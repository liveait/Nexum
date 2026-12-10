use nexum_resolver::{
    magnet::{MagnetInfo, parse_magnet},
    torrent::udp_tracker::{Error, discover},
};
use std::{
    net::{SocketAddr, UdpSocket},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

fn identity() -> MagnetInfo {
    parse_magnet("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").unwrap()
}

fn socket(addr: &str) -> UdpSocket {
    let socket = UdpSocket::bind(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
}

fn connect_reply(tracker: &UdpSocket) -> SocketAddr {
    let mut packet = [0; 128];
    let (length, client) = tracker.recv_from(&mut packet).unwrap();
    assert_eq!(length, 16);
    assert_eq!(&packet[..8], &0x41727101980u64.to_be_bytes());
    assert_eq!(&packet[8..12], &[0; 4]);
    let mut response = vec![0; 4];
    response.extend_from_slice(&packet[12..16]);
    response.extend_from_slice(&73_u64.to_be_bytes());
    response.push(42); // BEP 15 permits extension bytes on a connect reply.
    tracker.send_to(&response, client).unwrap();
    client
}

fn announce_reply(tracker: &UdpSocket, client: SocketAddr, url_data: &[u8], compact_peers: &[u8]) {
    let mut packet = [0; 1201];
    let (length, source) = tracker.recv_from(&mut packet).unwrap();
    assert_eq!(source, client);
    assert_eq!(&packet[..8], &73_u64.to_be_bytes());
    assert_eq!(&packet[8..12], &1_u32.to_be_bytes());
    assert_eq!(&packet[16..36], identity().info_hash());
    assert_eq!(&packet[36..56], &[97; 20]);
    assert_eq!(&packet[56..64], &[0; 8]);
    assert_eq!(&packet[64..72], &1_u64.to_be_bytes());
    assert_eq!(&packet[72..88], &[0; 16]);
    assert_eq!(&packet[92..96], &32_u32.to_be_bytes());
    assert_eq!(&packet[96..98], &[0; 2]);
    let options = &packet[98..length];
    let mut decoded = Vec::new();
    let mut offset = 0;
    while offset < options.len() {
        assert_eq!(options[offset], 2);
        let chunk = options[offset + 1] as usize;
        assert!(chunk != 0);
        offset += 2;
        decoded.extend_from_slice(&options[offset..offset + chunk]);
        offset += chunk;
    }
    assert_eq!(decoded, url_data);

    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&1_u32.to_be_bytes());
    response[4..8].copy_from_slice(&packet[12..16]);
    response.extend_from_slice(compact_peers);
    tracker.send_to(&response, client).unwrap();
}

fn round_trip(
    bind: &str,
    url_data: &'static [u8],
    peers: Vec<u8>,
) -> Result<Vec<SocketAddr>, Error> {
    let tracker = socket(bind);
    let endpoint = tracker.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let client = connect_reply(&tracker);
        announce_reply(&tracker, client, url_data, &peers);
    });
    let result = discover(
        endpoint,
        identity(),
        [97; 20],
        url_data,
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(3),
    );
    worker.join().unwrap();
    result
}

#[test]
fn forwards_exact_bytes_and_decodes_ipv4_peers() {
    let peers = [127, 0, 0, 1, 0x10, 0x11, 192, 0, 2, 64, 0x12, 0x13];
    let url_data = b"/a%2f/../b+?key=literal%26part&empty=";
    let discovered = round_trip("127.0.0.1:0", url_data, peers.to_vec()).unwrap();
    assert_eq!(
        discovered,
        [
            "127.0.0.1:4113".parse::<SocketAddr>().unwrap(),
            "192.0.2.64:4627".parse().unwrap()
        ]
    );
}

#[test]
fn decodes_ipv6_and_splits_long_url_data_without_changing_bytes() {
    static URL_DATA: [u8; 256] = {
        let mut data = [b'a'; 256];
        data[0] = b'/';
        data
    };
    let mut peers = std::net::Ipv6Addr::LOCALHOST.octets().to_vec();
    peers.extend_from_slice(&51413_u16.to_be_bytes());
    let discovered = round_trip("[::1]:0", &URL_DATA, peers).unwrap();
    assert_eq!(discovered, ["[::1]:51413".parse::<SocketAddr>().unwrap()]);
}

#[test]
fn rejects_malformed_oversized_and_overcount_announce_replies() {
    for (peers, error) in [
        (vec![0; 7], Error::InvalidReply),
        (vec![0; 6 * 33], Error::ReplyLimit),
        (vec![0; 2049], Error::ReplyLimit),
    ] {
        assert_eq!(round_trip("127.0.0.1:0", b"", peers), Err(error));
    }
}

#[test]
fn wrong_transaction_and_wrong_source_cannot_complete_connect() {
    let tracker = socket("127.0.0.1:0");
    let impostor = socket("127.0.0.1:0");
    let endpoint = tracker.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let mut request = [0; 16];
        let (_, client) = tracker.recv_from(&mut request).unwrap();
        let mut reply = [0; 16];
        reply[4..8].copy_from_slice(&request[12..16]);
        impostor.send_to(&reply, client).unwrap();
        reply[4] ^= 1;
        tracker.send_to(&reply, client).unwrap();
        tracker
    });
    assert_eq!(
        discover(
            endpoint,
            identity(),
            [97; 20],
            b"",
            &AtomicBool::new(false),
            Instant::now() + Duration::from_millis(400),
        ),
        Err(Error::Deadline)
    );
    worker.join().unwrap();
}

#[test]
fn cancel_interrupts_wait_and_large_requests_send_nothing() {
    let tracker = socket("127.0.0.1:0");
    let endpoint = tracker.local_addr().unwrap();
    let cancelled = AtomicBool::new(false);
    assert_eq!(
        discover(
            endpoint,
            identity(),
            [97; 20],
            &vec![b'a'; 1200],
            &cancelled,
            Instant::now() + Duration::from_secs(3),
        ),
        Err(Error::RequestLimit)
    );
    let rejected = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            discover(
                endpoint,
                identity(),
                [97; 20],
                b"",
                &cancelled,
                Instant::now() + Duration::from_secs(3),
            )
        });
        let mut packet = [0; 17];
        let (length, _) = tracker.recv_from(&mut packet).unwrap();
        assert_eq!(length, 16);
        cancelled.store(true, Ordering::Release);
        worker.join().unwrap()
    });
    assert_eq!(rejected, Err(Error::Cancelled));
}

#[test]
fn ipv4_mapped_tracker_responses_use_ipv4_stride() {
    let tracker = socket("127.0.0.1:0");
    let endpoint = format!(
        "[::ffff:127.0.0.1]:{}",
        tracker.local_addr().unwrap().port()
    )
    .parse()
    .unwrap();
    let worker = thread::spawn(move || {
        let client = connect_reply(&tracker);
        assert!(client.is_ipv4());
        announce_reply(&tracker, client, b"", &[127, 0, 0, 1, 0x10, 0x11]);
    });
    let peers = discover(
        endpoint,
        identity(),
        [97; 20],
        b"",
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(3),
    );
    worker.join().unwrap();
    assert_eq!(
        peers.unwrap(),
        ["127.0.0.1:4113".parse::<SocketAddr>().unwrap()]
    );
}

#[test]
fn incorrect_transactions_consume_budget_and_tracker_text_stays_private() {
    for reject in [false, true] {
        let tracker = socket("127.0.0.1:0");
        let endpoint = tracker.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let mut request = [0; 16];
            let (_, client) = tracker.recv_from(&mut request).unwrap();
            let mut reply = 3_u32.to_be_bytes().to_vec();
            reply.extend_from_slice(&request[12..]);
            reply.extend_from_slice(b"private tracker text");
            if reject {
                tracker.send_to(&reply, client).unwrap();
            } else {
                reply[4] ^= 1;
                for _ in 0..64 {
                    tracker.send_to(&reply, client).unwrap();
                }
            }
            tracker
        });
        let error = discover(
            endpoint,
            identity(),
            [97; 20],
            b"",
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap_err();
        worker.join().unwrap();
        if reject {
            assert_eq!(error.to_string(), "tracker_rejected_announce");
        } else {
            assert_eq!(error, Error::ReplyLimit);
        }
    }
}

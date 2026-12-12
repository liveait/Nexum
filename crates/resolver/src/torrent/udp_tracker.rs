//! Bounded BEP 15/41 announce for an already authorized, literal tracker.
//! Peer addresses in the reply require independent authorization before use.

use crate::magnet::MagnetInfo;
use std::{
    fmt, io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const PROTOCOL_ID: u64 = 0x41727101980;
const CONNECT: u32 = 0;
const ANNOUNCE: u32 = 1;
const TRACKER_ERROR: u32 = 3;
const URL_DATA: u8 = 2;
pub const MAX_REQUEST: usize = 1200;
pub const MAX_REPLY: usize = 2048;
pub const MAX_DATAGRAMS: usize = 64;
pub const MAX_PEERS: usize = 32;
const CONTROL_WINDOW: Duration = Duration::from_millis(100);
const METADATA_TIMEOUT: Duration = Duration::from_secs(60);
const INITIAL_RETRY: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    Deadline,
    InvalidEndpoint,
    RequestLimit,
    ReplyLimit,
    InvalidReply,
    Rejected,
    Io,
    Entropy,
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Deadline => "tracker_deadline_exceeded",
            Self::InvalidEndpoint => "invalid_tracker_endpoint",
            Self::RequestLimit => "tracker_request_limit",
            Self::ReplyLimit => "tracker_reply_limit",
            Self::InvalidReply => "invalid_tracker_reply",
            Self::Rejected => "tracker_rejected_announce",
            Self::Io => "tracker_io_failed",
            Self::Entropy => "tracker_entropy_unavailable",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for Error {}

/// Announce metadata interest to an authorized endpoint. The caller must select
/// and authorize the tracker, and authorize compact peer addresses independently.
pub fn discover(
    tracker: SocketAddr,
    identity: MagnetInfo,
    peer_id: [u8; 20],
    url_data: &[u8],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, Error> {
    if !super::metadata::valid_peer(tracker) {
        return Err(Error::InvalidEndpoint);
    }
    let tracker = match tracker {
        SocketAddr::V6(addr) => addr
            .ip()
            .to_ipv4_mapped()
            .map_or(tracker, |ip| (ip, addr.port()).into()),
        SocketAddr::V4(_) => tracker,
    };
    let ipv4 = tracker.is_ipv4();
    let mut entropy = [[0; 4]; 3];
    getrandom::fill(entropy.as_flattened_mut()).map_err(|_| Error::Entropy)?;
    let [connect_tx, announce_tx, key] = entropy;
    let mut request = announce_request(identity, peer_id, announce_tx, key, url_data)?;

    let local = if ipv4 { "0.0.0.0:0" } else { "[::]:0" };
    let deadline = deadline.min(Instant::now() + METADATA_TIMEOUT);
    check(cancel, deadline)?;
    let socket = UdpSocket::bind(local).map_err(|_| Error::Io)?;
    socket.connect(tracker).map_err(|_| Error::Io)?;
    let mut exchange = Exchange {
        socket,
        cancel,
        deadline,
        remaining: MAX_DATAGRAMS,
        reply: [0; MAX_REPLY + 1],
    };

    let mut connect = [0; 16];
    connect[..8].copy_from_slice(&PROTOCOL_ID.to_be_bytes());
    connect[12..].copy_from_slice(&connect_tx);
    let response = exchange.request(&connect, CONNECT, connect_tx)?;
    let connection = response.get(8..16).ok_or(Error::InvalidReply)?;
    request[..8].copy_from_slice(connection);

    let response = exchange.request(&request, ANNOUNCE, announce_tx)?;
    compact_peers(response.get(20..).ok_or(Error::InvalidReply)?, ipv4)
}

const ANNOUNCE_HEADER: usize = 98;
const URL_DATA_CHUNK: usize = 255;

pub(super) fn fits_announce(url_data_len: usize) -> bool {
    url_data_len <= MAX_REQUEST - ANNOUNCE_HEADER
        && ANNOUNCE_HEADER + url_data_len + 2 * url_data_len.div_ceil(URL_DATA_CHUNK) <= MAX_REQUEST
}

fn announce_request(
    identity: MagnetInfo,
    peer_id: [u8; 20],
    transaction: [u8; 4],
    key: [u8; 4],
    url_data: &[u8],
) -> Result<Vec<u8>, Error> {
    if !fits_announce(url_data.len()) {
        return Err(Error::RequestLimit);
    }
    let mut packet = vec![0; ANNOUNCE_HEADER];
    packet[8..12].copy_from_slice(&ANNOUNCE.to_be_bytes());
    packet[12..16].copy_from_slice(&transaction);
    packet[16..36].copy_from_slice(identity.info_hash());
    packet[36..56].copy_from_slice(&peer_id);
    packet[64..72].copy_from_slice(&1_u64.to_be_bytes()); // Nonzero placeholder until metadata arrives.
    packet[88..92].copy_from_slice(&key);
    packet[92..96].copy_from_slice(&(MAX_PEERS as u32).to_be_bytes());
    for chunk in url_data.chunks(URL_DATA_CHUNK) {
        packet.extend_from_slice(&[URL_DATA, chunk.len() as u8]);
        packet.extend_from_slice(chunk);
    }
    Ok(packet)
}

fn check(cancel: &AtomicBool, deadline: Instant) -> Result<Instant, Error> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let now = Instant::now();
    if now >= deadline {
        return Err(Error::Deadline);
    }
    Ok(now)
}

struct Exchange<'a> {
    socket: UdpSocket,
    cancel: &'a AtomicBool,
    deadline: Instant,
    remaining: usize,
    reply: [u8; MAX_REPLY + 1],
}

impl Exchange<'_> {
    fn request(
        &mut self,
        packet: &[u8],
        action: u32,
        transaction: [u8; 4],
    ) -> Result<&[u8], Error> {
        if self.remaining == 0 {
            return Err(Error::ReplyLimit);
        }
        let mut next_send = check(self.cancel, self.deadline)?;
        let mut retry = INITIAL_RETRY;
        let matching_length = loop {
            let now = check(self.cancel, self.deadline)?;
            if now >= next_send {
                self.socket
                    .set_write_timeout(Some(
                        self.deadline
                            .saturating_duration_since(now)
                            .min(CONTROL_WINDOW),
                    ))
                    .map_err(|_| Error::Io)?;
                match self.socket.send(packet) {
                    Ok(n) if n == packet.len() => {
                        next_send = now + retry;
                        retry *= 2;
                    }
                    Err(error) if transient(&error) => continue,
                    _ => return Err(Error::Io),
                }
            }
            let now = check(self.cancel, self.deadline)?;
            if now >= next_send {
                continue;
            }
            let timeout = self
                .deadline
                .min(next_send)
                .duration_since(now)
                .min(CONTROL_WINDOW);
            self.socket
                .set_read_timeout(Some(timeout))
                .map_err(|_| Error::Io)?;
            let length = match self.socket.recv(&mut self.reply) {
                Ok(length) => length,
                Err(error) if transient(&error) => continue,
                // Winsock reports truncated datagrams as WSAEMSGSIZE.
                #[cfg(windows)]
                Err(error) if error.raw_os_error() == Some(10040) => return Err(Error::ReplyLimit),
                Err(_) => return Err(Error::Io),
            };
            check(self.cancel, self.deadline)?;
            self.remaining -= 1;
            if length > MAX_REPLY {
                return Err(Error::ReplyLimit);
            }
            if length < 8 || self.reply[4..8] != transaction {
                if self.remaining == 0 {
                    return Err(Error::ReplyLimit);
                }
                continue;
            }
            let received = u32::from_be_bytes(self.reply[..4].try_into().expect("action bytes"));
            if received == TRACKER_ERROR {
                return Err(Error::Rejected);
            }
            if received != action {
                return Err(Error::InvalidReply);
            }
            break length;
        };
        Ok(&self.reply[..matching_length])
    }
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn compact_peers(bytes: &[u8], ipv4: bool) -> Result<Vec<SocketAddr>, Error> {
    let stride = if ipv4 { 6 } else { 18 };
    let peers = bytes.chunks_exact(stride);
    if !peers.remainder().is_empty() {
        return Err(Error::InvalidReply);
    }
    if peers.len() > MAX_PEERS {
        return Err(Error::ReplyLimit);
    }
    Ok(peers
        .map(|peer| {
            let port = u16::from_be_bytes(peer[stride - 2..].try_into().expect("two port bytes"));
            if ipv4 {
                let addr: [u8; 4] = peer[..4].try_into().expect("four IPv4 bytes");
                (Ipv4Addr::from(addr), port).into()
            } else {
                let addr: [u8; 16] = peer[..16].try_into().expect("16 IPv6 bytes");
                (Ipv6Addr::from(addr), port).into()
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announce_serializes_supplied_key_and_peer_limit() {
        let identity = crate::magnet::parse_magnet(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        )
        .unwrap();
        let key = [0x12, 0x34, 0x56, 0x78];
        let packet = announce_request(identity, [0; 20], [0; 4], key, b"").unwrap();

        assert_eq!(&packet[88..92], &key);
        assert_eq!(&packet[92..96], &(MAX_PEERS as u32).to_be_bytes());
        assert_eq!(MAX_PEERS, 32);
    }
}

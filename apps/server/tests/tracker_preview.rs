use nexum_core::nexum_resolver::torrent::inspect_metainfo;
use rcgen::generate_simple_self_signed;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOKEN: &str = "SERVER_AUTH_PASSWORD_SENTINEL";
const PASSKEY: &str = "TRACKER_PASSKEY_SENTINEL";
const FIXTURE_CHANNEL_WAIT: Duration = Duration::from_secs(15);
const FIXTURE_SOCKET_WAIT: Duration = Duration::from_secs(30);
const FIXTURE_PEER_WAIT: Duration = Duration::from_secs(20);
const FIXTURE_RELEASE_WAIT: Duration = Duration::from_secs(40);
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
enum PeerEvent {
    Accepted(usize),
    Closed(usize),
}

struct TestDir {
    root: PathBuf,
    data: PathBuf,
    output: PathBuf,
    cli_config: PathBuf,
    cert_pem: PathBuf,
    cert_key: PathBuf,
    server_config: PathBuf,
    server_log: PathBuf,
}

impl TestDir {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "nexum-tracker-consumer-{}-{stamp}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let data = root.join("server-data");
        let output = root.join("cli-output");
        let cli_config = root.join("cli-config");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&output).unwrap();
        fs::create_dir(&cli_config).unwrap();

        let generated = generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert_pem = root.join("server-cert.pem");
        let cert_key = root.join("server-key.pem");
        fs::write(&cert_pem, generated.cert.pem()).unwrap();
        fs::write(&cert_key, generated.key_pair.serialize_pem()).unwrap();
        Self {
            server_config: root.join("server.conf"),
            server_log: root.join("server.stderr"),
            root,
            data,
            output,
            cli_config,
            cert_pem,
            cert_key,
        }
    }

    fn configure_server(&self, trackers: &[String], peers: &[String]) {
        fs::write(
            &self.server_config,
            format!(
                "port={}\ndata_dir={}\nrequire_auth=true\nauth_scheme=Bearer\nauth_token={}\ntls_cert_path={}\ntls_key_path={}\nmagnet_udp_tracker_preview=true\nmagnet_udp_tracker_endpoints={}\nmagnet_udp_tracker_peer_endpoints={}\n",
                unused_tcp_port(),
                self.data.display(),
                TOKEN,
                self.cert_pem.display(),
                self.cert_key.display(),
                trackers.join(","),
                peers.join(",")
            ),
        )
        .unwrap();
        fs::create_dir_all(self.cli_config.join("nexum")).unwrap();
        fs::write(
            self.cli_config.join("nexum/config.txt"),
            format!("default_auth_scheme = Bearer\ndefault_auth_token = {TOKEN}\n"),
        )
        .unwrap();
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct StandaloneServer {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl StandaloneServer {
    fn start(dir: &TestDir) -> Self {
        let config = File::create(&dir.server_log).unwrap();
        let port = config_port(&dir.server_config);
        let mut child = Command::new(env!("CARGO_BIN_EXE_nexum-server"))
            .arg("--config")
            .arg(&dir.server_config)
            .env("RUST_LOG", "trace")
            .stdout(Stdio::null())
            .stderr(Stdio::from(config))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("standalone Server exited before listen: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "standalone Server did not listen"
            );
            thread::sleep(Duration::from_millis(10));
        }
        Self {
            child,
            port,
            log: dir.server_log.clone(),
        }
    }

    fn stop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for StandaloneServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn config_port(path: &Path) -> u16 {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("port="))
        .unwrap()
        .parse()
        .unwrap()
}

fn unused_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn cli_binary() -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--message-format=json",
            "-p",
            "nexum-cli",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "CLI build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["target"]["name"] == "nexum-cli" && record["executable"].is_string())
        .unwrap()["executable"]
        .as_str()
        .unwrap()
        .into()
}

fn run_cli(
    cli: &Path,
    dir: &TestDir,
    server: &StandaloneServer,
    arguments: &[&str],
    stdin: Option<&str>,
    with_credentials: bool,
) -> Output {
    spawn_cli(cli, dir, server, arguments, stdin, with_credentials)
        .wait_with_output()
        .unwrap()
}

fn spawn_cli(
    cli: &Path,
    dir: &TestDir,
    server: &StandaloneServer,
    arguments: &[&str],
    stdin: Option<&str>,
    with_credentials: bool,
) -> Child {
    let config = dir.cli_config.join("nexum/config.txt");
    let mut contents = format!("default_server = tls://localhost:{}\n", server.port);
    if with_credentials {
        contents.push_str(&format!(
            "default_auth_scheme = Bearer\ndefault_auth_token = {TOKEN}\n"
        ));
    }
    fs::write(config, contents).unwrap();
    let mut command = Command::new(cli);
    command
        .args(arguments)
        .env("XDG_CONFIG_HOME", &dir.cli_config)
        .env("SSL_CERT_FILE", &dir.cert_pem)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(stdin) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
    }
    child
}

fn wait_with_output_timeout(mut child: Child, timeout: Duration) -> Result<Output, ()> {
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(());
        }
        thread::sleep(Duration::from_millis(25));
    };
    Ok(Output {
        status,
        stdout: stdout_reader.join().unwrap(),
        stderr: stderr_reader.join().unwrap(),
    })
}

fn info() -> Vec<u8> {
    [
        b"d6:lengthi3e4:name5:a.txt12:piece lengthi4e6:pieces20:".as_slice(),
        &[0; 20],
        b"e",
    ]
    .concat()
}

fn identity() -> (String, Vec<u8>) {
    let info = info();
    let metainfo = [b"d4:info".as_slice(), &info, b"e"].concat();
    let inspected = inspect_metainfo(
        &metainfo,
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap();
    (inspected.info_hash, info)
}

fn magnet(trackers: &[String], hash: &str) -> String {
    let mut fields = vec![format!("xt=urn:btih:{hash}")];
    fields.extend(trackers.iter().map(|tracker| format!("tr={tracker}")));
    format!("magnet:?{}", fields.join("&"))
}

fn start_peer(
    info_hash: String,
    raw_info: Vec<u8>,
    peer_id: Option<Receiver<Vec<u8>>>,
    stalled: bool,
) -> (String, Receiver<()>, Receiver<()>, JoinHandle<()>) {
    start_peer_with_attempt_observer(info_hash, raw_info, peer_id, stalled, None)
}

fn start_peer_with_attempt_observer(
    info_hash: String,
    raw_info: Vec<u8>,
    peer_id: Option<Receiver<Vec<u8>>>,
    stalled: bool,
    attempt_observer: Option<(usize, mpsc::Sender<PeerEvent>)>,
) -> (String, Receiver<()>, Receiver<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    start_peer_on_listener(
        listener,
        info_hash,
        raw_info,
        peer_id,
        stalled,
        attempt_observer,
    )
}

fn start_peer_on_listener(
    listener: TcpListener,
    info_hash: String,
    raw_info: Vec<u8>,
    peer_id: Option<Receiver<Vec<u8>>>,
    stalled: bool,
    attempt_observer: Option<(usize, mpsc::Sender<PeerEvent>)>,
) -> (String, Receiver<()>, Receiver<()>, JoinHandle<()>) {
    listener.set_nonblocking(false).unwrap();
    let address = listener.local_addr().unwrap();
    let (connected_tx, connected) = mpsc::channel();
    let (closed_tx, closed) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        if let Some((index, observer)) = &attempt_observer {
            observer.send(PeerEvent::Accepted(*index)).unwrap();
        }
        peer.set_read_timeout(Some(FIXTURE_PEER_WAIT)).unwrap();
        peer.set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut handshake = [0; 68];
        peer.read_exact(&mut handshake).unwrap();
        assert_eq!(&handshake[..20], b"\x13BitTorrent protocol");
        assert_eq!(hex(&handshake[28..48]), info_hash);
        if let Some(peer_id) = peer_id {
            assert_eq!(
                handshake[48..68],
                peer_id.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap()
            );
        }
        peer.write_all(&handshake).unwrap();

        assert_eq!(
            read_peer_frame(&mut peer),
            b"\x14\x00d1:md11:ut_metadatai1eee"
        );
        let extension = format!(
            "\x14\x00d1:md11:ut_metadatai7ee13:metadata_sizei{}ee",
            raw_info.len()
        );
        write_peer_frame(&mut peer, extension.as_bytes());
        assert_eq!(
            read_peer_frame(&mut peer),
            b"\x14\x07d8:msg_typei0e5:piecei0ee"
        );
        connected_tx.send(()).unwrap();
        if !stalled {
            let header = format!(
                "\x14\x01d8:msg_typei1e5:piecei0e10:total_sizei{}ee",
                raw_info.len()
            );
            write_peer_frame(&mut peer, &[header.as_bytes(), &raw_info].concat());
        }
        let mut byte = [0; 1];
        assert_eq!(
            peer.read(&mut byte).unwrap(),
            0,
            "inspector must close peer socket"
        );
        if let Some((index, observer)) = &attempt_observer {
            observer.send(PeerEvent::Closed(*index)).unwrap();
        }
        closed_tx.send(()).unwrap();
    });
    (address.to_string(), connected, closed, worker)
}

fn start_stalled_handshake_peer(
    info_hash: String,
    peer_id: Receiver<Vec<u8>>,
) -> (String, Receiver<()>, Receiver<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (handshake_received_tx, handshake_received) = mpsc::channel();
    let (closed_tx, closed) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(FIXTURE_PEER_WAIT)).unwrap();
        let mut handshake = [0; 68];
        peer.read_exact(&mut handshake).unwrap();
        assert_eq!(&handshake[..20], b"\x13BitTorrent protocol");
        assert_eq!(hex(&handshake[28..48]), info_hash);
        assert_eq!(
            handshake[48..68],
            peer_id.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap()
        );
        handshake_received_tx.send(()).unwrap();
        let mut byte = [0; 1];
        assert_eq!(
            peer.read(&mut byte).unwrap(),
            0,
            "cancel must close a peer blocked before its handshake reply"
        );
        closed_tx.send(()).unwrap();
    });
    (address.to_string(), handshake_received, closed, worker)
}

fn start_quick_failure_peer(
    info_hash: String,
    index: usize,
    attempt_observer: mpsc::Sender<PeerEvent>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (attempted_tx, attempted) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        attempt_observer.send(PeerEvent::Accepted(index)).unwrap();
        peer.set_read_timeout(Some(FIXTURE_PEER_WAIT)).unwrap();
        let mut handshake = [0; 68];
        peer.read_exact(&mut handshake).unwrap();
        assert_eq!(&handshake[..20], b"\x13BitTorrent protocol");
        assert_eq!(hex(&handshake[28..48]), info_hash);
        attempted_tx.send(()).unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let mut byte = [0; 1];
        assert_eq!(
            peer.read(&mut byte).unwrap(),
            0,
            "inspector must close the failed peer socket"
        );
        attempt_observer.send(PeerEvent::Closed(index)).unwrap();
    });
    (address.to_string(), attempted, worker)
}

fn read_peer_frame(peer: &mut TcpStream) -> Vec<u8> {
    let mut length = [0; 4];
    peer.read_exact(&mut length).unwrap();
    let length = u32::from_be_bytes(length) as usize;
    assert!(length < 1024);
    let mut frame = vec![0; length];
    peer.read_exact(&mut frame).unwrap();
    frame
}

fn write_peer_frame(peer: &mut TcpStream, frame: &[u8]) {
    peer.write_all(&(frame.len() as u32).to_be_bytes()).unwrap();
    peer.write_all(frame).unwrap();
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn tracker_fixture(
    expected_hash: String,
    expected_url_data: Vec<u8>,
    peer: Option<String>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    tracker_fixture_with_peers(
        expected_hash,
        expected_url_data,
        peer.into_iter().collect(),
        peer_id,
    )
}

fn tracker_fixture_with_peers(
    expected_hash: String,
    expected_url_data: Vec<u8>,
    peers: Vec<String>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    let mut compact_peers = Vec::with_capacity(peers.len() * 6);
    for peer in peers {
        let endpoint = peer.parse::<std::net::SocketAddr>().unwrap();
        let std::net::SocketAddr::V4(endpoint) = endpoint else {
            panic!("fixture expects IPv4 peer");
        };
        compact_peers.extend_from_slice(&endpoint.ip().octets());
        compact_peers.extend_from_slice(&endpoint.port().to_be_bytes());
    }
    tracker_fixture_with_announce_payload(expected_hash, expected_url_data, compact_peers, peer_id)
}

fn tracker_fixture_with_ipv6_peers(
    expected_hash: String,
    expected_url_data: Vec<u8>,
    peers: Vec<String>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    let mut compact_peers = Vec::with_capacity(peers.len() * 18);
    for peer in peers {
        let endpoint = peer.parse::<std::net::SocketAddr>().unwrap();
        let std::net::SocketAddr::V6(endpoint) = endpoint else {
            panic!("fixture expects IPv6 peer");
        };
        compact_peers.extend_from_slice(&endpoint.ip().octets());
        compact_peers.extend_from_slice(&endpoint.port().to_be_bytes());
    }
    tracker_fixture_with_announce_response_on(
        UdpSocket::bind("[::1]:0").unwrap(),
        expected_hash,
        expected_url_data,
        1,
        compact_peers,
        peer_id,
    )
}

fn tracker_fixture_with_announce_payload(
    expected_hash: String,
    expected_url_data: Vec<u8>,
    announce_payload: Vec<u8>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    tracker_fixture_with_announce_response(
        expected_hash,
        expected_url_data,
        1,
        announce_payload,
        peer_id,
    )
}

fn tracker_fixture_with_announce_response(
    expected_hash: String,
    expected_url_data: Vec<u8>,
    announce_action: u32,
    announce_payload: Vec<u8>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    tracker_fixture_with_announce_response_on(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        expected_hash,
        expected_url_data,
        announce_action,
        announce_payload,
        peer_id,
    )
}

fn tracker_fixture_with_announce_response_on(
    socket: UdpSocket,
    expected_hash: String,
    expected_url_data: Vec<u8>,
    announce_action: u32,
    announce_payload: Vec<u8>,
    peer_id: mpsc::Sender<Vec<u8>>,
) -> (String, Receiver<()>, JoinHandle<()>) {
    socket.set_read_timeout(Some(FIXTURE_SOCKET_WAIT)).unwrap();
    let address = socket.local_addr().unwrap();
    let (announced_tx, announced) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut request = [0; 1400];
        let (length, source) = socket.recv_from(&mut request).unwrap();
        assert_eq!(length, 16);
        assert_eq!(
            u64::from_be_bytes(request[..8].try_into().unwrap()),
            0x41727101980
        );
        assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 0);
        let connect_transaction = request[12..16].to_vec();
        let connection_id = 0x0102030405060708u64;
        let mut response = Vec::new();
        response.extend_from_slice(&0u32.to_be_bytes());
        response.extend_from_slice(&connect_transaction);
        response.extend_from_slice(&connection_id.to_be_bytes());
        socket.send_to(&response, source).unwrap();

        let (length, source) = socket.recv_from(&mut request).unwrap();
        assert!(length >= 98);
        assert_eq!(
            u64::from_be_bytes(request[..8].try_into().unwrap()),
            connection_id
        );
        assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 1);
        let transaction = request[12..16].to_vec();
        assert_eq!(hex(&request[16..36]), expected_hash);
        assert_eq!(u64::from_be_bytes(request[56..64].try_into().unwrap()), 0);
        assert_eq!(u64::from_be_bytes(request[64..72].try_into().unwrap()), 1);
        assert_eq!(u64::from_be_bytes(request[72..80].try_into().unwrap()), 0);
        assert_eq!(u32::from_be_bytes(request[80..84].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_be_bytes(request[92..96].try_into().unwrap()),
            32,
            "announce requests at most 32 raw peers"
        );
        assert_eq!(u16::from_be_bytes(request[96..98].try_into().unwrap()), 0);
        assert_eq!(request[98], 2, "BEP 41 URLData extension type");
        assert_eq!(request[99] as usize, expected_url_data.len());
        assert_eq!(&request[100..length], expected_url_data);
        peer_id.send(request[36..56].to_vec()).unwrap();
        announced_tx.send(()).unwrap();

        let mut response = Vec::new();
        response.extend_from_slice(&announce_action.to_be_bytes());
        response.extend_from_slice(&transaction);
        response.extend_from_slice(&1800u32.to_be_bytes());
        response.extend_from_slice(&0u32.to_be_bytes());
        response.extend_from_slice(&0u32.to_be_bytes());
        response.extend_from_slice(&announce_payload);
        socket.send_to(&response, source).unwrap();
    });
    (address.to_string(), announced, worker)
}

fn tracker_fixture_with_connect_action(action: u32) -> (String, Receiver<()>, JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(FIXTURE_SOCKET_WAIT)).unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let (request_tx, request_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut request = [0; 1400];
        let (length, source) = socket.recv_from(&mut request).unwrap();
        assert_eq!(length, 16);
        assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 0);
        let mut response = Vec::new();
        response.extend_from_slice(&action.to_be_bytes());
        response.extend_from_slice(&request[12..16]);
        response.extend_from_slice(&0x0102030405060708u64.to_be_bytes());
        socket.send_to(&response, source).unwrap();
        request_tx.send(()).unwrap();
    });
    (address, request_rx, worker)
}

fn waiting_tracker_fixture() -> (String, Receiver<()>, mpsc::Sender<()>, JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(FIXTURE_SOCKET_WAIT)).unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let (announced_tx, announced) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut request = [0; 1400];
        let (length, source) = socket.recv_from(&mut request).unwrap();
        assert_eq!(length, 16);
        assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 0);
        let connection_id = 0x0807060504030201u64;
        let mut response = Vec::new();
        response.extend_from_slice(&0u32.to_be_bytes());
        response.extend_from_slice(&request[12..16]);
        response.extend_from_slice(&connection_id.to_be_bytes());
        socket.send_to(&response, source).unwrap();
        let (length, _) = socket.recv_from(&mut request).unwrap();
        assert!(length >= 100);
        assert_eq!(
            u64::from_be_bytes(request[..8].try_into().unwrap()),
            connection_id
        );
        assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 1);
        announced_tx.send(()).unwrap();
        release_rx.recv_timeout(FIXTURE_RELEASE_WAIT).unwrap();
    });
    (address, announced, release, worker)
}

fn assert_no_inspection_persistence(dir: &TestDir, sentinels: &[&str]) {
    assert_eq!(fs::read_dir(&dir.output).unwrap().count(), 0);
    let db = rusqlite::Connection::open(dir.data.join("nexum.sqlite")).unwrap();
    for table in ["tasks", "task_origins", "origin_cleanup"] {
        let count = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
        assert_eq!(count, 0, "inspection must not persist {table} rows");
    }
    drop(db);
    let database = fs::read(dir.data.join("nexum.sqlite")).unwrap();
    let database = String::from_utf8_lossy(&database);
    for sentinel in sentinels {
        assert!(!database.contains(sentinel), "SQLite contains {sentinel}");
    }
}

fn assert_tcp_listener_unconnected(listener: &TcpListener) {
    assert!(matches!(
        listener.accept(),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
}

fn assert_standalone_tracker_announce_error(announce_payload: Vec<u8>, expected_error: &str) {
    assert_standalone_tracker_announce_response_error(1, announce_payload, expected_error);
}

fn assert_standalone_tracker_announce_response_error(
    action: u32,
    announce_payload: Vec<u8>,
    expected_error: &str,
) {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let peer_trap = TcpListener::bind("127.0.0.1:0").unwrap();
    peer_trap.set_nonblocking(true).unwrap();
    let peer_address = peer_trap.local_addr().unwrap().to_string();
    let (peer_id_tx, peer_id_rx) = mpsc::channel();
    let (tracker, announced, tracker_worker) = tracker_fixture_with_announce_response(
        info_hash.clone(),
        format!("/announce?token={PASSKEY}").into_bytes(),
        action,
        announce_payload,
        peer_id_tx,
    );
    dir.configure_server(
        std::slice::from_ref(&tracker),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(
        &[format!("udp://{tracker}/announce?token={PASSKEY}")],
        &info_hash,
    );
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    assert!(!output.status.success());
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();
    drop(peer_id_rx);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(expected_error), "{stderr}");
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(!stdout.contains(value), "CLI stdout leaked {value}");
        assert!(!stderr.contains(value), "CLI stderr leaked {value}");
    }
    assert_tcp_listener_unconnected(&peer_trap);

    server.stop();
    let server_stderr = server.stderr();
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(
            !server_stderr.contains(value),
            "Server stderr leaked {value}"
        );
    }
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &tracker, &peer_address]);
}

fn assert_standalone_tracker_connect_error(action: u32, expected_error: &str) {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let peer_trap = TcpListener::bind("127.0.0.1:0").unwrap();
    peer_trap.set_nonblocking(true).unwrap();
    let peer_address = peer_trap.local_addr().unwrap().to_string();
    let (tracker, request_seen, tracker_worker) = tracker_fixture_with_connect_action(action);
    dir.configure_server(
        std::slice::from_ref(&tracker),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(
        &[format!("udp://{tracker}/announce?token={PASSKEY}")],
        &info_hash,
    );
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    assert!(!output.status.success());
    request_seen.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(expected_error), "{stderr}");
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(!stdout.contains(value), "CLI stdout leaked {value}");
        assert!(!stderr.contains(value), "CLI stderr leaked {value}");
    }
    assert_tcp_listener_unconnected(&peer_trap);

    server.stop();
    let server_stderr = server.stderr();
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(
            !server_stderr.contains(value),
            "Server stderr leaked {value}"
        );
    }
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &tracker, &peer_address]);
}

#[test]
fn standalone_cli_selects_tracker_and_verifies_actual_bep9_metadata() {
    let dir = TestDir::new();
    let (info_hash, raw_info) = identity();
    let (peer_id_tx, peer_id_rx) = mpsc::channel();
    let (peer_address, peer_connected, peer_closed, peer_worker) =
        start_peer(info_hash.clone(), raw_info.clone(), Some(peer_id_rx), false);
    let url_data = format!("/announce?token={PASSKEY}").into_bytes();
    let unselected_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    unselected_socket.set_nonblocking(true).unwrap();
    let unselected = format!("udp://{}", unselected_socket.local_addr().unwrap());
    let (selected, announced, tracker_worker) = tracker_fixture(
        info_hash.clone(),
        url_data.clone(),
        Some(peer_address.clone()),
        peer_id_tx,
    );
    let selected_uri = format!("udp://{selected}/announce?token={PASSKEY}");
    dir.configure_server(
        std::slice::from_ref(&selected),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(&[unselected, selected_uri], &info_hash);
    let selection_check =
        nexum_core::nexum_resolver::torrent::tracker_selection::select(&source, 1)
            .map(|tracker| tracker.url_data().to_vec())
            .map_err(|error| format!("{error:?}"));
    assert!(
        selection_check.is_ok(),
        "fixture Magnet must select tracker: {selection_check:?}; {source}"
    );
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "1",
        ],
        Some(&source),
        true,
    );
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_connected.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_closed.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();
    peer_worker.join().unwrap();

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["info_hash"], info_hash);
    assert_eq!(result["total_bytes"], 3);
    assert_eq!(result["files"][0]["path"], json!(["a.txt"]));
    for output in [&output.stdout, &output.stderr] {
        let output = String::from_utf8_lossy(output);
        assert!(!output.contains(&selected));
        assert!(!output.contains(&peer_address));
    }
    assert!(!String::from_utf8_lossy(&output.stdout).contains(PASSKEY));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(PASSKEY));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
    assert!(!server.stderr().contains(PASSKEY));
    assert!(!server.stderr().contains(TOKEN));
    assert!(!server.stderr().contains(&selected));
    assert!(!server.stderr().contains(&peer_address));
    assert!(
        fs::read_dir(&dir.data)
            .unwrap()
            .any(|entry| entry.unwrap().file_name() == "nexum.sqlite")
    );
    assert!(unselected_socket.recv_from(&mut [0; 1024]).is_err());
    assert_eq!(url_data, format!("/announce?token={PASSKEY}").as_bytes());
    server.stop();
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &selected, &peer_address]);
    assert!(!server.stderr().contains(PASSKEY));
}

#[test]
fn standalone_cli_inspects_metadata_over_ipv6_tracker_and_peer() {
    let dir = TestDir::new();
    let (info_hash, raw_info) = identity();
    let peer_listener = TcpListener::bind("[::1]:0").unwrap();
    let peer_address = peer_listener.local_addr().unwrap().to_string();
    let (peer_id_tx, peer_id_rx) = mpsc::channel();
    let (_, peer_connected, peer_closed, peer_worker) = start_peer_on_listener(
        peer_listener,
        info_hash.clone(),
        raw_info,
        Some(peer_id_rx),
        false,
        None,
    );
    let (tracker, announced, tracker_worker) = tracker_fixture_with_ipv6_peers(
        info_hash.clone(),
        format!("/announce?token={PASSKEY}").into_bytes(),
        vec![peer_address.clone()],
        peer_id_tx,
    );
    dir.configure_server(
        std::slice::from_ref(&tracker),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let encoded_tracker = tracker.replace('[', "%5B").replace(']', "%5D");
    let source = magnet(
        &[format!("udp://{encoded_tracker}/announce?token={PASSKEY}")],
        &info_hash,
    );
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_connected.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_closed.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();
    peer_worker.join().unwrap();

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["info_hash"], info_hash);
    assert_eq!(result["total_bytes"], 3);
    assert_eq!(result["files"][0]["path"], json!(["a.txt"]));
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        for bytes in [&output.stdout, &output.stderr] {
            assert!(
                !String::from_utf8_lossy(bytes).contains(value),
                "CLI output leaked {value}"
            );
        }
    }
    server.stop();
    let server_stderr = server.stderr();
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(
            !server_stderr.contains(value),
            "Server stderr leaked {value}"
        );
    }
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &tracker, &peer_address]);
}

#[test]
fn standalone_cli_explicit_peer_ignores_allowlisted_tracker_in_magnet() {
    let dir = TestDir::new();
    let (info_hash, raw_info) = identity();
    let (peer_address, peer_connected, peer_closed, peer_worker) =
        start_peer(info_hash.clone(), raw_info, None, false);
    let tracker_trap = UdpSocket::bind("127.0.0.1:0").unwrap();
    tracker_trap.set_nonblocking(true).unwrap();
    let tracker_address = tracker_trap.local_addr().unwrap().to_string();
    let tracker_uri = format!("udp://{tracker_address}/announce?token={PASSKEY}");
    dir.configure_server(
        std::slice::from_ref(&tracker_address),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(std::slice::from_ref(&tracker_uri), &info_hash);
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &["torrent", "inspect-magnet", "--stdin", &peer_address],
        Some(&source),
        true,
    );
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    peer_connected.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_closed.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_worker.join().unwrap();
    assert!(matches!(
        tracker_trap.recv_from(&mut [0; 1400]),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["info_hash"], info_hash);
    assert_eq!(result["total_bytes"], 3);
    assert_eq!(result["files"][0]["path"], json!(["a.txt"]));
    for value in [
        PASSKEY,
        TOKEN,
        tracker_address.as_str(),
        peer_address.as_str(),
    ] {
        for output in [&output.stdout, &output.stderr] {
            assert!(
                !String::from_utf8_lossy(output).contains(value),
                "CLI output leaked {value}"
            );
        }
    }
    server.stop();
    let server_stderr = server.stderr();
    for value in [
        PASSKEY,
        TOKEN,
        tracker_address.as_str(),
        peer_address.as_str(),
    ] {
        assert!(
            !server_stderr.contains(value),
            "Server stderr leaked {value}"
        );
    }
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &tracker_address, &peer_address]);
}

#[test]
fn standalone_cli_rejects_announce_with_invalid_compact_ipv4_stride() {
    assert_standalone_tracker_announce_error(vec![0x7f], "invalid_tracker_reply");
}

#[test]
fn standalone_cli_rejects_connect_response_with_unexpected_action() {
    assert_standalone_tracker_connect_error(9, "invalid_tracker_reply");
}

#[test]
fn standalone_cli_rejects_announce_response_with_unexpected_action() {
    assert_standalone_tracker_announce_response_error(9, Vec::new(), "invalid_tracker_reply");
}

#[test]
fn standalone_cli_enforces_tracker_announce_deadline() {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let peer_trap = TcpListener::bind("127.0.0.1:0").unwrap();
    peer_trap.set_nonblocking(true).unwrap();
    let peer_address = peer_trap.local_addr().unwrap().to_string();
    let (tracker, announced, release, tracker_worker) = waiting_tracker_fixture();
    dir.configure_server(
        std::slice::from_ref(&tracker),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(
        &[format!("udp://{tracker}/announce?token={PASSKEY}")],
        &info_hash,
    );
    let started = Instant::now();
    let child = spawn_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    let output = match wait_with_output_timeout(child, Duration::from_secs(35)) {
        Ok(output) => output,
        Err(()) => {
            let _ = release.send(());
            panic!("CLI did not exit within the tracker deadline test watchdog");
        }
    };
    let elapsed = started.elapsed();
    assert!(!output.status.success());
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    release.send(()).unwrap();
    tracker_worker.join().unwrap();
    assert!(
        elapsed >= Duration::from_secs(18),
        "announce returned before the configured 20-second tracker budget: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(35),
        "announce exceeded its bounded tracker budget: {elapsed:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tracker_deadline_exceeded"), "{stderr}");
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(!stdout.contains(value), "CLI stdout leaked {value}");
        assert!(!stderr.contains(value), "CLI stderr leaked {value}");
    }
    assert_tcp_listener_unconnected(&peer_trap);
    server.stop();
    let server_stderr = server.stderr();
    for value in [PASSKEY, TOKEN, tracker.as_str(), peer_address.as_str()] {
        assert!(
            !server_stderr.contains(value),
            "Server stderr leaked {value}"
        );
    }
    assert_no_inspection_persistence(&dir, &[PASSKEY, TOKEN, &tracker, &peer_address]);
}

#[test]
fn standalone_cli_redacts_tracker_rejection_payload() {
    let payload = format!("rejected {PASSKEY}").into_bytes();
    assert_standalone_tracker_announce_response_error(3, payload, "tracker_rejected_announce");
}

#[test]
fn standalone_cli_rejects_oversized_announce_datagram() {
    const MAX_REPLY_BYTES: usize = 2048;
    const ANNOUNCE_HEADER_BYTES: usize = 20;
    let payload = vec![0; MAX_REPLY_BYTES + 1 - ANNOUNCE_HEADER_BYTES];
    assert_standalone_tracker_announce_error(payload, "tracker_reply_limit");
}

#[test]
fn standalone_cli_falls_back_to_fourth_tracker_peer_and_never_attempts_fifth() {
    let dir = TestDir::new();
    let (info_hash, raw_info) = identity();
    let (events_tx, events_rx) = mpsc::channel();
    let mut wrong_info = raw_info.clone();
    let name_offset = wrong_info
        .windows(b"a.txt".len())
        .position(|bytes| bytes == b"a.txt")
        .unwrap();
    wrong_info[name_offset] = b'b';

    let (wrong_peer_id_tx, wrong_peer_id_rx) = mpsc::channel();
    let (wrong_peer, wrong_peer_connected, wrong_peer_closed, wrong_peer_worker) =
        start_peer_with_attempt_observer(
            info_hash.clone(),
            wrong_info,
            Some(wrong_peer_id_rx),
            false,
            Some((1, events_tx.clone())),
        );
    let (second_peer, second_attempted, second_peer_worker) =
        start_quick_failure_peer(info_hash.clone(), 2, events_tx.clone());
    let (third_peer, third_attempted, third_peer_worker) =
        start_quick_failure_peer(info_hash.clone(), 3, events_tx.clone());
    let (valid_peer_id_tx, valid_peer_id_rx) = mpsc::channel();
    let (fourth_peer, fourth_peer_connected, fourth_peer_closed, fourth_peer_worker) =
        start_peer_with_attempt_observer(
            info_hash.clone(),
            raw_info,
            Some(valid_peer_id_rx),
            false,
            Some((4, events_tx.clone())),
        );
    drop(events_tx);
    let fifth_trap = TcpListener::bind("127.0.0.1:0").unwrap();
    fifth_trap.set_nonblocking(true).unwrap();
    let fifth_peer = fifth_trap.local_addr().unwrap().to_string();
    let peers = vec![
        wrong_peer.clone(),
        second_peer.clone(),
        third_peer.clone(),
        fourth_peer.clone(),
        fifth_peer.clone(),
    ];

    let (tracker_peer_id_tx, tracker_peer_id_rx) = mpsc::channel();
    let (tracker, announced, tracker_worker) = tracker_fixture_with_peers(
        info_hash.clone(),
        format!("/announce?token={PASSKEY}").into_bytes(),
        peers.clone(),
        tracker_peer_id_tx,
    );
    dir.configure_server(std::slice::from_ref(&tracker), &peers);
    let mut server = StandaloneServer::start(&dir);

    let peer_id_fanout = thread::spawn(move || {
        let peer_id = tracker_peer_id_rx
            .recv_timeout(FIXTURE_CHANNEL_WAIT)
            .unwrap();
        wrong_peer_id_tx.send(peer_id.clone()).unwrap();
        valid_peer_id_tx.send(peer_id).unwrap();
    });
    let cli = cli_binary();
    let source = magnet(
        &[format!("udp://{tracker}/announce?token={PASSKEY}")],
        &info_hash,
    );
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    wrong_peer_connected
        .recv_timeout(FIXTURE_CHANNEL_WAIT)
        .unwrap();
    wrong_peer_closed
        .recv_timeout(FIXTURE_CHANNEL_WAIT)
        .unwrap();
    second_attempted.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    third_attempted.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    fourth_peer_connected
        .recv_timeout(FIXTURE_CHANNEL_WAIT)
        .unwrap();
    fourth_peer_closed
        .recv_timeout(FIXTURE_CHANNEL_WAIT)
        .unwrap();
    peer_id_fanout.join().unwrap();
    tracker_worker.join().unwrap();
    wrong_peer_worker.join().unwrap();
    second_peer_worker.join().unwrap();
    third_peer_worker.join().unwrap();
    fourth_peer_worker.join().unwrap();
    let events = events_rx.try_iter().collect::<Vec<_>>();
    // The Server attempts tracker peers one at a time: each fetch owns its
    // socket until it returns, so the client closes peer i before connecting
    // to peer i+1. The fixtures emit Accepted/Closed from their own threads,
    // though, and a Closed(i) emission only happens once that thread observes
    // the EOF — under load it can lag behind Accepted(i+1), which fires the
    // moment the next connect lands. Cross-thread emission order is not
    // causally tied to client progress, so assert the guaranteed properties
    // instead of the raw interleaving: attempts happen strictly in order (a
    // fixture emits Accepted(i) before its handshake reply, which the client
    // must complete before connecting onward), each peer closes exactly once
    // (workers are joined before collection), and each close follows its own
    // accept (same-thread program order). The fifth-peer protections are
    // asserted below.
    let accepted = events
        .iter()
        .filter_map(|event| match event {
            PeerEvent::Accepted(index) => Some(*index),
            PeerEvent::Closed(_) => None,
        })
        .collect::<Vec<_>>();
    let mut closed = events
        .iter()
        .filter_map(|event| match event {
            PeerEvent::Accepted(_) => None,
            PeerEvent::Closed(index) => Some(*index),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        accepted,
        vec![1, 2, 3, 4],
        "Tracker peers must be attempted in order, with at most four attempts"
    );
    closed.sort_unstable();
    assert_eq!(
        closed,
        vec![1, 2, 3, 4],
        "Every attempted tracker peer must be closed exactly once"
    );
    for index in 1..=4 {
        let accepted_at = events
            .iter()
            .position(|event| *event == PeerEvent::Accepted(index))
            .expect("Accepted event asserted above");
        let closed_at = events
            .iter()
            .position(|event| *event == PeerEvent::Closed(index))
            .expect("Closed event asserted above");
        assert!(
            accepted_at < closed_at,
            "peer {index} must close only after its accept"
        );
    }
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, PeerEvent::Accepted(5) | PeerEvent::Closed(5))),
        "the fifth peer must not receive an event"
    );

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["info_hash"], info_hash);
    assert_eq!(result["total_bytes"], 3);
    assert_eq!(result["files"][0]["path"], json!(["a.txt"]));
    assert!(matches!(
        fifth_trap.accept(),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    for output in [&output.stdout, &output.stderr] {
        let output = String::from_utf8_lossy(output);
        assert!(!output.contains(PASSKEY));
        for peer in &peers {
            assert!(!output.contains(peer));
        }
    }
    server.stop();
    assert_no_inspection_persistence(
        &dir,
        &[
            PASSKEY,
            &tracker,
            &wrong_peer,
            &second_peer,
            &third_peer,
            &fourth_peer,
            &fifth_peer,
        ],
    );
    assert!(!server.stderr().contains(PASSKEY));
    for peer in &peers {
        assert!(!server.stderr().contains(peer));
    }
}

#[test]
fn standalone_cli_denies_unlisted_tracker_before_udp_traffic() {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let denied = UdpSocket::bind("127.0.0.1:0").unwrap();
    denied.set_nonblocking(true).unwrap();
    let denied_uri = format!("udp://{}", denied.local_addr().unwrap());
    let permitted = format!("127.0.0.1:{}", unused_tcp_port());
    let permitted_peer = format!("127.0.0.1:{}", unused_tcp_port());
    dir.configure_server(std::slice::from_ref(&permitted), &[permitted_peer]);
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let unauthenticated = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker-begin",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&magnet(std::slice::from_ref(&denied_uri), &info_hash)),
        false,
    );
    assert!(!unauthenticated.status.success());
    assert!(String::from_utf8_lossy(&unauthenticated.stderr).contains("authentication required"));
    assert!(!String::from_utf8_lossy(&unauthenticated.stderr).contains(TOKEN));
    let plaintext = Command::new(&cli)
        .args([
            "--server",
            &format!("127.0.0.1:{}", server.port),
            "torrent",
            "inspect-magnet-tracker-begin",
            "--stdin",
            "--tracker-index",
            "0",
        ])
        .env("XDG_CONFIG_HOME", dir.root.join("plain-cli-config"))
        .output()
        .unwrap();
    assert!(!plaintext.status.success());
    assert!(String::from_utf8_lossy(&plaintext.stderr).contains("requires verified TLS"));
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker-begin",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&magnet(std::slice::from_ref(&denied_uri), &info_hash)),
        true,
    );
    assert!(!output.status.success());
    let response = String::from_utf8_lossy(&output.stderr);
    assert!(response.contains("tracker_endpoint_denied"), "{response}");
    assert!(!response.contains(&denied_uri));
    assert!(denied.recv_from(&mut [0; 1024]).is_err());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&denied_uri));
    server.stop();
    assert_no_inspection_persistence(&dir, &[TOKEN, &denied_uri]);
    assert!(!server.stderr().contains(TOKEN));
}

#[test]
fn standalone_cli_rejects_tracker_returned_peer_without_separate_peer_authorization() {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let peer = TcpListener::bind("127.0.0.1:0").unwrap();
    peer.set_nonblocking(true).unwrap();
    let peer_address = peer.local_addr().unwrap().to_string();
    let (peer_id_tx, peer_id_rx) = mpsc::channel();
    let (tracker, announced, tracker_worker) = tracker_fixture(
        info_hash.clone(),
        b"/announce?token=PEER_POLICY_SENTINEL".to_vec(),
        Some(peer_address.clone()),
        peer_id_tx,
    );
    dir.configure_server(
        std::slice::from_ref(&tracker),
        &[format!("127.0.0.1:{}", unused_tcp_port())],
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&magnet(
            &[format!(
                "udp://{tracker}/announce?token=PEER_POLICY_SENTINEL"
            )],
            &info_hash,
        )),
        true,
    );
    assert!(!output.status.success());
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();
    assert!(peer_id_rx.recv_timeout(Duration::from_millis(10)).is_ok());
    assert!(
        peer.accept().is_err(),
        "unauthorized returned peer received traffic"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tracker_no_authorized_peers"), "{stderr}");
    assert!(!stderr.contains(&peer_address));
    assert!(!stderr.contains(&tracker));
    assert!(!stderr.contains("PEER_POLICY_SENTINEL"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&peer_address));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&tracker));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("PEER_POLICY_SENTINEL"));
    server.stop();
    assert_no_inspection_persistence(
        &dir,
        &["PEER_POLICY_SENTINEL", &peer_address, &tracker, TOKEN],
    );
    assert!(!server.stderr().contains(&peer_address));
    assert!(!server.stderr().contains(&tracker));
    assert!(!server.stderr().contains("PEER_POLICY_SENTINEL"));
}

#[test]
fn standalone_cli_cancels_during_metadata_reception_and_redacts_input() {
    let dir = TestDir::new();
    let (info_hash, raw_info) = identity();
    let (peer_id_tx, peer_id_rx) = mpsc::channel();
    let (peer_address, peer_connected, peer_closed, peer_worker) =
        start_peer(info_hash.clone(), raw_info, Some(peer_id_rx), true);
    let (tracker_address, announced, tracker_worker) = tracker_fixture(
        info_hash.clone(),
        b"/announce?token=cancel-sentinel".to_vec(),
        Some(peer_address.clone()),
        peer_id_tx,
    );
    dir.configure_server(
        std::slice::from_ref(&tracker_address),
        std::slice::from_ref(&peer_address),
    );
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let source = magnet(
        &[format!(
            "udp://{tracker_address}/announce?token=cancel-sentinel"
        )],
        &info_hash,
    );
    let begin_output = run_cli(
        &cli,
        &dir,
        &server,
        &[
            "torrent",
            "inspect-magnet-tracker-begin",
            "--stdin",
            "--tracker-index",
            "0",
        ],
        Some(&source),
        true,
    );
    assert!(
        begin_output.status.success(),
        "{}",
        String::from_utf8_lossy(&begin_output.stderr)
    );
    let begin: Value = serde_json::from_slice(&begin_output.stdout).unwrap();
    let id = begin["inspection_id"].as_str().unwrap();
    announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_connected.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();

    let cancel = run_cli(
        &cli,
        &dir,
        &server,
        &["torrent", "inspect-cancel", id],
        None,
        true,
    );
    assert!(
        cancel.status.success(),
        "{}",
        String::from_utf8_lossy(&cancel.stderr)
    );
    peer_closed.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    tracker_worker.join().unwrap();
    peer_worker.join().unwrap();
    let cancelled: Value = serde_json::from_slice(&cancel.stdout).unwrap();
    assert_eq!(cancelled["cancelled"], true);
    assert!(!String::from_utf8_lossy(&begin_output.stdout).contains("cancel-sentinel"));
    assert!(!String::from_utf8_lossy(&begin_output.stderr).contains("cancel-sentinel"));
    assert!(!String::from_utf8_lossy(&begin_output.stdout).contains(&peer_address));
    assert!(!String::from_utf8_lossy(&begin_output.stderr).contains(&peer_address));
    assert!(!String::from_utf8_lossy(&begin_output.stdout).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&begin_output.stderr).contains(TOKEN));
    assert!(!String::from_utf8_lossy(&cancel.stdout).contains("cancel-sentinel"));
    assert!(!String::from_utf8_lossy(&cancel.stderr).contains(TOKEN));
    assert!(!server.stderr().contains("cancel-sentinel"));
    assert!(!server.stderr().contains(&tracker_address));
    assert!(!server.stderr().contains(&peer_address));
    server.stop();
    assert_no_inspection_persistence(
        &dir,
        &["cancel-sentinel", TOKEN, &tracker_address, &peer_address],
    );
}

#[test]
fn standalone_cli_cancels_before_peer_handshake_reply_and_reuses_capacity_after_join() {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let (first_peer_id_tx, first_peer_id_rx) = mpsc::channel();
    let (peer_address, handshake_received, peer_closed, peer_worker) =
        start_stalled_handshake_peer(info_hash.clone(), first_peer_id_rx);
    let (first_tracker, first_announced, first_tracker_worker) = tracker_fixture(
        info_hash.clone(),
        b"/announce?token=handshake-wait-sentinel".to_vec(),
        Some(peer_address.clone()),
        first_peer_id_tx,
    );
    let second = waiting_tracker_fixture();
    let third = waiting_tracker_fixture();
    let tracker_endpoints = [&first_tracker, &second.0, &third.0]
        .into_iter()
        .map(|address| format!("127.0.0.1:{}", address.rsplit_once(':').unwrap().1))
        .collect::<Vec<_>>();
    dir.configure_server(&tracker_endpoints, std::slice::from_ref(&peer_address));
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let begin_args = [
        "torrent",
        "inspect-magnet-tracker-begin",
        "--stdin",
        "--tracker-index",
        "0",
    ];
    let first_output = run_cli(
        &cli,
        &dir,
        &server,
        &begin_args,
        Some(&magnet(
            &[format!(
                "udp://{first_tracker}/announce?token=handshake-wait-sentinel"
            )],
            &info_hash,
        )),
        true,
    );
    assert!(
        first_output.status.success(),
        "{}",
        String::from_utf8_lossy(&first_output.stderr)
    );
    first_announced.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    handshake_received
        .recv_timeout(FIXTURE_CHANNEL_WAIT)
        .unwrap();
    let first_id = serde_json::from_slice::<Value>(&first_output.stdout).unwrap()["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let second_output = run_cli(
        &cli,
        &dir,
        &server,
        &begin_args,
        Some(&magnet(
            &[format!("udp://{}/announce?token=second", second.0)],
            &info_hash,
        )),
        true,
    );
    assert!(
        second_output.status.success(),
        "{}",
        String::from_utf8_lossy(&second_output.stderr)
    );
    second.1.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    let second_id =
        serde_json::from_slice::<Value>(&second_output.stdout).unwrap()["inspection_id"]
            .as_str()
            .unwrap()
            .to_owned();

    let third_blocked = run_cli(
        &cli,
        &dir,
        &server,
        &begin_args,
        Some(&magnet(
            &[format!("udp://{}/announce?token=third-blocked", third.0)],
            &info_hash,
        )),
        true,
    );
    assert!(!third_blocked.status.success());
    assert!(
        String::from_utf8_lossy(&third_blocked.stderr)
            .contains("inspection resource limit reached")
    );
    assert!(third.1.recv_timeout(Duration::from_millis(100)).is_err());

    let cancel = run_cli(
        &cli,
        &dir,
        &server,
        &["torrent", "inspect-cancel", &first_id],
        None,
        true,
    );
    assert!(
        cancel.status.success(),
        "{}",
        String::from_utf8_lossy(&cancel.stderr)
    );
    peer_closed.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    peer_worker.join().unwrap();

    let third_output = run_cli(
        &cli,
        &dir,
        &server,
        &begin_args,
        Some(&magnet(
            &[format!("udp://{}/announce?token=third", third.0)],
            &info_hash,
        )),
        true,
    );
    assert!(
        third_output.status.success(),
        "{}",
        String::from_utf8_lossy(&third_output.stderr)
    );
    third.1.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    let third_id = serde_json::from_slice::<Value>(&third_output.stdout).unwrap()["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    for id in [&second_id, &third_id] {
        let output = run_cli(
            &cli,
            &dir,
            &server,
            &["torrent", "inspect-cancel", id],
            None,
            true,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    second.2.send(()).unwrap();
    third.2.send(()).unwrap();
    first_tracker_worker.join().unwrap();
    second.3.join().unwrap();
    third.3.join().unwrap();

    for output in [
        &first_output,
        &second_output,
        &third_blocked,
        &cancel,
        &third_output,
    ] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains("handshake-wait-sentinel"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("handshake-wait-sentinel"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
    }
    assert!(!server.stderr().contains("handshake-wait-sentinel"));
    assert!(!server.stderr().contains(&peer_address));
    server.stop();
    assert_no_inspection_persistence(
        &dir,
        &[
            "handshake-wait-sentinel",
            "third-blocked",
            TOKEN,
            &peer_address,
        ],
    );
}

#[test]
fn standalone_cli_cancels_during_udp_announce_and_releases_capacity_after_join() {
    let dir = TestDir::new();
    let (info_hash, _) = identity();
    let first = waiting_tracker_fixture();
    let second = waiting_tracker_fixture();
    let third = waiting_tracker_fixture();
    let endpoints = [&first.0, &second.0, &third.0]
        .into_iter()
        .map(|address| format!("127.0.0.1:{}", address.rsplit_once(':').unwrap().1))
        .collect::<Vec<_>>();
    dir.configure_server(&endpoints, &[format!("127.0.0.1:{}", unused_tcp_port())]);
    let mut server = StandaloneServer::start(&dir);
    let cli = cli_binary();
    let begin_args = [
        "torrent",
        "inspect-magnet-tracker-begin",
        "--stdin",
        "--tracker-index",
        "0",
    ];
    let begin = |address: &str, token: &str| {
        run_cli(
            &cli,
            &dir,
            &server,
            &begin_args,
            Some(&magnet(
                &[format!("udp://{address}/announce?token={token}")],
                &info_hash,
            )),
            true,
        )
    };
    let first_output = begin(&first.0, "udp-sentinel-a");
    let second_output = begin(&second.0, "udp-sentinel-b");
    assert!(
        first_output.status.success(),
        "{}",
        String::from_utf8_lossy(&first_output.stderr)
    );
    assert!(
        second_output.status.success(),
        "{}",
        String::from_utf8_lossy(&second_output.stderr)
    );
    first.1.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    second.1.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    let first_id = serde_json::from_slice::<Value>(&first_output.stdout).unwrap()["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second_id =
        serde_json::from_slice::<Value>(&second_output.stdout).unwrap()["inspection_id"]
            .as_str()
            .unwrap()
            .to_owned();

    let exhausted = begin(&third.0, "udp-sentinel-blocked");
    assert!(!exhausted.status.success());
    assert!(
        String::from_utf8_lossy(&exhausted.stderr).contains("inspection resource limit reached")
    );
    assert!(third.1.recv_timeout(Duration::from_millis(100)).is_err());

    let cancel_first = run_cli(
        &cli,
        &dir,
        &server,
        &["torrent", "inspect-cancel", &first_id],
        None,
        true,
    );
    assert!(
        cancel_first.status.success(),
        "{}",
        String::from_utf8_lossy(&cancel_first.stderr)
    );
    let third_output = begin(&third.0, "udp-sentinel-c");
    assert!(
        third_output.status.success(),
        "{}",
        String::from_utf8_lossy(&third_output.stderr)
    );
    third.1.recv_timeout(FIXTURE_CHANNEL_WAIT).unwrap();
    let third_id = serde_json::from_slice::<Value>(&third_output.stdout).unwrap()["inspection_id"]
        .as_str()
        .unwrap()
        .to_owned();

    for id in [&second_id, &third_id] {
        let output = run_cli(
            &cli,
            &dir,
            &server,
            &["torrent", "inspect-cancel", id],
            None,
            true,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for tracker in [&first, &second, &third] {
        tracker.2.send(()).unwrap();
    }
    first.3.join().unwrap();
    second.3.join().unwrap();
    third.3.join().unwrap();
    server.stop();
    for output in [
        &first_output,
        &second_output,
        &exhausted,
        &cancel_first,
        &third_output,
    ] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains("udp-sentinel"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("udp-sentinel"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
    }
    assert!(!server.stderr().contains("udp-sentinel"));
    assert!(!server.stderr().contains(TOKEN));
    assert_no_inspection_persistence(
        &dir,
        &["udp-sentinel-a", "udp-sentinel-b", "udp-sentinel-c", TOKEN],
    );
}

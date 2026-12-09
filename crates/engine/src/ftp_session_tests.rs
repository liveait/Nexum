use super::*;
use crate::ftp::{
    FtpCheckpointRequest, FtpCredentialBinding, FtpPathMode, FtpReceiveError, FtpResumeBinding,
    FtpSessionCredentials, FtpSessionFactory, FtpTransferControl, FtpTransferSessionRequest,
    checkpoint,
};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "nexum-ftp-session-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn request(
        &self,
        endpoint: SocketAddr,
        credentials: FtpSessionCredentials,
        binding: FtpResumeBinding,
        control: FtpTransferControl,
    ) -> (FtpTransferSessionRequest, std::path::PathBuf) {
        let staging_path = self.0.join("staging.part");
        let staging = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&staging_path)
            .unwrap();
        (
            FtpTransferSessionRequest {
                endpoint,
                command_path: binding.command_path.clone(),
                credentials,
                staging,
                parent: File::open(&self.0).unwrap(),
                binding,
                owner_generation: "owner-2".into(),
                prefix_proof: None,
                control,
            },
            staging_path,
        )
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binding(endpoint: SocketAddr, authenticated: bool) -> FtpResumeBinding {
    FtpResumeBinding {
        server_instance_id: "server".into(),
        task_id: "task".into(),
        operation_id: "operation".into(),
        source_origin: format!("ftp://{}:{}", endpoint.ip(), endpoint.port()),
        command_path: "folder/file.bin".into(),
        path_mode: FtpPathMode::LoginRelative,
        destination: "/tmp/file.bin".into(),
        credential: authenticated.then(|| FtpCredentialBinding {
            credential_id: "credential".into(),
            revision: 1,
        }),
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
    let (stream, _) = listener.accept().unwrap();
    stream
}

fn command(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    if stream.read_line(&mut line).is_err() {
        return String::new();
    }
    line.trim_end().to_owned()
}

fn reply(stream: &mut BufReader<TcpStream>, text: &str) {
    stream.get_mut().write_all(text.as_bytes()).unwrap();
}

fn login(stream: &mut BufReader<TcpStream>, user: &str, password: &str) {
    reply(stream, "220 ready\r\n");
    assert_eq!(command(stream), format!("USER {user}"));
    reply(stream, "331 password required\r\n");
    assert_eq!(command(stream), format!("PASS {password}"));
    reply(stream, "230 logged in\r\n");
    assert_eq!(command(stream), "TYPE I");
    reply(stream, "200 binary\r\n");
}

fn open_epsv(stream: &mut BufReader<TcpStream>, data_listener: &TcpListener) {
    assert_eq!(command(stream), "SIZE folder/file.bin");
    reply(stream, "213 5\r\n");
    assert_eq!(command(stream), "EPSV");
    reply(
        stream,
        &format!(
            "229 Entering Extended Passive Mode (|||{}|)\r\n",
            data_listener.local_addr().unwrap().port()
        ),
    );
}

fn success_server(data: &'static [u8]) -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (control, peer) = control_listener.accept().unwrap();
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        let data_listener = TcpListener::bind((peer.ip(), 0)).unwrap();
        open_epsv(&mut control, &data_listener);
        assert_eq!(command(&mut control), "RETR folder/file.bin");
        reply(&mut control, "150 opening data\r\n");
        let mut data_stream = accept(&data_listener);
        assert_eq!(data_stream.peer_addr().unwrap().ip(), peer.ip());
        let _ = data_stream.write_all(data);
        drop(data_stream);
        reply(&mut control, "226 transfer complete\r\n");
        let next = command(&mut control);
        if next == "SIZE folder/file.bin" {
            reply(&mut control, "213 5\r\n");
        } else {
            assert!(next.is_empty());
        }
    });
    (endpoint, worker)
}

fn short_body_server() -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (control, peer) = control_listener.accept().unwrap();
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        let data_listener = TcpListener::bind((peer.ip(), 0)).unwrap();
        open_epsv(&mut control, &data_listener);
        assert_eq!(command(&mut control), "RETR folder/file.bin");
        reply(&mut control, "150 opening data\r\n");
        let mut data = accept(&data_listener);
        data.write_all(b"hey").unwrap();
        drop(data);
        reply(&mut control, "226 transfer complete\r\n");
    });
    (endpoint, worker)
}

fn gated_resume_server(
    size_seen: mpsc::Sender<()>,
    release_size: mpsc::Receiver<()>,
) -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (control, peer) = control_listener.accept().unwrap();
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        assert_eq!(command(&mut control), "SIZE folder/file.bin");
        size_seen.send(()).unwrap();
        release_size.recv_timeout(Duration::from_secs(5)).unwrap();
        reply(&mut control, "213 5\r\n");

        assert_eq!(command(&mut control), "EPSV");
        let data_listener = TcpListener::bind((peer.ip(), 0)).unwrap();
        reply(
            &mut control,
            &format!(
                "229 Entering Extended Passive Mode (|||{}|)\r\n",
                data_listener.local_addr().unwrap().port()
            ),
        );
        assert_eq!(command(&mut control), "RETR folder/file.bin");
        reply(&mut control, "150 opening data\r\n");
        let mut data = accept(&data_listener);
        data.write_all(b"hello").unwrap();
        drop(data);
        reply(&mut control, "226 transfer complete\r\n");
        assert_eq!(command(&mut control), "SIZE folder/file.bin");
        reply(&mut control, "213 5\r\n");
    });
    (endpoint, worker)
}

fn fallback_server() -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (control, peer) = control_listener.accept().unwrap();
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        assert_eq!(command(&mut control), "SIZE folder/file.bin");
        reply(&mut control, "213 5\r\n");
        assert_eq!(command(&mut control), "EPSV");
        reply(&mut control, "502 EPSV unsupported\r\n");
        assert_eq!(command(&mut control), "PASV");
        let data_listener = TcpListener::bind((peer.ip(), 0)).unwrap();
        let port = data_listener.local_addr().unwrap().port();
        reply(
            &mut control,
            &format!(
                "227 Entering Passive Mode (192,0,2,1,{},{})\r\n",
                port >> 8,
                port & 255
            ),
        );
        assert_eq!(command(&mut control), "RETR folder/file.bin");
        reply(&mut control, "150 opening data\r\n");
        let mut data = accept(&data_listener);
        assert_eq!(data.peer_addr().unwrap().ip(), peer.ip());
        data.write_all(b"hello").unwrap();
        drop(data);
        reply(&mut control, "226 transfer complete\r\n");
        assert_eq!(command(&mut control), "SIZE folder/file.bin");
        reply(&mut control, "213 5\r\n");
    });
    (endpoint, worker)
}

fn rejected_epsv_server() -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (control, _) = control_listener.accept().unwrap();
        control
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        assert_eq!(command(&mut control), "SIZE folder/file.bin");
        reply(&mut control, "213 5\r\n");
        assert_eq!(command(&mut control), "EPSV");
        reply(&mut control, "550 EPSV rejected\r\n");
        let mut line = String::new();
        assert!(control.read_line(&mut line).is_err() || line.is_empty());
        assert_ne!(line.trim_end(), "PASV");
    });
    (endpoint, worker)
}

fn staged_server(
    release_rx: mpsc::Receiver<()>,
    ready_tx: mpsc::Sender<()>,
    send_data: bool,
    hold_final_reply: bool,
) -> (SocketAddr, JoinHandle<()>) {
    let control_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = control_listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let Ok((control, peer)) = control_listener.accept() else {
            return;
        };
        let mut control = BufReader::new(control);
        login(&mut control, "anonymous", "anonymous@");
        let data_listener = TcpListener::bind((peer.ip(), 0)).unwrap();
        open_epsv(&mut control, &data_listener);
        assert_eq!(command(&mut control), "RETR folder/file.bin");
        reply(&mut control, "150 opening data\r\n");
        let Ok(mut data) = data_listener.accept().map(|(stream, _)| stream) else {
            return;
        };
        ready_tx.send(()).unwrap();
        if release_rx.recv_timeout(Duration::from_secs(5)).is_err() {
            return;
        }
        if send_data && data.write_all(b"hello").is_err() {
            return;
        }
        drop(data);
        if hold_final_reply {
            ready_tx.send(()).unwrap();
            if release_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                return;
            }
        }
        if send_data && !hold_final_reply {
            reply(&mut control, "226 transfer complete\r\n");
            if command(&mut control) == "SIZE folder/file.bin" {
                reply(&mut control, "213 5\r\n");
            }
        } else if hold_final_reply {
            let mut byte = [0; 1];
            let _ = control.get_mut().read(&mut byte);
        }
    });
    (endpoint, worker)
}

#[test]
fn ftp_session_returns_joined_handles_and_completion_proof_for_publication() {
    let dir = TestDir::new();
    let (endpoint, origin) = success_server(b"hello");
    let control = FtpTransferControl::default();
    let mut transfer_binding = binding(endpoint, false);
    transfer_binding.destination = dir.0.join("final.bin").to_string_lossy().into_owned();
    let (request, staging_path) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        transfer_binding,
        control,
    );
    let session = FtpSessionFactory.start(request).unwrap();
    origin.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.state() == EngineTaskState::Downloading && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(session.state(), EngineTaskState::Completed);
    assert!(!session.pause().unwrap());
    let outcome = session.wait();
    let proof = outcome.result.unwrap();
    assert_eq!(outcome.progress, proof.progress());
    assert_eq!(outcome.progress.downloaded_bytes, 5);
    assert_eq!(outcome.staging.metadata().unwrap().len(), 5);
    assert!(outcome.parent.metadata().unwrap().is_dir());
    assert_eq!(fs::read(&staging_path).unwrap(), b"hello");

    let plan = crate::ftp::FtpPublicationPlan::prepare(
        &outcome.staging,
        &outcome.parent,
        "staging.part",
        crate::ftp::FtpPublicationRequest {
            completion: crate::ftp::FtpCompletionRequest {
                binding: proof.binding(),
                attempt_generation: proof.attempt_generation(),
            },
            proof: &proof,
            owner_generation: "owner-2",
            authorization: "authorization-1",
        },
    );
    if cfg!(target_os = "macos") {
        assert!(plan.is_ok(), "publication prepare failed: {plan:?}");
    } else {
        assert!(matches!(
            plan,
            Err(crate::ftp::FtpPublicationError::UnsupportedPlatform)
        ));
    }
}

#[test]
fn resumed_session_publishes_prefix_progress_before_size_and_keeps_it_when_paused() {
    let dir = TestDir::new();
    let (size_seen_tx, size_seen_rx) = mpsc::channel();
    let (release_size_tx, release_size_rx) = mpsc::channel();
    let (endpoint, origin) = gated_resume_server(size_seen_tx, release_size_rx);
    let mut transfer_binding = binding(endpoint, false);
    transfer_binding.destination = dir.0.join("final.bin").to_string_lossy().into_owned();

    let staging_path = dir.0.join("staging.part");
    let mut staging = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&staging_path)
        .unwrap();
    staging.write_all(b"he").unwrap();
    let prefix_control = FtpTransferControl::default();
    let prefix_proof = checkpoint(
        FtpCheckpointRequest {
            binding: &transfer_binding,
            attempt_generation: "owner-1",
            trusted_bytes: 2,
            total_bytes: Some(5),
        },
        &mut staging,
        &File::open(&dir.0).unwrap(),
        &prefix_control,
    )
    .unwrap();
    let prefix_progress = prefix_proof.progress();
    let control = FtpTransferControl::default();
    let request = FtpTransferSessionRequest {
        endpoint,
        command_path: transfer_binding.command_path.clone(),
        credentials: FtpSessionCredentials::Anonymous,
        staging,
        parent: File::open(&dir.0).unwrap(),
        binding: transfer_binding,
        owner_generation: "owner-2".into(),
        prefix_proof: Some(prefix_proof),
        control,
    };
    let session = FtpSessionFactory.start(request).unwrap();
    assert_eq!(session.progress(), prefix_progress);
    size_seen_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    session.pause().unwrap();
    assert_eq!(session.state(), EngineTaskState::Paused);
    assert_eq!(session.progress(), prefix_progress);
    session.resume().unwrap();
    release_size_tx.send(()).unwrap();

    let outcome = session.wait();
    origin.join().unwrap();
    let proof = outcome.result.unwrap();
    assert_eq!(outcome.progress, proof.progress());
    assert_eq!(outcome.progress.downloaded_bytes, 5);
    assert_eq!(fs::read(&staging_path).unwrap(), b"hello");
}

#[test]
fn ftp_session_cancel_while_waiting_for_greeting_joins_with_typed_error() {
    let dir = TestDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let origin = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accepted_tx.send(()).unwrap();
        let mut byte = [0; 1];
        let _ = stream.read(&mut byte);
    });
    let control = FtpTransferControl::default();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        control,
    );
    let session = FtpSessionFactory.start(request).unwrap();
    accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    session.cancel();
    let outcome = session.wait();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap_err(), FtpReceiveError::Cancelled);
    assert_eq!(outcome.staging.metadata().unwrap().len(), 0);
}

#[test]
fn ftp_session_redacts_credentials_from_request_debug_and_login_error() {
    let dir = TestDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap();
    let origin = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut control = BufReader::new(stream);
        reply(&mut control, "220 ready\r\n");
        assert_eq!(command(&mut control), "USER account");
        reply(&mut control, "331 password required\r\n");
        assert_eq!(command(&mut control), "PASS PASSWORD-SENTINEL");
        reply(&mut control, "530 rejected SECRET-REPLY-TEXT\r\n");
    });
    let binding = binding(endpoint, true);
    let source_origin = binding.source_origin.clone();
    let control = FtpTransferControl::default();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Password {
            username: "account".into(),
            password: "PASSWORD-SENTINEL".into(),
        },
        binding,
        control,
    );
    let debug = format!("{request:?}");
    assert!(!debug.contains("PASSWORD-SENTINEL"));
    assert!(!debug.contains(&source_origin));
    let session = FtpSessionFactory.start(request).unwrap();
    origin.join().unwrap();
    let expires = Instant::now() + Duration::from_secs(2);
    while session.state() == EngineTaskState::Downloading && Instant::now() < expires {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.state(), EngineTaskState::Failed);
    assert!(!session.pause().unwrap());
    assert_eq!(
        session.error(),
        Some(FtpReceiveError::Rejected(crate::ftp::FtpStage::Login, 530))
    );
    let outcome = session.wait();
    let error = outcome.result.unwrap_err();
    assert_eq!(
        error,
        FtpReceiveError::Rejected(crate::ftp::FtpStage::Login, 530)
    );
    assert!(!format!("{error:?}{error}").contains("PASSWORD-SENTINEL"));
    assert!(!format!("{error:?}{error}").contains("SECRET-REPLY-TEXT"));
    assert!(!format!("{error:?}{error}").contains(&source_origin));
}

#[test]
fn ftp_session_falls_back_once_to_pasv_and_uses_control_peer_address() {
    let dir = TestDir::new();
    let (endpoint, origin) = fallback_server();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let outcome = FtpSessionFactory.start(request).unwrap().wait();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap().progress().downloaded_bytes, 5);
}

#[test]
fn ftp_session_does_not_try_pasv_after_non_fallback_epsv_failure() {
    let dir = TestDir::new();
    let (endpoint, origin) = rejected_epsv_server();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let outcome = FtpSessionFactory.start(request).unwrap().wait();
    origin.join().unwrap();
    assert_eq!(
        outcome.result.unwrap_err(),
        FtpReceiveError::Rejected(crate::ftp::FtpStage::Passive, 550)
    );
}

#[test]
fn ftp_session_pause_waits_for_acknowledgement_and_resumes() {
    let dir = TestDir::new();
    let (release_tx, release_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (endpoint, origin) = staged_server(release_rx, ready_tx, true, false);
    let control = FtpTransferControl::default();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        control.clone(),
    );
    let session = FtpSessionFactory.start(request).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let other_dir = TestDir::new();
    let (other, _) = other_dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        control,
    );
    assert!(matches!(
        FtpSessionFactory.start(other),
        Err(FtpReceiveError::ControlAlreadyUsed)
    ));
    assert!(session.pause().unwrap());
    assert_eq!(session.state(), EngineTaskState::Paused);
    session.resume().unwrap();
    assert_eq!(session.state(), EngineTaskState::Downloading);
    release_tx.send(()).unwrap();
    let outcome = session.wait();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap().progress().downloaded_bytes, 5);
}

#[test]
fn dropping_live_ftp_session_cancels_and_joins_worker() {
    let dir = TestDir::new();
    let (release_tx, release_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (endpoint, origin) = staged_server(release_rx, ready_tx, false, false);
    let (request, staging_path) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let session = FtpSessionFactory.start(request).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(session);
    release_tx.send(()).unwrap();
    origin.join().unwrap();
    let staging = File::open(staging_path).unwrap();
    assert_eq!(staging.metadata().unwrap().len(), 0);
}

#[test]
fn ftp_session_cancellation_during_data_read_preserves_cancel_error() {
    let dir = TestDir::new();
    let (release_tx, release_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (endpoint, origin) = staged_server(release_rx, ready_tx, false, false);
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let session = FtpSessionFactory.start(request).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    session.cancel();
    let outcome = session.wait();
    release_tx.send(()).unwrap();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap_err(), FtpReceiveError::Cancelled);
}

#[test]
fn ftp_session_cancellation_while_waiting_for_final_reply_joins_worker() {
    let dir = TestDir::new();
    let (release_tx, release_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (endpoint, origin) = staged_server(release_rx, ready_tx, true, true);
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let session = FtpSessionFactory.start(request).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    release_tx.send(()).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    session.cancel();
    let outcome = session.wait();
    release_tx.send(()).unwrap();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap_err(), FtpReceiveError::Cancelled);
}

#[test]
fn ftp_session_rejects_short_body_after_positive_terminal_reply() {
    let dir = TestDir::new();
    let (endpoint, origin) = short_body_server();
    let (request, _) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    let outcome = FtpSessionFactory.start(request).unwrap().wait();
    origin.join().unwrap();
    assert_eq!(outcome.result.unwrap_err(), FtpReceiveError::LengthMismatch);
    assert_eq!(outcome.progress.downloaded_bytes, 3);
}

#[test]
fn ftp_session_reports_local_write_failure_without_starting_an_unowned_file() {
    let dir = TestDir::new();
    let (endpoint, origin) = success_server(b"hello");
    let (mut request, staging_path) = dir.request(
        endpoint,
        FtpSessionCredentials::Anonymous,
        binding(endpoint, false),
        FtpTransferControl::default(),
    );
    request.staging = File::open(staging_path).unwrap();
    let outcome = FtpSessionFactory.start(request).unwrap().wait();
    origin.join().unwrap();
    assert!(matches!(outcome.result, Err(FtpReceiveError::LocalIo(_))));
}

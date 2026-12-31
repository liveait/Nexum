#[cfg(target_os = "macos")]
#[path = "support/ftp_producer.rs"]
mod ftp_producer;

#[cfg(target_os = "macos")]
#[path = "support/ftp_stream.rs"]
mod ftp_stream;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nexum_core::nexum_domain::TaskId;
use nexum_core::nexum_domain::{Destination, DownloadSource, Progress};
use nexum_core::nexum_engine::{
    CompletionContext, HttpEngine, HttpTransferControl, completion_receipt_path,
};
use nexum_core::nexum_storage::{SqliteRepository, TaskRepository};
use nexum_core::nexum_task::{DownloadTask, TaskState};
use nexum_protocol::Credential;
use rcgen::generate_simple_self_signed;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "support/legacy_sources.rs"]
mod legacy_sources;
#[path = "support/magnet_metadata.rs"]
mod magnet_metadata;
#[path = "support/origin_credentials.rs"]
mod origin_credentials;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
static SERVER_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn server_test_guard() -> std::sync::MutexGuard<'static, ()> {
    SERVER_TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct TestDir {
    root: PathBuf,
    data: PathBuf,
}

impl TestDir {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "nexum-server-test-{}-{stamp}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let data = path.join("data");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).unwrap();
        fs::create_dir(&data).unwrap();
        fs::create_dir(path.join("downloads")).unwrap();
        Self { root: path, data }
    }

    fn path(&self) -> &Path {
        &self.data
    }

    fn output_path(&self, name: &str) -> PathBuf {
        self.root.join("downloads").join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ServerProcess {
    child: Child,
    port: u16,
}

impl ServerProcess {
    fn start(data_dir: &Path) -> Self {
        Self::start_with_max_connections(data_dir, 100)
    }

    fn start_with_max_connections(data_dir: &Path, max_connections: usize) -> Self {
        Self::start_with_options(data_dir, max_connections, None)
    }

    fn start_with_auth(data_dir: &Path, scheme: &str, token: &str) -> Self {
        Self::start_with_options(data_dir, 100, Some((scheme, token)))
    }

    fn start_with_options(
        data_dir: &Path,
        max_connections: usize,
        auth: Option<(&str, &str)>,
    ) -> Self {
        Self::start_with_options_and_rate_limit(data_dir, max_connections, auth, None)
    }

    fn start_with_rate_limit(data_dir: &Path, auth: Option<(&str, &str)>, burst: usize) -> Self {
        // A refill takes 1,000 seconds, so normal CI scheduling cannot change
        // which request consumes the deliberately small test budget.
        Self::start_with_options_and_rate_limit(data_dir, 100, auth, Some(("0.001", burst)))
    }

    fn start_with_tls(data_dir: &Path, certificate_dir: &Path) -> (Self, Vec<u8>) {
        Self::start_with_tls_and_auth(data_dir, certificate_dir, None)
    }

    fn start_with_tls_and_auth(
        data_dir: &Path,
        certificate_dir: &Path,
        auth: Option<(&str, &str)>,
    ) -> (Self, Vec<u8>) {
        let generated = generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let certificate_path = certificate_dir.join("server-cert.pem");
        let key_path = certificate_dir.join("server-key.pem");
        fs::write(&certificate_path, generated.cert.pem()).unwrap();
        fs::write(&key_path, generated.key_pair.serialize_pem()).unwrap();
        let certificate_der = generated.cert.der().to_vec();
        let server = Self::start_with_options_and_rate_limit_and_tls(
            data_dir,
            100,
            auth,
            None,
            Some((&certificate_path, &key_path)),
        );
        (server, certificate_der)
    }

    fn start_with_options_and_rate_limit(
        data_dir: &Path,
        max_connections: usize,
        auth: Option<(&str, &str)>,
        rate_limit: Option<(&str, usize)>,
    ) -> Self {
        Self::start_with_options_and_rate_limit_and_tls(
            data_dir,
            max_connections,
            auth,
            rate_limit,
            None,
        )
    }

    fn start_with_options_and_rate_limit_and_tls(
        data_dir: &Path,
        max_connections: usize,
        auth: Option<(&str, &str)>,
        rate_limit: Option<(&str, usize)>,
        tls: Option<(&Path, &Path)>,
    ) -> Self {
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);

        let mut command = Command::new(env!("CARGO_BIN_EXE_nexum-server"));
        command
            .arg("--port")
            .arg(port.to_string())
            .arg("--max-connections")
            .arg(max_connections.to_string())
            .arg("--data-dir")
            .arg(data_dir);
        if let Some((scheme, token)) = auth {
            command
                .arg("--require-auth")
                .arg("true")
                .arg("--auth-scheme")
                .arg(scheme)
                .arg("--auth-token")
                .arg(token);
        }
        if let Some((rps, burst)) = rate_limit {
            command
                .arg("--rate-limit-rps")
                .arg(rps)
                .arg("--rate-limit-burst")
                .arg(burst.to_string());
        }
        if let Some((certificate_path, key_path)) = tls {
            command
                .arg("--tls-cert-path")
                .arg(certificate_path)
                .arg("--tls-key-path")
                .arg(key_path);
        }
        // ADR 0009: the fixture root is the single allowed save directory so
        // the existing output_path destinations stay valid; the confinement
        // tests below start the Server with explicit overrides instead.
        command.env(
            "NEXUM_ALLOWED_SAVE_DIRS",
            data_dir.parent().expect("data directory has a parent"),
        );
        let child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self { child, port };
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return server;
            }
            if let Some(status) = server.child.try_wait().unwrap() {
                panic!("server exited before listening: {status}");
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("server did not listen on port {port}");
    }

    /// Starts the server with a fixed base set of arguments plus `extra_args`,
    /// for exercising flags that are not part of the common option chain (e.g.
    /// `--bandwidth`).
    fn start_with_extra_args(data_dir: &Path, extra_args: &[&str]) -> Self {
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);
        let mut command = Command::new(env!("CARGO_BIN_EXE_nexum-server"));
        command
            .arg("--port")
            .arg(port.to_string())
            .arg("--data-dir")
            .arg(data_dir);
        for arg in extra_args {
            command.arg(arg);
        }
        // ADR 0009: same fixture-root allow list as the common option chain.
        command.env(
            "NEXUM_ALLOWED_SAVE_DIRS",
            data_dir.parent().expect("data directory has a parent"),
        );
        let child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self { child, port };
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return server;
            }
            if let Some(status) = server.child.try_wait().unwrap() {
                panic!("server exited before listening: {status}");
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("server did not listen on port {port}");
    }

    /// Starts the server with `extra_args` and explicit environment overrides;
    /// a `None` value removes the variable. Used by the ADR 0009 confinement
    /// tests, which need allow lists other than the default fixture injection.
    fn start_with_env(data_dir: &Path, extra_args: &[&str], env: &[(&str, Option<&Path>)]) -> Self {
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);
        let mut command = Command::new(env!("CARGO_BIN_EXE_nexum-server"));
        command
            .arg("--port")
            .arg(port.to_string())
            .arg("--data-dir")
            .arg(data_dir);
        for arg in extra_args {
            command.arg(arg);
        }
        for (key, value) in env {
            match value {
                Some(value) => {
                    command.env(key, value);
                }
                None => {
                    command.env_remove(key);
                }
            }
        }
        let child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self { child, port };
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return server;
            }
            if let Some(status) = server.child.try_wait().unwrap() {
                panic!("server exited before listening: {status}");
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("server did not listen on port {port}");
    }

    fn request(&self, method: &str, params: Option<Value>) -> Value {
        self.request_with_credential(method, params, None)
    }

    fn request_with_credential(
        &self,
        method: &str,
        params: Option<Value>,
        credential: Option<Credential>,
    ) -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        if let Some(credential) = credential {
            request["credential"] = serde_json::to_value(credential).unwrap();
        }
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        response
    }

    fn call(&self, method: &str, params: Option<Value>) -> Value {
        let response = self.request(method, params);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    fn call_with_credential(
        &self,
        method: &str,
        params: Option<Value>,
        credential: Credential,
    ) -> Value {
        let response = self.request_with_credential(method, params, Some(credential));
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    /// A plain `task.*` call with an explicit read timeout, for handlers that
    /// legitimately block (e.g. a pause that waits out a stalled read).
    fn request_with_timeout(
        &self,
        method: &str,
        params: Option<Value>,
        read_timeout: Duration,
    ) -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(read_timeout)).unwrap();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call_with_timeout(
        &self,
        method: &str,
        params: Option<Value>,
        read_timeout: Duration,
    ) -> Value {
        let response = self.request_with_timeout(method, params, read_timeout);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    fn http_request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (String, String, Value) {
        self.http_request_with_origin(method, path, body, None)
    }

    fn http_request_with_origin(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        origin: Option<&str>,
    ) -> (String, String, Value) {
        self.http_request_with_origin_and_content_type(
            method,
            path,
            body,
            origin,
            "application/json",
        )
    }

    fn http_request_with_origin_and_content_type(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        origin: Option<&str>,
        content_type: &str,
    ) -> (String, String, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let body = body.map(|value| value.to_string()).unwrap_or_default();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: {content_type}\r\n"
        )
        .unwrap();
        if let Some(origin) = origin {
            write!(stream, "Origin: {origin}\r\n").unwrap();
        }
        write!(stream, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        stream.flush().unwrap();
        let mut encoded = String::new();
        stream.read_to_string(&mut encoded).unwrap();
        let (headers, body) = encoded.split_once("\r\n\r\n").unwrap();
        let status = headers.lines().next().unwrap().to_owned();
        let parsed: Value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap()
        };
        (status, headers.to_owned(), parsed)
    }

    fn subscribe_events(&self) -> BufReader<TcpStream> {
        let (reader, response) = self.subscribe_events_with_credential(None);
        assert_eq!(response["result"]["subscribed"], true);
        reader
    }

    fn subscribe_events_with_credential(
        &self,
        credential: Option<Credential>,
    ) -> (BufReader<TcpStream>, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe"});
        if let Some(credential) = credential {
            request["credential"] = serde_json::to_value(credential).unwrap();
        }
        writeln!(stream, "{request}").unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        (reader, response)
    }

    fn task_state(&self, id: &str) -> String {
        self.call("task.get", Some(json!({"id": id})))["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn wait_for_state(&self, id: &str, expected: &str) {
        for _ in 0..100 {
            if self.task_state(id) == expected {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("task {id} did not reach {expected}");
    }

    fn stop(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

type TlsClientStream = StreamOwned<ClientConnection, TcpStream>;

fn tls_client_stream(port: u16, certificate_der: &[u8]) -> TlsClientStream {
    try_tls_client_stream(port, certificate_der, "localhost").unwrap()
}

fn try_tls_client_stream(
    port: u16,
    certificate_der: &[u8],
    server_name: &str,
) -> std::io::Result<TlsClientStream> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(certificate_der.to_vec()))
        .unwrap();
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name = ServerName::try_from(server_name.to_owned()).unwrap();
    let connection = ClientConnection::new(Arc::new(config), server_name).unwrap();
    let socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut stream = StreamOwned::new(connection, socket);
    stream.conn.complete_io(&mut stream.sock)?;
    Ok(stream)
}

fn tls_rpc_request(port: u16, certificate_der: &[u8], request: Value) -> Value {
    let mut stream = tls_client_stream(port, certificate_der);
    writeln!(stream, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn tls_http_request(
    port: u16,
    certificate_der: &[u8],
    method: &str,
    path: &str,
    body: Option<Value>,
    origin: Option<&str>,
) -> (String, String, Value) {
    let mut stream = tls_client_stream(port, certificate_der);
    let body = body.map(|value| value.to_string()).unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n"
    )
    .unwrap();
    if let Some(origin) = origin {
        write!(stream, "Origin: {origin}\r\n").unwrap();
    }
    write!(stream, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    stream.flush().unwrap();
    let mut encoded_bytes = Vec::new();
    match stream.read_to_end(&mut encoded_bytes) {
        Ok(_) => {}
        // The server closes the TLS socket without sending close_notify after
        // one-shot HTTP responses. The response bytes are still complete.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {}
        Err(error) => panic!("could not read TLS HTTP response: {error}"),
    }
    let encoded = String::from_utf8(encoded_bytes).unwrap();
    let (headers, body) = encoded.split_once("\r\n\r\n").unwrap();
    let status = headers.lines().next().unwrap().to_owned();
    let parsed = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    };
    (status, headers.to_owned(), parsed)
}

fn plaintext_probe_tls_port(port: u16) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(
            b"POST /jsonrpc HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    response
}

struct HttpFixture {
    source: String,
    connected: Receiver<()>,
    release: Sender<()>,
    worker: JoinHandle<()>,
}

struct CompletionFixture {
    source: String,
    destination: PathBuf,
    partial: PathBuf,
    context: CompletionContext,
    progress: Progress,
    body: &'static [u8],
}

impl CompletionFixture {
    // Create the actual engine receipt from a response with no validator and
    // no Content-Length. The HTTP listener exits before Server is started, so
    // successful recovery proves it did not issue another network request.
    fn published(dir: &TestDir, id: &str, body: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        Self::published_at(dir, id, body, listener, &dir.output_path(id))
    }

    fn published_at(
        dir: &TestDir,
        id: &str,
        body: &'static [u8],
        listener: TcpListener,
        output: &Path,
    ) -> Self {
        let source = format!("http://{}/complete", listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                .unwrap();
            stream.write_all(body).unwrap();
        });
        let destination = fs::canonicalize(output.parent().unwrap())
            .unwrap()
            .join(output.file_name().unwrap());
        let partial = destination.with_file_name(format!(".{id}.nexum.part"));
        let context = CompletionContext::new(id, dir.path());
        let progress = HttpEngine::new()
            .download_to_resumable_with_completion(
                &source,
                destination.to_str().unwrap(),
                &partial,
                &context,
                &HttpTransferControl::new(),
                |_| Ok(()),
            )
            .unwrap();
        worker.join().unwrap();
        assert_eq!(progress.total_bytes, None);
        assert!(completion_receipt_path(&context).exists());
        Self {
            source,
            destination,
            partial,
            context,
            progress,
            body,
        }
    }

    /// Produce a real v1 receipt using the new segment consumer, with every
    /// HTTP request served before this fixture returns. No hand-written proof.
    fn segmented(dir: &TestDir, id: &str, body: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/segmented", listener.local_addr().unwrap());
        let segments = HttpEngine::split_segments(body.len() as u64, 3);
        let count = segments.len();
        let worker = thread::spawn(move || {
            for _ in 0..count {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let range = request
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("range").then_some(value.trim())
                    })
                    .unwrap();
                let (start, end) = range
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
                write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nETag: \"segmented-recovery\"\r\nConnection: close\r\n\r\n", body.len(), end-start+1).unwrap();
                stream.write_all(&body[start..=end]).unwrap();
            }
        });
        let destination = fs::canonicalize(dir.output_path(id).parent().unwrap())
            .unwrap()
            .join(id);
        let partial = destination.with_file_name(format!(".{id}.nexum.part"));
        let context = CompletionContext::new(id, dir.path());
        fs::write(
            nexum_core::nexum_engine::resumable_metadata_path(&partial),
            b"unowned sidecar",
        )
        .unwrap();
        let progress = HttpEngine::new()
            .download_to_segments_with_completion(
                &source,
                &segments,
                destination.to_str().unwrap(),
                &partial,
                body.len() as u64,
                Some(&nexum_core::nexum_engine::HttpResumeValidator::Etag(
                    "\"segmented-recovery\"".into(),
                )),
                &context,
                &HttpTransferControl::new(),
                |_| Ok(()),
            )
            .unwrap();
        worker.join().unwrap();
        Self {
            source,
            destination,
            partial,
            context,
            progress,
            body,
        }
    }

    fn seed_task(&self, dir: &TestDir, id: &str, state: TaskState) {
        let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
        let mut task = DownloadTask::new(
            id,
            DownloadSource::new(&self.source),
            Destination::new(self.destination.to_string_lossy()),
        );
        task.state = state;
        task.progress = self.progress.clone();
        task.last_error =
            (state == TaskState::Failed).then(|| "completion save interrupted".to_owned());
        repository.insert(task.into()).unwrap();
    }
}

impl HttpFixture {
    fn new(body: &'static [u8]) -> Self {
        Self::with_status("200 OK", body)
    }

    fn with_status(status: &'static str, body: &'static [u8]) -> Self {
        Self::with_status_and_attempts(status, body, 1)
    }

    fn with_status_and_attempts(
        status: &'static str,
        body: &'static [u8],
        attempts: usize,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/file", listener.local_addr().unwrap());
        let (connected_tx, connected) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            for attempt in 0..attempts {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut method = [0u8; 3];
                stream.read_exact(&mut method).unwrap();
                assert_eq!(&method, b"GET");
                // Consume the full request before closing the fixture socket;
                // unread request bytes can otherwise cause a TCP reset that
                // races delivery of this deliberately short response.
                let mut request = method.to_vec();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.flush().unwrap();
                if attempt == 0 {
                    connected_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                let _ = stream.write_all(body);
            }
        });
        Self {
            source,
            connected,
            release,
            worker,
        }
    }

    fn wait_until_connected(&self) {
        self.connected.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    fn finish(self) {
        self.release.send(()).unwrap();
        self.worker.join().unwrap();
    }
}

// Advertise real Range support so a large localhost response exercises the
// same Server consumer path as a public origin, including any probe requests.
struct RangeAdvertisingHttpFixture {
    source: String,
    stop: Sender<()>,
    worker: Option<JoinHandle<Vec<String>>>,
}

impl RangeAdvertisingHttpFixture {
    fn new(body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let source = format!(
            "http://localhost:{}/large",
            listener.local_addr().unwrap().port()
        );
        let (stop, stopped) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                if stopped.try_recv().is_ok() {
                    return requests;
                }
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("could not accept HTTP fixture request: {error}"),
                };
                // macOS can inherit O_NONBLOCK from the listening socket.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let head = request.starts_with("HEAD ");
                let range = request.lines().find_map(|line| {
                    let line = line.to_ascii_lowercase();
                    let value = line.strip_prefix("range: bytes=")?;
                    let (start, end) = value.split_once('-').unwrap();
                    Some((
                        start.parse::<usize>().unwrap(),
                        if end.is_empty() {
                            body.len() - 1
                        } else {
                            end.parse::<usize>().unwrap()
                        },
                    ))
                });
                requests.push(request);
                let (status, start, end) = match range {
                    Some((start, end)) => ("206 Partial Content", start, end),
                    None => ("200 OK", 0, body.len() - 1),
                };
                let mut response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"large-v1\"\r\nConnection: close\r\n",
                    end - start + 1,
                );
                if range.is_some() {
                    response.push_str(&format!(
                        "Content-Range: bytes {start}-{end}/{}\r\n",
                        body.len()
                    ));
                }
                response.push_str("\r\n");
                // A probe may drop its connection as soon as headers arrive.
                let _ = stream.write_all(response.as_bytes());
                if !head {
                    let _ = stream.write_all(&body[start..=end]);
                }
            }
        });
        Self {
            source,
            stop,
            worker: Some(worker),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.send(()).unwrap();
        self.worker.take().unwrap().join().unwrap()
    }
}

impl Drop for RangeAdvertisingHttpFixture {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.stop.send(());
            let _ = worker.join();
        }
    }
}

fn large_http_body() -> Vec<u8> {
    // Distinct bytes across the former segments expose wrong offsets or
    // reordered data; the exact content is also checked against its receipt.
    (0..1536 * 1024 + 137)
        .map(|index| (((index * 31) ^ (index >> 9)) % 251) as u8)
        .collect()
}

fn assert_one_full_http_get(requests: &[String]) {
    assert_eq!(requests.len(), 1, "unexpected HTTP requests: {requests:#?}");
    assert!(requests[0].starts_with("GET /large HTTP/1.1\r\n"));
    assert!(
        !requests[0]
            .lines()
            .any(|line| line.to_ascii_lowercase().starts_with("range:"))
    );
}

struct ResumableHttpFixture {
    source: String,
    first_chunk_sent: Receiver<()>,
    release_first: Sender<()>,
    resumed_request: Receiver<String>,
    worker: JoinHandle<()>,
}

impl ResumableHttpFixture {
    fn new(body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/file", listener.local_addr().unwrap());
        let (first_chunk_tx, first_chunk_sent) = mpsc::channel();
        let (release_first, release_first_rx) = mpsc::channel();
        let (resumed_tx, resumed_request) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(!request.to_ascii_lowercase().contains("range:"));
            let split = body.len() / 2;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nETag: \"fixture-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body[..split]).unwrap();
            stream.flush().unwrap();
            first_chunk_tx.send(()).unwrap();
            release_first_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let _ = stream.write_all(&body[split..]);
            let _ = stream.flush();

            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            resumed_tx.send(request.clone()).unwrap();
            let offset = body.len() / 2;
            write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\nETag: \"fixture-v1\"\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                offset,
                body.len() - 1,
                body.len(),
                body.len() - offset
            )
            .unwrap();
            let _ = stream.write_all(&body[offset..]);
        });
        Self {
            source,
            first_chunk_sent,
            release_first,
            resumed_request,
            worker,
        }
    }

    fn wait_until_first_chunk(&self) {
        self.first_chunk_sent
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
    }

    fn release_first(&self) {
        self.release_first.send(()).unwrap();
    }

    fn wait_for_resume_request(&self) -> String {
        self.resumed_request
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
    }

    fn finish(self) {
        self.worker.join().unwrap();
    }
}

struct ChunkedHttpFixture {
    source: String,
    first_chunk_sent: Receiver<()>,
    release: Sender<()>,
    worker: JoinHandle<()>,
}

impl ChunkedHttpFixture {
    fn new(first: Vec<u8>, second: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/file", listener.local_addr().unwrap());
        let (first_chunk_tx, first_chunk_sent) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut method = [0u8; 3];
            stream.read_exact(&mut method).unwrap();
            assert_eq!(&method, b"GET");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                first.len() + second.len()
            )
            .unwrap();
            stream.write_all(&first).unwrap();
            stream.flush().unwrap();
            first_chunk_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let _ = stream.write_all(&second);
        });
        Self {
            source,
            first_chunk_sent,
            release,
            worker,
        }
    }

    fn wait_until_first_chunk(&self) {
        self.first_chunk_sent
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
    }

    fn finish(self) {
        self.release.send(()).unwrap();
        self.worker.join().unwrap();
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn tasks_survive_server_restart_and_active_states_requeue() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    for id in ["created", "queued", "downloading", "paused"] {
        server.call(
            "task.create",
            Some(json!({
                "id": id,
                "source": format!("https://example.invalid/{id}"),
                "destination": dir.output_path(id).to_string_lossy(),
            })),
        );
    }
    server.stop();

    // Simulate records written by a previous version before restarting.
    let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    for (id, state) in [
        ("created", TaskState::Created),
        ("queued", TaskState::Queued),
        ("downloading", TaskState::Downloading),
        ("paused", TaskState::Paused),
    ] {
        let mut task = repository.get(&TaskId::from(id)).unwrap().unwrap();
        task.source =
            DownloadSource::new("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567");
        task.state = state;
        repository.update(task).unwrap();
    }
    drop(repository);

    let mut restarted = ServerProcess::start(dir.path());
    assert_eq!(restarted.task_state("created"), "Created");
    for id in ["queued", "downloading", "paused"] {
        assert_eq!(restarted.task_state(id), "Queued");
    }
    restarted.stop();

    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    for id in ["queued", "downloading", "paused"] {
        let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
        assert_eq!(stored.state, TaskState::Queued);
    }
    drop(repository);
}

#[test]
fn queued_http_tasks_dispatch_after_server_restart() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = HttpFixture::new(b"recovered response");
    let mut server = ServerProcess::start(dir.path());
    let destination = dir.output_path("recovered-http");
    server.call(
        "task.create",
        Some(json!({
            "id": "recovered-http",
            "source": fixture.source.clone(),
            "destination": destination.to_string_lossy(),
        })),
    );
    server.stop();

    let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let mut task = repository
        .get(&TaskId::from("recovered-http"))
        .unwrap()
        .unwrap();
    task.state = TaskState::Queued;
    repository.update(task).unwrap();
    drop(repository);

    let restarted = ServerProcess::start(dir.path());
    fixture.wait_until_connected();
    assert_eq!(restarted.task_state("recovered-http"), "Downloading");
    fixture.finish();
    restarted.wait_for_state("recovered-http", "Completed");
    assert_eq!(fs::read(destination).unwrap(), b"recovered response");
}

#[test]
fn bandwidth_config_throttles_download_and_reports_capped_speed() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    // 5000 bytes at a 1 KiB/s cap takes ~5 s of pacing.
    let body: &'static [u8] = Box::leak(vec![b't'; 5000].into_boxed_slice());
    let fixture = HttpFixture::new(body);
    let mut server =
        ServerProcess::start_with_extra_args(dir.path(), &["--bandwidth", "fixed", "1000"]);
    let destination = dir.output_path("bandwidth");
    server.call(
        "task.create",
        Some(json!({
            "id": "bandwidth",
            "source": fixture.source.clone(),
            "destination": destination.to_string_lossy(),
        })),
    );
    let started = Instant::now();
    server.call("task.queue", Some(json!({"id": "bandwidth"})));
    fixture.wait_until_connected();
    fixture.finish(); // release the body; the worker paces it to 1000 B/s

    // Poll while the paced transfer runs, tracking the reported speed.
    let mut peak_speed = 0u64;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let task = server.call("task.get", Some(json!({"id": "bandwidth"})));
        peak_speed = peak_speed.max(task["speed_bytes_per_second"].as_u64().unwrap_or(0));
        if task["state"].as_str() == Some("Completed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "capped download did not complete in time"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(3),
        "a 5000 B / 1000 B/s capped download finished in {elapsed:?}, above its budget"
    );
    assert!(
        peak_speed <= 1000 * 8,
        "reported speed {peak_speed} B/s far exceeds the 1000 B/s cap"
    );
    assert_eq!(fs::read(&destination).unwrap().len(), 5000);
    server.stop();
}

#[test]
fn shared_bandwidth_policy_splits_the_total_between_competing_tasks() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    // Two independent fixtures, served as fast as possible, so the scheduler's
    // pacing — not the server — is what limits them.
    let body_a: &'static [u8] = Box::leak(vec![b'a'; 2000].into_boxed_slice());
    let body_b: &'static [u8] = Box::leak(vec![b'b'; 2000].into_boxed_slice());
    let fixture_a = HttpFixture::new(body_a);
    let fixture_b = HttpFixture::new(body_b);
    // A shared total of 2000 B/s split across the two active tasks is 1000 B/s
    // each; 2000 bytes each takes ~2 s. Unlimited would finish well under a
    // second, so the lower bound proves the shared cap is applied to both tasks.
    let mut server =
        ServerProcess::start_with_extra_args(dir.path(), &["--bandwidth", "shared", "2000"]);
    let dest_a = dir.output_path("shared-a");
    let dest_b = dir.output_path("shared-b");
    server.call(
        "task.create",
        Some(json!({
            "id": "shared-a",
            "source": fixture_a.source.clone(),
            "destination": dest_a.to_string_lossy(),
        })),
    );
    server.call(
        "task.create",
        Some(json!({
            "id": "shared-b",
            "source": fixture_b.source.clone(),
            "destination": dest_b.to_string_lossy(),
        })),
    );
    let started = Instant::now();
    server.call("task.queue", Some(json!({"id": "shared-a"})));
    fixture_a.wait_until_connected();
    server.call("task.queue", Some(json!({"id": "shared-b"})));
    fixture_b.wait_until_connected();
    fixture_a.finish();
    fixture_b.finish();

    server.wait_for_state("shared-a", "Completed");
    server.wait_for_state("shared-b", "Completed");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(1500),
        "a 2000 B/s shared cap across two 2000 B tasks finished in {elapsed:?}; the cap was not applied to both"
    );
    assert!(
        elapsed <= Duration::from_secs(30),
        "the shared cap over-slept: {elapsed:?}"
    );
    assert_eq!(fs::read(&dest_a).unwrap().len(), 2000);
    assert_eq!(fs::read(&dest_b).unwrap().len(), 2000);
    server.stop();
}

#[test]
fn pausing_a_stalled_download_returns_within_budget() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    // Headers are sent, then the body is held, so the worker's read stalls.
    let fixture = HttpFixture::new(b"stalled body");
    let mut server = ServerProcess::start(dir.path());
    let destination = dir.output_path("stalled-pause");
    server.call(
        "task.create",
        Some(json!({
            "id": "stalled-pause",
            "source": fixture.source.clone(),
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "stalled-pause"})));
    fixture.wait_until_connected();
    let started = Instant::now();
    let result = server.call_with_timeout(
        "task.pause",
        Some(json!({"id": "stalled-pause"})),
        Duration::from_secs(10),
    );
    let elapsed = started.elapsed();
    assert_eq!(result, json!(true), "pause should succeed");
    assert!(
        elapsed < Duration::from_secs(5),
        "task.pause took {elapsed:?} to return on a stalled read"
    );
    assert_eq!(server.task_state("stalled-pause"), "Paused");
    fixture.finish();
    server.stop();
}

#[test]
fn removing_a_stalled_download_returns_within_budget() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = HttpFixture::new(b"stalled body");
    let mut server = ServerProcess::start(dir.path());
    let destination = dir.output_path("stalled-remove");
    server.call(
        "task.create",
        Some(json!({
            "id": "stalled-remove",
            "source": fixture.source.clone(),
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "stalled-remove"})));
    fixture.wait_until_connected();
    let started = Instant::now();
    let result = server.call_with_timeout(
        "task.remove",
        Some(json!({"id": "stalled-remove"})),
        Duration::from_secs(10),
    );
    let elapsed = started.elapsed();
    assert_eq!(result, json!(true), "remove should succeed");
    assert!(
        elapsed < Duration::from_secs(5),
        "task.remove took {elapsed:?} to return on a stalled read"
    );
    let list = server.call("task.list", None);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|task| task["id"] != "stalled-remove"),
        "a removed task must leave the task list"
    );
    assert!(
        !destination.exists(),
        "a removed download leaves no destination file"
    );
    fixture.finish();
    server.stop();
}

#[test]
fn large_http_download_uses_one_get_and_persists_exact_completion() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let body = large_http_body();
    let fixture = RangeAdvertisingHttpFixture::new(body.clone());
    let id = "large-http-completion";
    let destination = dir.output_path(id);
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": id})));
    server.wait_for_state(id, "Completed");
    let task = server.call("task.get", Some(json!({"id": id})));
    server.stop();
    assert_one_full_http_get(&fixture.finish());
    assert_eq!(fs::read(&destination).unwrap(), body);
    assert_eq!(task["downloaded_bytes"], body.len());
    assert_eq!(task["total_bytes"], body.len());
    assert_eq!(task["error"], Value::Null);
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress.downloaded_bytes, body.len() as u64);
    assert_eq!(stored.progress.total_bytes, Some(body.len() as u64));
    assert!(!completion_receipt_path(&CompletionContext::new(id, dir.path())).exists());
}

#[test]
fn large_http_completion_sqlite_failure_recovers_without_origin() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let body = large_http_body();
    let fixture = RangeAdvertisingHttpFixture::new(body.clone());
    let id = "large-http-completion-save-failure";
    let destination = dir.output_path(id);
    let context = CompletionContext::new(id, dir.path());
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    let connection = rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_large_completion BEFORE UPDATE ON tasks
         WHEN NEW.state = 'completed' BEGIN SELECT RAISE(FAIL, 'completion save refused'); END;",
        )
        .unwrap();
    server.call("task.queue", Some(json!({"id": id})));
    server.wait_for_state(id, "Failed");
    assert_eq!(fs::read(&destination).unwrap(), body);
    let receipt_path = completion_receipt_path(&context);
    assert!(
        receipt_path.exists(),
        "completed large response lost its recovery receipt"
    );
    let receipt: Value = serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(
        receipt["file"]["sha256"],
        "f1fee4f08908ad9f81ebd057747783a9783aac7bba5625e02379566f014d21cc"
    );
    assert_eq!(receipt["downloaded_bytes"], body.len());
    assert_eq!(receipt["total_bytes"], body.len());
    server.stop();
    let requests = fixture.finish();
    assert_one_full_http_get(&requests);
    connection
        .execute_batch("DROP TRIGGER reject_large_completion")
        .unwrap();
    drop(connection);

    // The listener is closed before startup: successful receipt recovery must
    // persist Completed without fetching the origin again.
    let mut restarted = ServerProcess::start(dir.path());
    restarted.wait_for_state(id, "Completed");
    let task = restarted.call("task.get", Some(json!({"id": id})));
    assert_eq!(task["downloaded_bytes"], body.len());
    assert_eq!(task["total_bytes"], body.len());
    assert_eq!(task["error"], Value::Null);
    assert_eq!(fs::read(&destination).unwrap(), body);
    assert!(!receipt_path.exists());
    restarted.stop();
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress.downloaded_bytes, body.len() as u64);
    assert_eq!(stored.progress.total_bytes, Some(body.len() as u64));
}

#[test]
fn large_http_download_preserves_existing_destination() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = RangeAdvertisingHttpFixture::new(large_http_body());
    let id = "large-http-existing-destination";
    let destination = dir.output_path(id);
    let original = b"existing file must survive a large download";
    fs::write(&destination, original).unwrap();
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": id})));
    server.wait_for_state(id, "Failed");
    let task = server.call("task.get", Some(json!({"id": id})));
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .contains("destination already exists")
    );
    assert_eq!(fs::read(&destination).unwrap(), original);
    assert!(!completion_receipt_path(&CompletionContext::new(id, dir.path())).exists());
    server.stop();
    assert!(
        fixture.finish().is_empty(),
        "an existing target must be rejected before HTTP requests"
    );
}

#[test]
fn completion_reconciles_published_unknown_length_response_without_network() {
    let _test_guard = server_test_guard();
    for state in [TaskState::Downloading, TaskState::Failed] {
        let dir = TestDir::new();
        let id = "published-completion";
        let fixture =
            CompletionFixture::published(&dir, id, b"complete response without a validator");
        fixture.seed_task(&dir, id, state);
        let mut server = ServerProcess::start(dir.path());
        server.wait_for_state(id, "Completed");
        let task = server.call("task.get", Some(json!({"id": id})));
        assert_eq!(task["downloaded_bytes"], fixture.body.len());
        assert_eq!(task["total_bytes"], Value::Null);
        assert_eq!(task["error"], Value::Null);
        assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
        assert!(!completion_receipt_path(&fixture.context).exists());
        server.stop();
        let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
        let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
        assert_eq!(stored.state, TaskState::Completed);
        assert_eq!(stored.progress.downloaded_bytes, fixture.body.len() as u64);
        assert_eq!(stored.progress.total_bytes, None);
    }
}

#[test]
fn completion_republishes_proven_partial_without_network() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "unpublished-completion";
    let fixture = CompletionFixture::published(&dir, id, b"complete unpublished response");
    // Moving the published inode back to staging constructs the exact durable
    // journal + complete staging boundary before the no-clobber publication.
    fs::rename(&fixture.destination, &fixture.partial).unwrap();
    fixture.seed_task(&dir, id, TaskState::Downloading);
    let server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Completed");
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
    assert!(!fixture.partial.exists());
    assert!(!completion_receipt_path(&fixture.context).exists());
}

#[test]
fn completion_sqlite_failure_survives_process_termination_and_restart() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = HttpFixture::new(b"published before the completion database save");
    let id = "completion-save-failure";
    let destination = dir.output_path(id);
    let context = CompletionContext::new(id, dir.path());
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    let connection = rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_completion BEFORE UPDATE ON tasks
         WHEN NEW.state = 'completed' BEGIN SELECT RAISE(FAIL, 'completion save refused'); END;",
        )
        .unwrap();
    server.call("task.queue", Some(json!({"id": id})));
    fixture.wait_until_connected();
    fixture.finish();
    server.wait_for_state(id, "Failed");
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"published before the completion database save"
    );
    assert!(completion_receipt_path(&context).exists());
    server.stop();
    connection
        .execute_batch("DROP TRIGGER reject_completion")
        .unwrap();
    drop(connection);
    let restarted = ServerProcess::start(dir.path());
    restarted.wait_for_state(id, "Completed");
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"published before the completion database save"
    );
    assert!(!completion_receipt_path(&context).exists());
}

#[test]
fn completion_receipt_survives_when_neither_terminal_state_can_be_saved() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = HttpFixture::new(b"complete response despite both terminal saves failing");
    let id = "terminal-save-failure";
    let destination = dir.output_path(id);
    let context = CompletionContext::new(id, dir.path());
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    let connection = rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_terminal BEFORE UPDATE ON tasks
         WHEN NEW.state IN ('completed', 'failed')
         BEGIN SELECT RAISE(FAIL, 'terminal save refused'); END;",
        )
        .unwrap();
    server.call("task.queue", Some(json!({"id": id})));
    fixture.wait_until_connected();
    fixture.finish();
    for _ in 0..100 {
        if destination.exists() && completion_receipt_path(&context).exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"complete response despite both terminal saves failing"
    );
    assert!(completion_receipt_path(&context).exists());
    assert_eq!(server.task_state(id), "Downloading");
    server.stop();
    connection
        .execute_batch("DROP TRIGGER reject_terminal")
        .unwrap();
    drop(connection);
    let restarted = ServerProcess::start(dir.path());
    restarted.wait_for_state(id, "Completed");
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"complete response despite both terminal saves failing"
    );
    assert!(!completion_receipt_path(&context).exists());
}

#[test]
fn segmented_completion_receipts_recover_through_the_existing_server_without_network() {
    let _test_guard = server_test_guard();
    for staged in [false, true] {
        let dir = TestDir::new();
        let id = if staged {
            "segmented-staged"
        } else {
            "segmented-published"
        };
        let fixture =
            CompletionFixture::segmented(&dir, id, b"complete segmented response through Server");
        if staged {
            fs::rename(&fixture.destination, &fixture.partial).unwrap();
        }
        fixture.seed_task(
            &dir,
            id,
            if staged {
                TaskState::Failed
            } else {
                TaskState::Downloading
            },
        );
        // The segment listener has exited. A second request would fail; startup
        // must consume the real Engine receipt through existing reconciliation.
        let mut server = ServerProcess::start(dir.path());
        server.wait_for_state(id, "Completed");
        let task = server.call("task.get", Some(json!({"id": id})));
        assert_eq!(task["downloaded_bytes"], fixture.body.len() as u64);
        assert_eq!(task["total_bytes"], fixture.body.len() as u64);
        assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
        assert!(!completion_receipt_path(&fixture.context).exists());
        assert!(!fixture.partial.exists());
        assert_eq!(
            fs::read(nexum_core::nexum_engine::resumable_metadata_path(
                &fixture.partial
            ))
            .unwrap(),
            b"unowned sidecar"
        );
        server.stop();
        let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
        let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
        assert_eq!(stored.state, TaskState::Completed);
        assert_eq!(stored.progress, fixture.progress);
    }
}

#[test]
fn completion_malformed_receipt_reports_failure_and_preserves_download() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "malformed-completion";
    let fixture =
        CompletionFixture::published(&dir, id, b"published data must survive malformed metadata");
    let receipt = completion_receipt_path(&fixture.context);
    fs::write(&receipt, b"not a completion journal").unwrap();
    fixture.seed_task(&dir, id, TaskState::Downloading);
    let server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Failed");
    let task = server.call("task.get", Some(json!({"id": id})));
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .contains("completion reconciliation")
    );
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
    assert_eq!(fs::read(&receipt).unwrap(), b"not a completion journal");
}

#[test]
fn completion_recovery_save_failure_keeps_proof_and_does_not_retry_network() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "recovery-save-failure";
    let fixture = CompletionFixture::published(&dir, id, b"verified completed recovery bytes");
    fixture.seed_task(&dir, id, TaskState::Downloading);
    let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let mut stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
    stored.progress = Progress::new(3, None);
    repository.update(stored).unwrap();
    drop(repository);
    let database = rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER reject_recovery_completion BEFORE UPDATE ON tasks
         WHEN NEW.state = 'completed' BEGIN SELECT RAISE(FAIL, 'recovery save refused'); END;",
        )
        .unwrap();
    let mut server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Failed");
    let task = server.call("task.get", Some(json!({"id": id})));
    // Core claims intentionally reset the working snapshot. A rejected final
    // commit must retain that claim snapshot, rather than publish final bytes
    // independently of Completed.
    assert_eq!(task["downloaded_bytes"], 0);
    assert_eq!(task["total_bytes"], Value::Null);
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .contains("could not finalize HTTP transfer")
    );
    assert!(
        server.request("task.start", None)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no queued task")
    );
    assert!(completion_receipt_path(&fixture.context).exists());
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
    server.stop();
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let failed = repository.get(&TaskId::from(id)).unwrap().unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(failed.progress, Progress::default());
    drop(repository);
    database
        .execute_batch("DROP TRIGGER reject_recovery_completion")
        .unwrap();
    drop(database);
    let mut restarted = ServerProcess::start(dir.path());
    restarted.wait_for_state(id, "Completed");
    restarted.stop();
    let stored = SqliteRepository::open(dir.path().join("nexum.sqlite"))
        .unwrap()
        .get(&TaskId::from(id))
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress, fixture.progress);
    assert!(!completion_receipt_path(&fixture.context).exists());
}

#[test]
fn a_recovered_completion_can_be_explicitly_queued_for_another_download() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let body = large_http_body();
    let origin = RangeAdvertisingHttpFixture::new(body.clone());
    let id = "download-again-after-recovery";
    let destination = fs::canonicalize(dir.output_path(id).parent().unwrap())
        .unwrap()
        .join(id);
    let partial = destination.with_file_name(format!(".{id}.nexum.part"));
    let context = CompletionContext::new(id, dir.path());
    let progress = HttpEngine::new()
        .download_to_resumable_with_completion(
            &origin.source,
            destination.to_str().unwrap(),
            &partial,
            &context,
            &HttpTransferControl::new(),
            |_| Ok(()),
        )
        .unwrap();
    let mut task = DownloadTask::new(
        id,
        DownloadSource::new(&origin.source),
        Destination::new(destination.to_string_lossy()),
    );
    task.state = TaskState::Downloading;
    task.progress = progress.clone();
    SqliteRepository::open(dir.path().join("nexum.sqlite"))
        .unwrap()
        .insert(task.into())
        .unwrap();
    let mut server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Completed");
    assert!(!completion_receipt_path(&context).exists());
    fs::remove_file(&destination).unwrap();
    server.call("task.queue", Some(json!({"id": id})));
    server.wait_for_state(id, "Completed");
    assert_eq!(fs::read(&destination).unwrap(), body);
    server.stop();
    let requests = origin.finish();
    assert_eq!(
        requests.len(),
        2,
        "recovery must use no GET; explicit restart must use one GET"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.to_ascii_lowercase().contains("range:"))
    );
    let stored = SqliteRepository::open(dir.path().join("nexum.sqlite"))
        .unwrap()
        .get(&TaskId::from(id))
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress.downloaded_bytes, progress.downloaded_bytes);
    assert_eq!(stored.progress.total_bytes, progress.total_bytes);
}

#[test]
fn completion_startup_cleans_durable_completed_hardlink_residue() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "completed-residue";
    let fixture =
        CompletionFixture::published(&dir, id, b"completed response with hardlink residue");
    fs::hard_link(&fixture.destination, &fixture.partial).unwrap();
    fixture.seed_task(&dir, id, TaskState::Completed);
    let server = ServerProcess::start(dir.path());
    assert_eq!(server.task_state(id), "Completed");
    assert!(!fixture.partial.exists());
    assert!(!completion_receipt_path(&fixture.context).exists());
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
}

#[test]
fn completion_rejects_same_bytes_in_a_replacement_destination() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "replacement-completion";
    let fixture = CompletionFixture::published(&dir, id, b"identical bytes are insufficient proof");
    let original = dir.output_path("original-proof-inode");
    fs::rename(&fixture.destination, &original).unwrap();
    fs::write(&fixture.destination, fixture.body).unwrap();
    fixture.seed_task(&dir, id, TaskState::Failed);
    let server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Failed");
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
    assert_eq!(fs::read(original).unwrap(), fixture.body);
    assert!(completion_receipt_path(&fixture.context).exists());
    let task = server.call("task.get", Some(json!({"id": id})));
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .contains("completion reconciliation")
    );
}

#[cfg(unix)]
#[test]
fn completion_recovery_reports_symlink_destination_instead_of_leaving_it_queued() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "symlink-completion";
    let fixture = CompletionFixture::published(&dir, id, b"never follow the replacement link");
    let original = dir.output_path("original-proof-inode");
    fs::rename(&fixture.destination, &original).unwrap();
    std::os::unix::fs::symlink(&original, &fixture.destination).unwrap();
    fixture.seed_task(&dir, id, TaskState::Failed);
    let server = ServerProcess::start(dir.path());
    server.wait_for_state(id, "Failed");
    let task = server.call("task.get", Some(json!({"id": id})));
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .contains("completion reconciliation")
    );
    assert!(
        fs::symlink_metadata(&fixture.destination)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(original).unwrap(), fixture.body);
}

#[test]
fn completion_removal_preserves_replaced_partial_and_reuse_discards_old_receipt() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "reused-completion";
    let fixture = CompletionFixture::published(&dir, id, b"old completed response");
    let foreign = b"a user replacement staging file";
    fs::write(&fixture.partial, foreign).unwrap();
    fixture.seed_task(&dir, id, TaskState::Completed);
    let server = ServerProcess::start(dir.path());
    assert!(completion_receipt_path(&fixture.context).exists());
    let response = server.request("task.remove", Some(json!({"id": id})));
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("task removed")
    );
    assert_eq!(fs::read(&fixture.partial).unwrap(), foreign);
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
    assert!(completion_receipt_path(&fixture.context).exists());
    assert!(
        server
            .request("task.get", Some(json!({"id": id})))
            .get("error")
            .is_some()
    );
    let replacement = dir.output_path("new-task-destination");
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": replacement.to_string_lossy(),
        })),
    );
    assert_eq!(server.task_state(id), "Created");
    assert!(!completion_receipt_path(&fixture.context).exists());
    assert_eq!(fs::read(&fixture.partial).unwrap(), foreign);
    assert_eq!(fs::read(&fixture.destination).unwrap(), fixture.body);
}

#[test]
fn completion_orphan_cleanup_failure_blocks_task_id_reuse() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "blocked-reuse";
    let context = CompletionContext::new(id, dir.path());
    let receipt = completion_receipt_path(&context);
    fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    // A directory at the receipt filename makes remove_file fail on every
    // platform, without root-user permission exceptions or production hooks.
    fs::create_dir(&receipt).unwrap();
    let server = ServerProcess::start(dir.path());
    let response = server.request(
        "task.create",
        Some(json!({
            "id": id,
            "source": "http://127.0.0.1:1/unreachable",
            "destination": dir.output_path(id).to_string_lossy(),
        })),
    );
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("clear completion receipt")
    );
    assert!(
        server
            .request("task.get", Some(json!({"id": id})))
            .get("error")
            .is_some()
    );
    assert!(receipt.is_dir());
}

#[test]
fn completion_removal_cleanup_failure_still_dispatches_next_queued_download() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let server = ServerProcess::start(dir.path());
    let mut fixtures = Vec::new();
    // Default scheduling has three slots; hold all three at the HTTP body so
    // the fourth task can advance only after an active task is removed.
    for index in 0..4 {
        let fixture = HttpFixture::new(b"body held at a transfer boundary");
        let id = format!("cleanup-dispatch-{index}");
        server.call(
            "task.create",
            Some(json!({
                "id": id,
                "source": fixture.source,
                "destination": dir.output_path(&id).to_string_lossy(),
            })),
        );
        server.call("task.queue", Some(json!({"id": id})));
        if index < 3 {
            fixture.wait_until_connected();
        }
        fixtures.push(fixture);
    }
    assert_eq!(server.task_state("cleanup-dispatch-3"), "Queued");
    let context = CompletionContext::new("cleanup-dispatch-0", dir.path());
    let receipt = completion_receipt_path(&context);
    fs::create_dir_all(&receipt).unwrap();
    let mut remove_stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    remove_stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    writeln!(remove_stream, "{}", json!({
        "jsonrpc": "2.0", "id": 1, "method": "task.remove", "params": {"id": "cleanup-dispatch-0"},
    })).unwrap();
    // request_pause observes the cancellation flag and returns immediately.
    // This makes cancellation deterministic before releasing the HTTP body.
    let pause_response = server.request("task.pause", Some(json!({"id": "cleanup-dispatch-0"})));
    assert!(
        pause_response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );
    fixtures.remove(0).finish();
    let mut response = String::new();
    BufReader::new(remove_stream)
        .read_line(&mut response)
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("task removed")
    );
    assert!(receipt.is_dir());
    fixtures[2].wait_until_connected();
    assert_eq!(server.task_state("cleanup-dispatch-3"), "Downloading");
    for fixture in fixtures {
        fixture.finish();
    }
    server.wait_for_state("cleanup-dispatch-3", "Completed");
}

#[test]
fn interrupted_http_download_resumes_from_validated_partial_after_restart() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let body = vec![b'a'; 32 * 1024]
        .into_iter()
        .chain(vec![b'b'; 32 * 1024])
        .collect::<Vec<_>>();
    let fixture = ResumableHttpFixture::new(body.clone());
    let destination = dir.output_path("restart-resume");
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": "restart-resume",
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "restart-resume"})));
    fixture.wait_until_first_chunk();

    let mut observed = 0;
    for _ in 0..100 {
        observed =
            server.call("task.get", Some(json!({"id": "restart-resume"})))["downloaded_bytes"]
                .as_u64()
                .unwrap();
        if observed > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(observed > 0);
    let partial = destination
        .parent()
        .unwrap()
        .join(".restart-resume.nexum.part");
    let sidecar = nexum_core::nexum_engine::resumable_metadata_path(&partial);
    assert!(partial.exists());
    assert!(sidecar.exists());

    server.stop();
    fixture.release_first();
    let restarted = ServerProcess::start(dir.path());
    let resumed_request = fixture.wait_for_resume_request();
    let resumed_request = resumed_request.to_ascii_lowercase();
    assert!(resumed_request.contains("range: bytes=32768-"));
    assert!(resumed_request.contains("if-range: \"fixture-v1\""));
    restarted.wait_for_state("restart-resume", "Completed");
    assert_eq!(fs::read(&destination).unwrap(), body);
    assert!(!partial.exists());
    assert!(!sidecar.exists());
    fixture.finish();
}

#[test]
fn http_download_completes_without_blocking_other_rpc_and_releases_slots() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let body = b"Nexum HTTP download";

    for index in 0..4 {
        let fixture = HttpFixture::new(body);
        let id = format!("http-{index}");
        let destination = dir.output_path(&id);
        server.call(
            "task.create",
            Some(json!({
                "id": id,
                "source": fixture.source,
                "destination": destination.to_string_lossy(),
            })),
        );
        server.call("task.queue", Some(json!({"id": id})));
        fixture.wait_until_connected();
        assert_eq!(server.call("server.version", None), "1");
        assert_eq!(server.task_state(&id), "Downloading");
        fixture.finish();
        server.wait_for_state(&id, "Completed");
        assert_eq!(fs::read(&destination).unwrap(), body);
        let result = server.call("task.get", Some(json!({"id": id})));
        assert_eq!(result["downloaded_bytes"], body.len());
    }

    server.stop();
    let mut restarted = ServerProcess::start(dir.path());
    for index in 0..4 {
        assert_eq!(restarted.task_state(&format!("http-{index}")), "Completed");
    }
    restarted.stop();
}

#[test]
fn active_http_transfer_can_pause_and_resume() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let first = vec![b'a'; 32 * 1024];
    let second = vec![b'b'; 32 * 1024];
    let fixture = ChunkedHttpFixture::new(first, second);
    let destination = dir.output_path("paused-http");
    server.call(
        "task.create",
        Some(json!({
            "id": "paused-http",
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "paused-http"})));
    fixture.wait_until_first_chunk();

    assert_eq!(
        server.call("task.pause", Some(json!({"id": "paused-http"}))),
        true
    );
    server.wait_for_state("paused-http", "Paused");
    assert!(!destination.exists());

    assert_eq!(
        server.call("task.resume", Some(json!({"id": "paused-http"}))),
        true
    );
    fixture.finish();
    server.wait_for_state("paused-http", "Completed");
    let mut expected = vec![b'a'; 32 * 1024];
    expected.extend(vec![b'b'; 32 * 1024]);
    assert_eq!(fs::read(&destination).unwrap(), expected);
    server.stop();
}

#[test]
fn active_http_remove_cancels_worker_and_preserves_destination() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let first = vec![b'a'; 32 * 1024];
    let second = vec![b'b'; 32 * 1024];
    let fixture = ChunkedHttpFixture::new(first, second);
    let destination = dir.output_path("removed-http");
    server.call(
        "task.create",
        Some(json!({
            "id": "removed-http",
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "removed-http"})));
    fixture.wait_until_first_chunk();
    fs::write(&destination, b"old bytes").unwrap();
    assert_eq!(
        server.call("task.pause", Some(json!({"id": "removed-http"}))),
        true
    );
    server.wait_for_state("removed-http", "Paused");

    assert_eq!(
        server.call("task.remove", Some(json!({"id": "removed-http"}))),
        true
    );
    assert!(
        server
            .request("task.get", Some(json!({"id": "removed-http"})))
            .get("error")
            .is_some()
    );
    fixture.finish();
    assert_eq!(fs::read(&destination).unwrap(), b"old bytes");
    assert_eq!(
        fs::read_dir(destination.parent().unwrap()).unwrap().count(),
        1
    );
    server.stop();
}

#[test]
fn task_remove_cleans_stable_http_partial_and_sidecar() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let destination = dir.output_path("remove-partial");
    server.call(
        "task.create",
        Some(json!({
            "id": "remove-partial",
            "source": "https://example.invalid/remove-partial",
            "destination": destination.to_string_lossy(),
        })),
    );
    let partial = destination
        .parent()
        .unwrap()
        .join(".remove-partial.nexum.part");
    let sidecar = partial.with_file_name(".remove-partial.nexum.part.json");
    fs::write(&partial, b"partial bytes").unwrap();
    fs::write(&sidecar, b"resume metadata").unwrap();
    assert_eq!(
        server.call("task.remove", Some(json!({"id": "remove-partial"}))),
        true
    );
    assert!(!partial.exists());
    assert!(!sidecar.exists());
    server.stop();
}

#[test]
fn queued_http_tasks_dispatch_without_explicit_start() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let first = HttpFixture::new(b"first response");
    let second = HttpFixture::new(b"second response");

    for (id, source) in [("first", &first.source), ("second", &second.source)] {
        server.call(
            "task.create",
            Some(json!({
                "id": id,
                "source": source,
                "destination": dir.output_path(id).to_string_lossy(),
            })),
        );
        server.call("task.queue", Some(json!({"id": id})));
    }

    first.wait_until_connected();
    second.wait_until_connected();
    first.finish();
    second.finish();
    server.wait_for_state("first", "Completed");
    server.wait_for_state("second", "Completed");
    assert_eq!(
        fs::read(dir.output_path("first")).unwrap(),
        b"first response"
    );
    assert_eq!(
        fs::read(dir.output_path("second")).unwrap(),
        b"second response"
    );
    server.stop();
}

#[test]
fn http_download_persists_incremental_progress_for_rpc_reads() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let first = vec![b'a'; 32 * 1024];
    let second = vec![b'b'; 32 * 1024];
    let fixture = ChunkedHttpFixture::new(first, second);
    let id = "progress-http";
    let destination = dir.output_path(id);
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": id})));
    fixture.wait_until_first_chunk();

    let mut observed = 0;
    for _ in 0..100 {
        let task = server.call("task.get", Some(json!({"id": id})));
        observed = task["downloaded_bytes"].as_u64().unwrap();
        if observed > 0 {
            assert_eq!(task["state"], "Downloading");
            assert!(observed < 64 * 1024);
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(observed > 0, "no incremental progress was persisted");

    fixture.finish();
    server.wait_for_state(id, "Completed");
    assert_eq!(fs::read(&destination).unwrap().len(), 64 * 1024);
    server.stop();
}

#[test]
fn unsupported_sources_stay_queued_and_http_errors_are_retried() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    // Legacy records enter through recovery, with new creation tested separately.
    let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    repository
        .insert(
            DownloadTask::new(
                "magnet",
                DownloadSource::new("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"),
                Destination::new(dir.output_path("magnet").to_str().unwrap()),
            )
            .into(),
        )
        .unwrap();
    drop(repository);
    let mut server = ServerProcess::start(dir.path());
    server.call("task.queue", Some(json!({"id": "magnet"})));
    assert!(server.request("task.start", None).get("error").is_some());
    assert_eq!(server.task_state("magnet"), "Queued");

    let fixture =
        HttpFixture::with_status_and_attempts("503 Service Unavailable", b"retry later", 4);
    let destination = dir.output_path("failed-http");
    server.call(
        "task.create",
        Some(json!({
            "id": "failed-http",
            "source": fixture.source,
            "destination": destination.to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "failed-http"})));
    assert_eq!(server.task_state("magnet"), "Queued");
    fixture.wait_until_connected();
    fixture.finish();
    server.wait_for_state("failed-http", "Failed");
    assert!(!destination.exists());
    let failed = server.call("task.get", Some(json!({"id": "failed-http"})));
    let error = failed["error"]
        .as_str()
        .filter(|message| !message.is_empty())
        .expect("failed HTTP task should persist an error");
    server.call("task.remove", Some(json!({"id": "magnet"})));
    server.stop();

    let mut restarted = ServerProcess::start(dir.path());
    let failed = restarted.call("task.get", Some(json!({"id": "failed-http"})));
    assert_eq!(failed["state"], "Failed");
    assert_eq!(failed["error"].as_str(), Some(error));
    restarted.stop();
}

#[test]
fn http_download_cannot_replace_server_database_or_lock() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    for file in ["nexum.sqlite", "nexum.lock"] {
        // ADR 0009 decision 5: the data-directory exclusion is validated at
        // create, so the protected paths are never persisted as destinations.
        let response = server.request(
            "task.create",
            Some(json!({
                "id": format!("protected-{file}"),
                "source": "http://127.0.0.1:9/file",
                "destination": dir.path().join(file).to_string_lossy(),
            })),
        );
        assert_eq!(response["error"]["code"], json!(-32602), "{response}");
        assert_eq!(
            response["error"]["message"],
            json!("task.create destination cannot be inside the server data directory")
        );
    }
    assert_eq!(server.call("task.list", None), json!([]));
    assert_eq!(server.call("server.version", None), "1");
    server.stop();

    let mut restarted = ServerProcess::start(dir.path());
    assert_eq!(restarted.call("server.version", None), "1");
    restarted.stop();
}

#[test]
fn http_downloads_to_the_same_destination_do_not_overlap_or_replace() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let first = HttpFixture::new(b"first response");
    let destination = dir.output_path("shared");
    for (id, source) in [
        ("first", first.source.as_str()),
        ("second", "http://127.0.0.1:9/file"),
    ] {
        server.call(
            "task.create",
            Some(json!({
                "id": id,
                "source": source,
                "destination": destination.to_string_lossy(),
            })),
        );
        server.call("task.queue", Some(json!({"id": id})));
    }

    first.wait_until_connected();
    assert!(server.request("task.start", None).get("error").is_some());
    assert_eq!(server.task_state("second"), "Queued");
    first.finish();
    server.wait_for_state("first", "Completed");
    assert_eq!(fs::read(&destination).unwrap(), b"first response");

    server.wait_for_state("second", "Failed");
    assert!(
        server.call("task.get", Some(json!({"id": "second"})))["error"]
            .as_str()
            .unwrap()
            .contains("destination already exists")
    );
    assert_eq!(fs::read(&destination).unwrap(), b"first response");
    server.stop();
}

fn server_output_with_timeout(data_dir: &Path, port: Option<u16>) -> Output {
    server_output_with_args(data_dir, port, &[])
}

fn server_output_with_args(data_dir: &Path, port: Option<u16>, extra_args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nexum-server"));
    command.arg("--data-dir").arg(data_dir);
    if let Some(port) = port {
        command.arg("--port").arg(port.to_string());
    }
    command.args(extra_args);
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    panic!("server did not exit within five seconds");
}

fn assert_tls_startup_fails(
    data_dir: &Path,
    certificate_path: Option<&Path>,
    key_path: Option<&Path>,
    expected_error: &str,
) {
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);

    let mut args = Vec::new();
    if let Some(path) = certificate_path {
        args.extend(["--tls-cert-path", path.to_str().unwrap()]);
    }
    if let Some(path) = key_path {
        args.extend(["--tls-key-path", path.to_str().unwrap()]);
    }
    let output = server_output_with_args(data_dir, Some(port), &args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "server started with invalid TLS configuration: {stderr}"
    );
    assert!(
        stderr.contains(expected_error),
        "expected {expected_error:?}, got: {stderr}"
    );
}

#[test]
fn tls_startup_rejects_incomplete_or_missing_certificate_material() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let generated = generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate_path = dir.root.join("server-cert.pem");
    let key_path = dir.root.join("server-key.pem");
    fs::write(&certificate_path, generated.cert.pem()).unwrap();
    fs::write(&key_path, generated.key_pair.serialize_pem()).unwrap();
    let missing_path = dir.root.join("missing.pem");

    assert_tls_startup_fails(
        dir.path(),
        Some(&certificate_path),
        None,
        "tls_cert_path and tls_key_path must be configured together",
    );
    assert_tls_startup_fails(
        dir.path(),
        None,
        Some(&key_path),
        "tls_cert_path and tls_key_path must be configured together",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&missing_path),
        Some(&key_path),
        "cannot read TLS file",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&certificate_path),
        Some(&missing_path),
        "cannot read TLS file",
    );
}

#[test]
fn tls_startup_rejects_invalid_pem_and_mismatched_private_key() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let generated = generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let unrelated = generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate_path = dir.root.join("server-cert.pem");
    let key_path = dir.root.join("server-key.pem");
    let empty_path = dir.root.join("empty.pem");
    let invalid_certificate_path = dir.root.join("invalid-cert.pem");
    let invalid_key_path = dir.root.join("invalid-key.pem");
    let unrelated_key_path = dir.root.join("unrelated-key.pem");
    fs::write(&certificate_path, generated.cert.pem()).unwrap();
    fs::write(&key_path, generated.key_pair.serialize_pem()).unwrap();
    fs::write(&empty_path, b"").unwrap();
    fs::write(
        &invalid_certificate_path,
        b"-----BEGIN CERTIFICATE-----\n%%%\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    fs::write(
        &invalid_key_path,
        b"-----BEGIN PRIVATE KEY-----\n%%%\n-----END PRIVATE KEY-----\n",
    )
    .unwrap();
    fs::write(&unrelated_key_path, unrelated.key_pair.serialize_pem()).unwrap();

    assert_tls_startup_fails(
        dir.path(),
        Some(&empty_path),
        Some(&key_path),
        "contains no certificates",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&invalid_certificate_path),
        Some(&key_path),
        "invalid TLS certificate PEM",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&certificate_path),
        Some(&empty_path),
        "contains no private key",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&certificate_path),
        Some(&invalid_key_path),
        "invalid TLS private key PEM",
    );
    assert_tls_startup_fails(
        dir.path(),
        Some(&certificate_path),
        Some(&unrelated_key_path),
        "cannot build TLS server configuration",
    );
}

#[test]
fn second_server_cannot_recover_a_live_servers_tasks() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let fixture = HttpFixture::new(b"slow download");
    let mut first = ServerProcess::start(dir.path());
    first.call(
        "task.create",
        Some(json!({
            "id": "running",
            "source": fixture.source,
            "destination": dir.output_path("running").to_string_lossy(),
        })),
    );
    first.call("task.queue", Some(json!({"id": "running"})));
    fixture.wait_until_connected();
    assert_eq!(first.task_state("running"), "Downloading");

    let output = server_output_with_timeout(dir.path(), Some(0));
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot acquire data directory lock"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(first.task_state("running"), "Downloading");
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    assert_eq!(
        repository
            .get(&TaskId::from("running"))
            .unwrap()
            .unwrap()
            .state,
        TaskState::Downloading
    );
    drop(repository);

    first.stop();
    fixture.finish();
    let mut restarted = ServerProcess::start(dir.path());
    // Listening readiness precedes asynchronous recovery dispatch/retries. The
    // fixture is closed, so wait for the terminal failure instead of racing a
    // legitimate Queued/Downloading state on the first RPC after startup.
    restarted.wait_for_state("running", "Failed");
    assert_eq!(restarted.task_state("running"), "Failed");
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let recovered = repository.get(&TaskId::from("running")).unwrap().unwrap();
    assert_eq!(recovered.state, TaskState::Failed);
    assert!(
        recovered.last_error.is_some(),
        "failed recovery must persist its transfer error"
    );
    drop(repository);
    restarted.stop();
}

#[test]
fn startup_fails_when_data_dir_is_a_file() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let invalid_dir = dir.path().join("not-a-directory");
    fs::write(&invalid_dir, "occupied").unwrap();
    let output = server_output_with_timeout(&invalid_dir, None);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot create data directory"));
}

#[test]
fn startup_fails_when_database_cannot_be_opened() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    fs::write(dir.path().join("nexum.sqlite"), "not a SQLite database").unwrap();
    let output = server_output_with_timeout(dir.path(), None);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("nexum.sqlite"));
}

fn assert_unauthorized(response: &Value) {
    assert_eq!(response["error"]["code"], -32001);
    assert_eq!(response["error"]["message"], "authentication required");
}

fn assert_rate_limited(response: &Value) {
    assert_eq!(response["error"]["code"], -32002, "{response}");
    assert!(response.get("result").is_none(), "{response}");
}

#[test]
fn require_auth_rejects_missing_and_invalid_credentials() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_auth(dir.path(), "ApiKey", "test-secret");

    assert_unauthorized(&server.request("server.version", None));
    assert_unauthorized(&server.request_with_credential(
        "server.version",
        None,
        Some(Credential::ApiKey {
            key: "wrong-secret".to_owned(),
        }),
    ));
    assert_unauthorized(&server.request_with_credential(
        "server.version",
        None,
        Some(Credential::Bearer {
            token: "test-secret".to_owned(),
        }),
    ));

    let credential = Credential::ApiKey {
        key: "test-secret".to_owned(),
    };
    assert_eq!(
        server.call_with_credential("server.version", None, credential.clone()),
        "1"
    );
    assert_eq!(
        server.call_with_credential("server.auth", None, credential),
        json!(["ApiKey"])
    );
    server.stop();
}

fn inspection_info() -> Vec<u8> {
    [
        b"d6:lengthi3e4:name5:a.txt12:piece lengthi4e6:pieces20:".as_slice(),
        &[0; 20],
        b"e",
    ]
    .concat()
}

fn inspection_fixture() -> Vec<u8> {
    let tracker = b"https://tracker.invalid/sentinel-passkey";
    [
        format!("d8:announce{}:", tracker.len()).into_bytes(),
        tracker.to_vec(),
        b"4:info".to_vec(),
        inspection_info(),
        b"e".to_vec(),
    ]
    .concat()
}

fn metainfo_params(bytes: &[u8]) -> Value {
    json!({"metainfo_base64": STANDARD.encode(bytes)})
}

fn await_inspection(mut query: impl FnMut() -> Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = query();
        if !matches!(status["phase"].as_str(), Some("parsing" | "metadata")) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "inspection did not become terminal"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn torrent_inspection_round_trips_without_tasks_output_or_restart_reuse() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let caps = server.call("server.capabilities", None);
    assert_eq!(caps["ftp"]["durable_credentials"], false);
    assert_eq!(caps["ftp"]["metadata_create"], true);
    assert_eq!(caps["torrent_inspect"]["version"], 1);
    assert_eq!(
        caps["torrent_inspect"]["sources"],
        json!(["metainfo_base64", "magnet_peer"])
    );
    let (status, _, caps) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc":"2.0","id":1,"method":"server.capabilities"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(caps["result"]["ftp"]["durable_credentials"], false);
    assert_eq!(caps["result"]["ftp"]["metadata_create"], true);
    assert_eq!(caps["result"]["torrent_inspect"]["version"], 1);
    let (status,_,begin) = server.http_request("POST","/jsonrpc",Some(json!({
        "jsonrpc":"2.0","id":1,"method":"torrent.inspect.begin","params":metainfo_params(&inspection_fixture())
    })));
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(begin.get("error").is_none());
    let id = begin["result"]["inspection_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    let result = await_inspection(|| {
        server.call("torrent.inspect.status", Some(json!({"inspection_id":id})))
    });
    assert_eq!(result["phase"], "ready");
    assert_eq!(result["result"]["files"][0]["path"], json!(["a.txt"]));
    assert_eq!(result["result"]["files"][0]["length"], 3);
    assert_eq!(result["result"]["total_bytes"], 3);
    assert_eq!(result["result"]["info_hash"].as_str().unwrap().len(), 40);
    assert!(!result.to_string().contains("sentinel-passkey"));
    assert_eq!(server.call("task.list", None), json!([]));
    assert_eq!(fs::read_dir(dir.root.join("downloads")).unwrap().count(), 0);
    let db = rusqlite::Connection::open_with_flags(
        dir.path().join("nexum.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    server.stop();
    let mut restarted = ServerProcess::start(dir.path());
    assert_eq!(
        restarted.request("torrent.inspect.status", Some(json!({"inspection_id":id})))["error"]["code"],
        -32031
    );
    assert_eq!(restarted.call("task.list", None), json!([]));
    restarted.stop();
}

#[test]
fn torrent_inspection_rejects_unsupported_sources_and_redacts_parse_failures() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    for params in [
        json!({"path":dir.path()}),
        json!({"magnet":"magnet:?xt=urn:btih:sentinel-passkey"}),
        json!({"metainfo_base64":"??"}),
        json!({"metainfo_base64":"","extra":true}),
    ] {
        let response = server.request("torrent.inspect.begin", Some(params));
        assert_eq!(response["error"]["code"], -32602);
        assert!(!response.to_string().contains("sentinel-passkey"));
    }
    let begin = server.call(
        "torrent.inspect.begin",
        Some(metainfo_params(b"sentinel-passkey")),
    );
    let id = begin["inspection_id"].as_str().unwrap();
    let failed = await_inspection(|| {
        server.call("torrent.inspect.status", Some(json!({"inspection_id":id})))
    });
    assert_eq!(failed["phase"], "failed");
    assert_eq!(failed["error"]["code"], "invalid_bencode");
    assert!(!failed.to_string().contains("sentinel-passkey"));
    assert_eq!(
        server.call("torrent.inspect.cancel", Some(json!({"inspection_id":id})))["cancelled"],
        true
    );
    assert_eq!(
        server.call("torrent.inspect.cancel", Some(json!({"inspection_id":id})))["cancelled"],
        true
    );
    assert_eq!(
        server.call("torrent.inspect.status", Some(json!({"inspection_id":id})))["phase"],
        "cancelled"
    );
    server.stop();
}

#[test]
fn torrent_inspection_requires_authentication_and_ignores_unverified_scope_fields() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_auth(dir.path(), "Bearer", "inspection-token");
    assert_unauthorized(&server.request(
        "torrent.inspect.begin",
        Some(metainfo_params(&inspection_fixture())),
    ));
    let credential = Credential::Bearer {
        token: "inspection-token".into(),
    };
    let begin = server.call_with_credential(
        "torrent.inspect.begin",
        Some(metainfo_params(&inspection_fixture())),
        credential.clone(),
    );
    let id = begin["inspection_id"].as_str().unwrap();
    assert_unauthorized(&server.request_with_credential(
        "torrent.inspect.status",
        Some(json!({"inspection_id":id})),
        Some(Credential::Bearer {
            token: "wrong-token".into(),
        }),
    ));
    assert_eq!(
        await_inspection(|| server.call_with_credential(
            "torrent.inspect.status",
            Some(json!({"inspection_id":id})),
            credential.clone()
        ))["phase"],
        "ready"
    );
    server.stop();
    let mut anonymous = ServerProcess::start(dir.path());
    let begin = anonymous.request_with_credential(
        "torrent.inspect.begin",
        Some(metainfo_params(&inspection_fixture())),
        Some(Credential::Bearer {
            token: "unverified".into(),
        }),
    );
    let id = begin["result"]["inspection_id"].as_str().unwrap();
    assert_eq!(
        await_inspection(
            || anonymous.call("torrent.inspect.status", Some(json!({"inspection_id":id})))
        )["phase"],
        "ready"
    );
    let cancelled = anonymous.request_with_credential(
        "torrent.inspect.cancel",
        Some(json!({"inspection_id":id})),
        Some(Credential::ApiKey {
            key: "another-unverified-field".into(),
        }),
    );
    assert_eq!(cancelled["result"]["cancelled"], true);
    anonymous.stop();
}

#[test]
fn torrent_inspection_runs_through_https_and_verified_tls_rpc() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate) = ServerProcess::start_with_tls(dir.path(), &dir.root);
    let capabilities = json!({"jsonrpc":"2.0","id":1,"method":"server.capabilities"});
    let (status, _, https_caps) = tls_http_request(
        server.port,
        &certificate,
        "POST",
        "/jsonrpc",
        Some(capabilities.clone()),
        None,
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    for response in [
        tls_rpc_request(server.port, &certificate, capabilities),
        https_caps,
    ] {
        assert_eq!(
            response["result"]["ftp"]["durable_credentials"],
            cfg!(target_os = "macos")
        );
        assert_eq!(response["result"]["ftp"]["metadata_create"], true);
        assert_eq!(response["result"]["torrent_inspect"]["version"], 1);
    }
    let (status, _, begin) = tls_http_request(
        server.port,
        &certificate,
        "POST",
        "/jsonrpc",
        Some(json!({
            "jsonrpc":"2.0","id":1,"method":"torrent.inspect.begin","params":metainfo_params(&inspection_fixture())
        })),
        None,
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    let id = begin["result"]["inspection_id"].as_str().unwrap();
    let result = await_inspection(|| {
        let reply = tls_rpc_request(
            server.port,
            &certificate,
            json!({"jsonrpc":"2.0","id":2,"method":"torrent.inspect.status","params":{"inspection_id":id}}),
        );
        assert!(reply.get("error").is_none());
        reply["result"].clone()
    });
    assert_eq!(result["phase"], "ready");
    assert!(!result.to_string().contains("sentinel-passkey"));
    let cancelled = tls_rpc_request(
        server.port,
        &certificate,
        json!({"jsonrpc":"2.0","id":3,"method":"torrent.inspect.cancel","params":{"inspection_id":id}}),
    );
    assert_eq!(cancelled["result"]["cancelled"], true);
    server.stop();
}

#[test]
fn torrent_inspection_accepts_the_exact_raw_budget_and_rejects_decoded_overflow() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let limit = 512 * 1024;
    let suffix = [b"4:info".as_slice(), &inspection_info(), b"e"].concat();
    let prefix = b"d7:comment";
    let length = limit - prefix.len() - 7 - suffix.len();
    assert_eq!(length.to_string().len(), 6);
    let raw = [
        prefix.to_vec(),
        format!("{length}:").into_bytes(),
        vec![b'x'; length],
        suffix,
    ]
    .concat();
    assert_eq!(raw.len(), limit);
    let begin = server.call("torrent.inspect.begin", Some(metainfo_params(&raw)));
    let id = begin["inspection_id"].as_str().unwrap();
    assert_eq!(
        await_inspection(
            || server.call("torrent.inspect.status", Some(json!({"inspection_id":id})))
        )["phase"],
        "ready"
    );
    let mut over = raw;
    over.push(b'x');
    assert_eq!(
        server.request("torrent.inspect.begin", Some(metainfo_params(&over)))["error"]["code"],
        -32602
    );
    server.stop();
}

const RPC_REQUEST_LIMIT: usize = 1024 * 1024;

fn padded_rpc_request(method: &str, length: usize) -> Vec<u8> {
    let mut request = json!({
        "jsonrpc": "2.0", "id": "frame-secret-id", "method": method,
        "params": {"padding": ""}
    });
    let overhead = serde_json::to_vec(&request).unwrap().len();
    request["params"]["padding"] = Value::String("x".repeat(length - overhead));
    let encoded = serde_json::to_vec(&request).unwrap();
    assert_eq!(encoded.len(), length);
    encoded
}

fn assert_frame_limit_response<R: Read>(reader: &mut BufReader<R>) {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.len() < 256, "oversize errors must have bounded size");
    assert!(!line.contains("frame-secret-id"));
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response.get("id"), Some(&Value::Null));
    assert_eq!(response["error"]["code"], -32600);
    assert_eq!(
        response["error"]["message"],
        "request exceeds the 1 MiB limit"
    );
    let mut byte = [0];
    match reader.read(&mut byte) {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        result => panic!("oversize connection must close without another frame: {result:?}"),
    }
}

#[test]
fn rpc_ingress_accepts_exact_limit_and_following_frames() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    for ending in [b"\n".as_slice(), b"\r\n".as_slice()] {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(&padded_rpc_request("server.version", RPC_REQUEST_LIMIT))
            .unwrap();
        stream.write_all(ending).unwrap();
        writeln!(
            stream,
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"server.version\"}}"
        )
        .unwrap();
        let mut reader = BufReader::new(stream);
        for id in [json!("frame-secret-id"), json!(2)] {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], id);
            assert_eq!(response["result"], "1");
        }
    }
    server.stop();
}

#[test]
fn rpc_ingress_rejects_unterminated_oversize_before_authentication() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_auth(dir.path(), "Bearer", "unused-auth-secret");
    for method in [
        "server.version",
        "events.subscribe",
        "torrent.inspect.begin",
    ] {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(&padded_rpc_request(method, RPC_REQUEST_LIMIT + 1))
            .unwrap();
        // Keep the write side open without a newline: rejection must not wait
        // for EOF, parsing, authentication, or the remainder of the stream.
        assert_frame_limit_response(&mut BufReader::new(stream));
    }
    assert_eq!(
        server.call_with_credential(
            "server.version",
            None,
            Credential::Bearer {
                token: "unused-auth-secret".to_owned()
            }
        ),
        "1"
    );
    server.stop();
}

#[test]
fn rpc_ingress_rejects_unterminated_oversize_http_headers() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(b"POST /jsonrpc HTTP/1.1\r\nX-Secret: ")
        .unwrap();
    stream.write_all(&vec![b'x'; 16 * 1024]).unwrap();
    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader.read_line(&mut status).unwrap();
    assert_eq!(status, "HTTP/1.1 400 Bad Request\r\n");
    let mut response = String::new();
    reader.read_to_string(&mut response).unwrap();
    assert!(response.len() < 512);
    assert!(!response.contains("X-Secret"));
    assert!(response.contains("HTTP headers are too large"));
    assert_eq!(server.call("server.version", None), "1");
    server.stop();
}

#[test]
fn rpc_ingress_rejects_malformed_header_names_and_values_without_reflection() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"server.version"}"#;
    // U+2028 encodes as e2 80 a8; byte literals cannot hold the escape.
    let cases: [(Vec<u8>, &str, &str); 6] = [
        (
            b"X Bad: NAME_SPACE_SECRET\r\n".to_vec(),
            "invalid HTTP header name",
            "NAME_SPACE_SECRET",
        ),
        (
            b"X\x01Bad: NAME_CTRL_SECRET\r\n".to_vec(),
            "invalid HTTP header name",
            "NAME_CTRL_SECRET",
        ),
        (
            b": EMPTY_NAME_SECRET\r\n".to_vec(),
            "invalid HTTP header name",
            "EMPTY_NAME_SECRET",
        ),
        (
            b"X-Bad: va\x02LUE_SENTINEL\r\n".to_vec(),
            "invalid HTTP header value",
            "VALUE_SENTINEL",
        ),
        (
            b"X-Sep: line\xe2\x80\xa8SEP_SENTINEL\r\n".to_vec(),
            "invalid HTTP header value",
            "SEP_SENTINEL",
        ),
        // The actual CRLF-injection vector: a bare CR embedded mid-value.
        (
            b"X-Cr: a\rINJECT_SECRETb\r\n".to_vec(),
            "invalid HTTP header value",
            "INJECT_SECRET",
        ),
    ];
    for (header, expected, marker) in cases {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        request.extend_from_slice(
            b"POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n",
        );
        request.extend_from_slice(&header);
        request.extend_from_slice(b"Content-Type: application/json\r\n");
        write!(request, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        request.extend_from_slice(body);
        stream.write_all(&request).unwrap();
        let mut encoded = String::new();
        stream.read_to_string(&mut encoded).unwrap();
        let (headers, response_body) = encoded.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            headers.lines().next(),
            Some("HTTP/1.1 400 Bad Request"),
            "{headers}"
        );
        assert!(headers.len() + response_body.len() < 512);
        assert!(response_body.contains(expected), "{response_body}");
        assert!(!encoded.contains(marker), "rejection reflected input");
    }
    // Non-ASCII, empty, and tab-containing values stay valid and dispatch.
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let request = format!(
        "POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nX-Note: \u{4e2d}\u{6587}\r\nX-Empty:\r\nX-Tab: a\tb\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut encoded = String::new();
    stream.read_to_string(&mut encoded).unwrap();
    let (headers, response_body) = encoded.split_once("\r\n\r\n").unwrap();
    assert_eq!(headers.lines().next(), Some("HTTP/1.1 200 OK"), "{headers}");
    assert_eq!(
        serde_json::from_str::<Value>(response_body).unwrap()["result"],
        json!("1")
    );
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn server_pre_dispatch_gate_rejects_unsafe_task_create_before_storage_work() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let response = server.request(
        "task.create",
        Some(json!({"id":"gate","source":"http://example.invalid/file","destination":"out\u{7}GATE_SECRET"})),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert!(!response.to_string().contains("GATE_SECRET"));
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn rpc_ingress_preserves_eof_frames_and_counts_utf8_bytes() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(&padded_rpc_request("server.version", RPC_REQUEST_LIMIT))
        .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["result"], "1");

    let mut bytes = padded_rpc_request("server.version", RPC_REQUEST_LIMIT);
    let padding = bytes.iter().position(|byte| *byte == b'x').unwrap();
    bytes.splice(padding..=padding, "é".bytes());
    assert_eq!(bytes.len(), RPC_REQUEST_LIMIT + 1);
    assert_eq!(
        std::str::from_utf8(&bytes).unwrap().chars().count(),
        RPC_REQUEST_LIMIT
    );
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(&bytes).unwrap();
    assert_frame_limit_response(&mut BufReader::new(stream));
    server.stop();
}

#[test]
fn rpc_ingress_rejects_oversize_after_a_valid_frame_without_creating_tasks() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        stream,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server.version\"}}"
    )
    .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["result"], "1");
    let mut request = json!({
        "jsonrpc": "2.0", "id": "frame-secret-id", "method": "task.create",
        "params": {"id": "must-stay-absent", "source": "https://example.invalid/a",
            "destination": dir.output_path("absent.bin"), "padding": ""}
    });
    let overhead = serde_json::to_vec(&request).unwrap().len();
    request["params"]["padding"] = json!("x".repeat(RPC_REQUEST_LIMIT + 1 - overhead));
    reader
        .get_mut()
        .write_all(&serde_json::to_vec(&request).unwrap())
        .unwrap();
    assert_frame_limit_response(&mut reader);
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn rpc_ingress_uses_the_same_limit_over_tls() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate_der) = ServerProcess::start_with_tls(dir.path(), &dir.root);
    let mut stream = tls_client_stream(server.port, &certificate_der);
    stream
        .write_all(&padded_rpc_request("server.version", RPC_REQUEST_LIMIT))
        .unwrap();
    stream.write_all(b"\r\n").unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["result"], "1");
    reader
        .get_mut()
        .write_all(&padded_rpc_request("server.version", RPC_REQUEST_LIMIT + 1))
        .unwrap();
    reader.get_mut().flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response.get("id"), Some(&Value::Null));
    assert_eq!(response["error"]["code"], -32600);
    assert!(line.len() < 256 && !line.contains("frame-secret-id"));
    // TLS currently closes the underlying socket without close_notify.
    let mut byte = [0];
    match reader.read(&mut byte) {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ) => {}
        result => panic!("oversize TLS connection must close: {result:?}"),
    }
    assert_eq!(
        tls_rpc_request(
            server.port,
            &certificate_der,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "server.version"
            })
        )["result"],
        "1"
    );
    server.stop();
}

#[test]
fn rpc_ingress_preserves_http_header_and_body_boundaries() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let body = padded_rpc_request("server.version", RPC_REQUEST_LIMIT);
    let prefix = format!(
        "POST /jsonrpc HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Padding: ",
        body.len()
    );
    let suffix = "\r\n\r\n";
    let headers = format!(
        "{prefix}{}{suffix}",
        "x".repeat(16 * 1024 - prefix.len() - suffix.len())
    );
    assert_eq!(headers.len(), 16 * 1024);
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(headers.as_bytes()).unwrap();
    stream.write_all(&body).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
    assert_eq!(serde_json::from_str::<Value>(body).unwrap()["result"], "1");

    // A rejected Content-Length must not wait to receive the oversized body.
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "POST /jsonrpc HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        RPC_REQUEST_LIMIT + 1
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 400 Bad Request\r\n"));
    assert!(response.contains("HTTP request body is too large"));
    server.stop();
}

#[test]
fn http_jsonrpc_bridge_supports_cors_and_task_queueing() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());

    let (status, headers, options_body) = server.http_request("OPTIONS", "/jsonrpc", None);
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert!(!headers.contains("Access-Control-Allow-Origin"));
    assert_eq!(options_body, Value::Null);

    let (status, headers, _) = server.http_request_with_origin(
        "OPTIONS",
        "/jsonrpc",
        None,
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert!(headers.contains("Vary: Origin"));
    assert!(headers.contains("Access-Control-Allow-Methods: POST, OPTIONS"));
    assert!(headers.contains("Access-Control-Allow-Headers: Content-Type"));

    let (status, headers, _) = server.http_request_with_origin(
        "OPTIONS",
        "/jsonrpc",
        None,
        Some("moz-extension://test-uuid"),
    );
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert!(headers.contains("Access-Control-Allow-Origin: moz-extension://test-uuid"));

    let fixture = HttpFixture::new(b"browser HTTP response");
    let task = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "task.create",
        "params": {
            "id": "browser-http",
            "source": fixture.source,
            "destination": dir.output_path("browser-http").to_string_lossy(),
        }
    });
    let (status, headers, response) = server.http_request("POST", "/jsonrpc", Some(task));
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(!headers.contains("Access-Control-Allow-Origin"));
    assert_eq!(response["result"]["id"], "browser-http");

    let (status, headers, response) = server.http_request_with_origin(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 3, "method": "server.version"})),
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert_eq!(response["result"], "1");

    let (status, _, response) = server.http_request_with_origin_and_content_type(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 4, "method": "server.version"})),
        None,
        "text/plain",
    );
    assert_eq!(status, "HTTP/1.1 415 Unsupported Media Type");
    assert_eq!(
        response["error"],
        "Content-Type application/json is required"
    );

    let queue = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "task.queue",
        "params": {"id": "browser-http"}
    });
    let (_, _, response) = server.http_request("POST", "/jsonrpc", Some(queue));
    assert_eq!(response["result"], true);
    fixture.wait_until_connected();
    assert_eq!(server.task_state("browser-http"), "Downloading");
    fixture.finish();
    server.wait_for_state("browser-http", "Completed");
    assert_eq!(
        fs::read(dir.output_path("browser-http")).unwrap(),
        b"browser HTTP response"
    );

    let (status, _, response) = server.http_request("POST", "/unknown", Some(json!({})));
    assert_eq!(status, "HTTP/1.1 404 Not Found");
    assert_eq!(response["error"], "unknown HTTP endpoint");
    server.stop();
}

#[test]
fn http_jsonrpc_bridge_rejects_web_page_origins_before_dispatch() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let task = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "task.create",
        "params": {
            "id": "web-origin-task",
            "source": "https://example.invalid/web-origin-task",
            "destination": dir.output_path("web-origin-task").to_string_lossy(),
        }
    });
    let (status, headers, _) = server.http_request_with_origin(
        "POST",
        "/jsonrpc",
        Some(task),
        Some("https://evil.example"),
    );
    assert_eq!(status, "HTTP/1.1 403 Forbidden");
    assert!(!headers.contains("Access-Control-Allow-Origin"));
    assert_eq!(server.call("task.list", None), json!([]));

    let (status, headers, _) =
        server.http_request_with_origin("OPTIONS", "/jsonrpc", None, Some("https://evil.example"));
    assert_eq!(status, "HTTP/1.1 403 Forbidden");
    assert!(!headers.contains("Access-Control-Allow-Origin"));
    server.stop();
}

#[test]
fn http_jsonrpc_bridge_uses_the_same_authentication_gate() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_auth(dir.path(), "ApiKey", "http-secret");
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server.version"
    });
    let (_, _, response) = server.http_request("POST", "/jsonrpc", Some(request.clone()));
    assert_unauthorized(&response);

    let mut authenticated = request;
    authenticated["credential"] = json!({"ApiKey": {"key": "http-secret"}});
    let (_, _, response) = server.http_request("POST", "/jsonrpc", Some(authenticated));
    assert_eq!(response["result"], "1");
    server.stop();
}

#[test]
fn require_auth_applies_to_event_subscriptions() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_auth(dir.path(), "Bearer", "event-secret");

    let (rejected_events, rejected) = server.subscribe_events_with_credential(None);
    assert_unauthorized(&rejected);
    drop(rejected_events);

    let credential = Credential::Bearer {
        token: "event-secret".to_owned(),
    };
    let (mut events, subscribed) =
        server.subscribe_events_with_credential(Some(credential.clone()));
    assert_eq!(subscribed["result"]["subscribed"], true);

    let fixture = HttpFixture::new(b"authenticated event response");
    server.call_with_credential(
        "task.create",
        Some(json!({
            "id": "authenticated-event",
            "source": fixture.source,
            "destination": dir.output_path("authenticated-event").to_string_lossy(),
        })),
        credential.clone(),
    );
    server.call_with_credential(
        "task.queue",
        Some(json!({"id": "authenticated-event"})),
        credential,
    );

    let mut observed = Vec::new();
    for _ in 0..12 {
        let mut line = String::new();
        events.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["method"] == "events.event" {
            observed.push(message["params"]["event"].as_str().unwrap().to_owned());
        }
        if observed.iter().any(|event| event == "task.created") {
            break;
        }
    }
    assert!(
        observed.iter().any(|event| event == "task.created"),
        "authenticated event subscription did not receive task.created: {observed:?}"
    );
    fixture.wait_until_connected();
    fixture.finish();
    drop(events);
    server.stop();
}

#[test]
fn rate_limit_is_disabled_by_default_for_tcp_http_and_subscriptions() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());

    for _ in 0..8 {
        assert_eq!(server.call("server.version", None), "1");
        let (status, _, response) = server.http_request(
            "POST",
            "/jsonrpc",
            Some(json!({"jsonrpc": "2.0", "id": 1, "method": "server.version"})),
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(response["result"], "1");
    }
    let first = server.subscribe_events();
    let second = server.subscribe_events();
    drop((first, second));
    server.stop();
}

#[test]
fn rate_limit_budget_is_shared_across_tcp_connections_and_http() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_rate_limit(dir.path(), None, 2);

    let (status, _, body) = server.http_request("OPTIONS", "/jsonrpc", None);
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert_eq!(body, Value::Null);

    assert_eq!(server.call("server.version", None), "1");
    let (status, _, response) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 2, "method": "server.version"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(response["result"], "1");

    // request() opens a new TCP connection for each call. Both transports now
    // see the exhausted process-level budget.
    assert_rate_limited(&server.request("server.version", None));
    let (status, _, response) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 3, "method": "server.version"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_rate_limited(&response);
    server.stop();
}

#[test]
fn tcp_notifications_stay_silent_when_accepted_or_rate_limited() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_rate_limit(dir.path(), None, 1);
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let notification = json!({"jsonrpc": "2.0", "method": "server.version"});
    writeln!(stream, "{notification}").unwrap();
    writeln!(stream, "{notification}").unwrap();
    writeln!(
        stream,
        "{}",
        json!({"jsonrpc": "2.0", "id": 77, "method": "server.version"})
    )
    .unwrap();

    // The first notification consumes the only token. Neither it nor the
    // rejected notification can write a response ahead of the numbered call.
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], 77);
    assert_rate_limited(&response);

    let (status, _, response) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 78, "method": "server.version"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_rate_limited(&response);
    server.stop();
}

#[test]
fn http_notifications_return_no_content_when_accepted_or_rate_limited() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_rate_limit(dir.path(), None, 1);
    let notification = json!({"jsonrpc": "2.0", "method": "server.version"});

    let (status, _, response) = server.http_request("POST", "/jsonrpc", Some(notification.clone()));
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert_eq!(response, Value::Null);

    // HTTP notification spent the shared token, so both transports reject
    // subsequent calls while another over-limit notification remains silent.
    assert_rate_limited(&server.request("server.version", None));
    let (status, _, response) = server.http_request("POST", "/jsonrpc", Some(notification));
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert_eq!(response, Value::Null);
    let (status, _, response) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 79, "method": "server.version"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_rate_limited(&response);
    server.stop();
}

#[test]
fn failed_authentication_does_not_spend_rate_limit_budget() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server =
        ServerProcess::start_with_rate_limit(dir.path(), Some(("ApiKey", "rate-secret")), 1);

    let mut malformed_stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    malformed_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(malformed_stream, "{{invalid json").unwrap();
    let mut malformed_response = String::new();
    BufReader::new(malformed_stream)
        .read_line(&mut malformed_response)
        .unwrap();
    let malformed_response: Value = serde_json::from_str(&malformed_response).unwrap();
    assert_eq!(malformed_response["error"]["code"], -32700);

    assert_unauthorized(&server.request("server.version", None));
    assert_unauthorized(&server.request_with_credential(
        "server.version",
        None,
        Some(Credential::ApiKey {
            key: "wrong-secret".to_owned(),
        }),
    ));
    let (status, _, response) = server.http_request(
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "server.version"})),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_unauthorized(&response);

    let credential = Credential::ApiKey {
        key: "rate-secret".to_owned(),
    };
    assert_eq!(
        server.call_with_credential("server.version", None, credential.clone()),
        "1"
    );
    assert_rate_limited(&server.request_with_credential("server.version", None, Some(credential)));
    server.stop();
}

#[test]
fn event_heartbeat_does_not_spend_budget_and_excess_subscription_is_rejected() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_rate_limit(dir.path(), None, 2);
    let mut events = server.subscribe_events();
    events
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(25)))
        .unwrap();

    let mut line = String::new();
    events.read_line(&mut line).unwrap();
    let heartbeat: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(heartbeat["method"], "events.event");
    assert_eq!(heartbeat["params"]["event"], "events.heartbeat");

    assert_eq!(server.call("server.version", None), "1");
    let (rejected_events, rejected) = server.subscribe_events_with_credential(None);
    assert_rate_limited(&rejected);
    drop(rejected_events);
    drop(events);
    server.stop();
}

#[test]
fn rate_limit_arguments_must_be_paired_and_positive() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    for args in [
        &["--rate-limit-rps", "1"][..],
        &["--rate-limit-burst", "1"],
        &["--rate-limit-rps", "0", "--rate-limit-burst", "1"],
        &["--rate-limit-rps", "-1", "--rate-limit-burst", "1"],
        &["--rate-limit-rps", "NaN", "--rate-limit-burst", "1"],
        &["--rate-limit-rps", "inf", "--rate-limit-burst", "1"],
        &["--rate-limit-rps", "1", "--rate-limit-burst", "0"],
    ] {
        let output = server_output_with_args(dir.path(), None, args);
        assert!(!output.status.success(), "server accepted {args:?}");
    }
}

#[test]
fn startup_fails_when_authentication_is_required_without_credentials() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let output = server_output_with_args(dir.path(), None, &["--require-auth", "true"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("require_auth=true requires auth_scheme and a non-empty auth_token"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn event_subscription_broadcasts_task_changes() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let mut events = server.subscribe_events();

    server.call(
        "task.create",
        Some(json!({
            "id": "streamed",
            "source": "https://example.com/file",
            "destination": dir.output_path("streamed").to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": "streamed"})));

    let mut observed = Vec::new();
    for _ in 0..12 {
        let mut line = String::new();
        events.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["method"] == "events.event" {
            observed.push(message["params"]["event"].as_str().unwrap().to_owned());
        }
        if observed.iter().any(|event| event == "task.created")
            && observed.iter().any(|event| event == "scheduler.enqueued")
        {
            break;
        }
    }

    assert!(observed.iter().any(|event| event == "task.created"));
    assert!(observed.iter().any(|event| event == "task.state_changed"));
    assert!(observed.iter().any(|event| event == "scheduler.enqueued"));
    server.stop();
}

#[test]
fn max_connections_rejects_excess_connections_and_releases_after_close() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_max_connections(dir.path(), 1);

    let mut first = None;
    for _ in 0..20 {
        let Ok(mut candidate) = TcpStream::connect(("127.0.0.1", server.port)) else {
            thread::sleep(Duration::from_millis(25));
            continue;
        };
        candidate
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let _ = writeln!(
            candidate,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "server.version"})
        );
        let mut first_line = String::new();
        if BufReader::new(candidate.try_clone().unwrap())
            .read_line(&mut first_line)
            .is_ok()
            && first_line.contains("\"result\":\"1\"")
        {
            first = Some(candidate);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let first = first.expect("first connection was not admitted");

    let mut second = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    second
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let _ = writeln!(
        second,
        "{}",
        json!({"jsonrpc": "2.0", "id": 2, "method": "server.version"})
    );
    let mut rejected = [0_u8; 1];
    let second_result = second.read(&mut rejected);
    match second_result {
        Ok(0) => {}
        Ok(bytes) => panic!("rejected connection returned {bytes} bytes"),
        Err(error) => assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::UnexpectedEof
            ),
            "unexpected rejection error: {error}"
        ),
    }

    drop(first);
    let mut released = false;
    for _ in 0..20 {
        let mut third = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        third
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let _ = writeln!(
            third,
            "{}",
            json!({"jsonrpc": "2.0", "id": 3, "method": "server.version"})
        );
        let mut line = String::new();
        if BufReader::new(third).read_line(&mut line).is_ok() && line.contains("\"result\":\"1\"") {
            released = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        released,
        "connection slot was not released after the first client closed"
    );
    server.stop();
}

#[test]
fn tls_handshake_rejects_untrusted_and_wrong_hostname_certificates() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate_der) = ServerProcess::start_with_tls(dir.path(), &dir.root);
    let unrelated = generate_simple_self_signed(vec!["unrelated.example".to_owned()]).unwrap();

    let untrusted = try_tls_client_stream(server.port, unrelated.cert.der().as_ref(), "localhost")
        .expect_err("an unrelated root must not trust the Server certificate");
    assert!(
        matches!(
            untrusted
                .get_ref()
                .and_then(|error| error.downcast_ref::<rustls::Error>()),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer | rustls::CertificateError::BadSignature
            ))
        ),
        "unexpected trust error: {untrusted}"
    );

    let wrong_hostname = try_tls_client_stream(server.port, &certificate_der, "wrong.example")
        .expect_err("a trusted certificate must not match an unrelated hostname");
    assert!(
        matches!(
            wrong_hostname
                .get_ref()
                .and_then(|error| error.downcast_ref::<rustls::Error>()),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName
                    | rustls::CertificateError::NotValidForNameContext { .. }
            ))
        ),
        "unexpected hostname error: {wrong_hostname}"
    );

    // A failed handshake must not switch the listener to plaintext or stop it.
    let response = tls_rpc_request(
        server.port,
        &certificate_der,
        json!({"jsonrpc": "2.0", "id": 1, "method": "server.version"}),
    );
    assert_eq!(response["result"], "1");
    server.stop();
}

#[test]
fn tls_transport_rejects_plaintext_and_serves_https_jsonrpc_with_cors() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate_der) = ServerProcess::start_with_tls(dir.path(), &dir.root);

    // A TLS listener must not accept an HTTP request as a plaintext fallback.
    let plaintext_response = plaintext_probe_tls_port(server.port);
    assert!(!plaintext_response.starts_with(b"HTTP/1.1"));
    assert!(!plaintext_response.starts_with(b"{\"jsonrpc\""));

    let (status, headers, body) = tls_http_request(
        server.port,
        &certificate_der,
        "OPTIONS",
        "/jsonrpc",
        None,
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 204 No Content");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert_eq!(body, Value::Null);

    let (status, headers, body) = tls_http_request(
        server.port,
        &certificate_der,
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "server.version"})),
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert_eq!(body["result"], "1");

    let (status, headers, body) = tls_http_request(
        server.port,
        &certificate_der,
        "POST",
        "/jsonrpc",
        Some(json!({"jsonrpc": "2.0", "id": 2, "method": "server.version"})),
        Some("https://evil.example"),
    );
    assert_eq!(status, "HTTP/1.1 403 Forbidden");
    assert!(!headers.contains("Access-Control-Allow-Origin"));
    assert_eq!(body["error"], "cross-origin request is not allowed");

    let response = tls_rpc_request(
        server.port,
        &certificate_der,
        json!({"jsonrpc": "2.0", "id": 3, "method": "server.version"}),
    );
    assert_eq!(response["result"], "1");
    server.stop();
}

#[test]
fn tls_transport_applies_authentication_to_tcp_and_https_requests() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate_der) = ServerProcess::start_with_tls_and_auth(
        dir.path(),
        &dir.root,
        Some(("ApiKey", "tls-secret")),
    );

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server.version"
    });
    let response = tls_rpc_request(server.port, &certificate_der, request.clone());
    assert_unauthorized(&response);

    let mut authenticated = request.clone();
    authenticated["credential"] = json!({"ApiKey": {"key": "tls-secret"}});
    let response = tls_rpc_request(server.port, &certificate_der, authenticated.clone());
    assert_eq!(response["result"], "1");

    let (status, headers, response) = tls_http_request(
        server.port,
        &certificate_der,
        "POST",
        "/jsonrpc",
        Some(request),
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert_unauthorized(&response);

    let (status, headers, response) = tls_http_request(
        server.port,
        &certificate_der,
        "POST",
        "/jsonrpc",
        Some(authenticated),
        Some("chrome-extension://test-id"),
    );
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(headers.contains("Access-Control-Allow-Origin: chrome-extension://test-id"));
    assert_eq!(response["result"], "1");
    server.stop();
}

#[test]
fn tls_authenticated_event_subscription_receives_task_events() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let (mut server, certificate_der) = ServerProcess::start_with_tls_and_auth(
        dir.path(),
        &dir.root,
        Some(("ApiKey", "tls-event-secret")),
    );

    let rejected = tls_rpc_request(
        server.port,
        &certificate_der,
        json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe"}),
    );
    assert_unauthorized(&rejected);

    let mut stream = tls_client_stream(server.port, &certificate_der);
    writeln!(
        stream,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "events.subscribe",
            "credential": {"ApiKey": {"key": "tls-event-secret"}}
        })
    )
    .unwrap();
    let mut events = BufReader::new(stream);
    let mut line = String::new();
    events.read_line(&mut line).unwrap();
    let subscribed: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(subscribed["result"]["subscribed"], true);

    let created = tls_rpc_request(
        server.port,
        &certificate_der,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "task.create",
            "params": {
                "id": "tls-event-task",
                "source": "https://example.invalid/tls-event-task",
                "destination": dir.output_path("tls-event-task").to_string_lossy(),
            },
            "credential": {"ApiKey": {"key": "tls-event-secret"}}
        }),
    );
    assert_eq!(created["result"]["id"], "tls-event-task");

    let mut observed_created = false;
    for _ in 0..12 {
        line.clear();
        match events.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.trim().is_empty() {
                    continue;
                }
                let message: Value = serde_json::from_str(&line).unwrap();
                if message["method"] == "events.event"
                    && message["params"]["event"] == "task.created"
                {
                    observed_created = true;
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                break;
            }
            Err(error) => panic!("could not read TLS event: {error}"),
        }
    }
    assert!(observed_created, "TLS event stream missed task.created");
    drop(events);
    server.stop();
}

#[test]
fn ftp_protection_empty_catalog_keeps_http_available() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let server = ServerProcess::start(dir.path());
    let fixture = HttpFixture::new(b"leased download");
    let destination = dir.output_path("new/nested/result");
    server.call(
        "task.create",
        Some(json!({"id":"ordinary", "source":fixture.source, "destination":destination})),
    );
    server.call("task.queue", Some(json!({"id":"ordinary"})));
    fixture.wait_until_connected();
    fixture.finish();
    server.wait_for_state("ordinary", "Completed");
    assert_eq!(fs::read(destination).unwrap(), b"leased download");
}

#[test]
fn ftp_protection_startup_receipts_never_create_parents_or_use_network() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let absent = dir.output_path("missing");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let nested = absent.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let mut receipts = Vec::new();
    for (id, state) in [("failed", TaskState::Failed), ("queued", TaskState::Queued)] {
        let fixture = CompletionFixture::published_at(
            &dir,
            id,
            b"already received",
            listener.try_clone().unwrap(),
            &nested.join(id),
        );
        fixture.seed_task(&dir, id, state);
        receipts.push((
            id,
            fs::read(completion_receipt_path(&fixture.context)).unwrap(),
        ));
    }
    fs::remove_dir_all(&absent).unwrap();
    listener.set_nonblocking(true).unwrap();
    rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap().execute_batch(
        "INSERT INTO ftp_publications VALUES('unknown','orphan','removed',1,'owner','auth',1,'prepared',x'00');"
    ).unwrap();
    let server = ServerProcess::start(dir.path());
    assert_eq!(server.call("task.list", None).as_array().unwrap().len(), 2);
    assert!(
        !absent.exists(),
        "receipt observation created download directories"
    );
    for (id, original_receipt) in receipts {
        server.wait_for_state(id, "Failed");
        let task = server.call("task.get", Some(json!({"id":id})));
        assert!(task["error"].as_str().unwrap().contains("parent"), "{task}");
        assert_eq!(
            fs::read(completion_receipt_path(&CompletionContext::new(
                id,
                dir.path()
            )))
            .unwrap(),
            original_receipt
        );
    }
    server.call("task.create",Some(json!({"id":"ordinary","source":format!("http://{}/unused",listener.local_addr().unwrap()),"destination":absent.join("other/file")})));
    let refused = server.request("task.queue", Some(json!({"id":"ordinary"})));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("namespace unavailable"),
        "{refused}"
    );
    assert_eq!(server.task_state("ordinary"), "Queued");
    assert!(!absent.exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(target_os = "macos")]
#[path = "support/ftp_protection.rs"]
mod ftp_publication_fixture;

#[cfg(target_os = "macos")]
#[test]
fn ftp_protection_blocks_http_cleanup_without_stealing_a_lease() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let parent = dir.output_path("ftp");
    fs::create_dir(&parent).unwrap();
    let database = dir.path().join("nexum.sqlite");
    ftp_publication_fixture::seed(&database, &parent.join("final"), "retained", true);

    let completed = CompletionFixture::published(&dir, "completed", b"completed HTTP bytes");
    completed.seed_task(&dir, "completed", TaskState::Completed);
    let receipt = completion_receipt_path(&completed.context);
    // Capture a second name for the actual v1 receipt at the recorded FTP leaf.
    fs::hard_link(parent.join("final"), parent.join("original")).unwrap();
    if parent.join("retained").exists() {
        fs::remove_file(parent.join("retained")).unwrap();
    }
    fs::hard_link(&receipt, parent.join("retained")).unwrap();
    let server = ServerProcess::start(dir.path());
    assert_eq!(server.task_state("completed"), "Completed");
    let receipt_bytes = fs::read(&receipt).unwrap();
    let destination = dir.output_path("idle");
    let partial = dir.output_path(".idle.nexum.part");
    let metadata = dir.output_path(".idle.nexum.part.json");
    server.call(
        "task.create",
        Some(json!({"id":"idle","source":"http://127.0.0.1:1/unused","destination":destination})),
    );
    for entry in [&partial, &metadata] {
        fs::hard_link(parent.join("original"), entry).unwrap();
        assert!(
            server.request("task.remove", Some(json!({"id":"idle"})))["error"]["message"]
                .as_str()
                .unwrap()
                .contains("FTP")
        );
        assert_eq!(server.task_state("idle"), "Created");
        assert_eq!(fs::read(entry).unwrap(), b"firstend");
        fs::remove_file(entry).unwrap();
    }
    let orphan = completion_receipt_path(&CompletionContext::new("orphan", dir.path()));
    fs::hard_link(&receipt, &orphan).unwrap();
    let input = json!({"id":"orphan","source":"http://127.0.0.1:1/unused","destination":dir.output_path("orphan")});
    assert!(
        server.request("task.create", Some(input.clone()))["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FTP")
    );
    assert_eq!(fs::read(&orphan).unwrap(), receipt_bytes);
    // Typed removal narrows the parent exclusion; named replacements and original IDs stay protected.
    server.call("task.remove", Some(json!({"id":"ftp"})));
    fs::remove_file(parent.join("retained")).unwrap();
    fs::write(parent.join("retained"), b"later replacement").unwrap();
    fs::remove_file(&orphan).unwrap();
    fs::hard_link(parent.join("retained"), &orphan).unwrap();
    assert!(
        server.request("task.create", Some(input))["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FTP")
    );
    assert_eq!(fs::read(&orphan).unwrap(), b"later replacement");
    assert_eq!(fs::read(&receipt).unwrap(), receipt_bytes);
    let live = HttpFixture::new(b"active HTTP writer");
    for id in ["owner", "idle-neighbor"] {
        server.call(
            "task.create",
            Some(json!({"id":id,"source":live.source,"destination":destination})),
        );
    }
    server.call("task.queue", Some(json!({"id":"owner"})));
    live.wait_until_connected();
    assert!(
        server.request("task.remove", Some(json!({"id":"idle-neighbor"})))["error"]["message"]
            .as_str()
            .unwrap()
            .contains("busy")
    );
    assert_eq!(server.task_state("idle-neighbor"), "Created");
    live.finish();
    server.wait_for_state("owner", "Completed");
    assert_eq!(fs::read(&destination).unwrap(), b"active HTTP writer");
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_protection_prepared_parent_wakes_queued_http_only_after_typed_removal() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let parent = dir.output_path("prepared");
    fs::create_dir(&parent).unwrap();
    ftp_publication_fixture::prepare(
        &dir.path().join("nexum.sqlite"),
        &parent.join("final"),
        "source",
    );
    fs::rename(parent.join("source"), parent.join("final")).unwrap();
    // With offline dispatch enabled, keep the journal prepared until typed
    // removal by rejecting its terminal commit. The original final stays bound.
    rusqlite::Connection::open(dir.path().join("nexum.sqlite")).unwrap()
        .execute_batch("CREATE TRIGGER refuse_terminal BEFORE UPDATE OF phase ON ftp_publications WHEN NEW.phase='completed' BEGIN SELECT RAISE(ABORT,'retained intent'); END").unwrap();
    let http = HttpFixture::new(b"released");
    let server = ServerProcess::start(dir.path());
    let destination = parent.join("new/nested/output");
    server.call(
        "task.create",
        Some(json!({"id":"waiting","source":http.source,"destination":destination})),
    );
    let rejected = server.request("task.queue", Some(json!({"id":"waiting"})));
    assert!(
        rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("prepared FTP"),
        "{rejected}"
    );
    let view = server.call("task.get", Some(json!({"id":"waiting"})));
    assert_eq!(view["state"], "Queued");
    assert!(view["error"].as_str().unwrap().contains("prepared FTP"));
    assert!(!parent.join("new").exists());
    assert!(matches!(
        http.connected.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    server.call("task.remove", Some(json!({"id":"ftp"})));
    http.wait_until_connected();
    http.finish();
    server.wait_for_state("waiting", "Completed");
    assert_eq!(fs::read(destination).unwrap(), b"released");
    assert_eq!(fs::read(parent.join("final")).unwrap(), b"firstend");
}

#[cfg(target_os = "macos")]
#[path = "support/ftp_recovery.rs"]
mod ftp_recovery;

#[cfg(target_os = "macos")]
#[test]
fn ftp_recovery_standalone_converges_offline_after_producer_is_reaped() {
    if ftp_recovery::child_mode() {
        return;
    }
    let _guard = server_test_guard();
    let dir = TestDir::new();
    // Row order establishes startup FIFO. Occupy the three real scheduler
    // slots so the authenticated subscriber is present before any FTP claim.
    let mut gates = Vec::new();
    let mut repository = SqliteRepository::open(dir.data.join("nexum.sqlite")).unwrap();
    for n in 0..3 {
        let gate = HttpFixture::new(b"gate");
        let id = format!("gate-{n}");
        let mut task = DownloadTask::new(
            TaskId::from(id.clone()),
            DownloadSource::new(&gate.source),
            Destination::new(dir.output_path(&id).to_string_lossy()),
        );
        task.state = TaskState::Queued;
        repository.insert(task.into()).unwrap();
        gates.push(gate);
    }
    drop(repository);
    let mut seeds = Vec::new();
    for (id, point) in [
        ("source", "source"),
        ("both", "both"),
        ("final", "final"),
        ("failed", "source"),
        ("missing", "source"),
        ("corrupt", "source"),
        ("mislabelled", "source"),
    ] {
        let inode = ftp_recovery::prepare(
            &dir.root,
            "ftp_recovery_standalone_converges_offline_after_producer_is_reaped",
            point,
            id,
            |cmd| cmd.spawn().unwrap(),
        );
        seeds.push((id, point, inode));
    }
    let db = rusqlite::Connection::open(dir.data.join("nexum.sqlite")).unwrap();
    db.execute_batch(
        "UPDATE tasks SET state='failed' WHERE id='failed';
        DELETE FROM ftp_publications WHERE task_id='missing';
        UPDATE ftp_publications SET plan=x'00' WHERE task_id='corrupt'",
    )
    .unwrap();
    let false_http = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    false_http.set_nonblocking(true).unwrap();
    db.execute(
        "UPDATE tasks SET source=?1 WHERE id='mislabelled'",
        [format!("http://{}/wrong", false_http.local_addr().unwrap())],
    )
    .unwrap();
    let receipt = CompletionFixture::published(&dir, "http", b"offline HTTP receipt");
    receipt.seed_task(&dir, "http", TaskState::Downloading);
    let server = ServerProcess::start_with_auth(&dir.data, "ApiKey", "offline-test");
    let auth = Credential::ApiKey {
        key: "offline-test".into(),
    };
    for gate in &gates {
        gate.wait_until_connected();
    }
    assert_eq!(
        server.call_with_credential("task.get", Some(json!({"id":"source"})), auth.clone())["state"],
        "Queued"
    );
    let (mut events, subscribed) = server.subscribe_events_with_credential(Some(auth.clone()));
    assert_eq!(subscribed["result"]["subscribed"], true);
    for gate in gates {
        gate.finish();
    }
    for (id, point, inode) in seeds {
        if matches!(id, "missing" | "corrupt" | "mislabelled") {
            let task =
                server.call_with_credential("task.get", Some(json!({"id":id})), auth.clone());
            // A source that disagrees with a retained typed origin has no trustworthy
            // task witness. Both the malformed and missing journal retain their files.
            if id != "mislabelled" {
                assert_eq!(task["state"], "Failed", "{task}");
                assert!(task["error"].is_string());
            } else {
                assert_ne!(task["state"], "Completed");
            }
            assert!(!dir.root.join(id).join("final").exists());
            assert_eq!(
                fs::read(dir.root.join(id).join("source")).unwrap(),
                b"firstend"
            );
            continue;
        }
        ftp_recovery::check_completed(&dir.root, id, inode, point != "final", || {
            server.call_with_credential("task.get", Some(json!({"id":id})), auth.clone())
        });
        ftp_recovery::check_digest(&dir.root.join(id).join("final"), |cmd| cmd.spawn().unwrap());
    }
    let until = Instant::now() + Duration::from_secs(5);
    while server.call_with_credential("task.get", Some(json!({"id":"http"})), auth.clone())["state"]
        != "Completed"
    {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    let expected: std::collections::HashSet<_> =
        ["source", "both", "final", "failed"].into_iter().collect();
    let mut completed = std::collections::HashSet::new();
    let until = Instant::now() + Duration::from_secs(5);
    while completed.len() < expected.len() {
        let mut line = String::new();
        assert!(events.read_line(&mut line).unwrap() > 0);
        let event: Value = serde_json::from_str(&line).unwrap();
        let params = &event["params"];
        if params["event"] == "task.state_changed"
            && params["data"]["to"] == "Completed"
            && let Some(id) = params["data"]["task_id"].as_str()
            && expected.contains(id)
        {
            assert_eq!(params["data"]["from"], "Downloading");
            assert!(completed.insert(id.to_owned()));
        }
        assert!(Instant::now() < until);
    }
    assert!(matches!(false_http.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    assert_eq!(
        server
            .call_with_credential("task.list", None, auth)
            .as_array()
            .unwrap()
            .len(),
        11
    );
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_healthy_publication_survives_damaged_orphan_in_server() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let parent = dir.output_path("ftp");
    fs::create_dir(&parent).unwrap();
    let database = dir.path().join("nexum.sqlite");
    let (_, operation) =
        ftp_publication_fixture::prepare(&database, &parent.join("final"), "partial");
    let db = rusqlite::Connection::open(&database).unwrap();
    db.execute_batch("INSERT INTO ftp_publications SELECT instance_id,'damaged',task_id,version,owner_generation,authorization,revision,phase,X'00' FROM ftp_publications").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = ServerProcess::start(dir.path());
    server.wait_for_state("ftp", "Completed");
    assert_eq!(fs::read(parent.join("final")).unwrap(), b"firstend");
    let phase: String = db
        .query_row(
            "SELECT phase FROM ftp_publications WHERE operation_id=?1",
            [&operation],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(phase, "completed");
    server.call("task.create",Some(json!({"id":"http","source":format!("http://{}/unused",listener.local_addr().unwrap()),"destination":dir.output_path("elsewhere/target")})));
    let refused = server.request("task.queue", Some(json!({"id":"http"})));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("namespace unavailable"),
        "{refused}"
    );
    assert_eq!(server.task_state("http"), "Queued");
    assert!(!dir.output_path("elsewhere").exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let damaged: Vec<u8> = db
        .query_row(
            "SELECT plan FROM ftp_publications WHERE operation_id='damaged'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(damaged, vec![0]);
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_restart_between_completion_proof_and_intent_uses_only_original_staging() {
    if ftp_recovery::child_mode() {
        return;
    }
    let _guard = server_test_guard();
    for case in [
        "original",
        "replacement",
        "occupied-final",
        "dangling-final",
    ] {
        let dir = TestDir::new();
        let inode = ftp_recovery::prepare(
            &dir.root,
            "ftp_restart_between_completion_proof_and_intent_uses_only_original_staging",
            "proof",
            "ftp",
            |cmd| cmd.spawn().unwrap(),
        );
        let parent = dir.root.join("ftp");
        let db = rusqlite::Connection::open(dir.data.join("nexum.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM ftp_publications", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        if case == "replacement" {
            fs::rename(parent.join("source"), parent.join("original")).unwrap();
            fs::write(parent.join("source"), b"new file").unwrap();
        }
        if case == "occupied-final" {
            fs::hard_link(parent.join("source"), parent.join("final")).unwrap();
        }
        let dangling = case == "dangling-final";
        if dangling {
            std::os::unix::fs::symlink("missing", parent.join("final")).unwrap();
        }
        if case == "occupied-final" || dangling {
            for restart in 0..2 {
                let mut server = ServerProcess::start(dir.path());
                ftp_recovery::check_occupied_without_intent(&dir.root, inode, dangling, || {
                    server.call("task.get", Some(json!({"id":"ftp"})))
                });
                let fixture = HttpFixture::new(b"unrelated");
                let http = format!("same-parent-{restart}");
                server.call(
                    "task.create",
                    Some(
                        json!({"id":http,"source":fixture.source,"destination":parent.join(&http)}),
                    ),
                );
                server.request("task.queue", Some(json!({"id":http})));
                fixture.wait_until_connected();
                fixture.finish();
                server.wait_for_state(&http, "Completed");
                assert_eq!(fs::read(parent.join(&http)).unwrap(), b"unrelated");
                let alias_id = format!("original-alias-{restart}");
                let alias = dir.root.join(&alias_id);
                fs::hard_link(parent.join("source"), &alias).unwrap();
                let probe = TcpListener::bind("127.0.0.1:0").unwrap();
                probe.set_nonblocking(true).unwrap();
                let source = format!("http://{}/unused", probe.local_addr().unwrap());
                server.call(
                    "task.create",
                    Some(json!({"id":alias_id,"source":source,"destination":alias})),
                );
                let refused = server.request("task.queue", Some(json!({"id":alias_id})));
                assert!(
                    refused["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("protected"),
                    "{refused}"
                );
                assert_eq!(
                    probe.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
                server.stop();
            }
            continue;
        }
        let server = ServerProcess::start(dir.path());
        server.wait_for_state(
            "ftp",
            if case == "original" {
                "Completed"
            } else {
                "Failed"
            },
        );
        if case == "replacement" {
            assert_eq!(fs::read(parent.join("source")).unwrap(), b"new file");
            assert_eq!(fs::read(parent.join("original")).unwrap(), b"firstend");
            assert!(!parent.join("final").exists());
            let cause: String = db
                .query_row("SELECT last_error FROM tasks WHERE id='ftp'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!(!cause.is_empty());
        } else {
            ftp_recovery::check_completed(&dir.root, "ftp", inode, true, || {
                server.call("task.get", Some(json!({"id":"ftp"})))
            });
            ftp_recovery::check_digest(&parent.join("final"), |cmd| cmd.spawn().unwrap());
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn live_ftp_keeps_a_dangling_destination_out_of_the_first_intent() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let destination = dir
        .root
        .join("downloads")
        .canonicalize()
        .unwrap()
        .join("occupied");
    std::os::unix::fs::symlink("missing", &destination).unwrap();
    let (endpoint, producer) = ftp_producer::ftp_server::origin(false);
    let mut server = ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
    server.call("task.create_transfer", Some(json!({
        "version": 1, "id": "ftp", "destination": destination,
        "source": {"kind": "ftp", "security": "plain", "source_url":format!("ftp://{endpoint}/pub/a.bin"), "authentication":{"kind":"anonymous"}}
    })));
    server.call("task.queue", Some(json!({"id":"ftp"})));
    server.wait_for_state("ftp", "Failed");
    producer.join().unwrap();
    let db = SqliteRepository::open(dir.data.join("nexum.sqlite")).unwrap();
    let id = TaskId::from("ftp");
    let origin = db.active_origin(&id).unwrap().unwrap();
    let attempt = db.ftp_attempt(&origin).unwrap().unwrap();
    assert!(attempt.completion.is_some());
    assert!(attempt.publication.is_none());
    assert_eq!(fs::read_link(&destination).unwrap(), Path::new("missing"));
    server.stop();
    let mut restarted =
        ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
    restarted.wait_for_state("ftp", "Failed");
    assert_eq!(db.ftp_attempt(&origin).unwrap().unwrap(), attempt);
    assert_eq!(fs::read_link(destination).unwrap(), Path::new("missing"));
    restarted.stop();
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_proof_only_renamed_parent_allows_unrelated_http_and_protects_alias() {
    use nexum_core::{Core, nexum_scheduler::SchedulerConfig};
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let parent = dir.output_path("ftp");
    fs::create_dir(&parent).unwrap();
    let database = dir.path().join("nexum.sqlite");
    let (endpoint, producer) = ftp_producer::ftp_server::origin(false);
    let mut owner = Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(database).unwrap(),
    )
    .unwrap();
    ftp_producer::receive(
        &"ftp".into(),
        &mut owner,
        &parent.canonicalize().unwrap().join("final"),
        "partial",
        endpoint,
    );
    producer.join().unwrap();
    drop(owner);
    let server = ServerProcess::start(dir.path());
    let moved = dir.output_path("renamed");
    fs::rename(&parent, &moved).unwrap();
    let alias = dir.output_path("alias");
    fs::hard_link(moved.join("partial"), &alias).unwrap();
    let fixture = HttpFixture::new(b"unrelated");
    let safe = dir.output_path("safe");
    server.call(
        "task.create",
        Some(json!({"id":"safe","source":fixture.source,"destination":safe})),
    );
    server.call("task.queue", Some(json!({"id":"safe"})));
    fixture.wait_until_connected();
    fixture.finish();
    server.wait_for_state("safe", "Completed");
    assert_eq!(fs::read(safe).unwrap(), b"unrelated");
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    probe.set_nonblocking(true).unwrap();
    server.call("task.create",Some(json!({"id":"alias","source":format!("http://{}/unused",probe.local_addr().unwrap()),"destination":alias})));
    let refused = server.request("task.queue", Some(json!({"id":"alias"})));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("protected"),
        "{refused}"
    );
    assert_eq!(server.task_state("alias"), "Queued");
    assert_eq!(
        probe.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(alias).unwrap(), b"firstend");
    assert_eq!(server.task_state("ftp"), "Failed");
    let task = server.call("task.get", Some(json!({"id":"ftp"})));
    assert!(task["error"].as_str().unwrap().contains("staging locator"));
}

#[test]
fn queued_bound_http_receipts_corrupted_before_admission_fail_without_get() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let mut gates = Vec::new();
    let mut repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    for n in 0..3 {
        let gate = HttpFixture::new(b"gate");
        let id = format!("gate-{n}");
        let mut task = DownloadTask::new(
            id.clone(),
            DownloadSource::new(&gate.source),
            Destination::new(dir.output_path(&id).to_string_lossy()),
        );
        task.state = TaskState::Queued;
        repository.insert(task.into()).unwrap();
        gates.push(gate);
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut fixtures = Vec::new();
    for id in ["malformed", "mismatched"] {
        let fixture = CompletionFixture::published_at(
            &dir,
            id,
            b"original file",
            listener.try_clone().unwrap(),
            &dir.output_path(id),
        );
        fixture.seed_task(&dir, id, TaskState::Downloading);
        fixtures.push((id, fixture));
    }
    listener.set_nonblocking(true).unwrap();
    let server = ServerProcess::start(dir.path());
    for gate in &gates {
        gate.wait_until_connected();
    }
    let mut events = server.subscribe_events();
    let mut retained = Vec::new();
    for (id, fixture) in &fixtures {
        assert_eq!(server.task_state(id), "Queued");
        let path = completion_receipt_path(&fixture.context);
        let bytes = if *id == "malformed" {
            b"unreadable journal".to_vec()
        } else {
            let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            receipt["task_id"] = json!("changed");
            serde_json::to_vec(&receipt).unwrap()
        };
        fs::write(&path, &bytes).unwrap();
        retained.push((path, bytes));
    }
    for gate in gates {
        gate.finish();
    }
    for (id, fixture) in &fixtures {
        server.wait_for_state(id, "Failed");
        let stored = repository.get(&TaskId::from(*id)).unwrap().unwrap();
        assert_eq!(stored.state, TaskState::Failed);
        assert!(
            stored
                .last_error
                .unwrap()
                .contains("completion reconciliation")
        );
        assert_eq!(fs::read(&fixture.destination).unwrap(), b"original file");
    }
    let mut observed = std::collections::HashSet::new();
    let until = Instant::now() + Duration::from_secs(5);
    while observed.len() < fixtures.len() {
        let mut line = String::new();
        assert!(events.read_line(&mut line).unwrap() > 0 && Instant::now() < until);
        let event: Value = serde_json::from_str(&line).unwrap();
        let e = &event["params"];
        if let Some(id @ ("malformed" | "mismatched")) = e["data"]["task_id"].as_str() {
            assert_ne!(e["event"], "scheduler.retrying");
            if e["event"] == "task.state_changed" {
                assert_eq!(e["data"]["from"], "Queued");
                assert_eq!(e["data"]["to"], "Failed");
                assert!(observed.insert(id.to_owned()));
            }
        }
    }
    for (path, bytes) in retained {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(unix)]
#[test]
fn receipt_lookup_denied_keeps_fresh_http_queued_until_same_process_retry() {
    let _guard = server_test_guard();
    for restart_while_denied in [false, true] {
        check_receipt_lookup_retry(restart_while_denied);
    }
}

#[cfg(unix)]
fn check_receipt_lookup_retry(restart_while_denied: bool) {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreDirectory(PathBuf, fs::Permissions);
    impl Drop for RestoreDirectory {
        fn drop(&mut self) {
            fs::set_permissions(&self.0, self.1.clone()).unwrap();
        }
    }

    let dir = TestDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut server = ServerProcess::start(dir.path());
    let id = "fresh";
    let parent = dir.output_path("new-parent");
    let destination = parent.join("file");
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": format!("http://{}/file", listener.local_addr().unwrap()),
            "destination": destination,
        })),
    );
    let receipt = completion_receipt_path(&CompletionContext::new(id, dir.path()));
    let journals = receipt.parent().unwrap();
    fs::create_dir_all(journals).unwrap();
    let restore = RestoreDirectory(
        journals.to_owned(),
        fs::metadata(journals).unwrap().permissions(),
    );
    fs::set_permissions(journals, fs::Permissions::from_mode(0o400)).unwrap();
    let denied = fs::symlink_metadata(&receipt).unwrap_err();
    assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
    server.call("task.queue", Some(json!({"id":id})));
    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    // Either the queue RPC or the concurrent startup dispatcher can own the
    // probe. Observe its committed diagnostic while access is still denied.
    let deadline = Instant::now() + Duration::from_secs(5);
    let stored = loop {
        let row = repository.get(&id.into()).unwrap().unwrap();
        assert_eq!(row.state, TaskState::Queued, "{row:?}");
        if row.last_error.is_some() {
            break row;
        }
        assert!(
            Instant::now() < deadline,
            "receipt lookup was never diagnosed"
        );
        thread::sleep(Duration::from_millis(5));
    };
    let task = server.call("task.get", Some(json!({"id":id})));
    assert_eq!(task["state"], "Queued", "{task}");
    assert!(
        stored
            .last_error
            .as_deref()
            .unwrap()
            .contains(&denied.to_string())
    );
    assert_eq!(task["error"].as_str(), stored.last_error.as_deref());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!parent.exists());
    if restart_while_denied {
        server.stop();
        server = ServerProcess::start(dir.path());
        assert_eq!(server.task_state(id), "Queued");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(!parent.exists());
        server.stop();
    }
    drop(restore);
    assert_eq!(fs::read_dir(journals).unwrap().count(), 0);
    if restart_while_denied {
        server = ServerProcess::start(dir.path());
    } else {
        assert_eq!(server.call("task.start", None), id);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("expected the original task's GET: {e}"),
        }
    };
    // macOS inherits the listener's nonblocking mode.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = String::new();
    let mut reader = BufReader::new(&stream);
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        request.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    assert!(request.starts_with("GET /file HTTP/1.1\r\n"));
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nfirstend")
        .unwrap();
    drop(stream);
    server.wait_for_state(id, "Completed");
    let done = repository.get(&id.into()).unwrap().unwrap();
    assert_eq!(done.state, TaskState::Completed);
    assert_eq!(done.progress.downloaded_bytes, 8);
    assert_eq!(done.progress.total_bytes, Some(8));
    assert!(done.last_error.is_none());
    assert_eq!(fs::read(&destination).unwrap(), b"firstend");
    #[cfg(target_os = "macos")]
    ftp_recovery::check_digest(&destination, |cmd| cmd.spawn().unwrap());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!receipt.exists());
}

#[cfg(target_os = "macos")]
fn run_ftp_cli(
    cli: &Path,
    server: &ServerProcess,
    config: &Path,
    args: &[&str],
    input: Option<&Value>,
) {
    let mut command = Command::new(cli);
    command
        .arg("--server")
        .arg(format!("127.0.0.1:{}", server.port))
        .args(args)
        .env("XDG_CONFIG_HOME", config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        writeln!(child.stdin.take().unwrap(), "{input}").unwrap()
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_preview_cli_queue_downloads_through_the_server_and_persists_completion() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let destination = dir
        .root
        .join("downloads")
        .canonicalize()
        .unwrap()
        .join("result");
    let mut server = ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
    let cli = cli_binary::build();
    let mut events = server.subscribe_events();
    let (endpoint, origin) = ftp_producer::ftp_server::origin(false);
    let input = json!({"version":1,"id":"network","destination":destination,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{endpoint}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
    let config = dir.root.join("config");
    run_ftp_cli(
        &cli,
        &server,
        &config,
        &["task", "create-transfer"],
        Some(&input),
    );
    run_ftp_cli(&cli, &server, &config, &["task", "queue", "network"], None);
    server.wait_for_state("network", "Completed");
    origin.join().unwrap();
    ftp_recovery::check_digest(&destination, |command| command.spawn().unwrap());
    let view = server.call("task.get", Some(json!({"id":"network"})));
    assert_eq!(view["downloaded_bytes"], 8);
    assert_eq!(view["total_bytes"], 8);
    let mut line = String::new();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < until);
        line.clear();
        assert!(events.read_line(&mut line).unwrap() > 0);
        let notification: Value = serde_json::from_str(&line).unwrap();
        let p = &notification["params"];
        if p["event"] == "task.state_changed"
            && p["data"]["task_id"] == "network"
            && p["data"]["to"] == "Completed"
        {
            assert_eq!(p["data"]["from"], "Downloading");
            break;
        }
    }
    server.stop();
    let repo = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let saved = repo.get(&TaskId::from("network")).unwrap().unwrap();
    assert_eq!(saved.state, TaskState::Completed);
    assert_eq!(saved.progress, Progress::new(8, Some(8)));
    assert_eq!(repo.completed_ftp_publications().unwrap().len(), 1);
}

// ADR 0009: download directory confinement. The default helpers inject the
// fixture root as the single allowed directory; these tests override the
// environment to exercise each configured state.

#[test]
fn create_outside_allowed_dirs_is_refused_with_a_static_error() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let elsewhere = dir.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path()))],
    );
    let response = server.request(
        "task.create",
        Some(json!({"id":"outside","source":"http://127.0.0.1:1/unused","destination":elsewhere.join("escaped.bin")})),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert_eq!(
        response["error"]["message"],
        json!("task.create destination is outside the allowed save directories")
    );
    // The refusal never reflects the submitted value and never persists it.
    assert!(!response.to_string().contains("escaped.bin"), "{response}");
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn create_inside_allowed_dirs_is_accepted_and_stored_as_submitted() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path()))],
    );
    let destination = dir.output_path("inside.bin");
    server.call(
        "task.create",
        Some(json!({"id":"inside","source":"http://127.0.0.1:1/unused","destination":destination.to_string_lossy()})),
    );
    let view = server.call("task.get", Some(json!({"id":"inside"})));
    assert_eq!(view["destination"], json!(destination.to_string_lossy()));
    server.stop();
}

#[cfg(unix)]
#[test]
fn create_refuses_symlink_escape_out_of_the_allowed_dir() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let elsewhere = dir.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, downloads.join("link")).unwrap();
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path()))],
    );
    let response = server.request(
        "task.create",
        Some(json!({"id":"link","source":"http://127.0.0.1:1/unused","destination":downloads.join("link").join("escaped.bin")})),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert_eq!(
        response["error"]["message"],
        json!("task.create destination is outside the allowed save directories")
    );
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn explicit_empty_allow_list_closes_every_destination() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[
            ("NEXUM_ALLOWED_SAVE_DIRS", Some(Path::new(""))),
            ("NEXUM_DOWNLOAD_DIR", Some(downloads.as_path())),
        ],
    );
    let response = server.request(
        "task.create",
        Some(json!({"id":"closed","source":"http://127.0.0.1:1/unused","destination":dir.output_path("closed.bin")})),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert_eq!(
        response["error"]["message"],
        json!("task.create destination is outside the allowed save directories")
    );
    // A bare name fails too: the managed default directory is not allowed.
    let bare = server.request(
        "task.create",
        Some(json!({"id":"closed-bare","source":"http://127.0.0.1:1/unused","destination":"closed.bin"})),
    );
    assert_eq!(bare["error"]["code"], json!(-32602), "{bare}");
    assert!(
        bare["error"]["message"]
            .as_str()
            .unwrap()
            .contains("allowed save directories"),
        "{bare}"
    );
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn unconfigured_server_confines_downloads_to_the_managed_default_dir() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let elsewhere = dir.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[
            // Unconfigured: the allow-list variable is removed entirely.
            ("NEXUM_ALLOWED_SAVE_DIRS", None),
            ("NEXUM_DOWNLOAD_DIR", Some(downloads.as_path())),
        ],
    );
    server.call(
        "task.create",
        Some(json!({"id":"default-inside","source":"http://127.0.0.1:1/unused","destination":dir.output_path("inside.bin")})),
    );
    server.call(
        "task.create",
        Some(json!({"id":"default-bare","source":"http://127.0.0.1:1/unused","destination":"report.zip"})),
    );
    let view = server.call("task.get", Some(json!({"id":"default-bare"})));
    let expected = dir
        .root
        .canonicalize()
        .unwrap()
        .join("downloads")
        .join("report.zip");
    assert_eq!(view["destination"], json!(expected.to_string_lossy()));
    let rejected = server.request(
        "task.create",
        Some(json!({"id":"default-outside","source":"http://127.0.0.1:1/unused","destination":elsewhere.join("x.bin")})),
    );
    assert_eq!(rejected["error"]["code"], json!(-32602), "{rejected}");
    assert!(server.request("task.get", Some(json!({"id":"default-outside"})))["error"].is_object());
    server.stop();
}

#[test]
fn bare_filenames_resolve_with_collision_free_numbering() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[
            ("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path())),
            ("NEXUM_DOWNLOAD_DIR", Some(downloads.as_path())),
        ],
    );
    let downloads_real = dir.root.canonicalize().unwrap().join("downloads");
    server.call(
        "task.create",
        Some(json!({"id":"first","source":"http://127.0.0.1:1/unused","destination":"report.zip"})),
    );
    let view = server.call("task.get", Some(json!({"id":"first"})));
    assert_eq!(
        view["destination"],
        json!(downloads_real.join("report.zip").to_string_lossy())
    );
    // A file already on disk blocks the name as well as a reserved task.
    fs::write(downloads.join("report (1).zip"), b"occupied").unwrap();
    server.call(
        "task.create",
        Some(
            json!({"id":"second","source":"http://127.0.0.1:1/unused","destination":"report.zip"}),
        ),
    );
    let view = server.call("task.get", Some(json!({"id":"second"})));
    assert_eq!(
        view["destination"],
        json!(downloads_real.join("report (2).zip").to_string_lossy())
    );
    server.stop();
}

#[test]
fn claim_recheck_blocks_a_task_after_the_allow_list_tightens_across_restarts() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let other = dir.root.join("other");
    fs::create_dir(&other).unwrap();
    let destination = dir.output_path("tightened.bin");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path()))],
    );
    server.call(
        "task.create",
        Some(json!({"id":"tight","source":"http://127.0.0.1:1/unused","destination":destination.to_string_lossy()})),
    );
    server.stop();
    // The restarted Server no longer allows the task's directory.
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(other.as_path()))],
    );
    let _ = server.request("task.queue", Some(json!({"id":"tight"})));
    let mut error = None;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        let view = server.call("task.get", Some(json!({"id":"tight"})));
        if let Some(message) = view["error"].as_str() {
            error = Some(message.to_owned());
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let message = error.expect("the blocked claim never recorded a diagnostic");
    assert!(
        message.contains("outside the allowed save directories"),
        "{message}"
    );
    // The task stays inspectable, never completes, and its file is untouched.
    let view = server.call("task.get", Some(json!({"id":"tight"})));
    assert_ne!(view["state"], json!("Completed"));
    assert_ne!(view["state"], json!("Downloading"));
    assert!(!destination.exists());
    server.stop();
}

#[test]
fn server_refuses_to_start_with_a_missing_allowed_dir() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let missing = dir.root.join("no-such-dir");
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let output = Command::new(env!("CARGO_BIN_EXE_nexum-server"))
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(dir.path())
        .env("NEXUM_ALLOWED_SAVE_DIRS", &missing)
        .output()
        .unwrap();
    assert!(!output.status.success());
    // The startup diagnostic may name the offending entry; it is not an RPC.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("allowed_save_dirs entry is not an existing directory"),
        "{stderr}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn ftp_queue_refuses_a_destination_outside_the_allowed_dirs() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let elsewhere = dir.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let destination = elsewhere.join("result");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &["--ftp-transfer-preview"],
        &[("NEXUM_ALLOWED_SAVE_DIRS", Some(downloads.as_path()))],
    );
    let cli = cli_binary::build();
    // Creation persists without contacting the origin, and the refusal fires
    // at queue time before any FTP session opens (ADR 0009 decision 7), so
    // the endpoint never needs a live server.
    let input = json!({"version":1,"id":"network","destination":destination,"source":{"kind":"ftp","security":"plain","source_url":"ftp://127.0.0.1:1/pub/a.bin","authentication":{"kind":"anonymous"}}});
    let config = dir.root.join("config");
    run_ftp_cli(
        &cli,
        &server,
        &config,
        &["task", "create-transfer"],
        Some(&input),
    );
    let rejected = server.request("task.queue", Some(json!({"id":"network"})));
    assert_eq!(rejected["error"]["code"], json!(-32602), "{rejected}");
    assert_eq!(
        rejected["error"]["message"],
        json!(
            "FTP destination requires an existing safe directory inside the allowed save directories"
        )
    );
    assert!(!rejected.to_string().contains("elsewhere"), "{rejected}");
    let view = server.call("task.get", Some(json!({"id":"network"})));
    assert_eq!(view["state"], json!("Created"));
    assert!(!destination.exists());
    server.stop();
}

#[test]
fn bare_create_is_refused_when_the_default_dir_is_inside_data_dir() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[
            // A misconfiguration: the managed default points inside the
            // server data directory. Bare creates must be refused with the
            // static data-directory error and never persisted (ADR 0009
            // decisions 2/5), even though the directory is writable.
            ("NEXUM_ALLOWED_SAVE_DIRS", None),
            ("NEXUM_DOWNLOAD_DIR", Some(dir.path())),
        ],
    );
    let response = server.request(
        "task.create",
        Some(json!({
            "id": "inside-data",
            "source": "http://127.0.0.1:1/inside.bin",
            "destination": "inside.bin",
        })),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert_eq!(
        response["error"]["message"],
        json!("task.create destination cannot be inside the server data directory")
    );
    assert!(!response.to_string().contains("inside.bin"), "{response}");
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

#[test]
fn concurrent_bare_creates_receive_distinct_names() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads");
    let mut server = ServerProcess::start_with_env(
        dir.path(),
        &[],
        &[
            ("NEXUM_ALLOWED_SAVE_DIRS", Some(dir.root.as_path())),
            ("NEXUM_DOWNLOAD_DIR", Some(downloads.as_path())),
        ],
    );
    // Two connections create the same bare name at once; the create lock must
    // serialize allocation against persistence so the second task receives
    // collision-free ` (n)` naming instead of the same destination (ADR 0009).
    let port = server.port;
    let handles = ["race-a", "race-b"]
        .into_iter()
        .map(|id| {
            thread::spawn(move || {
                let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let request = json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "task.create",
                    "params": {
                        "id": id,
                        "source": "http://127.0.0.1:1/race.bin",
                        "destination": "race.bin",
                    }
                });
                writeln!(stream, "{request}").unwrap();
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line).unwrap();
                serde_json::from_str::<Value>(&line).unwrap()
            })
        })
        .collect::<Vec<_>>();
    let responses = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<Value>>();
    for response in &responses {
        assert!(response.get("error").is_none(), "{response}");
    }
    let prefix = dir.root.canonicalize().unwrap().join("downloads");
    let mut destinations = server
        .call("task.list", None)
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["destination"].as_str().unwrap().to_owned())
        .collect::<Vec<String>>();
    destinations.sort();
    assert_eq!(
        destinations,
        vec![
            prefix.join("race (1).bin").to_string_lossy().into_owned(),
            prefix.join("race.bin").to_string_lossy().into_owned(),
        ]
    );
    server.stop();
}

#[test]
fn bare_create_refuses_a_file_name_over_255_bytes() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let mut server = ServerProcess::start(dir.path());
    let long_name = "a".repeat(256);
    let response = server.request(
        "task.create",
        Some(json!({
            "id": "long-name",
            "source": "http://127.0.0.1:1/long.bin",
            "destination": long_name,
        })),
    );
    assert_eq!(response["error"]["code"], json!(-32602), "{response}");
    assert_eq!(
        response["error"]["message"],
        json!("task.create destination file name must be within 255 bytes")
    );
    assert_eq!(server.call("task.list", None), json!([]));
    server.stop();
}

/// D#12: SIGTERM must not die by the signal default. The serving loops exit
/// through the normal return path with a success status, and the database
/// keeps the Downloading row — with its committed progress — that restart
/// recovery consumes. What the persistence hook itself writes (the fresh
/// in-memory sample of a downloading task, and the frozen sample of a paused
/// one left alone) is pinned by the unit test
/// `the_shutdown_hook_commits_fresh_samples_but_not_paused_ones`; a worker's
/// own throttled commits already satisfy the assertions below on their own.
#[cfg(unix)]
#[test]
fn sigterm_exits_cleanly_and_persisted_state_stays_recoverable() {
    let _test_guard = server_test_guard();
    let dir = TestDir::new();
    let id = "shutdown-progress";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let source = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let fixture = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // macOS can inherit O_NONBLOCK from the listening socket.
        stream.set_nonblocking(false).unwrap();
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        // The paced body keeps the engine actively reading until the signal
        // arrives; a stalled stream would fail the task through the
        // inactivity timeout before the test could terminate the server.
        let total: usize = 64 * 1024 * 1024;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream.flush().unwrap();
        let chunk = vec![0xABu8; 64 * 1024];
        let mut sent = 0;
        while sent < total {
            if stop_rx.recv_timeout(Duration::from_millis(20)).is_ok() {
                break;
            }
            if stream.write_all(&chunk).is_err() || stream.flush().is_err() {
                break;
            }
            sent += chunk.len();
        }
    });
    let mut server = ServerProcess::start(dir.path());
    server.call(
        "task.create",
        Some(json!({
            "id": id,
            "source": source,
            "destination": dir.output_path("shutdown.bin").to_string_lossy(),
        })),
    );
    server.call("task.queue", Some(json!({"id": id})));

    // The first progress sample persists immediately and later samples are
    // throttled to 1MiB/250ms; wait until in-memory progress passes the first
    // threshold, proving the worker is live and has committed at least once.
    let mut observed = 0;
    for _ in 0..200 {
        let task = server.call("task.get", Some(json!({"id": id})));
        assert_ne!(
            task["state"].as_str(),
            Some("Failed"),
            "the task failed before the shutdown signal: {task}"
        );
        observed = task["downloaded_bytes"].as_u64().unwrap_or(0);
        if observed >= 1024 * 1024 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        observed >= 1024 * 1024,
        "in-memory progress never passed 1 MiB (observed {observed})"
    );

    let pid = server.child.id() as libc::pid_t;
    // SAFETY: the pid belongs to a child process this test spawned and has not
    // reaped yet.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the server did not exit after SIGTERM"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "the server exited abnormally: {status}");

    let repository = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let stored = repository.get(&TaskId::from(id)).unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Downloading);
    assert!(
        stored.progress.downloaded_bytes >= 1024 * 1024,
        "persisted progress is only {} bytes after a clean shutdown",
        stored.progress.downloaded_bytes
    );
    drop(repository);

    // A SendError here means the fixture thread already exited on its own:
    // the server's death closed the connection, its next paced write failed,
    // and the thread left the loop — so there is nothing left to stop. The
    // join below still asserts the thread exited without panicking.
    let _ = stop_tx.send(());
    fixture.join().unwrap();
}

#[cfg(target_os = "macos")]
#[path = "support/ftp_attempt_controls.rs"]
mod ftp_attempt_controls;

#[cfg(target_os = "macos")]
#[path = "support/cli_binary.rs"]
mod cli_binary;

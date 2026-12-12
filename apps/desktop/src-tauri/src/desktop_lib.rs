//! Nexum desktop commands — JSON-RPC client for server communication.

pub mod about_links;
#[path = "credential_store.rs"]
mod credential_store;
mod deadline_socket;
#[path = "managed_server.rs"]
pub mod managed_server;
mod managed_tls;
pub mod process_launch;

pub use credential_store::{clear_credential, credential_status, save_credential};

use deadline_socket::DeadlineSocket;
use nexum_protocol::{Credential, RpcRequest, transfer::CreateTransferRequest};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(test)]
use std::net::SocketAddr;
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

enum ClientTransport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, DeadlineSocket>>),
}

/// A backend-owned destination and authentication policy. Managed credentials
/// deliberately have no serialization or Debug implementation.
#[derive(Clone)]
pub struct RpcRoute {
    server: String,
    authentication: RouteAuthentication,
}

#[derive(Clone)]
enum RouteAuthentication {
    External,
    Managed(String),
    ManagedTls {
        token: String,
        config: Arc<ClientConfig>,
    },
}

impl RpcRoute {
    pub fn external(server: String) -> Self {
        Self {
            server,
            authentication: RouteAuthentication::External,
        }
    }

    pub fn managed(endpoint: String, token: String) -> Result<Self, String> {
        let address: std::net::SocketAddr = endpoint
            .parse()
            .map_err(|_| "invalid local service endpoint".to_owned())?;
        if address.ip() != IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) || address.port() == 0 {
            return Err("invalid local service endpoint".to_owned());
        }
        if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid local service credential".to_owned());
        }
        Ok(Self {
            server: address.to_string(),
            authentication: RouteAuthentication::Managed(token),
        })
    }

    pub fn managed_tls(
        endpoint: String,
        token: String,
        certificate_der: Vec<u8>,
    ) -> Result<Self, String> {
        let mut route = Self::managed(endpoint, token.clone())?;
        route.server = format!("tls://{}", route.server);
        route.authentication = RouteAuthentication::ManagedTls {
            token,
            config: managed_tls::client_config(certificate_der)?,
        };
        Ok(route)
    }

    fn connect(&self, address: &str, timeout: Duration) -> Result<(ClientTransport, bool), String> {
        match &self.authentication {
            RouteAuthentication::ManagedTls { config, .. } => {
                connect_transport_with_tls_config(address, timeout, || Ok(Arc::clone(config)))
            }
            _ => connect_transport(address, timeout),
        }
    }

    fn credential(&self) -> Result<Option<Credential>, String> {
        match &self.authentication {
            RouteAuthentication::External => credential_store::credential_for_request(&self.server),
            RouteAuthentication::Managed(token) | RouteAuthentication::ManagedTls { token, .. } => {
                Ok(Some(Credential::Bearer {
                    token: token.clone(),
                }))
            }
        }
    }

    pub fn verified_tls(&self) -> bool {
        match &self.authentication {
            RouteAuthentication::ManagedTls { .. } => true,
            RouteAuthentication::External => self.server.starts_with("tls://"),
            RouteAuthentication::Managed(_) => false,
        }
    }

    pub fn call(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        call_rpc_with(
            &self.server,
            method,
            params,
            timeout_ms,
            |address, timeout| self.connect(address, timeout),
            |_| self.credential(),
        )
        .into_result()
        .map_err(|error| self.sanitize_error(error))
    }

    fn event_stream(&self, stop: &AtomicBool) -> Result<BufReader<ClientTransport>, String> {
        connect_event_stream_with(
            &self.server,
            stop,
            |address, timeout| self.connect(address, timeout),
            |_| self.credential(),
        )
        .map_err(|error| self.sanitize_error(error))
    }

    fn startup_probe(&self, timeout: Duration, enabled: Arc<AtomicBool>) -> Result<Value, String> {
        let RouteAuthentication::ManagedTls { config, .. } = &self.authentication else {
            return Err("Local service startup requires a pinned TLS route.".to_owned());
        };
        call_rpc_with(
            &self.server,
            "server.version",
            None,
            timeout.as_millis() as u64,
            |address, timeout| {
                connect_transport_with_tls_deadline(
                    address,
                    timeout,
                    || Ok(Arc::clone(config)),
                    Some(enabled),
                    true,
                )
            },
            |_| self.credential(),
        )
        .into_result()
        .map_err(|error| self.sanitize_error(error))
    }

    fn sanitize_error(&self, error: String) -> String {
        match &self.authentication {
            RouteAuthentication::External => error,
            RouteAuthentication::Managed(token) | RouteAuthentication::ManagedTls { token, .. } => {
                error.replace(token, "<redacted>")
            }
        }
    }
}

pub type RouteResolver = Arc<dyn Fn() -> Result<RpcRoute, String> + Send + Sync>;

fn connect_with_timeout(authority: &str, timeout: Duration) -> Result<TcpStream, String> {
    let addresses = authority
        .to_socket_addrs()
        .map_err(|error| format!("resolve: {error}"))?;
    let deadline = std::time::Instant::now() + timeout;
    let mut last_error = None;
    for address in addresses {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.map_or_else(
        || "connect: no reachable server address".to_owned(),
        |error| format!("connect: {error}"),
    ))
}

impl Read for ClientTransport {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for ClientTransport {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TransportAddress {
    Plain {
        authority: String,
    },
    Tls {
        authority: String,
        server_name: String,
    },
}

fn parse_transport_address(address: &str) -> Result<TransportAddress, String> {
    if let Some(authority) = address.strip_prefix("tls://") {
        let authority = authority.trim();
        if authority.is_empty() || authority.contains('/') || authority.contains('?') {
            return Err(format!("invalid TLS server address: {address}"));
        }
        let server_name = server_name_from_authority(authority)?;
        return Ok(TransportAddress::Tls {
            authority: authority.to_owned(),
            server_name,
        });
    }

    let authority = address.trim();
    if address.contains("://")
        || authority.is_empty()
        || authority.contains('/')
        || authority.contains('?')
    {
        return Err(format!("invalid server address: {address}"));
    }
    authority_host_port(authority).map_err(|_| format!("invalid server address: {address}"))?;
    Ok(TransportAddress::Plain {
        authority: authority.to_owned(),
    })
}

fn authority_host_port(authority: &str) -> Result<(&str, u16), String> {
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, rest) = bracketed
            .split_once(']')
            .ok_or_else(|| "IPv6 server address must close the bracket".to_owned())?;
        let port = rest
            .strip_prefix(':')
            .ok_or_else(|| "server address must include a port".to_owned())?;
        (host, port)
    } else {
        let (host, port) = authority
            .rsplit_once(':')
            .ok_or_else(|| "server address must include a port".to_owned())?;
        if host.contains(':') {
            return Err("IPv6 server addresses must use [address]:port".to_owned());
        }
        (host, port)
    };
    if host.is_empty() {
        return Err("server address must include a host".to_owned());
    }
    let port = port
        .parse::<u16>()
        .map_err(|_| "server address port must be between 1 and 65535".to_owned())?;
    if port == 0 {
        return Err("server address port must be between 1 and 65535".to_owned());
    }
    Ok((host, port))
}

fn server_name_from_authority(authority: &str) -> Result<String, String> {
    let (host, _) = authority_host_port(authority)
        .map_err(|error| format!("invalid TLS server address: {authority} ({error})"))?;
    if host.parse::<IpAddr>().is_err() {
        ServerName::try_from(host.to_owned())
            .map_err(|_| format!("invalid TLS server name: {host}"))?;
    }
    Ok(host.to_owned())
}

fn native_client_config() -> Result<StdArc<ClientConfig>, String> {
    let native = rustls_native_certs::load_native_certs();
    let mut roots = RootCertStore::empty();
    let mut invalid_roots = 0usize;
    for certificate in native.certs {
        if roots.add(certificate).is_err() {
            invalid_roots = invalid_roots.saturating_add(1);
        }
    }
    if roots.is_empty() {
        let detail = native
            .errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>();
        let suffix = if detail.is_empty() {
            if invalid_roots == 0 {
                String::new()
            } else {
                format!(" ({invalid_roots} invalid certificates)")
            }
        } else {
            format!(
                ": {}; {} invalid certificates",
                detail.join("; "),
                invalid_roots
            )
        };
        return Err(format!("no system root certificates are available{suffix}"));
    }
    Ok(StdArc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

fn connect_transport(address: &str, timeout: Duration) -> Result<(ClientTransport, bool), String> {
    connect_transport_with_tls_config(address, timeout, native_client_config)
}

fn connect_transport_with_tls_config<F>(
    address: &str,
    timeout: Duration,
    tls_config: F,
) -> Result<(ClientTransport, bool), String>
where
    F: FnOnce() -> Result<StdArc<ClientConfig>, String>,
{
    connect_transport_with_tls_deadline(address, timeout, tls_config, None, false)
}

fn connect_transport_with_tls_deadline<F>(
    address: &str,
    timeout: Duration,
    tls_config: F,
    enabled: Option<Arc<AtomicBool>>,
    retain_deadline: bool,
) -> Result<(ClientTransport, bool), String>
where
    F: FnOnce() -> Result<StdArc<ClientConfig>, String>,
{
    let deadline = Instant::now() + timeout;
    let parsed = parse_transport_address(address)?;
    let (authority, server_name) = match parsed {
        TransportAddress::Plain { authority } => {
            let stream = connect_with_timeout(&authority, timeout)?;
            stream
                .set_read_timeout(Some(timeout))
                .map_err(|error| format!("read timeout: {error}"))?;
            stream
                .set_write_timeout(Some(timeout))
                .map_err(|error| format!("write timeout: {error}"))?;
            let credential_allowed = stream
                .peer_addr()
                .map(|peer| peer.ip().is_loopback())
                .unwrap_or(false);
            return Ok((ClientTransport::Plain(stream), credential_allowed));
        }
        TransportAddress::Tls {
            authority,
            server_name,
        } => (authority, server_name),
    };

    let stream = connect_with_timeout(&authority, timeout)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("read timeout: {error}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("write timeout: {error}"))?;
    let server_name = if let Ok(ip) = server_name.parse::<IpAddr>() {
        ServerName::IpAddress(ip.into())
    } else {
        ServerName::try_from(server_name.clone())
            .map_err(|_| format!("invalid TLS server name: {server_name}"))?
    };
    let connection = ClientConnection::new(tls_config()?, server_name)
        .map_err(|error| format!("cannot initialize TLS connection: {error}"))?;
    let socket = DeadlineSocket::new(stream, deadline, enabled)
        .map_err(|error| format!("TLS socket: {error}"))?;
    let mut transport = StreamOwned::new(connection, socket);
    while transport.conn.is_handshaking() {
        transport
            .conn
            .complete_io(&mut transport.sock)
            .map_err(|error| format!("TLS handshake failed: {error}"))?;
    }
    transport
        .sock
        .check_budget()
        .map_err(|error| format!("TLS handshake failed: {error}"))?;
    if !retain_deadline {
        transport
            .sock
            .clear_budget()
            .map_err(|error| format!("TLS socket: {error}"))?;
    }
    Ok((ClientTransport::Tls(Box::new(transport)), true))
}

fn connect_authenticated_transport<C, F>(
    server: &str,
    timeout: Duration,
    connect: C,
    load_credential: F,
) -> Result<(ClientTransport, Option<Credential>), String>
where
    C: FnOnce(&str, Duration) -> Result<(ClientTransport, bool), String>,
    F: FnOnce(&str) -> Result<Option<Credential>, String>,
{
    let (stream, credential_allowed) = connect(server, timeout)?;
    let credential = load_credential(server)?;
    if credential.is_some() && !credential_allowed {
        return Err(
            "credentials can only be sent to a loopback plaintext server or a verified TLS server"
                .to_owned(),
        );
    }
    Ok((stream, credential))
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize)]
pub enum JsonRpcError {
    #[serde(untagged)]
    ConnectError(String),
    #[serde(untagged)]
    RpcError { code: i32, message: String },
    #[serde(untagged)]
    Timeout(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcResult {
    pub success: bool,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ServerEvent {
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub generation: u64,
    pub sequence: u64,
    pub event: String,
    pub data: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct EventStreamStatus {
    pub server: String,
    pub generation: u64,
    pub connected: bool,
    pub error: Option<String>,
    pub resync_required: bool,
}

#[derive(Default)]
pub struct EventSubscriptionManager {
    next_generation: AtomicU64,
    active: Mutex<Option<ActiveSubscription>>,
}

struct ActiveSubscription {
    generation: u64,
    control: Arc<SubscriptionControl>,
}

/// Serializes stop with event emission so a stopped generation cannot publish
/// another status or notification after stop returns.
#[derive(Default)]
struct SubscriptionControl {
    stopped: AtomicBool,
    emission: Mutex<()>,
}

impl SubscriptionControl {
    fn stop(&self) {
        let _guard = self.emission.lock().expect("event emission mutex poisoned");
        self.stopped.store(true, Ordering::Release);
    }

    fn run_if_active(&self, action: impl FnOnce()) -> bool {
        let _guard = self.emission.lock().expect("event emission mutex poisoned");
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        action();
        true
    }

    fn emit_if_active<S>(&self, app: &AppHandle, event: &str, payload: S) -> bool
    where
        S: Serialize + Clone,
    {
        self.run_if_active(|| {
            let _ = app.emit(event, payload);
        })
    }
}

impl EventSubscriptionManager {
    pub fn start(&self, app: AppHandle, server: String) -> u64 {
        let address = server.clone();
        self.start_resolved(
            app,
            server,
            Arc::new(move || Ok(RpcRoute::external(address.clone()))),
        )
    }

    pub fn start_resolved(
        &self,
        app: AppHandle,
        public_label: String,
        resolver: RouteResolver,
    ) -> u64 {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let control = Arc::new(SubscriptionControl::default());
        let previous = self
            .active
            .lock()
            .expect("event subscription mutex poisoned")
            .replace(ActiveSubscription {
                generation,
                control: Arc::clone(&control),
            });
        if let Some(previous) = previous {
            previous.control.stop();
        }

        std::thread::Builder::new()
            .name("nexum-events".to_owned())
            .spawn(move || run_event_subscription(app, public_label, generation, control, resolver))
            .expect("could not start desktop event subscription");
        generation
    }

    pub fn stop(&self, generation: u64) {
        let mut active = self
            .active
            .lock()
            .expect("event subscription mutex poisoned");
        if active
            .as_ref()
            .is_some_and(|subscription| subscription.generation == generation)
            && let Some(subscription) = active.take()
        {
            subscription.control.stop();
        }
    }
}

const EVENT_CONNECT_RETRY_MIN: Duration = Duration::from_millis(250);
const EVENT_CONNECT_RETRY_MAX: Duration = Duration::from_secs(5);
const EVENT_READ_TIMEOUT: Duration = Duration::from_secs(1);

fn run_event_subscription(
    app: AppHandle,
    server: String,
    generation: u64,
    control: Arc<SubscriptionControl>,
    resolver: RouteResolver,
) {
    let mut retry_delay = EVENT_CONNECT_RETRY_MIN;
    while !control.stopped.load(Ordering::Acquire) {
        match resolver().and_then(|route| route.event_stream(&control.stopped)) {
            Ok(mut reader) => {
                retry_delay = EVENT_CONNECT_RETRY_MIN;
                if !control.emit_if_active(
                    &app,
                    "server-event-status",
                    EventStreamStatus {
                        server: server.clone(),
                        generation,
                        connected: true,
                        error: None,
                        // Every reconnection may have missed events, including
                        // a managed child restart with a new sequence counter.
                        resync_required: true,
                    },
                ) {
                    return;
                }
                let disconnected_error;
                let mut resync_required = false;
                let mut last_sequence = None;
                loop {
                    if control.stopped.load(Ordering::Acquire) {
                        return;
                    }
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => {
                            disconnected_error = Some("event stream closed".to_owned());
                            break;
                        }
                        Ok(_) => {
                            if let Some(mut event) = parse_server_event(&line) {
                                if event.event == "events.heartbeat" {
                                    continue;
                                }
                                match record_event_sequence(&mut last_sequence, event.sequence) {
                                    Ok(true) => {
                                        event.server = server.clone();
                                        event.generation = generation;
                                        if !control.emit_if_active(&app, "server-event", event) {
                                            return;
                                        }
                                    }
                                    Ok(_) => {}
                                    Err((expected, received)) => {
                                        disconnected_error = Some(format!(
                                            "event sequence gap: expected {expected}, received {received}"
                                        ));
                                        resync_required = true;
                                        break;
                                    }
                                }
                            }
                        }
                        Err(error) if is_timeout(&error) => continue,
                        Err(error) => {
                            disconnected_error = Some(format!("event stream read failed: {error}"));
                            break;
                        }
                    }
                }
                if !control.emit_if_active(
                    &app,
                    "server-event-status",
                    EventStreamStatus {
                        server: server.clone(),
                        generation,
                        connected: false,
                        error: disconnected_error,
                        resync_required,
                    },
                ) {
                    return;
                }
            }
            Err(error) => {
                if !control.emit_if_active(
                    &app,
                    "server-event-status",
                    EventStreamStatus {
                        server: server.clone(),
                        generation,
                        connected: false,
                        error: Some(error),
                        resync_required: false,
                    },
                ) {
                    return;
                }
            }
        }

        if wait_for_stop(&control.stopped, retry_delay) {
            return;
        }
        retry_delay = std::cmp::min(retry_delay.saturating_mul(2), EVENT_CONNECT_RETRY_MAX);
    }
}

fn connect_event_stream_with<C, F>(
    server: &str,
    stop: &AtomicBool,
    connect: C,
    load_credential: F,
) -> Result<BufReader<ClientTransport>, String>
where
    C: FnOnce(&str, Duration) -> Result<(ClientTransport, bool), String>,
    F: FnOnce(&str) -> Result<Option<Credential>, String>,
{
    if stop.load(Ordering::Acquire) {
        return Err("event subscription stopped".to_owned());
    }
    let (mut stream, credential) =
        connect_authenticated_transport(server, EVENT_READ_TIMEOUT, connect, load_credential)?;

    let payload = encode_request("events.subscribe", None, credential)?;
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|error| format!("write: {error}"))?;

    let mut reader = BufReader::new(stream);
    let ack = read_line_until_available(&mut reader, stop)?
        .ok_or_else(|| "event stream closed before acknowledgement".to_owned())?;
    let response: Value =
        serde_json::from_str(&ack).map_err(|error| format!("parse ack: {error}"))?;
    if let Some(error) = response.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("event subscription rejected");
        return Err(message.to_owned());
    }
    if response
        .get("result")
        .and_then(|result| result.get("subscribed"))
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err("server returned an invalid event subscription acknowledgement".to_owned());
    }
    Ok(reader)
}

fn read_line_until_available(
    reader: &mut BufReader<ClientTransport>,
    stop: &AtomicBool,
) -> Result<Option<String>, String> {
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(line)),
            Err(error) if is_timeout(&error) => continue,
            Err(error) => return Err(format!("read: {error}")),
        }
    }
}

fn parse_server_event(line: &str) -> Option<ServerEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("jsonrpc")?.as_str()? != "2.0" || value.get("method")?.as_str()? != "events.event"
    {
        return None;
    }
    let mut event: ServerEvent = serde_json::from_value(value.get("params")?.clone()).ok()?;
    event.server.clear();
    event.generation = 0;
    Some(event)
}

/// Accept only the first or next contiguous event sequence on one stream.
/// Duplicate and stale notifications are harmless; a forward gap means the
/// client must reconnect and refresh its full task snapshot because the server
/// does not provide replay.
fn record_event_sequence(
    last_sequence: &mut Option<u64>,
    sequence: u64,
) -> Result<bool, (u64, u64)> {
    let Some(previous) = *last_sequence else {
        *last_sequence = Some(sequence);
        return Ok(true);
    };
    if sequence == previous {
        return Ok(false);
    }
    if sequence == previous.saturating_add(1) {
        *last_sequence = Some(sequence);
        return Ok(true);
    }
    if sequence > previous {
        return Err((previous.saturating_add(1), sequence));
    }
    Ok(false)
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

fn wait_for_stop(stop: &AtomicBool, duration: Duration) -> bool {
    let mut remaining = duration;
    while !remaining.is_zero() {
        if stop.load(Ordering::Acquire) {
            return true;
        }
        let slice = std::cmp::min(remaining, Duration::from_millis(50));
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
    stop.load(Ordering::Acquire)
}

fn encode_request(
    method: &str,
    params: Option<Value>,
    credential: Option<Credential>,
) -> Result<String, String> {
    let mut request = RpcRequest::new(1, method, params);
    if let Some(credential) = credential {
        request = request.with_credential(credential);
    }
    serde_json::to_string(&request).map_err(|_| "could not serialize RPC request".to_owned())
}

#[cfg(test)]
fn peer_is_safe_for_credential(has_credential: bool, peer: SocketAddr) -> bool {
    !has_credential || peer.ip().is_loopback()
}

impl RpcResult {
    pub fn ok(result: Value) -> Self {
        Self {
            success: true,
            result: Some(result),
            error: None,
        }
    }
    pub fn err(message: String) -> Self {
        Self {
            success: false,
            result: None,
            error: Some(message),
        }
    }

    fn into_result(self) -> Result<Value, String> {
        if self.success {
            self.result
                .ok_or_else(|| "server returned no result".to_owned())
        } else {
            Err(self
                .error
                .unwrap_or_else(|| "unknown server error".to_owned()))
        }
    }
}

/// Call a JSON-RPC method on the server.
pub fn call_rpc(server: &str, method: &str, params: Option<Value>, timeout_ms: u64) -> RpcResult {
    call_rpc_with(
        server,
        method,
        params,
        timeout_ms,
        connect_transport,
        credential_store::credential_for_request,
    )
}

fn call_rpc_with<C, F>(
    server: &str,
    method: &str,
    params: Option<Value>,
    timeout_ms: u64,
    connect: C,
    load_credential: F,
) -> RpcResult
where
    C: FnOnce(&str, Duration) -> Result<(ClientTransport, bool), String>,
    F: FnOnce(&str) -> Result<Option<Credential>, String>,
{
    let timeout = std::time::Duration::from_millis(timeout_ms);
    let (mut stream, credential) =
        match connect_authenticated_transport(server, timeout, connect, load_credential) {
            Ok(stream) => stream,
            Err(error) => return RpcResult::err(error),
        };

    let payload = match encode_request(method, params, credential) {
        Ok(p) => p,
        Err(e) => return RpcResult::err(e),
    };

    // Send request
    if let Err(e) = stream.write_all(payload.as_bytes()) {
        return RpcResult::err(format!("write: {e}"));
    }
    if let Err(e) = stream.write_all(b"\n") {
        return RpcResult::err(format!("newline: {e}"));
    }
    if let Err(e) = stream.flush() {
        return RpcResult::err(format!("flush: {e}"));
    }

    // Read response
    let reader = BufReader::new(stream);
    let line = match reader.lines().next() {
        Some(Ok(l)) => l,
        Some(Err(e)) => return RpcResult::err(format!("read: {e}")),
        None => return RpcResult::err("no response".to_owned()),
    };

    // Parse response
    match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(response) => {
            if let Some(err) = response.get("error") {
                if let Some(code) = err.get("code").and_then(|c| c.as_i64()) {
                    let message = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error");
                    RpcResult::err(format!("[{}] {}", code, message))
                } else {
                    RpcResult::err("missing error code".to_owned())
                }
            } else {
                RpcResult::ok(response.get("result").cloned().unwrap_or(Value::Null))
            }
        }
        Err(e) => RpcResult::err(format!("parse: {e}")),
    }
}

/// Call server.version and return the protocol version string.
pub fn server_version(server: &str, timeout_ms: u64) -> Result<String, String> {
    call_rpc(server, "server.version", None, timeout_ms)
        .into_result()?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "server returned an invalid protocol version".to_owned())
}

/// Call task.list and return task items.
pub fn task_list(server: &str, timeout_ms: u64) -> Result<Vec<Value>, String> {
    match call_rpc(server, "task.list", None, timeout_ms).into_result()? {
        Value::Array(tasks) => Ok(tasks),
        _ => Err("server returned an invalid task list".to_owned()),
    }
}

/// Call task.get and return a single task.
pub fn task_get(server: &str, task_id: &str, timeout_ms: u64) -> Result<Value, String> {
    let params = serde_json::json!({"id": task_id});
    call_rpc(server, "task.get", Some(params), timeout_ms).into_result()
}

/// Call task.create and return the created task.
pub fn task_create(
    server: &str,
    id: &str,
    source: &str,
    destination: &str,
    timeout_ms: u64,
) -> Result<Value, String> {
    let params = serde_json::json!({
        "id": id,
        "source": source,
        "destination": destination,
    });
    call_rpc(server, "task.create", Some(params), timeout_ms).into_result()
}

pub fn ftp_transfer_preview_available(route: &RpcRoute) -> Result<bool, String> {
    let capabilities = route.call("server.capabilities", None, 5000)?;
    Ok(
        capabilities["ftp"]["transfer_preview"].as_bool() == Some(true)
            || capabilities["ftp"]["transfer"].as_bool() == Some(true),
    )
}

pub fn validate_ftp_authentication(
    route: &RpcRoute,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<(), String> {
    match (username, password) {
        (None, None) => Ok(()),
        (Some(_), Some(_)) if route.verified_tls() => Ok(()),
        (Some(_), Some(_)) => Err("FTP password submission requires verified TLS.".to_owned()),
        _ => Err("FTP username and password must be supplied together.".to_owned()),
    }
}

pub struct FtpCreateInput<'a> {
    pub id: &'a str,
    pub destination: &'a str,
    pub source_url: &'a str,
    pub path_mode: &'a str,
    pub username: Option<&'a str>,
    pub password: Option<&'a str>,
}

pub fn task_create_ftp(
    route: &RpcRoute,
    input: FtpCreateInput<'_>,
    timeout_ms: u64,
) -> Result<Value, String> {
    validate_ftp_authentication(route, input.username, input.password)?;
    let authentication = match (input.username, input.password) {
        (None, None) => serde_json::json!({"kind":"anonymous"}),
        (Some(username), Some(password)) => {
            serde_json::json!({"kind":"password","username":username,"password":password})
        }
        _ => unreachable!("FTP authentication was validated before serialization"),
    };
    let params = serde_json::json!({
        "version": 1,
        "id": input.id,
        "destination": input.destination,
        "source": {
            "kind": "ftp",
            "source_url": input.source_url,
            "security": "plain",
            "path_mode": input.path_mode,
            "authentication": authentication,
        }
    });
    let params = CreateTransferRequest::normalize_client(&params).map_err(|error| error.message)?;
    if !ftp_transfer_preview_available(route)? {
        return Err("FTP transfer preview is not enabled on this Server.".to_owned());
    }
    route.call("task.create_transfer", Some(params), timeout_ms)
}

/// Call task.queue to queue a task.
pub fn task_queue(server: &str, task_id: &str, timeout_ms: u64) -> Result<bool, String> {
    let params = serde_json::json!({"id": task_id});
    expect_bool(call_rpc(server, "task.queue", Some(params), timeout_ms))
}

/// Call task.start to start the next queued task.
pub fn task_start(server: &str, timeout_ms: u64) -> Result<String, String> {
    call_rpc(server, "task.start", None, timeout_ms)
        .into_result()?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "server returned an invalid task ID".to_owned())
}

/// Call task.pause to pause a task.
pub fn task_pause(server: &str, task_id: &str, timeout_ms: u64) -> Result<bool, String> {
    let params = serde_json::json!({"id": task_id});
    expect_bool(call_rpc(server, "task.pause", Some(params), timeout_ms))
}

/// Call task.resume to resume a task.
pub fn task_resume(server: &str, task_id: &str, timeout_ms: u64) -> Result<bool, String> {
    let params = serde_json::json!({"id": task_id});
    expect_bool(call_rpc(server, "task.resume", Some(params), timeout_ms))
}

/// Call task.remove to remove a task.
pub fn task_remove(server: &str, task_id: &str, timeout_ms: u64) -> Result<bool, String> {
    let params = serde_json::json!({"id": task_id});
    expect_bool(call_rpc(server, "task.remove", Some(params), timeout_ms))
}

fn expect_bool(result: RpcResult) -> Result<bool, String> {
    result
        .into_result()?
        .as_bool()
        .ok_or_else(|| "server returned an invalid boolean result".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::generate_simple_self_signed;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection};
    use std::cell::Cell;
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    struct TestTlsServer {
        address: String,
        certificate: CertificateDer<'static>,
        request: JoinHandle<Option<Value>>,
    }

    impl TestTlsServer {
        fn start(certificate_name: &str, response: Option<Value>) -> Self {
            let generated = generate_simple_self_signed(vec![certificate_name.to_owned()]).unwrap();
            let certificate = generated.cert.der().clone();
            let key =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
            let config = StdArc::new(
                ServerConfig::builder()
                    .with_no_client_auth()
                    .with_single_cert(vec![certificate.clone()], key)
                    .unwrap(),
            );
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("tls://localhost:{}", listener.local_addr().unwrap().port());
            let request = thread::spawn(move || {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let connection = ServerConnection::new(config).unwrap();
                let mut reader = BufReader::new(StreamOwned::new(connection, socket));
                let mut line = String::new();
                if reader.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if let Some(response) = response {
                    writeln!(reader.get_mut(), "{response}").unwrap();
                    reader.get_mut().flush().unwrap();
                }
                Some(serde_json::from_str(&line).unwrap())
            });
            Self {
                address,
                certificate,
                request,
            }
        }

        fn finish(self) -> Option<Value> {
            self.request.join().unwrap()
        }
    }

    struct TestTlsSequence {
        address: String,
        certificate: CertificateDer<'static>,
        requests: JoinHandle<Vec<Value>>,
    }

    impl TestTlsSequence {
        fn start(certificate_name: &str, responses: Vec<Value>) -> Self {
            let generated = generate_simple_self_signed(vec![certificate_name.to_owned()]).unwrap();
            let certificate = generated.cert.der().clone();
            let key =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
            let config = StdArc::new(
                ServerConfig::builder()
                    .with_no_client_auth()
                    .with_single_cert(vec![certificate.clone()], key)
                    .unwrap(),
            );
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!(
                "tls://{certificate_name}:{}",
                listener.local_addr().unwrap().port()
            );
            let requests = thread::spawn(move || {
                let mut requests = Vec::new();
                for response in responses {
                    let (socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    socket
                        .set_write_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let connection = ServerConnection::new(StdArc::clone(&config)).unwrap();
                    let mut reader = BufReader::new(StreamOwned::new(connection, socket));
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    requests.push(serde_json::from_str(&line).unwrap());
                    writeln!(reader.get_mut(), "{response}").unwrap();
                    reader.get_mut().flush().unwrap();
                }
                requests
            });
            Self {
                address,
                certificate,
                requests,
            }
        }

        fn finish(self) -> Vec<Value> {
            self.requests.join().unwrap()
        }
    }

    fn client_config_with_root(
        certificate: Option<CertificateDer<'static>>,
    ) -> StdArc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        if let Some(certificate) = certificate {
            roots.add(certificate).unwrap();
        }
        StdArc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    fn start_plain_server() -> (String, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let received = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).unwrap();
            bytes
        });
        (address, received)
    }

    #[test]
    fn rpc_result_ok_serializes() {
        let result = RpcResult::ok(serde_json::json!({"tasks": []}));
        assert!(result.success);
        assert!(!result.error.is_some());
    }

    #[test]
    fn rpc_result_err_serializes() {
        let result = RpcResult::err("test error".to_owned());
        assert!(!result.success);
        assert_eq!(result.error, Some("test error".to_owned()));
    }

    #[test]
    fn call_timeout_configures_stream() {
        // We can't actually test with a real server without one running,
        // but this test verifies the function signature is correct.
        let _ = call_rpc("127.0.0.1:1", "server.version", None, 1000);
    }

    #[test]
    fn ftp_preview_capability_requires_an_explicit_server_boolean() {
        let preview = TestTlsServer::start(
            "127.0.0.1",
            Some(serde_json::json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"ftp":{"transfer":false,"transfer_preview":true}}
            })),
        );
        let route = RpcRoute::managed_tls(
            preview.address.replace("tls://localhost:", "127.0.0.1:"),
            "a".repeat(64),
            preview.certificate.as_ref().to_vec(),
        )
        .unwrap();
        assert!(ftp_transfer_preview_available(&route).unwrap());
        assert_eq!(preview.finish().unwrap()["method"], "server.capabilities");

        let accepted_transfer = TestTlsServer::start(
            "127.0.0.1",
            Some(serde_json::json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"ftp":{"transfer":true,"transfer_preview":false}}
            })),
        );
        let route = RpcRoute::managed_tls(
            accepted_transfer
                .address
                .replace("tls://localhost:", "127.0.0.1:"),
            "d".repeat(64),
            accepted_transfer.certificate.as_ref().to_vec(),
        )
        .unwrap();
        assert!(ftp_transfer_preview_available(&route).unwrap());
        accepted_transfer.finish().unwrap();

        let unavailable = TestTlsServer::start(
            "127.0.0.1",
            Some(serde_json::json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"ftp":{"transfer":false}}
            })),
        );
        let route = RpcRoute::managed_tls(
            unavailable
                .address
                .replace("tls://localhost:", "127.0.0.1:"),
            "b".repeat(64),
            unavailable.certificate.as_ref().to_vec(),
        )
        .unwrap();
        assert!(!ftp_transfer_preview_available(&route).unwrap());
        unavailable.finish().unwrap();
    }

    #[test]
    fn ftp_password_preflight_rejects_plaintext_before_any_rpc() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let route = RpcRoute::external(listener.local_addr().unwrap().to_string());
        let result = validate_ftp_authentication(&route, Some("user"), Some("password"));
        assert!(result.unwrap_err().contains("verified TLS"));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(validate_ftp_authentication(&route, None, None).is_ok());
        assert!(validate_ftp_authentication(&route, Some("user"), None).is_err());
    }

    #[test]
    fn password_ftp_uses_verified_tls_and_a_separate_versioned_authentication_object() {
        let fixture = TestTlsSequence::start(
            "127.0.0.1",
            vec![
                serde_json::json!({
                    "jsonrpc":"2.0", "id":1,
                    "result":{"ftp":{"transfer":false,"transfer_preview":true}}
                }),
                serde_json::json!({
                    "jsonrpc":"2.0", "id":2,
                    "result":{"state":"Created","id":"task-1"}
                }),
            ],
        );
        let route = RpcRoute::managed_tls(
            fixture.address.strip_prefix("tls://").unwrap().to_owned(),
            "c".repeat(64),
            fixture.certificate.as_ref().to_vec(),
        )
        .unwrap();
        let task = task_create_ftp(
            &route,
            FtpCreateInput {
                id: "task-1",
                destination: "/downloads/file.zip",
                source_url: "ftp://example.com/pub/file.zip",
                path_mode: "login_relative",
                username: Some("user"),
                password: Some("password"),
            },
            1000,
        )
        .unwrap();
        assert_eq!(task["id"], "task-1");
        let requests = fixture.finish();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], "server.capabilities");
        assert_eq!(requests[1]["method"], "task.create_transfer");
        assert_eq!(requests[1]["params"]["version"], 1);
        assert_eq!(requests[1]["params"]["destination"], "/downloads/file.zip");
        assert_eq!(requests[1]["params"]["source"]["kind"], "ftp");
        assert_eq!(
            requests[1]["params"]["source"]["path_mode"],
            "login_relative"
        );
        assert_eq!(
            requests[1]["params"]["source"]["source_url"],
            "ftp://example.com/pub/file.zip"
        );
        assert_eq!(
            requests[1]["params"]["source"]["authentication"],
            serde_json::json!({
                "kind":"password", "username":"user", "password":"password"
            })
        );
    }

    #[test]
    fn parses_plain_and_tls_transport_addresses() {
        assert_eq!(
            parse_transport_address("127.0.0.1:39100").unwrap(),
            TransportAddress::Plain {
                authority: "127.0.0.1:39100".to_owned()
            }
        );
        assert_eq!(
            parse_transport_address("tls://example.com:443").unwrap(),
            TransportAddress::Tls {
                authority: "example.com:443".to_owned(),
                server_name: "example.com".to_owned()
            }
        );
        assert_eq!(
            parse_transport_address("tls://[::1]:39100").unwrap(),
            TransportAddress::Tls {
                authority: "[::1]:39100".to_owned(),
                server_name: "::1".to_owned()
            }
        );
        for address in [
            "",
            "https://example.com:443",
            "tls://example.com",
            "tls://example.com:0",
            "::1:39100",
        ] {
            assert!(parse_transport_address(address).is_err(), "{address}");
        }
    }

    #[test]
    fn parses_event_notification_and_ignores_other_lines() {
        let line = r#"{"jsonrpc":"2.0","method":"events.event","params":{"server":"forged","generation":999,"sequence":4,"event":"task.created","data":{"task_id":"t1"}}}"#;
        let event = parse_server_event(line).expect("event notification should parse");
        assert_eq!(event.server, "");
        assert_eq!(event.generation, 0);
        assert_eq!(event.sequence, 4);
        assert_eq!(event.event, "task.created");
        assert_eq!(event.data["task_id"], "t1");
        assert!(parse_server_event(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
    }

    #[test]
    fn event_sequence_requires_contiguous_forward_progress() {
        let mut last = None;
        assert_eq!(record_event_sequence(&mut last, 4), Ok(true));
        assert_eq!(record_event_sequence(&mut last, 4), Ok(false));
        assert_eq!(record_event_sequence(&mut last, 5), Ok(true));
        assert_eq!(record_event_sequence(&mut last, 3), Ok(false));
        assert_eq!(record_event_sequence(&mut last, 7), Err((6, 7)));
    }

    #[test]
    fn ordinary_and_event_requests_encode_protocol_credentials() {
        let task = encode_request(
            "task.list",
            None,
            Some(Credential::Bearer {
                token: "test-token".to_owned(),
            }),
        )
        .unwrap();
        let task: Value = serde_json::from_str(&task).unwrap();
        assert_eq!(task["method"], "task.list");
        assert_eq!(task["credential"]["Bearer"]["token"], "test-token");

        let event = encode_request(
            "events.subscribe",
            None,
            Some(Credential::ApiKey {
                key: "test-key".to_owned(),
            }),
        )
        .unwrap();
        let event: Value = serde_json::from_str(&event).unwrap();
        assert_eq!(event["method"], "events.subscribe");
        assert_eq!(event["credential"]["ApiKey"]["key"], "test-key");

        let anonymous: Value =
            serde_json::from_str(&encode_request("server.version", None, None).unwrap()).unwrap();
        assert!(anonymous["credential"].is_null());
    }

    #[test]
    fn trusted_tls_allows_rpc_and_event_credentials() {
        let rpc_server = TestTlsServer::start(
            "localhost",
            Some(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"ok":true}})),
        );
        let rpc_config = client_config_with_root(Some(rpc_server.certificate.clone()));
        let rpc = call_rpc_with(
            &rpc_server.address,
            "server.version",
            None,
            2000,
            |address, timeout| {
                connect_transport_with_tls_config(address, timeout, || Ok(rpc_config))
            },
            |_| {
                Ok(Some(Credential::Bearer {
                    token: "rpc-secret".to_owned(),
                }))
            },
        );
        assert!(rpc.success, "{:?}", rpc.error);
        assert_eq!(rpc.result.unwrap()["ok"], true);
        let request = rpc_server.finish().unwrap();
        assert_eq!(request["method"], "server.version");
        assert_eq!(request["credential"]["Bearer"]["token"], "rpc-secret");

        let event_server = TestTlsServer::start(
            "localhost",
            Some(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"subscribed":true}})),
        );
        let event_config = client_config_with_root(Some(event_server.certificate.clone()));
        let stopped = AtomicBool::new(false);
        let reader = connect_event_stream_with(
            &event_server.address,
            &stopped,
            |address, timeout| {
                connect_transport_with_tls_config(address, timeout, || Ok(event_config))
            },
            |_| {
                Ok(Some(Credential::ApiKey {
                    key: "event-secret".to_owned(),
                }))
            },
        );
        assert!(reader.is_ok(), "{:?}", reader.err());
        let request = event_server.finish().unwrap();
        assert_eq!(request["method"], "events.subscribe");
        assert_eq!(request["credential"]["ApiKey"]["key"], "event-secret");
    }

    #[test]
    fn untrusted_tls_fails_before_loading_rpc_credential() {
        let server = TestTlsServer::start("localhost", None);
        let config = client_config_with_root(None);
        let credential_loaded = Cell::new(false);
        let result = call_rpc_with(
            &server.address,
            "server.version",
            None,
            2000,
            |address, timeout| connect_transport_with_tls_config(address, timeout, || Ok(config)),
            |_| {
                credential_loaded.set(true);
                Ok(Some(Credential::Bearer {
                    token: "must-not-send".to_owned(),
                }))
            },
        );
        assert!(!result.success);
        assert!(result.error.unwrap().contains("TLS handshake failed"));
        assert!(!credential_loaded.get());
        assert!(server.finish().is_none());
    }

    #[test]
    fn managed_pin_protects_rpc_and_each_event_connection() {
        let token = "ab".repeat(32);
        let rpc = TestTlsServer::start(
            "127.0.0.1",
            Some(serde_json::json!({"jsonrpc":"2.0","id":1,"result":"1"})),
        );
        let endpoint = rpc.address.replace("tls://localhost:", "127.0.0.1:");
        let route =
            RpcRoute::managed_tls(endpoint, token.clone(), rpc.certificate.to_vec()).unwrap();
        assert_eq!(route.call("server.version", None, 2000).unwrap(), "1");
        assert_eq!(
            rpc.finish().unwrap()["credential"]["Bearer"]["token"],
            token
        );
        let events = TestTlsServer::start(
            "127.0.0.1",
            Some(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"subscribed":true}})),
        );
        let endpoint = events.address.replace("tls://localhost:", "127.0.0.1:");
        let event_route =
            RpcRoute::managed_tls(endpoint, token.clone(), events.certificate.to_vec()).unwrap();
        assert!(event_route.event_stream(&AtomicBool::new(false)).is_ok());
        assert_eq!(
            events.finish().unwrap()["credential"]["Bearer"]["token"],
            token
        );
        // A reconnect resolving a new endpoint must also use its new certificate.
        let replacement = TestTlsServer::start("127.0.0.1", None);
        let mut stale = route;
        stale.server = replacement.address.replace("localhost", "127.0.0.1");
        assert!(stale.event_stream(&AtomicBool::new(false)).is_err());
        assert!(replacement.finish().is_none());
    }

    #[test]
    fn wrong_managed_pin_fails_before_loading_or_sending_rpc_payload() {
        let original = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let replacement = TestTlsServer::start("127.0.0.1", None);
        let config = managed_tls::client_config(original.cert.der().to_vec()).unwrap();
        let loaded = Cell::new(false);
        let result = call_rpc_with(
            &replacement.address.replace("localhost", "127.0.0.1"),
            "future.secret.submission",
            Some(serde_json::json!({"password":"origin-password-sentinel"})),
            2000,
            |address, timeout| connect_transport_with_tls_config(address, timeout, || Ok(config)),
            |_| {
                loaded.set(true);
                Ok(Some(Credential::Bearer {
                    token: "must-not-send".to_owned(),
                }))
            },
        );
        assert!(!result.success);
        assert!(!loaded.get());
        assert!(replacement.finish().is_none());
    }

    #[test]
    fn same_endpoint_certificate_rotation_rejects_old_rpc_and_event_routes() {
        let first = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let next = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let first_der = first.cert.der().to_vec();
        let next_der = next.cert.der().to_vec();
        let configs: Vec<_> = [first, next]
            .into_iter()
            .map(|identity| {
                Arc::new(
                    ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
                        .with_no_client_auth()
                        .with_single_cert(
                            vec![identity.cert.der().clone()],
                            PrivatePkcs8KeyDer::from(identity.key_pair.serialize_der()).into(),
                        )
                        .unwrap(),
                )
            })
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let requests = thread::spawn(move || {
            let mut requests = Vec::new();
            // The endpoint stays fixed while its serving identity changes.
            for index in [0, 1, 1, 1, 1] {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut stream = StreamOwned::new(
                    ServerConnection::new(configs[index].clone()).unwrap(),
                    socket,
                );
                let mut line = String::new();
                if BufReader::new(&mut stream).read_line(&mut line).is_err() {
                    assert!(
                        line.is_empty(),
                        "a rejected TLS connection yielded application bytes"
                    );
                    continue;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = if request["method"] == "events.subscribe" {
                    serde_json::json!({"subscribed":true})
                } else {
                    serde_json::json!("1")
                };
                writeln!(
                    stream,
                    "{}",
                    serde_json::json!({"jsonrpc":"2.0","id":1,"result":result})
                )
                .unwrap();
                requests.push(request);
            }
            requests
        });
        let old = RpcRoute::managed_tls(endpoint.clone(), "aa".repeat(32), first_der).unwrap();
        assert_eq!(old.call("server.version", None, 2000).unwrap(), "1");
        assert!(
            old.call(
                "future.secret.submission",
                Some(serde_json::json!({"password":"origin-password-sentinel"})),
                2000
            )
            .is_err()
        );
        assert!(old.event_stream(&AtomicBool::new(false)).is_err());
        let fresh = RpcRoute::managed_tls(endpoint, "bb".repeat(32), next_der).unwrap();
        assert_eq!(fresh.call("server.version", None, 2000).unwrap(), "1");
        assert!(fresh.event_stream(&AtomicBool::new(false)).is_ok());
        let requests = requests.join().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[0]["credential"]["Bearer"]["token"],
            "aa".repeat(32)
        );
        for request in &requests[1..] {
            assert_eq!(request["credential"]["Bearer"]["token"], "bb".repeat(32));
            assert!(!request.to_string().contains("origin-password-sentinel"));
        }
    }

    #[test]
    fn managed_tls_never_falls_back_to_a_plaintext_replacement() {
        let (address, received) = start_plain_server();
        let original = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let token = "cd".repeat(32);
        let route =
            RpcRoute::managed_tls(address, token.clone(), original.cert.der().to_vec()).unwrap();
        assert!(
            route
                .call(
                    "future.secret.submission",
                    Some(serde_json::json!({"password":"origin-password-sentinel"})),
                    500
                )
                .is_err()
        );
        let bytes = received.join().unwrap();
        assert!(!bytes.is_empty());
        let captured = String::from_utf8_lossy(&bytes);
        assert!(!captured.contains(&token));
        assert!(!captured.contains("origin-password-sentinel"));
        assert!(!captured.contains("future.secret.submission"));
    }

    #[test]
    fn incomplete_and_trickling_tls_handshakes_do_not_load_credentials() {
        for trickle in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("tls://127.0.0.1:{}", listener.local_addr().unwrap().port());
            let captured = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut bytes = [0; 4096];
                let length = socket.read(&mut bytes).unwrap();
                let mut captured = bytes[..length].to_vec();
                socket.write_all(&[22, 3, 3, 16, 0, 2]).unwrap();
                if trickle {
                    for _ in 0..200 {
                        if socket.write_all(&[0]).is_err() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                let _ = socket.read_to_end(&mut captured);
                captured
            });
            let loaded = Cell::new(false);
            let before = Instant::now();
            let result = call_rpc_with(
                &address,
                "future.secret.submission",
                Some(serde_json::json!({"password":"origin-password-sentinel"})),
                100,
                |address, timeout| {
                    connect_transport_with_tls_config(address, timeout, || {
                        Ok(client_config_with_root(None))
                    })
                },
                |_| {
                    loaded.set(true);
                    Ok(Some(Credential::Bearer {
                        token: "must-not-send".to_owned(),
                    }))
                },
            );
            assert!(!result.success);
            assert!(
                !loaded.get(),
                "an incomplete handshake was classified as verified"
            );
            assert!(before.elapsed() < Duration::from_millis(800));
            let captured = String::from_utf8_lossy(&captured.join().unwrap()).into_owned();
            assert!(!captured.contains("origin-password-sentinel"));
            assert!(!captured.contains("future.secret.submission"));
            assert!(!captured.contains("must-not-send"));
        }
    }

    #[test]
    fn wrong_tls_hostname_fails_before_loading_event_credential() {
        let server = TestTlsServer::start("elsewhere.example", None);
        let config = client_config_with_root(Some(server.certificate.clone()));
        let credential_loaded = Cell::new(false);
        let stopped = AtomicBool::new(false);
        let result = connect_event_stream_with(
            &server.address,
            &stopped,
            |address, timeout| connect_transport_with_tls_config(address, timeout, || Ok(config)),
            |_| {
                credential_loaded.set(true);
                Ok(Some(Credential::ApiKey {
                    key: "must-not-send".to_owned(),
                }))
            },
        );
        assert!(result.err().unwrap().contains("TLS handshake failed"));
        assert!(!credential_loaded.get());
        assert!(server.finish().is_none());
    }

    #[test]
    fn credential_gate_rejects_rpc_and_event_requests_before_writing() {
        let (rpc_address, rpc_received) = start_plain_server();
        let rpc = call_rpc_with(
            &rpc_address,
            "server.version",
            None,
            2000,
            |address, timeout| {
                connect_transport(address, timeout).map(|(stream, _)| (stream, false))
            },
            |_| {
                Ok(Some(Credential::Bearer {
                    token: "must-not-send".to_owned(),
                }))
            },
        );
        assert!(!rpc.success);
        assert!(rpc.error.unwrap().contains("credentials can only be sent"));
        assert!(rpc_received.join().unwrap().is_empty());

        let (event_address, event_received) = start_plain_server();
        let stopped = AtomicBool::new(false);
        let result = connect_event_stream_with(
            &event_address,
            &stopped,
            |address, timeout| {
                connect_transport(address, timeout).map(|(stream, _)| (stream, false))
            },
            |_| {
                Ok(Some(Credential::ApiKey {
                    key: "must-not-send".to_owned(),
                }))
            },
        );
        assert!(
            result
                .err()
                .unwrap()
                .contains("credentials can only be sent")
        );
        assert!(event_received.join().unwrap().is_empty());
    }

    #[test]
    fn credential_destination_must_be_an_actual_loopback_peer() {
        assert!(peer_is_safe_for_credential(
            true,
            "127.4.5.6:39100".parse().unwrap()
        ));
        assert!(peer_is_safe_for_credential(
            true,
            "[::1]:39100".parse().unwrap()
        ));
        assert!(!peer_is_safe_for_credential(
            true,
            "192.168.1.5:39100".parse().unwrap()
        ));
        assert!(peer_is_safe_for_credential(
            false,
            "192.168.1.5:39100".parse().unwrap()
        ));
    }

    #[test]
    fn stopped_subscription_rejects_later_emission() {
        let control = SubscriptionControl::default();
        let emitted = std::cell::Cell::new(0);
        assert!(control.run_if_active(|| emitted.set(emitted.get() + 1)));
        control.stop();
        assert!(!control.run_if_active(|| emitted.set(emitted.get() + 1)));
        assert_eq!(emitted.get(), 1);
    }

    #[test]
    fn event_status_serializes_local_generation() {
        let status = EventStreamStatus {
            server: "localhost:39100".to_owned(),
            generation: 7,
            connected: true,
            error: None,
            resync_required: false,
        };
        let value = serde_json::to_value(status).unwrap();
        assert_eq!(value["generation"], 7);
    }
}

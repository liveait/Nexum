//! Nexum TCP server with configuration support.

mod download_confinement;
mod download_namespace;
mod ftp_attempt;
mod ftp_recovery;
mod managed;
mod origin_credentials;
mod orphan_scan;
#[cfg(test)]
mod recovery_readiness_tests;
mod request_framing;
mod shutdown;
mod torrent_inspection;

#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/support/ftp_producer.rs"]
mod ftp_producer;

use download_confinement::{
    BARE_FILE_NAME_MAX_BYTES, DestinationRejection, DownloadConfinement, allocate_unique_name,
    parse_bare_file_name, reserved_paths,
};
use download_namespace::{
    DownloadNamespace, FtpProtectionSnapshot, HttpNamespaceLease, HttpNamespaceProbe,
    LegacyHttpMutation, NamespaceConflict,
};
use nexum_core::{
    Core,
    ftp_publication::FtpRecoveryCandidate,
    nexum_domain::TaskId,
    nexum_engine::{
        CompletionContext, cleanup_completion_partial, clear_completion, completion_receipt_path,
        has_pending_completion, remove_resumable_files, resumable_partial_progress,
    },
    nexum_engine::{
        EngineError, EngineTaskState, HttpTransferControl, TransferSessionFactory,
        TransferSessionRequest, start_transfer_session,
    },
    nexum_resolver::ResolveKind,
    nexum_scheduler::{BandwidthPolicyKind, SchedulerConfig},
    nexum_storage::StoredTask,
    nexum_storage::{SqliteRepository, TaskRepository},
    nexum_task::TaskState,
};
use nexum_protocol::{
    Credential, EventBuffer, EventEnvelope, EventNotification, RateLimit, RpcDispatcher,
    RpcErrorObject, RpcRequest, RpcResponse, TlsConfig, parse_request, serialize_response,
};
use request_framing::{BoundedLine, read_bounded_line};
use rustls::{ServerConnection, StreamOwned};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

enum Transport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

#[derive(Clone)]
struct SharedStream(Arc<Mutex<Transport>>);

impl SharedStream {
    fn plain(stream: TcpStream) -> Self {
        Self(Arc::new(Mutex::new(Transport::Plain(stream))))
    }

    fn tls(stream: StreamOwned<ServerConnection, TcpStream>) -> Self {
        Self(Arc::new(Mutex::new(Transport::Tls(Box::new(stream)))))
    }

    fn is_tls(&self) -> bool {
        matches!(
            *self.0.lock().expect("stream mutex poisoned"),
            Transport::Tls(_)
        )
    }

    fn complete_handshake(&self) -> io::Result<()> {
        let mut locked = self
            .0
            .lock()
            .map_err(|_| io::Error::other("stream mutex poisoned"))?;
        if let Transport::Tls(stream) = &mut *locked {
            stream.conn.complete_io(&mut stream.sock)?;
        }
        Ok(())
    }

    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        let locked = self
            .0
            .lock()
            .map_err(|_| io::Error::other("stream mutex poisoned"))?;
        match &*locked {
            Transport::Plain(stream) => stream.set_write_timeout(Some(timeout)),
            Transport::Tls(stream) => stream.sock.set_write_timeout(Some(timeout)),
        }
    }
}

impl Read for SharedStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut locked = self
            .0
            .lock()
            .map_err(|_| io::Error::other("stream mutex poisoned"))?;
        match &mut *locked {
            Transport::Plain(stream) => stream.read(buffer),
            Transport::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for SharedStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut locked = self
            .0
            .lock()
            .map_err(|_| io::Error::other("stream mutex poisoned"))?;
        match &mut *locked {
            Transport::Plain(stream) => stream.write(buffer),
            Transport::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut locked = self
            .0
            .lock()
            .map_err(|_| io::Error::other("stream mutex poisoned"))?;
        match &mut *locked {
            Transport::Plain(stream) => stream.flush(),
            Transport::Tls(stream) => stream.flush(),
        }
    }
}

type ServerCore = Core<SqliteRepository>;
type CompletionReconciler =
    fn(&HttpTransfer) -> Result<nexum_core::nexum_domain::Progress, EngineError>;
const DATABASE_FILE: &str = "nexum.sqlite";
const LOCK_FILE: &str = "nexum.lock";

struct ServerState {
    namespace: DownloadNamespace,
    worker_leases: HashMap<TaskId, HttpNamespaceLease>,
    queued_namespace_errors: HashMap<TaskId, String>,
    ftp: ftp_recovery::FtpRecoveryWorkers,
    completed_cleanup: HashSet<TaskId>,
    core: ServerCore,
    origins: Arc<origin_credentials::Coordinator>,
    // Workers retain the lock along with the database until process termination.
    _data_dir_lock: File,
    data_dir: PathBuf,
    /// Resolved once at startup (ADR 0009); shared by every dispatch path.
    confinement: DownloadConfinement,
    active_http: HashMap<TaskId, HttpTransfer>,
    // A stopped worker retains its original cleanup binding until removal
    // commits. Its scheduler slot is settled independently on rejection.
    stopped_http: HashMap<TaskId, HttpTransfer>,
    reconcile_completion: CompletionReconciler,
    pending_completions: HashSet<TaskId>,
    events: EventHub,
    authentication: AuthenticationConfig,
    rate_limiter: Option<RateLimiter>,
    inspections: Arc<torrent_inspection::Inspector>,
}

// Publication workers have independent SQLite reservations. Abort before
// releasing authoritative state on unwind, even when the caller catches panic.
struct ServerGuard<'a>(std::sync::MutexGuard<'a, ServerState>);
impl std::ops::Deref for ServerGuard<'_> {
    type Target = ServerState;
    fn deref(&self) -> &ServerState {
        &self.0
    }
}
impl std::ops::DerefMut for ServerGuard<'_> {
    fn deref_mut(&mut self) -> &mut ServerState {
        &mut self.0
    }
}
impl Drop for ServerGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::abort();
        }
    }
}
trait LockServer {
    fn lock_state(&self) -> ServerGuard<'_>;
}
impl LockServer for Mutex<ServerState> {
    fn lock_state(&self) -> ServerGuard<'_> {
        ServerGuard(self.lock().unwrap_or_else(|_| std::process::abort()))
    }
}

#[derive(Default)]
struct EventHub {
    next_sequence: u64,
    next_subscriber: u64,
    subscribers: HashMap<u64, SyncSender<EventNotification>>,
}

#[derive(Clone)]
struct AuthenticationConfig {
    required: bool,
    credential: Option<Credential>,
}

struct RateLimiter {
    config: RateLimit,
    tokens: f64,
    updated_at: Instant,
}

impl RateLimiter {
    fn new(config: RateLimit, now: Instant) -> Self {
        Self {
            tokens: f64::from(config.burst_size),
            config,
            updated_at: now,
        }
    }

    fn try_acquire(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.updated_at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.config.requests_per_second)
            .min(f64::from(self.config.burst_size));
        self.updated_at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

impl AuthenticationConfig {
    fn from_server_config(config: &ServerConfig) -> Result<Self, String> {
        let credential = config.configured_credential()?;
        if config.require_auth && credential.is_none() {
            return Err(
                "require_auth=true requires auth_scheme and a non-empty auth_token".to_owned(),
            );
        }
        Ok(Self {
            required: config.require_auth,
            credential,
        })
    }

    fn authorize(&self, request: &RpcRequest) -> Result<(), RpcErrorObject> {
        if !self.required {
            return Ok(());
        }
        if self.credential.as_ref().is_some_and(|expected| {
            request
                .credential
                .as_ref()
                .is_some_and(|actual| actual.matches(expected))
        }) {
            Ok(())
        } else {
            Err(RpcErrorObject::unauthorized("authentication required"))
        }
    }

    fn schemes(&self) -> Vec<String> {
        match self.credential.as_ref() {
            Some(Credential::Bearer { .. }) => vec!["Bearer".to_owned()],
            Some(Credential::ApiKey { .. }) => vec!["ApiKey".to_owned()],
            Some(Credential::None) | None => vec!["none".to_owned()],
        }
    }
}

#[derive(Clone)]
struct ConnectionLimiter {
    limit: usize,
    active: Arc<AtomicUsize>,
}

struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl ConnectionLimiter {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn try_acquire(&self) -> Option<ConnectionPermit> {
        loop {
            let active = self.active.load(Ordering::Acquire);
            if active >= self.limit {
                return None;
            }
            if self
                .active
                .compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(ConnectionPermit {
                    active: Arc::clone(&self.active),
                });
            }
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl EventHub {
    fn subscribe(&mut self) -> (u64, Receiver<EventNotification>) {
        let (sender, receiver) = mpsc::sync_channel(256);
        let id = self.next_subscriber;
        self.next_subscriber = self.next_subscriber.saturating_add(1);
        self.subscribers.insert(id, sender);
        (id, receiver)
    }

    fn unsubscribe(&mut self, id: u64) {
        self.subscribers.remove(&id);
    }

    fn publish(&mut self, events: Vec<EventEnvelope>) {
        let mut closed = Vec::new();
        for event in events {
            self.next_sequence = self.next_sequence.saturating_add(1);
            let notification = EventNotification::new(self.next_sequence, event);
            for (&id, sender) in &self.subscribers {
                match sender.try_send(notification.clone()) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                        closed.push(id)
                    }
                }
            }
        }
        closed.sort_unstable();
        closed.dedup();
        for id in closed {
            self.subscribers.remove(&id);
        }
    }

    fn current_sequence(&self) -> u64 {
        self.next_sequence
    }

    #[cfg(test)]
    fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }
}

fn collect_core_events(state: &mut ServerState) {
    let mut buffer = EventBuffer::new();
    buffer.collect_core(&mut state.core);
    state.events.publish(buffer.drain());
}

#[derive(Clone)]
struct HttpTransfer {
    id: TaskId,
    source: String,
    destination: String,
    destination_path: PathBuf,
    partial_path: PathBuf,
    completion_context: CompletionContext,
    control: HttpTransferControl,
    completion: Arc<HttpWorkerCompletion>,
    fallback_progress: Arc<Mutex<nexum_core::nexum_domain::Progress>>,
    // Serializes pause/resume. The revision fences poll samples taken across
    // those operations without making them wait on a session trait call.
    pause_resume: Arc<Mutex<u64>>,
    remove_requested: Arc<AtomicBool>,
    recovery_only: bool,
    session_factory: Option<Arc<dyn TransferSessionFactory>>,
}

impl HttpTransfer {
    fn is_current(&self, state: &ServerState) -> bool {
        state.active_http.get(&self.id).is_some_and(|active| {
            Arc::ptr_eq(&self.completion, &active.completion)
                && !active.remove_requested.load(Ordering::Acquire)
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpWorkerOutcome {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Default)]
struct HttpWorkerCompletion {
    #[cfg(test)]
    before_cleanup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    outcome: Mutex<Option<HttpWorkerOutcome>>,
    wake: Condvar,
}

impl HttpWorkerCompletion {
    fn finish(&self, outcome: HttpWorkerOutcome) {
        let mut stored = self
            .outcome
            .lock()
            .expect("HTTP worker completion mutex poisoned");
        *stored = Some(outcome);
        self.wake.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Option<HttpWorkerOutcome> {
        let mut stored = self
            .outcome
            .lock()
            .expect("HTTP worker completion mutex poisoned");
        if stored.is_none() {
            let (guard, result) = self
                .wake
                .wait_timeout(stored, timeout)
                .expect("HTTP worker completion mutex poisoned while waiting");
            stored = guard;
            if result.timed_out() && stored.is_none() {
                return None;
            }
        }
        *stored
    }
}

const PROGRESS_MIN_BYTES: u64 = 1024 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
// A stalled read breaks on the engine's inactivity timeout (a few seconds) and
// a cancel is observed at the next read boundary, so a worker that is not going
// to stop within this window is stuck, not merely slow.
const HTTP_CONTROL_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

fn resumable_partial_path(destination: &Path) -> PathBuf {
    let file_name = destination
        .file_name()
        .expect("checked destination has a file name")
        .to_string_lossy();
    destination.with_file_name(format!(".{file_name}.nexum.part"))
}

#[derive(Default)]
#[allow(dead_code)]
struct ProgressReporter {
    last_persisted_bytes: u64,
    last_persisted_at: Option<Instant>,
}

impl ProgressReporter {
    fn should_persist(&self, progress: &nexum_core::nexum_domain::Progress) -> bool {
        self.last_persisted_at.is_none()
            || progress
                .downloaded_bytes
                .saturating_sub(self.last_persisted_bytes)
                >= PROGRESS_MIN_BYTES
            || self
                .last_persisted_at
                .is_some_and(|instant| instant.elapsed() >= PROGRESS_MIN_INTERVAL)
    }

    #[allow(dead_code)]
    fn record(&mut self, progress: &nexum_core::nexum_domain::Progress) {
        self.last_persisted_bytes = progress.downloaded_bytes;
        self.last_persisted_at = Some(Instant::now());
    }
}

/// Server configuration loaded from a simple config file or defaults.
pub struct ServerConfig {
    tracker_policy: Option<nexum_core::nexum_resolver::torrent::tracker_selection::EndpointPolicy>,
    /// Legacy managed-Desktop flag; macOS registers accepted FTP support by default.
    pub ftp_transfer_preview: bool,
    pub port: u16,
    pub max_connections: usize,
    pub data_dir: PathBuf,
    /// Server-side allowed save directories (ADR 0009); `None` is unconfigured.
    pub allowed_save_dirs: Option<Vec<PathBuf>>,
    /// Managed default download directory; `None` falls back to the platform default.
    pub download_dir: Option<PathBuf>,
    pub require_auth: bool,
    pub auth_scheme: Option<String>,
    pub auth_token: Option<String>,
    pub rate_limit: Option<RateLimit>,
    pub bandwidth_policy: BandwidthPolicyKind,
    pub tls_cert_path: Option<PathBuf>,
    pub tls_key_path: Option<PathBuf>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServerConfig")
            .field("ftp_transfer_preview", &self.ftp_transfer_preview)
            .field("magnet_udp_tracker_preview", &self.tracker_policy.is_some())
            .field("port", &self.port)
            .field("max_connections", &self.max_connections)
            .field("data_dir", &self.data_dir)
            .field("allowed_save_dirs", &self.allowed_save_dirs)
            .field("download_dir", &self.download_dir)
            .field("require_auth", &self.require_auth)
            .field("auth_scheme", &self.auth_scheme)
            .field("rate_limit", &self.rate_limit)
            .field("bandwidth_policy", &self.bandwidth_policy)
            .field("tls_cert_path", &self.tls_cert_path)
            .field("tls_key_path", &self.tls_key_path)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            tracker_policy: None,
            ftp_transfer_preview: false,
            port: 39100,
            max_connections: 100,
            data_dir: PathBuf::from("./data"),
            allowed_save_dirs: None,
            download_dir: None,
            require_auth: false,
            auth_scheme: None,
            auth_token: None,
            rate_limit: None,
            bandwidth_policy: BandwidthPolicyKind::Unlimited,
            tls_cert_path: None,
            tls_key_path: None,
        }
    }
}

fn configured_rate_limit(
    requests_per_second: Option<f64>,
    burst_size: Option<u32>,
) -> Result<Option<RateLimit>, String> {
    match (requests_per_second, burst_size) {
        (None, None) => Ok(None),
        (Some(requests_per_second), Some(burst_size))
            if requests_per_second.is_finite() && requests_per_second > 0.0 && burst_size > 0 =>
        {
            Ok(Some(RateLimit {
                requests_per_second,
                burst_size,
            }))
        }
        (Some(_), Some(_)) => {
            Err("rate limit requires a positive finite rps and a positive burst".to_owned())
        }
        _ => Err("rate_limit_rps and rate_limit_burst must be configured together".to_owned()),
    }
}

/// Parse a `bandwidth` value of the form `unlimited`, `fixed <bytes/sec>`, or
/// `shared <total bytes/sec>`.
fn parse_bandwidth_policy(value: &str) -> Result<BandwidthPolicyKind, String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("unlimited") {
        return Ok(BandwidthPolicyKind::Unlimited);
    }
    let (kind, rest) = value.split_once(char::is_whitespace).ok_or_else(|| {
        "bandwidth must be `unlimited`, `fixed <bytes/sec>`, or `shared <total bytes/sec>`"
            .to_owned()
    })?;
    let bytes = rest
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("bandwidth {kind} limit must be an integer: {value}"))?;
    if bytes == 0 {
        return Err(format!("bandwidth {kind} limit must be positive: {value}"));
    }
    match kind.trim().to_ascii_lowercase().as_str() {
        "fixed" => Ok(BandwidthPolicyKind::Fixed {
            bytes_per_second: bytes,
        }),
        "shared" => Ok(BandwidthPolicyKind::Shared {
            total_bytes_per_second: bytes,
        }),
        other => Err(format!(
            "bandwidth policy must be `unlimited`, `fixed <bytes/sec>`, or `shared <total bytes/sec>`: {other}"
        )),
    }
}

const TRACKER_SETTINGS: [&str; 3] = [
    "magnet_udp_tracker_preview",
    "magnet_udp_tracker_endpoints",
    "magnet_udp_tracker_peer_endpoints",
];

impl ServerConfig {
    /// Parse a simple key=value config file, falling back to defaults for missing fields.
    pub fn from_file(path: &str) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config file {path}: {e}"))?;
        let mut port = None;
        let mut max_connections = None;
        let mut data_dir = None;
        let mut require_auth = None;
        let mut auth_scheme = None;
        let mut auth_token = None;
        let mut rate_limit_rps = None;
        let mut rate_limit_burst = None;
        let mut bandwidth_policy = None;
        let mut allowed_save_dirs = None;
        let mut download_dir = None;
        let mut ftp_transfer_preview = false;
        let mut tracker_settings = [None; 3];
        let mut tls_cert_path = None;
        let mut tls_key_path = None;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                if let Some(index) = TRACKER_SETTINGS.iter().position(|name| *name == key.trim()) {
                    if tracker_settings[index].replace(value.trim()).is_some() {
                        return Err(format!("duplicate {}", TRACKER_SETTINGS[index]));
                    }
                    continue;
                }
                if key.trim().starts_with("magnet_udp_tracker_") {
                    return Err("unknown magnet_udp_tracker setting".to_owned());
                }
                match key.trim() {
                    "port" => {
                        if let Ok(p) = value.trim().parse::<u16>() {
                            port = Some(p);
                        }
                    }
                    "max_connections" => {
                        if let Ok(m) = value.trim().parse::<usize>() {
                            max_connections = Some(m);
                        }
                    }
                    "data_dir" => {
                        data_dir = Some(PathBuf::from(value.trim()));
                    }
                    // A present key wins over the environment; an empty value
                    // is the explicit "closed" list (ADR 0009).
                    "allowed_save_dirs" => {
                        allowed_save_dirs =
                            Some(download_confinement::split_path_list(value.trim()));
                    }
                    "download_dir" => {
                        let value = value.trim();
                        if !value.is_empty() {
                            download_dir = Some(PathBuf::from(value));
                        }
                    }
                    "require_auth" => {
                        require_auth = Some(value.trim().parse::<bool>().unwrap_or(false));
                    }
                    "auth_scheme" => auth_scheme = Some(value.trim().to_owned()),
                    "auth_token" => auth_token = Some(value.trim().to_owned()),
                    "rate_limit_rps" => {
                        rate_limit_rps = Some(value.trim().parse::<f64>().map_err(|_| {
                            "rate_limit_rps must be a positive finite number".to_owned()
                        })?);
                    }
                    "rate_limit_burst" => {
                        rate_limit_burst = Some(value.trim().parse::<u32>().map_err(|_| {
                            "rate_limit_burst must be a positive integer".to_owned()
                        })?);
                    }
                    "ftp_transfer_preview" => {
                        ftp_transfer_preview = value
                            .trim()
                            .parse::<bool>()
                            .map_err(|_| "ftp_transfer_preview must be true or false")?
                    }
                    "bandwidth" => {
                        bandwidth_policy = Some(parse_bandwidth_policy(value.trim())?);
                    }
                    "tls_cert_path" => tls_cert_path = Some(PathBuf::from(value.trim())),
                    "tls_key_path" => tls_key_path = Some(PathBuf::from(value.trim())),
                    key if key.starts_with("rate_limit_") => {
                        return Err(format!("unknown rate limit config key: {key}"));
                    }
                    _ => {}
                }
            } else if line.starts_with("magnet_udp_tracker_") {
                return Err("malformed magnet_udp_tracker setting".to_owned());
            } else if line.starts_with("rate_limit_") {
                return Err(format!("invalid rate limit config line: {line}"));
            }
        }
        let tracker_policy = match tracker_settings {
            [None | Some("false"), None, None] => None,
            [Some("true"), Some(trackers), Some(peers)] => {
                use nexum_core::nexum_resolver::torrent::tracker_selection::{
                    EndpointPolicy, PolicyError,
                };
                Some(
                    EndpointPolicy::parse(trackers, peers).map_err(|error| match error {
                        PolicyError::TrackerEndpoints => "invalid magnet_udp_tracker_endpoints",
                        PolicyError::PeerEndpoints => "invalid magnet_udp_tracker_peer_endpoints",
                    })?,
                )
            }
            [Some("true"), _, _] => {
                return Err("magnet_udp_tracker_preview requires both endpoint lists".to_owned());
            }
            [None | Some("false"), _, _] => {
                return Err(
                    "tracker endpoint lists require magnet_udp_tracker_preview=true".to_owned(),
                );
            }
            _ => return Err("magnet_udp_tracker_preview must be true or false".to_owned()),
        };
        Ok(Self {
            tracker_policy,
            ftp_transfer_preview,
            port: port.unwrap_or(Self::default().port),
            max_connections: max_connections.unwrap_or(Self::default().max_connections),
            data_dir: data_dir.unwrap_or(Self::default().data_dir),
            allowed_save_dirs,
            download_dir,
            require_auth: require_auth.unwrap_or(Self::default().require_auth),
            auth_scheme,
            auth_token,
            rate_limit: configured_rate_limit(rate_limit_rps, rate_limit_burst)?,
            bandwidth_policy: bandwidth_policy.unwrap_or_default(),
            tls_cert_path,
            tls_key_path,
        })
    }

    fn configured_credential(&self) -> Result<Option<Credential>, String> {
        match (&self.auth_scheme, &self.auth_token) {
            (None, None) => Ok(None),
            (Some(scheme), Some(token)) if !token.trim().is_empty() => {
                match scheme.trim().to_ascii_lowercase().as_str() {
                    "bearer" => Ok(Some(Credential::Bearer {
                        token: token.clone(),
                    })),
                    "apikey" => Ok(Some(Credential::ApiKey { key: token.clone() })),
                    _ => Err("auth_scheme must be Bearer or ApiKey".to_owned()),
                }
            }
            (Some(_), Some(_)) => Err("auth_token must not be empty".to_owned()),
            (Some(_), None) | (None, Some(_)) => {
                Err("auth_scheme and auth_token must be configured together".to_owned())
            }
        }
    }
}

fn run_http_transfer(state: Arc<Mutex<ServerState>>, transfer: HttpTransfer) {
    let completion = Arc::clone(&transfer.completion);

    // Every source uses the session's validated resume and completion-receipt
    // path. Segment execution must satisfy the same safety and control
    // invariants before the server can enable it (see M4 in the plan).
    let (outcome, dispatch_next) = if transfer.recovery_only {
        // Copy the dependency while holding the lock, then release it before
        // any file reads, hashing or cooperative pause/cancellation waits.
        let reconcile = state.lock_state().reconcile_completion;
        let result = reconcile(&transfer);
        complete_http_transfer(&state, &transfer, true, result)
    } else {
        run_session_download(&state, &transfer)
    };

    completion.finish(outcome);
    let mut released_capacity = false;
    if transfer.remove_requested.load(Ordering::Acquire) {
        let mut locked = state.lock_state();
        // The remove RPC settles post-stop errors. If its wait timed out
        // first, the completing worker owns this remaining settlement.
        if !locked.namespace.mutation_busy(&transfer.id) {
            match settle_stopped_http(&mut locked, &transfer, "removal wait ended") {
                Ok(released) => released_capacity = released,
                Err(error) => eprintln!("task {}: {}", transfer.id, error.message),
            }
        }
    }
    if dispatch_next || released_capacity {
        dispatch_available_http_tasks(&state);
    }
}

fn reconcile_http_transfer(
    transfer: &HttpTransfer,
) -> Result<nexum_core::nexum_domain::Progress, EngineError> {
    nexum_core::nexum_engine::reconcile_pending_completion(
        &transfer.completion_context,
        &transfer.source,
        &transfer.destination,
        &transfer.partial_path,
        &transfer.control,
    )
}

/// Runs the session-based single-connection download.
fn run_session_download(
    state: &Arc<Mutex<ServerState>>,
    transfer: &HttpTransfer,
) -> (HttpWorkerOutcome, bool) {
    let id = transfer.id.clone();

    // Factory selection happened before the scheduler claim. Startup and
    // protocol-specific partial validation run outside the Core lock.
    let control_clone = transfer.control.clone();
    let session = match start_transfer_session(
        transfer
            .session_factory
            .as_ref()
            .expect("network transfer has a selected factory")
            .as_ref(),
        TransferSessionRequest {
            source: transfer.source.clone(),
            destination: transfer.destination.clone(),
            partial_path: transfer.partial_path.clone(),
            control: transfer.control.clone(),
            completion_context: Some(transfer.completion_context.clone()),
        },
    ) {
        Ok(session) => session,
        Err(error) => {
            return complete_http_transfer(
                state,
                transfer,
                false,
                Err(
                    if control_clone.is_cancelled()
                        || transfer.remove_requested.load(Ordering::Acquire)
                    {
                        EngineError::Cancelled
                    } else {
                        error
                    },
                ),
            );
        }
    };

    // Poll progress until the session reaches a terminal state.
    let mut progress_reporter = ProgressReporter::default();
    // Keep terminal failures responsive while retaining a bounded polling
    // cadence for progress persistence.  A long first sleep leaves a task
    // reported as Downloading after startup even when the worker has already
    // failed (for example after recovering a stale connection).
    let poll_interval = Duration::from_millis(20);

    loop {
        std::thread::sleep(poll_interval);

        let session_state = session.state();
        match session_state {
            EngineTaskState::Downloading | EngineTaskState::Paused => {}
            EngineTaskState::Completed | EngineTaskState::Failed => break,
            EngineTaskState::Queued => {} // shouldn't happen, keep polling
        }

        let revision = match transfer.pause_resume.try_lock() {
            Ok(revision) => *revision,
            Err(_) => continue,
        };
        // Sample custom sessions without Core or the pause/resume lock.
        let progress = session.progress();
        let mut locked = state.lock_state();
        let Ok(current_revision) = transfer.pause_resume.try_lock() else {
            continue;
        };
        if *current_revision != revision
            || !transfer.is_current(&locked)
            || locked.core.tasks.get(&id).map(|task| task.state) != Some(TaskState::Downloading)
        {
            continue;
        }
        if progress_reporter.should_persist(&progress) {
            let _ = locked.core.update_progress(&id, progress.clone());
            progress_reporter.record(&progress);
        }
        *transfer.fallback_progress.lock().unwrap() = progress;
    }

    // Session reached terminal state — wait for the background thread and
    // handle the result.
    // Capture the engine's terminal error before consuming the session.  The
    // generic fallback hid useful causes such as an existing destination and
    // made RPC callers unable to distinguish a local publication refusal from
    // a network failure.
    let session_error = session.error();
    let (final_state, final_progress) = session.wait();

    let cancelled = final_state == EngineTaskState::Failed && control_clone.is_cancelled();
    let completed = final_state == EngineTaskState::Completed;

    complete_http_transfer(
        state,
        transfer,
        false,
        if cancelled {
            Err(EngineError::Cancelled)
        } else if completed {
            // Use the actual final progress from the session (includes
            // the byte count and total size of the completed download).
            Ok(final_progress)
        } else {
            Err(EngineError::Failed(
                session_error.unwrap_or_else(|| "transfer failed".to_owned()),
            ))
        },
    )
}

/// Completes an HTTP transfer: remove from active list, update task state,
/// handle the completion journal, and refresh bandwidth caps.
fn complete_http_transfer(
    state: &Arc<Mutex<ServerState>>,
    transfer: &HttpTransfer,
    recovery_only: bool,
    result: Result<nexum_core::nexum_domain::Progress, EngineError>,
) -> (HttpWorkerOutcome, bool) {
    let id = &transfer.id;
    let completion_context = &transfer.completion_context;
    let cancelled = matches!(result, Err(EngineError::Cancelled));
    let mut outcome = if cancelled {
        HttpWorkerOutcome::Cancelled
    } else if result.is_ok() {
        HttpWorkerOutcome::Completed
    } else {
        HttpWorkerOutcome::Failed
    };
    let dispatch_next = !cancelled;

    let mut completion = None;
    {
        let mut state = state.lock_state();

        if !cancelled {
            match result {
                Ok(progress) => {
                    state.pending_completions.insert(id.clone());
                    match state.core.persist_task_completion(id, progress) {
                        Err(error) => {
                            outcome = HttpWorkerOutcome::Failed;
                            eprintln!("task {id} completion failed: {error:?}");
                            // Bytes and their receipt are already complete. A
                            // database failure must not enqueue another network
                            // attempt, including on the initial fresh download.
                            if let Err(finish_error) = state.core.fail_task_without_retry(
                                id,
                                format!("could not finalize HTTP transfer: {error:?}"),
                            ) {
                                eprintln!(
                                    "task {id} failure state could not be saved: {finish_error:?}"
                                );
                            }
                        }
                        Ok(ticket) => completion = Some(ticket),
                    }
                }
                Err(error) => {
                    outcome = HttpWorkerOutcome::Failed;
                    eprintln!("task {id} HTTP transfer failed: {error}");
                    if let Err(finish_error) =
                        record_http_failure(&mut state.core, id, recovery_only, error.to_string())
                    {
                        eprintln!("task {id} failure state could not be saved: {finish_error:?}");
                    }
                }
            }
            refresh_http_bandwidth(&state);
        }
    }

    #[cfg(test)]
    if completion.is_some()
        && let Some(barrier) = transfer.completion.before_cleanup.lock().unwrap().take()
    {
        barrier();
    }
    let cleaned = completion.is_some()
        && match cleanup_completion_partial(
            completion_context,
            &transfer.source,
            &transfer.destination,
            &transfer.partial_path,
        )
        .and_then(|()| clear_completion(completion_context))
        {
            Ok(()) => true,
            Err(error) => {
                eprintln!("task {id} completion cleanup failed: {error}");
                false
            }
        };
    let mut locked = state.lock_state();
    if let Some(ticket) = completion {
        locked
            .core
            .publish_task_completion(ticket)
            .expect("HTTP worker owns its committed completion through cleanup");
        refresh_http_bandwidth(&locked);
    }
    if cleaned {
        locked.pending_completions.remove(id);
    }
    locked.active_http.remove(id);
    if transfer.remove_requested.load(Ordering::Acquire) {
        locked.stopped_http.insert(id.clone(), transfer.clone());
    } else if let Some(lease) = locked.worker_leases.remove(id) {
        locked.namespace.release_http(lease);
    }
    (outcome, dispatch_next)
}

// Resolve only the parent; the Engine observes the leaf without following it.
fn normalize_http_destination_without_creation(
    destination: &str,
    data_dir: &Path,
) -> io::Result<PathBuf> {
    // Receipt observation and cleanup never re-check confinement (ADR 0009
    // decision 5): recovery and post-claim bookkeeping must keep working after
    // the allow-list tightens across restarts.
    resolve_download_path(destination, data_dir, false, None).map_err(io::Error::other)
}
fn resolve_download_path(
    destination: &str,
    data_dir: &Path,
    allow_missing: bool,
    confinement: Option<&DownloadConfinement>,
) -> Result<PathBuf, DestinationRejection> {
    let destination = Path::new(destination);
    let Some(Component::Normal(name)) = destination.components().next_back() else {
        return Err(DestinationRejection::NotAFileName);
    };
    let absolute =
        std::path::absolute(destination).map_err(DestinationRejection::ParentUnresolvable)?;
    let mut parent = absolute.parent().ok_or(DestinationRejection::NoParent)?;
    let mut missing = Vec::new();
    let mut path = loop {
        match std::fs::canonicalize(parent) {
            Ok(path) => break path,
            Err(e) if allow_missing && e.kind() == io::ErrorKind::NotFound => {
                // Reject a dangling symlink or an ambiguous traversal; creating
                // directories must not reinterpret the path after admission.
                if std::fs::symlink_metadata(parent).is_ok() {
                    return Err(DestinationRejection::ParentUnresolvable(e));
                }
                let Some(Component::Normal(component)) = parent.components().next_back() else {
                    return Err(DestinationRejection::ParentUnresolvable(e));
                };
                missing.push(component);
                parent = parent
                    .parent()
                    .ok_or(DestinationRejection::ParentUnresolvable(e))?;
            }
            Err(e) => return Err(DestinationRejection::ParentUnresolvable(e)),
        }
    };
    for component in missing.into_iter().rev() {
        path.push(component);
    }
    path.push(name);
    if path.starts_with(data_dir) {
        return Err(DestinationRejection::InsideDataDir);
    }
    // Defense in depth (ADR 0009 decision 2): a fresh claim re-checks the
    // allow-list even though task.create already validated the destination.
    if let Some(confinement) = confinement
        && !confinement.allows(&path)
    {
        return Err(DestinationRejection::OutsideAllowedDirs);
    }
    if path.to_str().is_none() {
        return Err(DestinationRejection::NonUtf8);
    }
    Ok(path)
}

fn probe_http_paths(
    destination: Option<&Path>,
    context: &CompletionContext,
    snapshot: &FtpProtectionSnapshot,
) -> Result<HttpNamespaceProbe, NamespaceConflict> {
    let partial = destination.map(resumable_partial_path);
    probe_bound_http_paths(destination.zip(partial.as_deref()), context, snapshot)
}

fn probe_bound_http_paths(
    paths: Option<(&Path, &Path)>,
    context: &CompletionContext,
    snapshot: &FtpProtectionSnapshot,
) -> Result<HttpNamespaceProbe, NamespaceConflict> {
    let entries = paths
        .map(|(destination, partial)| {
            vec![
                destination.to_owned(),
                partial.to_owned(),
                nexum_core::nexum_engine::resumable_metadata_path(partial),
            ]
        })
        .unwrap_or_default();
    HttpNamespaceProbe::probe(&entries, Some(&completion_receipt_path(context)), snapshot)
}
fn reply_error(request: &RpcRequest, error: RpcErrorObject) -> Option<RpcResponse> {
    request
        .id
        .clone()
        .map(|id| RpcResponse::error(Some(id), error))
}

fn namespace_error(error: NamespaceConflict) -> RpcErrorObject {
    RpcErrorObject::invalid_params(error.to_string())
}

fn begin_legacy_http_mutation(
    state: &mut ServerState,
    id: &TaskId,
) -> Result<LegacyHttpMutation, RpcErrorObject> {
    if state.ftp.observed(id) {
        return Err(RpcErrorObject::invalid_params(
            "task id reserved by FTP recovery",
        ));
    }
    if state.core.repository.has_origin(id).map_err(|e| {
        RpcErrorObject::internal_error(format!("origin storage operation failed: {e}"))
    })? {
        return Err(RpcErrorObject::invalid_params(
            "task id reserved by transfer",
        ));
    }
    if state.core.repository.has_ftp_provenance(id).map_err(|e| {
        RpcErrorObject::internal_error(format!("transfer provenance unavailable: {e}"))
    })? {
        return Err(RpcErrorObject::invalid_params(
            "task id reserved by transfer",
        ));
    }
    state.namespace.begin_mutation(id).map_err(namespace_error)
}
fn finish_legacy_http_mutation(state: &mut ServerState, mutation: LegacyHttpMutation) {
    state.namespace.finish_mutation(mutation);
}

fn record_queued_http_diagnostic(
    core: &mut ServerCore,
    id: &TaskId,
    error: &NamespaceConflict,
) -> Result<(), RpcErrorObject> {
    use nexum_core::nexum_storage::TaskRepository;
    let message = error.to_string();
    if core
        .tasks
        .get(id)
        .is_some_and(|task| task.last_error.as_deref() == Some(&message))
    {
        return Ok(());
    }
    let mut tasks = core.tasks.clone();
    tasks
        .set_error(id, Some(message))
        .map_err(|e| RpcErrorObject::internal_error(e.to_string()))?;
    core.repository
        .update(tasks.get(id).expect("selected task").clone().into())
        .map_err(|e| {
            RpcErrorObject::internal_error(format!("could not save HTTP namespace diagnostic: {e}"))
        })?;
    core.tasks = tasks;
    Ok(())
}

fn claim_next_http_transfer(
    state: &Arc<Mutex<ServerState>>,
) -> Result<Option<HttpTransfer>, RpcErrorObject> {
    claim_http_with_parent_creation(state, |parent| std::fs::create_dir_all(parent))
}

fn claim_http_with_parent_creation(
    state: &Arc<Mutex<ServerState>>,
    create_parent: impl Fn(&Path) -> io::Result<()>,
) -> Result<Option<HttpTransfer>, RpcErrorObject> {
    claim_http_selected(state, None, create_parent)
}

fn claim_http_selected(
    state: &Arc<Mutex<ServerState>>,
    selected: Option<&TaskId>,
    create_parent: impl Fn(&Path) -> io::Result<()>,
) -> Result<Option<HttpTransfer>, RpcErrorObject> {
    let mut skipped = HashSet::new();
    let mut blocked = None;
    loop {
        let (id, task, protocol, data, confinement, pending, snapshot, mutation) = {
            let mut locked = state.lock_state();
            let Some(id) = locked
                .core
                .scheduler
                .next_queued_task_matching(|id| {
                    selected.is_none_or(|chosen| chosen == id)
                        && !skipped.contains(id)
                        && !locked.namespace.mutation_busy(id)
                        && !locked.active_http.contains_key(id)
                        && !locked.stopped_http.contains_key(id)
                })
                .cloned()
            else {
                return match blocked {
                    Some(error) => Err(error),
                    None => Ok(None),
                };
            };
            skipped.insert(id.clone());
            if locked.ftp.observed(&id)
                || locked
                    .core
                    .repository
                    .has_ftp_provenance(&id)
                    .map_err(|e| {
                        RpcErrorObject::internal_error(format!(
                            "transfer provenance unavailable: {e}"
                        ))
                    })?
            {
                continue;
            }
            let task = locked
                .core
                .tasks
                .get(&id)
                .expect("queued task exists")
                .clone();
            let protocol = match locked
                .core
                .resolve_source(task.source.as_str())
                .map(|source| source.kind)
            {
                Ok(ResolveKind::Http) => "http",
                Ok(ResolveKind::Https) => "https",
                _ => continue,
            };
            let mutation = begin_legacy_http_mutation(&mut locked, &id)?;
            (
                id.clone(),
                task,
                protocol,
                locked.data_dir.clone(),
                locked.confinement.clone(),
                locked.pending_completions.contains(&id),
                locked.namespace.protection_snapshot(),
                mutation,
            )
        };
        let context = CompletionContext::new(id.clone(), &data);
        let observation = observe_http_receipt(&task.clone().into(), &data);
        if let HttpReceiptObservation::ObservedInvalid(error) = observation {
            let mut locked = state.lock_state();
            // The owning legacy mutation spans the off-lock observation. A
            // known invalid receipt is evidence for failure, never a fresh GET.
            locked.pending_completions.insert(id.clone());
            let result = locked
                .core
                .fail_queued_recovery(&task, format!("HTTP completion reconciliation: {error}"));
            finish_legacy_http_mutation(&mut locked, mutation);
            result.map_err(|e| {
                RpcErrorObject::internal_error(format!("could not settle HTTP receipt: {e:?}"))
            })?;
            locked.queued_namespace_errors.remove(&id);
            continue;
        }
        // An inconclusive first lookup must block this claim without turning
        // a fresh task into receipt-only recovery on its next dispatch.
        let recovery_only = pending || matches!(observation, HttpReceiptObservation::BoundPending);
        let session_factory = if !pending && matches!(observation, HttpReceiptObservation::Absent) {
            let mut locked = state.lock_state();
            match locked.core.engines.session_factory_for_protocol(protocol) {
                Ok(factory) => Some(factory),
                Err(error) => {
                    finish_legacy_http_mutation(&mut locked, mutation);
                    return Err(RpcErrorObject::internal_error(error.to_string()));
                }
            }
        } else {
            None
        };
        let outcome = (|| {
            if let HttpReceiptObservation::LookupUnavailable(error) = observation {
                return Err(NamespaceConflict::Unavailable(format!(
                    "HTTP completion receipt lookup: {error}"
                )));
            }
            // A fresh claim re-checks confinement; receipt-only recovery never
            // re-validates (ADR 0009 decision 5).
            let path = resolve_download_path(
                task.destination.as_str(),
                &data,
                !recovery_only,
                (!recovery_only).then_some(&confinement),
            )
            .map_err(|e| NamespaceConflict::Unavailable(e.to_string()))?;
            if !recovery_only && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
                return Err(NamespaceConflict::Unavailable(
                    "download destination cannot be a symbolic link".into(),
                ));
            }
            let probe = probe_http_paths(Some(&path), &context, &snapshot)?;
            let lease = state.lock_state().namespace.reserve_http(&probe)?;
            Ok((path, lease))
        })();
        let (destination_path, lease) = match outcome {
            Ok(result) => result,
            Err(error) => {
                let mut locked = state.lock_state();
                if recovery_only {
                    locked.pending_completions.insert(id.clone());
                }
                if locked.namespace.retry_after(&snapshot, &error) {
                    finish_legacy_http_mutation(&mut locked, mutation);
                    skipped.remove(&id);
                    continue;
                }
                if !snapshot.is_empty() {
                    locked
                        .queued_namespace_errors
                        .insert(id.clone(), error.to_string());
                }
                let diagnostic = record_queued_http_diagnostic(&mut locked.core, &id, &error);
                finish_legacy_http_mutation(&mut locked, mutation);
                diagnostic?;
                blocked = Some(namespace_error(error));
                continue;
            }
        };
        let destination = destination_path
            .to_str()
            .expect("normalized UTF-8 path")
            .to_owned();
        let partial_path = resumable_partial_path(&destination_path);
        let source = task.source.as_str().to_owned();
        // The incarnation gate and initial namespace lease retain the physical
        // creation point while mkdir and inspection run outside ServerState.
        let initialized = if recovery_only {
            Ok(None)
        } else {
            let current = state.lock_state().namespace.protection_snapshot();
            (|| {
                current.verify_http_parents(&lease)?;
                create_parent(destination_path.parent().expect("download parent"))
                    .map_err(|error| NamespaceConflict::Unavailable(error.to_string()))?;
                current.verify_http_parents(&lease)?;
                let probe = probe_http_paths(Some(&destination_path), &context, &current)?;
                probe.require_actual_parent(&destination_path)?;
                Ok(Some(probe))
            })()
        };
        let progress = if !recovery_only && initialized.is_ok() {
            resumable_partial_progress(&source, &destination, &partial_path)
                .ok()
                .flatten()
        } else {
            None
        };
        let mut locked = state.lock_state();
        let admission = initialized.and_then(|probe| match probe {
            Some(probe) => locked.namespace.revalidate_http(&lease, &probe),
            None => Ok(()),
        });
        if let Err(error) = admission {
            // Nothing has consumed a slot or opened staging. Retain the queue
            // row, release this incarnation and lease, and report the reason.
            locked.namespace.release_http(lease);
            finish_legacy_http_mutation(&mut locked, mutation);
            if matches!(error, NamespaceConflict::ProtectionChanged) {
                skipped.remove(&id);
                continue;
            }
            locked
                .queued_namespace_errors
                .insert(id.clone(), error.to_string());
            record_queued_http_diagnostic(&mut locked.core, &id, &error)?;
            blocked = Some(namespace_error(error));
            continue;
        }
        let selected = (|| {
            if !locked.namespace.owns_mutation(&mutation)
                || locked.core.tasks.get(&id).is_none_or(|current| {
                    current.state != TaskState::Queued
                        || current.source != task.source
                        || current.destination != task.destination
                })
            {
                return Ok(None);
            }
            if !locked
                .core
                .claim_queued(&id)
                .map_err(|e| RpcErrorObject::internal_error(format!("{e:?}")))?
            {
                return Ok(None);
            }
            if recovery_only {
                locked.pending_completions.insert(id.clone());
            }
            if let Some(progress) = progress.clone()
                && let Err(e) = locked.core.update_progress(&id, progress)
            {
                let message = format!("could not restore HTTP resume progress: {e:?}");
                let _ = locked.core.fail_task_without_retry(&id, &message);
                return Err(RpcErrorObject::internal_error(message));
            }
            let transfer = HttpTransfer {
                id: id.clone(),
                source,
                destination,
                destination_path: destination_path.clone(),
                partial_path,
                completion_context: context,
                control: HttpTransferControl::new(),
                completion: Arc::new(HttpWorkerCompletion::default()),
                fallback_progress: Arc::new(Mutex::new(progress.unwrap_or(task.progress))),
                pause_resume: Arc::new(Mutex::new(0)),
                remove_requested: Arc::new(AtomicBool::new(false)),
                recovery_only,
                session_factory,
            };
            locked.queued_namespace_errors.remove(&id);
            locked.active_http.insert(id.clone(), transfer.clone());
            refresh_http_bandwidth(&locked);
            Ok(Some(transfer))
        })();
        finish_legacy_http_mutation(&mut locked, mutation);
        if matches!(&selected, Ok(Some(_))) {
            locked.worker_leases.insert(id, lease);
        } else {
            locked.namespace.release_http(lease);
        }
        return selected;
    }
}
/// Re-apply the scheduler's per-connection bandwidth cap to every active HTTP
/// transfer. The scheduler derives the per-task cap from the live active count
/// (`Scheduler::bandwidth_limit_bytes_per_second`), so this is called whenever
/// that count changes. A transfer whose cap is unchanged is skipped to avoid
/// restarting its pacing clock.
fn refresh_http_bandwidth(state: &ServerState) {
    let cap = state.core.scheduler.bandwidth_limit_bytes_per_second();
    for transfer in state.active_http.values() {
        if transfer.control.bytes_per_second() != cap {
            transfer.control.set_bytes_per_second(cap);
        }
    }
}

fn spawn_http_transfer(
    state: &Arc<Mutex<ServerState>>,
    transfer: HttpTransfer,
) -> Result<(), Box<(HttpTransfer, io::Error)>> {
    let id = transfer.id.clone();
    let failed_transfer = transfer.clone();
    let worker_state = Arc::clone(state);
    std::thread::Builder::new()
        .name(format!("nexum-http-{id}"))
        .spawn(move || run_http_transfer(worker_state, transfer))
        .map(|_| ())
        .map_err(|error| Box::new((failed_transfer, error)))
}

fn handle_http_spawn_failure(
    state: &Arc<Mutex<ServerState>>,
    transfer: &HttpTransfer,
    error: &io::Error,
) {
    let mut locked = state.lock_state();
    locked.active_http.remove(&transfer.id);
    if let Some(lease) = locked.worker_leases.remove(&transfer.id) {
        locked.namespace.release_http(lease);
    }
    if let Err(finish_error) = record_http_failure(
        &mut locked.core,
        &transfer.id,
        transfer.recovery_only,
        error.to_string(),
    ) {
        eprintln!(
            "task {} failure state could not be saved: {finish_error:?}",
            transfer.id
        );
    }
    refresh_http_bandwidth(&locked);
    drop(locked);
    transfer.completion.finish(HttpWorkerOutcome::Failed);
}

fn kick_transfer_dispatch(state: &Arc<Mutex<ServerState>>) {
    let state = state.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("transfer-dispatch".into())
        .spawn(move || {
            dispatch_available_http_tasks(&state);
            #[cfg(test)]
            ftp_recovery::hook(&state, "after-background-dispatch");
        })
    {
        eprintln!("could not start transfer dispatch: {e}");
    }
}
fn dispatch_available_http_tasks(state: &Arc<Mutex<ServerState>>) {
    cleanup_completed_receipts(state);
    let mut skipped = HashSet::new();
    loop {
        let id = {
            let mut s = state.lock_state();
            let Some(id) = s
                .core
                .scheduler
                .next_queued_task_matching(|id| {
                    !skipped.contains(id) && !s.namespace.mutation_busy(id)
                })
                .cloned()
            else {
                break;
            };
            skipped.insert(id.clone());
            if s.ftp.pending(&id) {
                let launch = ftp_recovery::claim(&mut s, &id);
                drop(s);
                match launch {
                    Ok(Some(launch)) => launch.start(state),
                    Ok(None) => {}
                    Err(error) => eprintln!("FTP publication recovery: {}", error.message),
                }
                continue;
            }
            id
        };
        match ftp_attempt::dispatch_candidate(state, &id) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => {
                eprintln!("FTP dispatch: {}", error.message);
                continue;
            }
        }
        let transfer =
            match claim_http_selected(state, Some(&id), |parent| std::fs::create_dir_all(parent)) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("could not claim queued HTTP task: {}", error.message);
                    continue;
                }
            };

        if let Err(error) = spawn_http_transfer(state, transfer) {
            let (transfer, error) = *error;
            eprintln!("could not start HTTP worker: {error}");
            // Leave a failed worker claim queued for a later explicit kick, rather
            // than spinning if the process cannot create any more threads.
            handle_http_spawn_failure(state, &transfer, &error);
            break;
        }
    }
}

fn start_http_task(state: &Arc<Mutex<ServerState>>, request: &RpcRequest) -> Option<RpcResponse> {
    let transfer = {
        match claim_next_http_transfer(state) {
            Ok(Some(transfer)) => transfer,
            Ok(None) => {
                let error = if state
                    .lock_state()
                    .core
                    .scheduler
                    .next_queued_task()
                    .is_some()
                {
                    RpcErrorObject::invalid_params(
                        "no queued HTTP/HTTPS task has an available, permitted destination",
                    )
                } else {
                    RpcErrorObject::task_not_found("no queued task")
                };
                return reply_error(request, error);
            }
            Err(error) => return reply_error(request, error),
        }
    };

    let id = transfer.id.clone();
    if let Err(error) = spawn_http_transfer(state, transfer) {
        let (transfer, error) = *error;
        eprintln!("could not start HTTP worker: {error}");
        handle_http_spawn_failure(state, &transfer, &error);
        return reply_error(request, RpcErrorObject::internal_error(error.to_string()));
    }

    dispatch_available_http_tasks(state);
    request.id.clone().map(|request_id| {
        RpcResponse::success(Some(request_id), serde_json::Value::String(id.to_string()))
    })
}

fn reply_bool(request: &RpcRequest, value: bool) -> Option<RpcResponse> {
    request
        .id
        .clone()
        .map(|id| RpcResponse::success(Some(id), serde_json::Value::Bool(value)))
}

fn request_task_id(request: &RpcRequest) -> Option<TaskId> {
    request
        .params
        .as_ref()
        .and_then(|params| params.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(TaskId::from)
}

fn pause_active_http_task(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    id: &TaskId,
    transfer: HttpTransfer,
) -> Option<RpcResponse> {
    let mut operation = transfer.pause_resume.lock().unwrap();
    *operation = operation.wrapping_add(1);

    if let Err(error) = transfer.control.request_pause() {
        return reply_error(
            request,
            RpcErrorObject::invalid_params(format!("could not pause HTTP transfer: {error}")),
        );
    }
    if !transfer.control.is_paused() {
        return reply_error(
            request,
            RpcErrorObject::invalid_params("HTTP transfer finished before it could be paused"),
        );
    }

    let result = {
        let mut locked = state.lock_state();
        if !transfer.is_current(&locked) {
            Err(RpcErrorObject::invalid_params(
                "HTTP transfer is being removed",
            ))
        } else {
            match locked.core.tasks.get(id).map(|task| task.state) {
                Some(TaskState::Paused) => Ok(()),
                Some(TaskState::Downloading) => {
                    let progress = transfer
                        .control
                        .session_progress()
                        .unwrap_or_else(|| transfer.fallback_progress.lock().unwrap().clone());
                    locked
                        .core
                        .commit_paused_task(id, progress)
                        .map_err(|error| RpcErrorObject::internal_error(format!("{error:?}")))
                }
                Some(state) => Err(RpcErrorObject::invalid_params(format!(
                    "HTTP transfer is in {state:?} state"
                ))),
                None => Err(RpcErrorObject::task_not_found("task not found")),
            }
        }
    };
    match result {
        Ok(()) => {
            {
                let locked = state.lock_state();
                refresh_http_bandwidth(&locked);
            }
            drop(operation);
            dispatch_available_http_tasks(state);
            reply_bool(request, true)
        }
        Err(error) => {
            let _ = transfer.control.resume();
            reply_error(request, error)
        }
    }
}

fn resume_active_http_task(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    id: &TaskId,
    transfer: HttpTransfer,
) -> Option<RpcResponse> {
    let mut operation = transfer.pause_resume.lock().unwrap();
    *operation = operation.wrapping_add(1);

    let resumed = {
        let mut locked = state.lock_state();
        if !transfer.is_current(&locked) {
            return reply_error(
                request,
                RpcErrorObject::invalid_params("HTTP transfer is being removed"),
            );
        }
        match locked.core.tasks.get(id).map(|task| task.state) {
            Some(TaskState::Paused) => locked
                .core
                .resume_task(id)
                .map_err(|error| RpcErrorObject::internal_error(format!("{error:?}"))),
            Some(TaskState::Downloading) => Ok(false),
            Some(state) => Err(RpcErrorObject::invalid_params(format!(
                "HTTP transfer is in {state:?} state"
            ))),
            None => Err(RpcErrorObject::task_not_found("task not found")),
        }
    };
    match resumed {
        Ok(true) => {
            // Apply the (possibly lowered) per-task cap before waking the worker,
            // so it does not run ahead on the pre-resume cap.
            {
                let locked = state.lock_state();
                refresh_http_bandwidth(&locked);
            }
            match transfer.control.resume() {
                Ok(()) => reply_bool(request, true),
                Err(error) => reply_error(
                    request,
                    RpcErrorObject::invalid_params(format!(
                        "could not resume HTTP transfer: {error}"
                    )),
                ),
            }
        }
        Ok(false) => reply_bool(request, false),
        Err(error) => reply_error(request, error),
    }
}

fn cleanup_removed_http(
    task: &nexum_core::nexum_task::DownloadTask,
    context: &CompletionContext,
    paths: Option<(&Path, &Path)>,
) -> Result<(), EngineError> {
    let has_receipt = match std::fs::symlink_metadata(completion_receipt_path(context)) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(EngineError::Failed(format!(
                "completion receipt could not be inspected: {e}"
            )));
        }
    };
    if has_receipt {
        if let Some((destination, partial)) = paths {
            cleanup_completion_partial(
                context,
                task.source.as_str(),
                destination.to_str().expect("normalized UTF-8 destination"),
                partial,
            )?;
        }
        clear_completion(context)
    } else {
        clear_completion(context)?;
        if let Some((_, partial)) = paths {
            remove_resumable_files(partial);
        }
        Ok(())
    }
}

fn remove_active_http_task(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    mutation: LegacyHttpMutation,
) -> Option<RpcResponse> {
    remove_legacy_http_with_cleanup(state, request, mutation, cleanup_removed_http)
}

fn remove_legacy_http_with_cleanup(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    mutation: LegacyHttpMutation,
    cleanup: impl FnOnce(
        &nexum_core::nexum_task::DownloadTask,
        &CompletionContext,
        Option<(&Path, &Path)>,
    ) -> Result<(), EngineError>,
) -> Option<RpcResponse> {
    let id = &mutation.id;
    let (task, active, data, mut lease) = {
        let mut locked = state.lock_state();
        let task = locked
            .core
            .tasks
            .get(id)
            .expect("remove captured a live task")
            .clone();
        let active = locked
            .active_http
            .get(id)
            .or_else(|| locked.stopped_http.get(id))
            .cloned();
        if let Some(active) = &active {
            active.remove_requested.store(true, Ordering::Release);
        }
        (
            task,
            active,
            locked.data_dir.clone(),
            locked.worker_leases.remove(id),
        )
    };
    let deadline = Instant::now() + HTTP_CONTROL_WAIT_TIMEOUT;
    let result = (|| {
        if let Some(active) = &active {
            active.control.cancel();
            if active.completion.wait(HTTP_CONTROL_WAIT_TIMEOUT).is_none() {
                return Err(RpcErrorObject::internal_error(
                    "timed out waiting for the HTTP worker to stop",
                ));
            }
        }
        let context = active
            .as_ref()
            .map(|t| t.completion_context.clone())
            .unwrap_or_else(|| CompletionContext::new(id.clone(), &data));
        let snapshot = state.lock_state().namespace.protection_snapshot();
        let paths = if let Some(active) = &active {
            Some((active.destination_path.clone(), active.partial_path.clone()))
        } else {
            // Stopping must keep working after the allow-list tightens: no
            // confinement re-check here (ADR 0009 decision 5).
            match resolve_download_path(task.destination.as_str(), &data, true, None) {
                Ok(path) => {
                    let partial = resumable_partial_path(&path);
                    Some((path, partial))
                }
                Err(_) if snapshot.is_empty() => None,
                Err(e) => {
                    return Err(namespace_error(NamespaceConflict::Unavailable(
                        e.to_string(),
                    )));
                }
            }
        };
        let mut snapshot = snapshot;
        let paths = paths
            .as_ref()
            .map(|(destination, partial)| (destination.as_path(), partial.as_path()));
        loop {
            if let Some(owned) = &lease {
                snapshot
                    .verify_http_parents(owned)
                    .map_err(namespace_error)?;
            }
            let probe =
                probe_bound_http_paths(paths, &context, &snapshot).map_err(namespace_error)?;
            let mut locked = state.lock_state();
            let admission = match &lease {
                Some(owned) => locked.namespace.revalidate_http(owned, &probe),
                None => locked
                    .namespace
                    .reserve_http(&probe)
                    .map(|fresh| lease = Some(fresh)),
            };
            match admission {
                Err(NamespaceConflict::ProtectionChanged)
                    if active.is_some() && Instant::now() < deadline =>
                {
                    // Retain this incarnation and lease while observing owners
                    // admitted since the last probe. Never resolve the input again.
                    snapshot = locked.namespace.protection_snapshot();
                    continue;
                }
                other => other.map_err(namespace_error)?,
            }
            locked
                .core
                .remove_task(id)
                .map_err(|error| RpcErrorObject::internal_error(format!("{error:?}")))?;
            locked.stopped_http.remove(id);
            locked.pending_completions.remove(id);
            locked.completed_cleanup.remove(id);
            locked.queued_namespace_errors.remove(id);
            refresh_http_bandwidth(&locked);
            break;
        }
        cleanup(&task, &context, paths).map_err(|error| {
            RpcErrorObject::internal_error(format!(
                "task removed, but completion cleanup failed: {error}"
            ))
        })
    })();
    let mut locked = state.lock_state();
    if let Some(owned) = lease {
        if active.is_some() && locked.core.tasks.get(id).is_some() {
            // A timeout or a rejected write retains the captured paths and
            // exclusive owner for the same task's removal retry.
            locked.worker_leases.insert(id.clone(), owned);
        } else {
            locked.namespace.release_http(owned);
        }
    }
    finish_legacy_http_mutation(&mut locked, mutation);
    let result = match (&active, &result) {
        (Some(active), Err(error)) if active.completion.outcome.lock().unwrap().is_some() => {
            settle_stopped_http(&mut locked, active, &error.message).and(result)
        }
        _ => result,
    };
    drop(locked);
    dispatch_available_http_tasks(state);
    match result {
        Ok(()) => reply_bool(request, true),
        Err(error) => reply_error(request, error),
    }
}

// Only the original removal registration can settle a stopped worker. Keep
// its paths and lease available for retry, including on storage rejection.
fn settle_stopped_http(
    state: &mut ServerState,
    transfer: &HttpTransfer,
    reason: &str,
) -> Result<bool, RpcErrorObject> {
    use nexum_core::nexum_storage::TaskRepository;
    let id = &transfer.id;
    if state
        .stopped_http
        .get(id)
        .is_none_or(|a| !Arc::ptr_eq(&a.completion, &transfer.completion))
    {
        return Ok(false);
    }
    let diagnostic = format!("HTTP worker stopped during removal: {reason}; retry task.remove");
    match state.core.tasks.get(id).map(|task| task.state) {
        Some(TaskState::Downloading) => state
            .core
            .fail_task_without_retry(id, &diagnostic)
            .map_err(|e| {
                RpcErrorObject::internal_error(format!(
                    "{diagnostic}; could not save failure: {e:?}"
                ))
            })?,
        Some(TaskState::Paused) => {
            let mut tasks = state.core.tasks.clone();
            tasks
                .fail_parked_recovery(id)
                .and_then(|()| tasks.set_error(id, Some(diagnostic.clone())).map(|_| ()))
                .map_err(|e| RpcErrorObject::internal_error(format!("{diagnostic}; {e}")))?;
            state
                .core
                .repository
                .update(tasks.get(id).expect("parked HTTP task").clone().into())
                .map_err(|e| {
                    RpcErrorObject::internal_error(format!(
                        "{diagnostic}; could not save failure: {e}"
                    ))
                })?;
            state.core.tasks = tasks;
        }
        _ => return Ok(false),
    }
    refresh_http_bandwidth(state);
    Ok(true)
}

/// Maps a destination rejection onto a static `invalid_params` error. The
/// rejection detail (which may name paths) only goes to the diagnostic log;
/// the RPC response never reflects the submitted value.
fn create_destination_rejection(rejection: DestinationRejection) -> RpcErrorObject {
    eprintln!("task.create destination rejected: {rejection}");
    let message = match rejection {
        DestinationRejection::ParentUnresolvable(_) => {
            "task.create destination parent could not be resolved"
        }
        DestinationRejection::NotAFileName | DestinationRejection::NoParent => {
            "task.create destination must name a file"
        }
        DestinationRejection::InsideDataDir => {
            "task.create destination cannot be inside the server data directory"
        }
        DestinationRejection::OutsideAllowedDirs => {
            "task.create destination is outside the allowed save directories"
        }
        DestinationRejection::NonUtf8 => "task.create destination path must be valid UTF-8",
    };
    RpcErrorObject::invalid_params(message)
}

/// Applies ADR 0009 to a legacy `task.create` before any persistence: a bare
/// file name resolves inside the managed default download directory with
/// collision-free ` (n)` naming, and a path destination must pass the same
/// checks a fresh claim enforces. The rewritten request carries the resolved
/// absolute path in `TaskView.destination`; path destinations are stored as
/// submitted. Rejections are static errors; the submitted value is never
/// reflected in an RPC response.
fn confine_legacy_create(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
) -> Result<RpcRequest, RpcErrorObject> {
    let params = request.params.clone().unwrap_or(serde_json::Value::Null);
    let destination = params
        .get("destination")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RpcErrorObject::invalid_params("missing destination"))?;
    let (confinement, data_dir, destinations) = {
        let locked = state.lock_state();
        (
            locked.confinement.clone(),
            locked.data_dir.clone(),
            locked
                .core
                .tasks
                .list()
                .map(|task| task.destination.as_str().to_owned())
                .collect::<Vec<_>>(),
        )
    };
    let reserved = reserved_paths(&destinations);
    let resolved = if let Some(file_name) = parse_bare_file_name(destination) {
        if file_name.len() > BARE_FILE_NAME_MAX_BYTES {
            return Err(RpcErrorObject::invalid_params(
                "task.create destination file name must be within 255 bytes",
            ));
        }
        let default_dir = confinement.default_dir().ok_or_else(|| {
            RpcErrorObject::invalid_params(
                "managed default download directory is unavailable; configure download_dir or NEXUM_DOWNLOAD_DIR",
            )
        })?;
        // ADR 0009 decisions 2/5: the data-directory exclusion applies to bare
        // names too; a managed default inside the data directory is a
        // misconfiguration and its destinations are never persisted.
        if default_dir.starts_with(&data_dir) {
            return Err(create_destination_rejection(
                DestinationRejection::InsideDataDir,
            ));
        }
        if !confinement.allows(default_dir) {
            return Err(RpcErrorObject::invalid_params(
                "managed default download directory is outside the allowed save directories; include it in allowed_save_dirs or NEXUM_ALLOWED_SAVE_DIRS",
            ));
        }
        let candidate =
            allocate_unique_name(default_dir, file_name, &reserved).ok_or_else(|| {
                RpcErrorObject::invalid_params(
                    "could not allocate a free file name in the managed default download directory",
                )
            })?;
        if candidate.to_str().is_none() {
            return Err(RpcErrorObject::invalid_params(
                "task.create destination path must be valid UTF-8",
            ));
        }
        candidate
    } else {
        resolve_download_path(destination, &data_dir, true, Some(&confinement))
            .map_err(create_destination_rejection)?;
        // Absolute destinations are stored exactly as submitted.
        return Ok(request.clone());
    };
    let mut rewritten = request.clone();
    let mut rewritten_params = rewritten.params.take().unwrap_or(serde_json::Value::Null);
    rewritten_params["destination"] =
        serde_json::Value::String(resolved.to_string_lossy().into_owned());
    rewritten.params = Some(rewritten_params);
    Ok(rewritten)
}

/// Serializes `task.create` end to end (ADR 0009): bare-name allocation
/// reserves against the persisted task list, so concurrent creates arriving
/// on different connections must not interleave allocation and persistence
/// or they would reserve the same name.
static TASK_CREATE_LOCK: Mutex<()> = Mutex::new(());

// Orphan receipt cleanup, including the gap after deleting the old database
// row, belongs to exactly one create/remove operation for this ID.
fn create_legacy_task(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    id: TaskId,
) -> Option<RpcResponse> {
    // ADR 0009 collision-free naming: hold the lock across validation,
    // allocation, and persistence; a panic elsewhere must not wedge creation.
    let _create_guard = TASK_CREATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // ADR 0009: confinement applies before receipt probing or persistence, so
    // an over-broad destination is refused and never stored.
    let confined;
    let request = match confine_legacy_create(state, request) {
        Ok(resolved) => {
            confined = resolved;
            &confined
        }
        Err(error) => return reply_error(request, error),
    };
    let (mutation, data, snapshot) = {
        let mut locked = state.lock_state();
        let mutation = match begin_legacy_http_mutation(&mut locked, &id) {
            Ok(m) => m,
            Err(e) => return reply_error(request, e),
        };
        if locked.core.tasks.get(&id).is_some() {
            finish_legacy_http_mutation(&mut locked, mutation);
            return RpcDispatcher::dispatch(&mut locked.core, request);
        }
        (
            mutation,
            locked.data_dir.clone(),
            locked.namespace.protection_snapshot(),
        )
    };
    let context = CompletionContext::new(id, &data);
    let mut released = false;
    let result = (|| {
        let path = completion_receipt_path(&context);
        if matches!(std::fs::symlink_metadata(&path),Err(e) if e.kind()==io::ErrorKind::NotFound) {
            return Ok(());
        }
        let probe = probe_http_paths(None, &context, &snapshot).map_err(namespace_error)?;
        let lease = state
            .lock_state()
            .namespace
            .reserve_http(&probe)
            .map_err(namespace_error)?;
        let result = clear_completion(&context).map_err(|error| {
            RpcErrorObject::internal_error(format!(
                "could not clear completion receipt before creating task: {error}"
            ))
        });
        state.lock_state().namespace.release_http(lease);
        released = true;
        result
    })();
    let mut locked = state.lock_state();
    finish_legacy_http_mutation(&mut locked, mutation);
    let response = match result {
        Ok(()) => RpcDispatcher::dispatch(&mut locked.core, request),
        Err(e) => reply_error(request, e),
    };
    drop(locked);
    if released {
        dispatch_available_http_tasks(state);
    }
    response
}

fn cleanup_completed_receipts(state: &Arc<Mutex<ServerState>>) {
    let mut ids = state
        .lock_state()
        .completed_cleanup
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    while let Some(id) = ids.pop() {
        let (task, mutation, data, snapshot) = {
            let mut locked = state.lock_state();
            if !locked.completed_cleanup.contains(&id) || locked.active_http.contains_key(&id) {
                continue;
            }
            let Some(task) = locked.core.tasks.get(&id).cloned() else {
                continue;
            };
            if task.state != TaskState::Completed {
                locked.completed_cleanup.remove(&id);
                continue;
            }
            let Ok(mutation) = begin_legacy_http_mutation(&mut locked, &id) else {
                continue;
            };
            (
                task,
                mutation,
                locked.data_dir.clone(),
                locked.namespace.protection_snapshot(),
            )
        };
        let context = CompletionContext::new(id.clone(), &data);
        let result = (|| {
            let path =
                normalize_http_destination_without_creation(task.destination.as_str(), &data)
                    .map_err(|e| NamespaceConflict::Unavailable(e.to_string()))?;
            let probe = probe_http_paths(Some(&path), &context, &snapshot)?;
            let lease = state.lock_state().namespace.reserve_http(&probe)?;
            let result = match observe_http_receipt(&task.clone().into(), &data) {
                HttpReceiptObservation::Absent => Ok(()),
                HttpReceiptObservation::LookupUnavailable(e) => {
                    Err(NamespaceConflict::Unavailable(e.to_string()))
                }
                HttpReceiptObservation::ObservedInvalid(e) => {
                    Err(NamespaceConflict::Unavailable(e))
                }
                HttpReceiptObservation::BoundPending => cleanup_completion_partial(
                    &context,
                    task.source.as_str(),
                    path.to_str().unwrap(),
                    resumable_partial_path(&path),
                )
                .and_then(|()| clear_completion(&context))
                .map_err(|e| NamespaceConflict::Unavailable(e.to_string())),
            };
            state.lock_state().namespace.release_http(lease);
            result
        })();
        let mut locked = state.lock_state();
        if let Err(error) = &result
            && locked.namespace.retry_after(&snapshot, error)
        {
            ids.push(id.clone());
        }
        if !matches!(
            result,
            Err(NamespaceConflict::Busy
                | NamespaceConflict::PreparedParent
                | NamespaceConflict::ProtectionChanged)
        ) {
            locked.completed_cleanup.remove(&id);
        }
        finish_legacy_http_mutation(&mut locked, mutation);
        if let Err(error) = result {
            eprintln!("task {id} completed receipt cleanup: {error}");
        }
    }
}

#[cfg(test)]
fn dispatch_server_request(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
) -> Option<RpcResponse> {
    dispatch_transport_request(state, request, false)
}

fn dispatch_transport_request(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    tls: bool,
) -> Option<RpcResponse> {
    if request.method == "task.create_transfer" {
        let origins = Arc::clone(&state.lock_state().origins);
        let result = origins.create(
            state,
            request.params.as_ref().unwrap_or(&serde_json::Value::Null),
            tls,
        );
        return request.id.clone().map(|id| match result {
            Ok(value) => RpcResponse::success(Some(id), value),
            Err(error) => RpcResponse::error(Some(id), error),
        });
    }
    if request.method == "task.get" || request.method == "task.list" {
        let locked = state.lock_state();
        let result = if request.method == "task.list" {
            let mut tasks: Vec<_> = locked.core.tasks.list().collect();
            tasks.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
            Ok(serde_json::Value::Array(
                tasks
                    .into_iter()
                    .map(|task| origin_credentials::project(&locked, task))
                    .collect(),
            ))
        } else {
            request_task_id(request)
                .ok_or_else(|| RpcErrorObject::invalid_params("missing id"))
                .and_then(|id| {
                    locked
                        .core
                        .tasks
                        .get(&id)
                        .map(|task| origin_credentials::project(&locked, task))
                        .ok_or_else(|| RpcErrorObject::task_not_found("task not found"))
                })
        };
        return request.id.clone().map(|id| match result {
            Ok(value) => RpcResponse::success(Some(id), value),
            Err(error) => RpcResponse::error(Some(id), error),
        });
    }
    if let Err(error) = RpcDispatcher::validate_legacy_task_create(request) {
        return reply_error(request, error);
    }
    if request.method == "server.capabilities" || request.method.starts_with("torrent.inspect.") {
        return dispatch_inspection_request(state, request, tls);
    }
    if request.method == "task.start" {
        return start_http_task(state, request);
    }

    if request.method == "task.remove"
        && let Some(id) = request_task_id(request)
    {
        let origins = state.lock_state().origins.clone();
        return origins.remove(state, request, &id);
    }

    if request.method == "server.auth" {
        let schemes = {
            let locked = state.lock_state();
            locked.authentication.schemes()
        };
        return request.id.clone().map(|id| {
            RpcResponse::success(
                Some(id),
                serde_json::to_value(schemes).expect("authentication schemes serialize"),
            )
        });
    }

    if request.method == "task.create"
        && let Some(id) = request_task_id(request)
    {
        return create_legacy_task(state, request, id);
    }
    if matches!(
        request.method.as_str(),
        "task.queue" | "task.pause" | "task.resume"
    ) && let Some(id) = request_task_id(request)
        && let Some(result) = ftp_attempt::route(state, request, &id)
    {
        return match result {
            Ok(value) => reply_bool(request, value),
            Err(error) => reply_error(request, error),
        };
    }
    let response = {
        let mut locked = state.lock_state();
        if matches!(
            request.method.as_str(),
            "task.queue" | "task.pause" | "task.resume"
        ) && let Some(id) = request_task_id(request)
        {
            match ftp_recovery::route_control(&locked, request, &id) {
                ftp_recovery::FtpControlRoute::Handled(response) => return response,
                ftp_recovery::FtpControlRoute::Execute(action) => {
                    drop(locked);
                    return action.execute(state);
                }
                ftp_recovery::FtpControlRoute::Legacy => {}
            }
            if let Some(transfer) = locked.active_http.get(&id).cloned() {
                if request.method == "task.pause" {
                    drop(locked);
                    return pause_active_http_task(state, request, &id, transfer);
                }
                if request.method == "task.resume" {
                    drop(locked);
                    return resume_active_http_task(state, request, &id, transfer);
                }
            }
            if locked.namespace.mutation_busy(&id)
                || locked.stopped_http.contains_key(&id)
                || locked
                    .active_http
                    .get(&id)
                    .is_some_and(|t| t.remove_requested.load(Ordering::Acquire))
            {
                return reply_error(request, namespace_error(NamespaceConflict::Busy));
            }
        }
        RpcDispatcher::dispatch(&mut locked.core, request)
    };

    if request.method == "task.queue" {
        dispatch_available_http_tasks(state);
        if let Some(id) = request_task_id(request)
            && let Some(error) = state.lock_state().queued_namespace_errors.get(&id)
        {
            return reply_error(request, RpcErrorObject::invalid_params(error.clone()));
        }
    }
    response
}

fn dispatch_inspection_request(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    tls: bool,
) -> Option<RpcResponse> {
    // Only verified authentication configuration determines scope. Optional,
    // unverified credential fields never grant a separate principal.
    let (inspections, principal, ftp_dispatcher_registered) = {
        let locked = state.lock_state();
        if let Err(error) = locked.authentication.authorize(request) {
            return reply_error(request, error);
        }
        (
            Arc::clone(&locked.inspections),
            if locked.authentication.required {
                torrent_inspection::Principal::Authenticated
            } else {
                torrent_inspection::Principal::Anonymous
            },
            locked
                .core
                .engines
                .ftp_session_factory_for_protocol("ftp")
                .is_ok(),
        )
    };
    let params = request.params.as_ref().unwrap_or(&serde_json::Value::Null);
    let result = match request.method.as_str() {
        "server.capabilities" => {
            let mut capabilities = origin_credentials::capabilities(tls, ftp_dispatcher_registered);
            capabilities["torrent_inspect"] = inspections.capabilities(tls, principal);
            Ok(capabilities)
        }
        "torrent.inspect.begin" => {
            // Tracker work requires a response ID for later status and cancellation.
            if params.get("tracker_index").is_some() {
                request.id.as_ref()?;
            }
            inspections.begin_with_transport(principal, params, tls)
        }
        "torrent.inspect.status" | "torrent.inspect.cancel" => {
            let id = params
                .as_object()
                .filter(|params| params.len() == 1)
                .and_then(|params| params.get("inspection_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
            match id {
                Some(id) if request.method == "torrent.inspect.status" => {
                    inspections.status(principal, id)
                }
                Some(id) => inspections.cancel(principal, id),
                None => Err(RpcErrorObject::invalid_params(
                    "expected only a valid inspection_id",
                )),
            }
        }
        _ => Err(RpcErrorObject::method_not_found(
            "torrent inspection method",
        )),
    };
    request.id.clone().map(|id| match result {
        Ok(result) => RpcResponse::success(Some(id), result),
        Err(error) => RpcResponse::error(Some(id), error),
    })
}

const EVENT_PUMP_INTERVAL: Duration = Duration::from_millis(50);
const EVENT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
// Short enough that the poll adds no perceptible latency to the serialized
// RPC connections the CLI, the extension and the tests open one per request.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(5);

fn spawn_event_pump(state: Arc<Mutex<ServerState>>) {
    let result = std::thread::Builder::new()
        .name("nexum-events".to_owned())
        .spawn(move || {
            loop {
                if shutdown::received() {
                    break;
                }
                std::thread::sleep(EVENT_PUMP_INTERVAL);
                let mut locked = state.lock_state();
                collect_core_events(&mut locked);
            }
        });
    if let Err(error) = result {
        eprintln!("could not start event pump: {error}");
    }
}

/// Persists the latest sampled progress of every actively downloading HTTP
/// worker and makes committed state durable. This is the shutdown hook body
/// (D#12): HTTP workers sample progress into memory between commits, so their
/// in-memory value can be newer than the database; FTP workers commit at
/// their own throttle points and leave no fresher sample here. Mirrors the
/// managed stop policy — nothing is cancelled or joined; the workers stop with
/// the process and their persisted partials are recovered on restart.
fn persist_pending_progress(state: &Arc<Mutex<ServerState>>) {
    let mut locked = state.lock_state();
    // Snapshot first: the repository writes below need &mut core while the
    // map iteration holds an immutable borrow of the state.
    let pending: Vec<(TaskId, nexum_core::nexum_domain::Progress)> = locked
        .active_http
        .iter()
        // Only a downloading worker's sample is newer than its last commit:
        // pausing commits the fresher session progress and then freezes the
        // in-memory value (same policy as the worker poll loop), so writing a
        // paused task's sample would move the database backwards.
        .filter(|(id, _)| {
            locked.core.tasks.get(id).map(|task| task.state) == Some(TaskState::Downloading)
        })
        .map(|(id, transfer)| {
            let progress = transfer
                .fallback_progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            (id.clone(), progress)
        })
        .collect();
    for (id, progress) in pending {
        let _ = locked.core.update_progress(&id, progress);
    }
    let _ = locked.core.repository.flush();
}

/// Starts the report-only orphan partial scan (D#14) in the background. Called
/// after the serving point so the scan can never delay the Ready frame or the
/// accept loop (Motrix #2631: check for ownerless paths only once RPC is
/// serving). Finds `.nexum.part` files inside the confinement scan roots that
/// have no matching task row and reports them on stderr; deletion is left to
/// the later identity-verified cleanup design, so nothing here removes a file.
fn spawn_orphan_scan(state: Arc<Mutex<ServerState>>) {
    let result = std::thread::Builder::new()
        .name("nexum-orphan-scan".to_owned())
        .spawn(move || {
            let (roots, destinations) = {
                let locked = state.lock_state();
                let destinations = locked
                    .core
                    .tasks
                    .list()
                    .map(|task| task.destination.as_str().to_owned())
                    .collect::<HashSet<String>>();
                (locked.confinement.scan_roots(), destinations)
            };
            let report = orphan_scan::scan_orphan_partials(
                &roots,
                &destinations,
                &orphan_scan::ScanLimits::default(),
            );
            if report.is_quiet() {
                return;
            }
            if report.orphans.is_empty() {
                // Read failures only: the scan made no finding, so it must
                // not print a "0 partial file(s)" line that reads like one.
                for error in &report.errors {
                    eprintln!("orphan partial scan could not read a root: {error}");
                }
                return;
            }
            // "No task row in this server": a sibling server sharing the save
            // directory would see its in-flight partials here too; only the
            // deferred identity-verified design can tell those apart.
            eprintln!(
                "orphan partial scan: {} resumable partial file(s) with no task row in this server{}",
                report.orphans.len(),
                if report.truncated {
                    " (scan truncated at its limits)"
                } else {
                    ""
                }
            );
            for orphan in &report.orphans {
                eprintln!("  orphaned partial: {}", orphan.display());
            }
            if report.orphan_sidecars > 0 {
                eprintln!(
                    "  {} sidecar file(s) alongside them",
                    report.orphan_sidecars
                );
            }
            for error in &report.errors {
                eprintln!("  scan could not read: {error}");
            }
        });
    if let Err(error) = result {
        eprintln!("could not start orphan partial scan: {error}");
    }
}

fn write_json_line(stream: &mut SharedStream, encoded: &str) -> io::Result<()> {
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

const HTTP_MAX_HEADER_BYTES: usize = 16 * 1024;
const RPC_MAX_REQUEST_BYTES: usize = 1024 * 1024;
const HTTP_MAX_BODY_BYTES: usize = RPC_MAX_REQUEST_BYTES;
const REJECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

struct HttpRequest {
    method: String,
    path: String,
    content_length: Option<usize>,
    body: Vec<u8>,
    origin: Option<String>,
    content_type: Option<String>,
}

fn is_http_request_line(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    matches!(
        parts.next(),
        Some("GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "DELETE")
    ) && parts.next().is_some()
        && parts
            .next()
            .is_some_and(|version| version.starts_with("HTTP/"))
}

/// RFC 9110 token characters; a header name must consist entirely of these.
fn is_http_header_token(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '!' | '#'
                        | '$'
                        | '%'
                        | '&'
                        | '\''
                        | '*'
                        | '+'
                        | '-'
                        | '.'
                        | '^'
                        | '_'
                        | '`'
                        | '|'
                        | '~'
                )
        })
}

/// Header values must decode as UTF-8 (so lone surrogates cannot occur) and
/// must not contain C0/C1 control characters other than horizontal tab, nor
/// the Unicode line separators U+2028/U+2029. Deliberately more permissive
/// than the strict RFC 9110 VCHAR/obs-text ranges in both directions: values
/// are never reflected back, except for the charset-checked CORS origin.
fn is_http_header_value(value: &str) -> bool {
    !value.chars().any(|character| {
        (character.is_control() && character != '\t')
            || character == '\u{2028}'
            || character == '\u{2029}'
    })
}

fn write_http_response(
    stream: &mut SharedStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    cors_origin: Option<&str>,
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    if let Some(origin) = cors_origin {
        write!(stream, "Access-Control-Allow-Origin: {origin}\r\n")?;
        stream.write_all(b"Vary: Origin\r\n")?;
        stream.write_all(b"Access-Control-Allow-Methods: POST, OPTIONS\r\n")?;
        stream.write_all(b"Access-Control-Allow-Headers: Content-Type\r\n")?;
    }
    stream.write_all(b"Connection: close\r\n\r\n")?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_http_json(
    stream: &mut SharedStream,
    status: &str,
    value: &serde_json::Value,
    cors_origin: Option<&str>,
) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(|error| io::Error::other(error.to_string()))?;
    write_http_response(stream, status, "application/json", &body, cors_origin)
}

fn write_http_jsonrpc_response(
    stream: &mut SharedStream,
    response: Option<RpcResponse>,
    cors_origin: Option<&str>,
) -> io::Result<()> {
    let Some(response) = response else {
        return write_http_response(
            stream,
            "204 No Content",
            "application/json",
            &[],
            cors_origin,
        );
    };
    let encoded =
        serialize_response(&response).map_err(|error| io::Error::other(error.to_string()))?;
    write_http_response(
        stream,
        "200 OK",
        "application/json",
        encoded.as_bytes(),
        cors_origin,
    )
}

fn http_error(
    stream: &mut SharedStream,
    status: &str,
    message: &str,
    cors_origin: Option<&str>,
) -> io::Result<()> {
    write_http_json(
        stream,
        status,
        &serde_json::json!({"error": message}),
        cors_origin,
    )
}

fn http_cors_origin(origin: Option<&str>) -> Result<Option<&str>, ()> {
    let Some(origin) = origin else {
        return Ok(None);
    };
    let is_extension_origin = [
        "chrome-extension://",
        "moz-extension://",
        "safari-web-extension://",
    ]
    .into_iter()
    .any(|prefix| {
        origin.strip_prefix(prefix).is_some_and(|extension_id| {
            !extension_id.is_empty()
                && extension_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    });
    if is_extension_origin {
        Ok(Some(origin))
    } else {
        Err(())
    }
}

fn authorize_and_limit_request(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
) -> Result<(), RpcErrorObject> {
    let mut locked = state.lock_state();
    locked.authentication.authorize(request)?;
    if locked
        .rate_limiter
        .as_mut()
        .is_some_and(|limiter| !limiter.try_acquire(Instant::now()))
    {
        return Err(RpcErrorObject::rate_limited("rate limit exceeded"));
    }
    Ok(())
}

fn read_http_request(
    reader: &mut BufReader<SharedStream>,
    first_line: &str,
) -> io::Result<HttpRequest> {
    if first_line.len() > HTTP_MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTTP request line is too large",
        ));
    }
    let mut request_line = first_line.split_whitespace();
    let method = request_line.next().unwrap_or_default().to_owned();
    let path = request_line.next().unwrap_or_default().to_owned();
    let version = request_line.next().unwrap_or_default().to_owned();
    if method.is_empty() || path.is_empty() || !version.starts_with("HTTP/") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "malformed HTTP request line",
        ));
    }

    let mut header_bytes = first_line.len();
    let mut content_length = None;
    let mut content_type = None;
    let mut origin = None;
    loop {
        let line = match read_bounded_line(reader, HTTP_MAX_HEADER_BYTES - header_bytes)? {
            BoundedLine::Eof => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "HTTP headers ended unexpectedly",
                ));
            }
            BoundedLine::TooLarge => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "HTTP headers are too large",
                ));
            }
            BoundedLine::Data(bytes) => String::from_utf8(bytes).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "HTTP header is not UTF-8")
            })?,
        };
        header_bytes = header_bytes.saturating_add(line.len());
        if header_bytes > HTTP_MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "HTTP headers are too large",
            ));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "malformed HTTP header",
            ));
        };
        // read_bounded_line keeps the line terminator; validate the bare value.
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(value);
        // Lenient about surrounding whitespace: each connection handles
        // exactly one request and there is no downstream proxy, so obs-fold
        // smuggling through this leniency has no recipient.
        if !is_http_header_token(name.trim()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid HTTP header name",
            ));
        }
        if !is_http_header_value(value) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid HTTP header value",
            ));
        }
        if name.trim().eq_ignore_ascii_case("content-length") {
            let length = value.trim().parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid HTTP content length")
            })?;
            if content_length.replace(length).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "duplicate HTTP content length",
                ));
            }
        } else if name.trim().eq_ignore_ascii_case("content-type") {
            if content_type.replace(value.trim().to_owned()).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "duplicate HTTP content type",
                ));
            }
        } else if name.trim().eq_ignore_ascii_case("origin") {
            if origin.replace(value.trim().to_owned()).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "duplicate HTTP origin",
                ));
            }
        } else if name.trim().eq_ignore_ascii_case("transfer-encoding")
            && !value.trim().eq_ignore_ascii_case("identity")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "chunked HTTP requests are not supported",
            ));
        }
    }

    let mut body = Vec::new();
    if let Some(length) = content_length {
        if length > HTTP_MAX_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "HTTP request body is too large",
            ));
        }
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }
    Ok(HttpRequest {
        method,
        path,
        content_length,
        body,
        origin,
        content_type,
    })
}

fn handle_http_connection(
    mut stream: SharedStream,
    mut reader: BufReader<SharedStream>,
    first_line: String,
    state: Arc<Mutex<ServerState>>,
) -> io::Result<()> {
    let parsed = read_http_request(&mut reader, &first_line);
    let HttpRequest {
        method,
        path,
        content_length,
        body,
        origin,
        content_type,
    } = match parsed {
        Ok(request) => request,
        Err(error) => {
            stream.set_write_timeout(REJECTION_WRITE_TIMEOUT)?;
            return http_error(&mut stream, "400 Bad Request", &error.to_string(), None);
        }
    };
    let cors_origin = match http_cors_origin(origin.as_deref()) {
        Ok(origin) => origin,
        Err(()) => {
            return http_error(
                &mut stream,
                "403 Forbidden",
                "cross-origin request is not allowed",
                None,
            );
        }
    };

    if path != "/jsonrpc" {
        return http_error(
            &mut stream,
            "404 Not Found",
            "unknown HTTP endpoint",
            cors_origin,
        );
    }
    if method == "OPTIONS" {
        return write_http_response(
            &mut stream,
            "204 No Content",
            "application/json",
            &[],
            cors_origin,
        );
    }
    if method != "POST" {
        return http_error(
            &mut stream,
            "405 Method Not Allowed",
            "only POST /jsonrpc is supported",
            cors_origin,
        );
    }
    if !content_type.as_deref().is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return http_error(
            &mut stream,
            "415 Unsupported Media Type",
            "Content-Type application/json is required",
            cors_origin,
        );
    }
    if content_length.is_none() {
        return http_error(
            &mut stream,
            "411 Length Required",
            "HTTP content length is required",
            cors_origin,
        );
    }

    let request = match std::str::from_utf8(&body)
        .map_err(|error| error.to_string())
        .and_then(|body| parse_request(body).map_err(|error| error.to_string()))
    {
        Ok(request) => request,
        Err(error) => {
            let response = RpcResponse::error(None, RpcErrorObject::parse_error(error));
            return write_http_jsonrpc_response(&mut stream, Some(response), cors_origin);
        }
    };
    if let Err(error) = authorize_and_limit_request(&state, &request) {
        return write_http_jsonrpc_response(&mut stream, reply_error(&request, error), cors_origin);
    }
    if request.method == "events.subscribe" {
        return write_http_jsonrpc_response(
            &mut stream,
            reply_error(
                &request,
                RpcErrorObject::invalid_params("events.subscribe requires a TCP connection"),
            ),
            cors_origin,
        );
    }
    let response = dispatch_transport_request(&state, &request, stream.is_tls());
    write_http_jsonrpc_response(&mut stream, response, cors_origin)
}

fn handle_event_subscription(
    mut stream: SharedStream,
    state: Arc<Mutex<ServerState>>,
    request: RpcRequest,
) -> io::Result<()> {
    let (subscriber_id, receiver, mut last_delivered_sequence) = {
        let mut locked = state.lock_state();
        let (subscriber_id, receiver) = locked.events.subscribe();
        (subscriber_id, receiver, locked.events.current_sequence())
    };

    let acknowledged = request.id.clone().map(|id| {
        RpcResponse::success(
            Some(id),
            serde_json::json!({"subscribed": true, "method": EventNotification::METHOD}),
        )
    });
    if let Some(response) = acknowledged {
        let encoded =
            serialize_response(&response).map_err(|error| io::Error::other(error.to_string()))?;
        if let Err(error) = write_json_line(&mut stream, &encoded) {
            let mut locked = state.lock_state();
            locked.events.unsubscribe(subscriber_id);
            return Err(error);
        }
    }

    loop {
        match receiver.recv_timeout(EVENT_HEARTBEAT_INTERVAL) {
            Ok(notification) => {
                let encoded = serde_json::to_string(&notification)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                if let Err(error) = write_json_line(&mut stream, &encoded) {
                    let mut locked = state.lock_state();
                    locked.events.unsubscribe(subscriber_id);
                    return Err(error);
                }
                last_delivered_sequence = notification.params.sequence;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let heartbeat = EventNotification::new(
                    last_delivered_sequence,
                    EventEnvelope::new("events.heartbeat", serde_json::json!({})),
                );
                let encoded = serde_json::to_string(&heartbeat)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                if let Err(error) = write_json_line(&mut stream, &encoded) {
                    let mut locked = state.lock_state();
                    locked.events.unsubscribe(subscriber_id);
                    return Err(error);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let mut locked = state.lock_state();
    locked.events.unsubscribe(subscriber_id);
    Ok(())
}

fn handle_connection(mut stream: SharedStream, state: Arc<Mutex<ServerState>>) -> io::Result<()> {
    let reader_stream = stream.clone();
    let mut reader = BufReader::new(reader_stream);
    loop {
        let first_line = match read_bounded_line(&mut reader, RPC_MAX_REQUEST_BYTES)? {
            BoundedLine::Eof => break,
            BoundedLine::TooLarge => {
                stream.set_write_timeout(REJECTION_WRITE_TIMEOUT)?;
                let response = RpcResponse::error(
                    Some(serde_json::Value::Null),
                    RpcErrorObject::invalid_request("request exceeds the 1 MiB limit"),
                );
                let encoded = serialize_response(&response)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                write_json_line(&mut stream, &encoded)?;
                return Ok(());
            }
            BoundedLine::Data(bytes) => String::from_utf8(bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "request is not UTF-8"))?,
        };
        if first_line.trim().is_empty() {
            continue;
        }
        if is_http_request_line(&first_line) {
            return handle_http_connection(stream, reader, first_line, state);
        }

        let response = match parse_request(&first_line) {
            Ok(request) => match authorize_and_limit_request(&state, &request) {
                Err(error) => reply_error(&request, error),
                Ok(()) if request.method == "events.subscribe" => {
                    return handle_event_subscription(stream, state, request);
                }
                Ok(()) => dispatch_transport_request(&state, &request, stream.is_tls()),
            },
            Err(error) => {
                let response =
                    RpcResponse::error(None, RpcErrorObject::parse_error(error.to_string()));
                Some(response)
            }
        };

        if let Some(response) = response {
            let encoded = serialize_response(&response)
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            stream.write_all(encoded.as_bytes())?;
            stream.write_all(b"\n")?;
            stream.flush()?;
        }
    }

    Ok(())
}

fn parse_cli_flags() -> Result<(ServerConfig, PathBuf, bool, bool), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_cli_args(&args)
}

fn parse_cli_args(args: &[String]) -> Result<(ServerConfig, PathBuf, bool, bool), String> {
    let mut config = ServerConfig::default();
    let mut config_path = PathBuf::new();
    let mut show_version = false;
    let mut show_help = false;
    let mut has_cli_port = false;
    let mut has_cli_data_dir = false;
    let mut has_cli_max_connections = false;
    let mut has_cli_require_auth = false;
    let mut has_cli_auth_scheme = false;
    let mut has_cli_auth_token = false;
    let mut has_cli_tls_cert = false;
    let mut has_cli_tls_key = false;
    let mut cli_rate_limit_rps = None;
    let mut cli_rate_limit_burst = None;
    let mut has_cli_bandwidth = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                let path = args.get(i).ok_or("--config requires a path")?;
                if path.is_empty() {
                    return Err("--config requires a non-empty path".to_owned());
                }
                config_path = PathBuf::from(path);
            }
            "--port" => {
                has_cli_port = true;
                i += 1;
                if i < args.len()
                    && let Ok(port) = args[i].parse::<u16>()
                {
                    config.port = port;
                }
            }
            "--data-dir" => {
                has_cli_data_dir = true;
                i += 1;
                if i < args.len() {
                    config.data_dir = PathBuf::from(&args[i]);
                }
            }
            "--max-connections" => {
                has_cli_max_connections = true;
                i += 1;
                if i < args.len()
                    && let Ok(max) = args[i].parse::<usize>()
                {
                    config.max_connections = max;
                }
            }
            "--require-auth" => {
                has_cli_require_auth = true;
                i += 1;
                if i < args.len()
                    && let Ok(req) = args[i].parse::<bool>()
                {
                    config.require_auth = req;
                }
            }
            "--auth-scheme" => {
                has_cli_auth_scheme = true;
                i += 1;
                if i < args.len() {
                    config.auth_scheme = Some(args[i].clone());
                }
            }
            "--auth-token" => {
                has_cli_auth_token = true;
                i += 1;
                if i < args.len() {
                    config.auth_token = Some(args[i].clone());
                }
            }
            "--tls-cert-path" => {
                has_cli_tls_cert = true;
                i += 1;
                config.tls_cert_path = Some(PathBuf::from(
                    args.get(i).ok_or("--tls-cert-path requires a path")?,
                ));
            }
            "--tls-key-path" => {
                has_cli_tls_key = true;
                i += 1;
                config.tls_key_path = Some(PathBuf::from(
                    args.get(i).ok_or("--tls-key-path requires a path")?,
                ));
            }
            "--rate-limit-rps" => {
                i += 1;
                let value = args.get(i).ok_or("--rate-limit-rps requires a value")?;
                cli_rate_limit_rps = Some(
                    value
                        .parse::<f64>()
                        .map_err(|_| "--rate-limit-rps must be a positive finite number")?,
                );
            }
            "--rate-limit-burst" => {
                i += 1;
                let value = args.get(i).ok_or("--rate-limit-burst requires a value")?;
                cli_rate_limit_burst = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| "--rate-limit-burst must be a positive integer")?,
                );
            }
            "--bandwidth" => {
                has_cli_bandwidth = true;
                i += 1;
                let kind = args.get(i).ok_or("--bandwidth requires a value")?;
                if kind.eq_ignore_ascii_case("unlimited") {
                    config.bandwidth_policy = BandwidthPolicyKind::Unlimited;
                } else {
                    i += 1;
                    let limit = args.get(i).ok_or("--bandwidth requires a numeric limit")?;
                    config.bandwidth_policy = parse_bandwidth_policy(&format!("{kind} {limit}"))?;
                }
            }
            "--ftp-transfer-preview" => config.ftp_transfer_preview = true,
            "--version" => show_version = true,
            "--help" | "-h" => show_help = true,
            flag if flag.starts_with("--rate-limit-") => {
                return Err(format!("unknown rate limit option: {flag}"));
            }
            _ => {}
        }
        i += 1;
    }

    // Load from config file if provided, applying file defaults only where CLI didn't override
    if !config_path.as_os_str().is_empty() {
        let file_config = ServerConfig::from_file(config_path.to_str().unwrap_or(""))?;
        config.ftp_transfer_preview |= file_config.ftp_transfer_preview;
        config.tracker_policy = file_config.tracker_policy;
        if !has_cli_port {
            config.port = file_config.port;
        }
        if !has_cli_data_dir {
            config.data_dir = file_config.data_dir;
        }
        if !has_cli_max_connections {
            config.max_connections = file_config.max_connections;
        }
        if !has_cli_require_auth {
            config.require_auth = file_config.require_auth;
        }
        if !has_cli_auth_scheme {
            config.auth_scheme = file_config.auth_scheme;
        }
        if !has_cli_auth_token {
            config.auth_token = file_config.auth_token;
        }
        if !has_cli_tls_cert {
            config.tls_cert_path = file_config.tls_cert_path;
        }
        if !has_cli_tls_key {
            config.tls_key_path = file_config.tls_key_path;
        }
        if !has_cli_bandwidth {
            config.bandwidth_policy = file_config.bandwidth_policy;
        }
        if cli_rate_limit_rps.is_none() && cli_rate_limit_burst.is_none() {
            config.rate_limit = file_config.rate_limit;
        }
        // Confinement has no CLI flag; the file entry always wins over the
        // environment (ADR 0009).
        config.allowed_save_dirs = file_config.allowed_save_dirs;
        config.download_dir = file_config.download_dir;
    }
    if cli_rate_limit_rps.is_some() || cli_rate_limit_burst.is_some() {
        config.rate_limit = configured_rate_limit(cli_rate_limit_rps, cli_rate_limit_burst)?;
    }

    Ok((config, config_path, show_version, show_help))
}

fn print_usage() {
    eprintln!("usage: nexum-server [OPTIONS]");
    eprintln!("Options:");
    eprintln!("  --config PATH       Load config from file");
    eprintln!("  --port PORT         Server port (default: 39100)");
    eprintln!("  --data-dir PATH     Data directory (default: ./data)");
    eprintln!("  --managed           Desktop-managed mode; requires an absolute --data-dir");
    eprintln!("  --max-connections N Max concurrent connections (default: 100)");
    eprintln!("  --require-auth BOOL Require authentication for all requests");
    eprintln!("  --auth-scheme SCHEME Authentication scheme (Bearer or ApiKey)");
    eprintln!("  --auth-token TOKEN  Authentication secret");
    eprintln!("  --rate-limit-rps N  Maximum average RPC requests per second (requires burst)");
    eprintln!("  --rate-limit-burst N Maximum RPC burst size (requires rps)");
    eprintln!(
        "  --bandwidth P       Download bandwidth: `unlimited`, `fixed <bytes/sec>`, or `shared <total bytes/sec>` (default: unlimited)"
    );
    eprintln!("  --ftp-transfer-preview  Legacy managed-Desktop compatibility flag");
    eprintln!("  --tls-cert-path PATH PEM server certificate (enables TLS with key)");
    eprintln!("  --tls-key-path PATH PEM server private key (enables TLS with certificate)");
    eprintln!("  --version           Show server and protocol version");
    eprintln!("  --help, -h          Show this help");
}

fn lock_data_dir(data_dir: &Path) -> io::Result<File> {
    std::fs::create_dir_all(data_dir).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot create data directory {}: {error}",
                data_dir.display()
            ),
        )
    })?;
    let lock_path = data_dir.join(LOCK_FILE);
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot open data directory lock {}: {error}",
                    lock_path.display()
                ),
            )
        })?;
    lock_file.try_lock().map_err(|error| {
        io::Error::other(format!(
            "cannot acquire data directory lock {}: {error}",
            lock_path.display()
        ))
    })?;
    Ok(lock_file)
}

struct OpenedCore {
    namespace: DownloadNamespace,
    ftp: ftp_recovery::FtpRecoveryWorkers,
    completed_cleanup: HashSet<TaskId>,
    core: ServerCore,
    // Remember observed receipts until task removal, including while a task
    // waits for a scheduler slot. Disappearance must never permit a fresh GET.
    pending_completions: HashSet<TaskId>,
}

fn is_http_source(source: &str) -> bool {
    source.trim().split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn configured_core(config: &ServerConfig) -> io::Result<OpenedCore> {
    let mut opened = open_core(&config.data_dir, config.bandwidth_policy)?;
    if config.ftp_transfer_preview && !cfg!(target_os = "macos") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FTP transfer preview requires macOS",
        ));
    }
    if cfg!(target_os = "macos") {
        opened.core.engines.register(Box::new(ftp_attempt::Adapter));
    }
    Ok(opened)
}

fn open_core(data_dir: &Path, bandwidth_policy: BandwidthPolicyKind) -> io::Result<OpenedCore> {
    let canonical = std::fs::canonicalize(data_dir)?;
    let data_dir = canonical.as_path();
    let database_path = data_dir.join(DATABASE_FILE);
    let repository = SqliteRepository::open(&database_path)
        .map_err(|error| io::Error::other(format!("{}: {error}", database_path.display())))?;
    let mut core = Core::with_repository(
        SchedulerConfig {
            bandwidth_policy,
            ..SchedulerConfig::default()
        },
        repository,
    )
    .map_err(|error| io::Error::other(error.to_string()))?;
    let mut pending_completions = HashSet::new();
    let mut invalid_receipts = HashMap::new();
    let recovered = core
        .recover_server_publications(|task| match observe_http_receipt(task, data_dir) {
            HttpReceiptObservation::Absent | HttpReceiptObservation::LookupUnavailable(_) => false,
            HttpReceiptObservation::ObservedInvalid(error) => {
                pending_completions.insert(task.id.clone());
                invalid_receipts.insert(task.id.clone(), error);
                false
            }
            HttpReceiptObservation::BoundPending => {
                pending_completions.insert(task.id.clone());
                true
            }
        })
        .map_err(|error| io::Error::other(format!("task recovery failed: {error:?}")))?;
    for diagnostic in recovered.protections.diagnostics() {
        eprintln!("FTP publication recovery: {diagnostic}");
    }
    for diagnostic in recovered.staging_protections.diagnostics() {
        eprintln!("FTP staging recovery: {diagnostic}");
    }
    let mut completed_cleanup = HashSet::new();
    for task in core.tasks.list().cloned().collect::<Vec<_>>() {
        if core
            .repository
            .has_ftp_provenance(&task.id)
            .map_err(io::Error::other)?
        {
            continue;
        }
        let observation = invalid_receipts
            .remove(&task.id)
            .map(HttpReceiptObservation::ObservedInvalid)
            .unwrap_or_else(|| observe_http_receipt(&task.clone().into(), data_dir));
        if task.state == TaskState::Completed {
            if !matches!(observation, HttpReceiptObservation::Absent) {
                completed_cleanup.insert(task.id);
            }
            continue;
        }
        match observation {
            HttpReceiptObservation::Absent | HttpReceiptObservation::LookupUnavailable(_) => {}
            HttpReceiptObservation::BoundPending => {
                pending_completions.insert(task.id);
            }
            HttpReceiptObservation::ObservedInvalid(error) => {
                pending_completions.insert(task.id.clone());
                mark_recovery_failed(
                    &mut core,
                    &task.id,
                    format!("HTTP completion reconciliation: {error}"),
                )?;
            }
        }
    }
    let mut namespace =
        DownloadNamespace::new(recovered.protections, recovered.staging_protections);
    let mut ftp = ftp_recovery::FtpRecoveryWorkers::from_candidates(
        recovered.candidates,
        recovered
            .reserved_candidates
            .into_iter()
            .chain(recovered.prefix_candidates)
            .chain(recovered.paused_staging),
    );
    ftp.reserve(&mut namespace);
    Ok(OpenedCore {
        core,
        pending_completions,
        namespace,
        ftp,
        completed_cleanup,
    })
}

enum HttpReceiptObservation {
    Absent,
    // Metadata did not establish whether the receipt exists.
    LookupUnavailable(io::Error),
    BoundPending,
    ObservedInvalid(String),
}

fn observe_http_receipt(task: &StoredTask, data_dir: &Path) -> HttpReceiptObservation {
    if !is_http_source(task.source.as_str()) {
        return HttpReceiptObservation::Absent;
    }
    let context = CompletionContext::new(task.id.clone(), data_dir);
    match std::fs::symlink_metadata(completion_receipt_path(&context)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return HttpReceiptObservation::Absent,
        Err(e) => return HttpReceiptObservation::LookupUnavailable(e),
        Ok(_) => {}
    }
    let inspected = (|| {
        let destination =
            normalize_http_destination_without_creation(task.destination.as_str(), data_dir)
                .map_err(|e| format!("download parent: {e}"))?;
        has_pending_completion(
            &context,
            task.source.as_str(),
            destination.to_str().expect("normalized UTF-8 destination"),
            resumable_partial_path(&destination),
        )
        .map_err(|e| e.to_string())
    })();
    match inspected {
        Ok(true) => HttpReceiptObservation::BoundPending,
        Ok(false) => HttpReceiptObservation::ObservedInvalid(
            "observed completion receipt disappeared".into(),
        ),
        Err(e) => HttpReceiptObservation::ObservedInvalid(e),
    }
}

fn record_http_failure(
    core: &mut ServerCore,
    id: &TaskId,
    recovery_only: bool,
    error: String,
) -> io::Result<()> {
    if recovery_only {
        core.fail_task_without_retry(id, error)
            .map_err(|error| io::Error::other(format!("{error:?}")))
    } else {
        core.finish_task_with_error(id, TaskState::Failed, error)
            .map_err(|error| io::Error::other(format!("{error:?}")))
    }
}

/// Persist a reconciliation failure without entering the normal retry loop.
/// Retain the receipt as evidence instead of requesting the origin again.
fn mark_recovery_failed(core: &mut ServerCore, id: &TaskId, error: String) -> io::Result<()> {
    let mut task = core
        .tasks
        .remove(id)
        .map_err(|error| io::Error::other(format!("task recovery failed: {error}")))?;
    let previous_state = task.state;
    core.scheduler.forget_task(id, previous_state);
    task.state = TaskState::Failed;
    task.last_error = Some(error);
    core.tasks
        .restore(task)
        .map_err(|error| io::Error::other(format!("task recovery failed: {error}")))?;
    core.persist_task(id)
        .map_err(|error| io::Error::other(format!("task recovery failed: {error:?}")))
}

fn load_tls_server_config(config: &ServerConfig) -> io::Result<Option<Arc<rustls::ServerConfig>>> {
    let tls_config = TlsConfig {
        cert_path: config.tls_cert_path.clone(),
        key_path: config.tls_key_path.clone(),
        ca_path: None,
    };
    if tls_config.is_complete() {
        return tls_config
            .load_server_config()
            .map(|server| Some(Arc::new(server)))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()));
    }
    if config.tls_cert_path.is_some() || config.tls_key_path.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "tls_cert_path and tls_key_path must be configured together",
        ));
    }
    Ok(None)
}

fn managed_mode_requested(args: &[String]) -> bool {
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--managed" => return true,
            "--config" | "--port" | "--data-dir" | "--max-connections" | "--require-auth"
            | "--auth-scheme" | "--auth-token" | "--tls-cert-path" | "--tls-key-path"
            | "--rate-limit-rps" | "--rate-limit-burst" => index += 2,
            _ => index += 1,
        }
    }
    false
}

fn main() -> io::Result<()> {
    // Block termination signals on the main thread before anything else: every
    // thread spawned afterwards inherits the mask, and the watcher consumes
    // SIGTERM/SIGINT by running the registered shutdown hook (D#12).
    shutdown::block_and_spawn_watcher();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if managed_mode_requested(&args) {
        return managed::run(&args);
    }
    let (config, _config_path, show_version, show_help) =
        parse_cli_flags().map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

    if show_version {
        eprintln!("nexum-server {}", env!("CARGO_PKG_VERSION"));
        eprintln!("protocol {}", RpcDispatcher::version());
        return Ok(());
    }

    if show_help {
        print_usage();
        return Ok(());
    }

    run_standalone(config)
}

fn run_standalone(config: ServerConfig) -> io::Result<()> {
    run_standalone_with_origins(config, origin_credentials::Coordinator::production)
}

fn run_standalone_with_origins(
    config: ServerConfig,
    origins: impl FnOnce(&SqliteRepository) -> io::Result<Arc<origin_credentials::Coordinator>>,
) -> io::Result<()> {
    let authentication = AuthenticationConfig::from_server_config(&config)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let tls_server = load_tls_server_config(&config)?;
    if config.tracker_policy.is_some() && (!authentication.required || tls_server.is_none()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "magnet_udp_tracker_preview requires Server authentication and TLS",
        ));
    }
    // Fail fast on an invalid allow list before touching the data directory
    // (ADR 0009 decision 1); the startup diagnostics may name paths.
    let confinement = DownloadConfinement::resolve(&config)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

    let data_dir_lock = lock_data_dir(&config.data_dir)?;
    let opened = configured_core(&config)?;
    let inspections = Arc::new(torrent_inspection::Inspector::with_tracker_policy(
        config.tracker_policy.clone(),
    )?);
    let _inspection_shutdown = inspections.shutdown_guard();
    let origins = origins(&opened.core.repository)?;
    let state = Arc::new(Mutex::new(ServerState {
        origins,
        core: opened.core,
        pending_completions: opened.pending_completions,
        namespace: opened.namespace,
        worker_leases: HashMap::new(),
        queued_namespace_errors: HashMap::new(),
        ftp: opened.ftp,
        completed_cleanup: opened.completed_cleanup,
        _data_dir_lock: data_dir_lock,
        data_dir: std::fs::canonicalize(&config.data_dir)?,
        confinement,
        active_http: HashMap::new(),
        stopped_http: HashMap::new(),
        reconcile_completion: reconcile_http_transfer,
        events: EventHub::default(),
        authentication,
        rate_limiter: config
            .rate_limit
            .clone()
            .map(|limit| RateLimiter::new(limit, Instant::now())),
        inspections,
    }));
    #[cfg(all(test, target_os = "macos"))]
    ftp_recovery::tests::configure_bootstrap(&state);
    let hook_state = Arc::clone(&state);
    shutdown::register_shutdown_hook(move || persist_pending_progress(&hook_state));
    let address = format!("127.0.0.1:{}", config.port);
    let listener = TcpListener::bind(&address)?;
    let connection_limiter = ConnectionLimiter::new(config.max_connections);

    spawn_event_pump(Arc::clone(&state));
    eprintln!("Nexum server listening on {address}");
    eprintln!(
        "max_connections: {}, data_dir: {:?}, rate_limit: {:?}",
        config.max_connections, config.data_dir, config.rate_limit
    );

    origin_credentials::spawn_recovery(&state);
    kick_transfer_dispatch(&state);
    spawn_orphan_scan(Arc::clone(&state));

    // Non-blocking accept so the shutdown flag is polled regularly instead of
    // waiting for the next connection (mirrors the managed loop). Accepted
    // streams return to blocking mode; macOS inherits the listener's mode.
    listener.set_nonblocking(true)?;
    loop {
        if shutdown::received() {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // A failure here would tear down the whole server for one
                // connection; match the pre-wave posture of dropping it.
                if let Err(error) = stream.set_nonblocking(false) {
                    let _ = stream.shutdown(Shutdown::Both);
                    eprintln!("could not prepare incoming connection: {error}");
                    continue;
                }
                let Some(permit) = connection_limiter.try_acquire() else {
                    let _ = stream.shutdown(Shutdown::Both);
                    eprintln!("connection limit reached; closing incoming connection");
                    continue;
                };
                let stream = match tls_server.as_ref() {
                    Some(config) => match ServerConnection::new(Arc::clone(config)) {
                        Ok(connection) => SharedStream::tls(StreamOwned::new(connection, stream)),
                        Err(error) => {
                            eprintln!("could not initialize TLS connection: {error}");
                            continue;
                        }
                    },
                    None => SharedStream::plain(stream),
                };
                let state = Arc::clone(&state);
                std::thread::spawn(move || {
                    let _permit = permit;
                    if let Err(error) = stream.complete_handshake() {
                        eprintln!("TLS handshake failed: {error}");
                        return;
                    }
                    if let Err(error) = handle_connection(stream, state) {
                        eprintln!("connection error: {error}");
                    }
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => eprintln!("accept error: {error}"),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn managed_args(options: &[&str]) -> Vec<String> {
        options.iter().map(|option| (*option).to_owned()).collect()
    }

    #[test]
    fn managed_mode_detection_preserves_external_option_values() {
        for flag in [
            "--config",
            "--port",
            "--data-dir",
            "--max-connections",
            "--require-auth",
            "--auth-scheme",
            "--auth-token",
            "--tls-cert-path",
            "--tls-key-path",
            "--rate-limit-rps",
            "--rate-limit-burst",
        ] {
            assert!(!managed_mode_requested(&managed_args(&[flag, "--managed"])));
        }
        let args = managed_args(&[
            "--auth-scheme",
            "Bearer",
            "--auth-token",
            "--managed",
            "--require-auth",
            "true",
        ]);
        assert!(!managed_mode_requested(&args));
        let (config, _, _, _) = parse_cli_args(&args).unwrap();
        assert!(config.require_auth);
        assert_eq!(config.auth_token.as_deref(), Some("--managed"));
    }

    #[test]
    fn managed_mode_detection_accepts_real_option_in_any_position() {
        for options in [
            vec!["--managed", "--data-dir", "/tmp/nexum"],
            vec!["--data-dir", "/tmp/nexum", "--managed"],
            vec!["--auth-token", "--managed", "--managed"],
            vec!["--ignored", "--managed"],
        ] {
            assert!(managed_mode_requested(&managed_args(&options)));
        }
        assert!(!managed_mode_requested(&managed_args(&[
            "--ignored",
            "value"
        ])));
    }

    #[test]
    fn bandwidth_policy_parses_all_forms() {
        assert_eq!(
            parse_bandwidth_policy("unlimited").unwrap(),
            BandwidthPolicyKind::Unlimited
        );
        assert_eq!(
            parse_bandwidth_policy(" UNLIMITED ").unwrap(),
            BandwidthPolicyKind::Unlimited
        );
        assert_eq!(
            parse_bandwidth_policy("fixed 1000").unwrap(),
            BandwidthPolicyKind::Fixed {
                bytes_per_second: 1000
            }
        );
        assert_eq!(
            parse_bandwidth_policy("shared 2000").unwrap(),
            BandwidthPolicyKind::Shared {
                total_bytes_per_second: 2000
            }
        );
        assert!(
            parse_bandwidth_policy("fixed").is_err(),
            "fixed requires a limit"
        );
        assert!(
            parse_bandwidth_policy("fixed 0").is_err(),
            "a zero limit is rejected"
        );
        assert!(
            parse_bandwidth_policy("fixed -5").is_err(),
            "a negative limit is rejected"
        );
        assert!(
            parse_bandwidth_policy("bogus 5").is_err(),
            "an unknown policy is rejected"
        );
    }

    #[test]
    fn cli_bandwidth_flag_parses() {
        let (config, _, _, _) =
            parse_cli_args(&managed_args(&["--bandwidth", "fixed", "1000"])).unwrap();
        assert_eq!(
            config.bandwidth_policy,
            BandwidthPolicyKind::Fixed {
                bytes_per_second: 1000
            }
        );
        let (config, _, _, _) =
            parse_cli_args(&managed_args(&["--bandwidth", "shared", "2000"])).unwrap();
        assert_eq!(
            config.bandwidth_policy,
            BandwidthPolicyKind::Shared {
                total_bytes_per_second: 2000
            }
        );
        let (config, _, _, _) =
            parse_cli_args(&managed_args(&["--bandwidth", "unlimited"])).unwrap();
        assert_eq!(config.bandwidth_policy, BandwidthPolicyKind::Unlimited);
        assert!(
            parse_cli_args(&managed_args(&["--bandwidth", "fixed"])).is_err(),
            "fixed requires a limit"
        );
        // No flag means unlimited.
        let (config, _, _, _) = parse_cli_args(&managed_args(&[])).unwrap();
        assert_eq!(config.bandwidth_policy, BandwidthPolicyKind::Unlimited);
    }

    #[test]
    fn config_file_bandwidth_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "nexum-server-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "port = 39999").unwrap();
        writeln!(file, "bandwidth = shared 5000").unwrap();
        let config = ServerConfig::from_file(path.to_str().unwrap()).unwrap();
        assert_eq!(config.port, 39999);
        assert_eq!(
            config.bandwidth_policy,
            BandwidthPolicyKind::Shared {
                total_bytes_per_second: 5000
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_mode_requires_explicit_absolute_data_dir() {
        for options in [
            vec!["--managed"],
            vec!["--managed", "--data-dir"],
            vec!["--managed", "--data-dir", "./data"],
            vec!["--managed", "--data-dir", ""],
        ] {
            assert!(managed::parse_args(&managed_args(&options)).is_err());
        }
        let config = managed::parse_args(&managed_args(&[
            "--managed",
            "--data-dir",
            "/tmp/nexum-managed",
            "--max-connections",
            "12",
        ]))
        .unwrap();
        assert_eq!(config.port, 0);
        assert_eq!(config.max_connections, 12);
        assert!(config.require_auth);
        assert_eq!(config.auth_scheme.as_deref(), Some("Bearer"));
        assert!(config.auth_token.is_none());
        assert!(config.tls_cert_path.is_none());
        assert!(config.tls_key_path.is_none());
        assert!(config.rate_limit.is_none());
    }

    #[test]
    fn managed_mode_rejects_external_flags_and_duplicate_options() {
        for flag in [
            "--config",
            "--port",
            "--require-auth",
            "--auth-scheme",
            "--auth-token",
            "--tls-cert-path",
            "--tls-key-path",
            "--rate-limit-rps",
            "--rate-limit-burst",
            "--version",
            "--help",
            "--unknown",
        ] {
            let args = managed_args(&[
                "--managed",
                "--data-dir",
                "/tmp/nexum-managed",
                flag,
                "private-token-do-not-log",
            ]);
            let error = managed::parse_args(&args).unwrap_err();
            assert!(!error.contains("private-token-do-not-log"));
        }
        for options in [
            vec!["--managed", "--managed", "--data-dir", "/tmp/nexum"],
            vec![
                "--managed",
                "--data-dir",
                "/tmp/nexum",
                "--data-dir",
                "/tmp/nexum",
            ],
            vec![
                "--managed",
                "--data-dir",
                "/tmp/nexum",
                "--max-connections",
                "10",
                "--max-connections",
                "10",
            ],
        ] {
            assert!(managed::parse_args(&managed_args(&options)).is_err());
        }
    }

    #[test]
    fn managed_mode_rejects_zero_or_invalid_connection_limit() {
        for limit in ["0", "-1", "invalid", "184467440737095516160"] {
            assert!(
                managed::parse_args(&managed_args(&[
                    "--managed",
                    "--data-dir",
                    "/tmp/nexum",
                    "--max-connections",
                    limit,
                ]))
                .is_err()
            );
        }
    }

    #[test]
    fn config_from_default_returns_defaults() {
        let config = ServerConfig::default();
        assert_eq!(config.port, 39100);
        assert_eq!(config.max_connections, 100);
        assert_eq!(config.data_dir, PathBuf::from("./data"));
        assert!(!config.require_auth);
        assert!(config.auth_scheme.is_none());
        assert!(config.auth_token.is_none());
        assert!(config.rate_limit.is_none());
    }

    #[test]
    fn default_server_registers_ftp_dispatcher_only_on_macos() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data_dir = std::env::temp_dir().join(format!(
            "nexum-server-ftp-capability-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&data_dir).unwrap();
        let config = ServerConfig {
            data_dir: data_dir.clone(),
            ..ServerConfig::default()
        };
        let opened = configured_core(&config).unwrap();
        let dispatcher_registered = opened
            .core
            .engines
            .ftp_session_factory_for_protocol("ftp")
            .is_ok();
        let capabilities = origin_credentials::capabilities(true, dispatcher_registered);

        assert_eq!(dispatcher_registered, cfg!(target_os = "macos"));
        assert_eq!(capabilities["ftp"]["transfer"], cfg!(target_os = "macos"));
        drop(opened);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn server_version_returns_correct_value() {
        assert_eq!(RpcDispatcher::version(), "1");
    }

    #[test]
    fn connection_limiter_releases_permit_when_handler_finishes() {
        let limiter = ConnectionLimiter::new(1);
        let permit = limiter.try_acquire().expect("first connection should fit");
        assert!(limiter.try_acquire().is_none());
        drop(permit);
        assert!(limiter.try_acquire().is_some());
    }

    #[test]
    fn zero_connection_limit_rejects_all_connections() {
        let limiter = ConnectionLimiter::new(0);
        assert!(limiter.try_acquire().is_none());
    }

    #[test]
    fn rate_limiter_refills_at_configured_rate_up_to_burst() {
        let start = Instant::now();
        let mut limiter = RateLimiter::new(
            RateLimit {
                requests_per_second: 2.0,
                burst_size: 2,
            },
            start,
        );
        assert!(limiter.try_acquire(start));
        assert!(limiter.try_acquire(start));
        assert!(!limiter.try_acquire(start));
        assert!(limiter.try_acquire(start + Duration::from_millis(500)));
        assert!(!limiter.try_acquire(start + Duration::from_millis(500)));
        assert!(limiter.try_acquire(start + Duration::from_secs(10)));
        assert!(limiter.try_acquire(start + Duration::from_secs(10)));
        assert!(!limiter.try_acquire(start + Duration::from_secs(10)));
    }

    #[test]
    fn rate_limit_requires_complete_positive_finite_configuration() {
        assert!(configured_rate_limit(None, None).unwrap().is_none());
        assert!(
            configured_rate_limit(Some(10.0), Some(20))
                .unwrap()
                .is_some()
        );
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(configured_rate_limit(Some(invalid), Some(20)).is_err());
        }
        assert!(configured_rate_limit(Some(10.0), Some(0)).is_err());
        assert!(configured_rate_limit(Some(10.0), None).is_err());
        assert!(configured_rate_limit(None, Some(20)).is_err());
    }

    #[test]
    fn parse_config_file_with_all_fields() {
        let dir = std::env::temp_dir().join("nexum-server-test-config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        {
            let mut f = std::fs::File::create(&config_file).unwrap();
            writeln!(f, "port=8080").unwrap();
            writeln!(f, "max_connections=50").unwrap();
            writeln!(f, "data_dir=/tmp/nexum").unwrap();
            writeln!(f, "require_auth=true").unwrap();
            writeln!(f, "auth_scheme=ApiKey").unwrap();
            writeln!(f, "auth_token=test-secret").unwrap();
            writeln!(f, "rate_limit_rps=10").unwrap();
            writeln!(f, "rate_limit_burst=20").unwrap();
            writeln!(f, "tls_cert_path=/tmp/server-cert.pem").unwrap();
            writeln!(f, "tls_key_path=/tmp/server-key.pem").unwrap();
        }
        let config = ServerConfig::from_file(config_file.to_str().unwrap()).unwrap();
        assert_eq!(config.port, 8080);
        assert_eq!(config.max_connections, 50);
        assert_eq!(config.data_dir, PathBuf::from("/tmp/nexum"));
        assert!(config.require_auth);
        assert_eq!(config.auth_scheme.as_deref(), Some("ApiKey"));
        assert_eq!(config.auth_token.as_deref(), Some("test-secret"));
        let rate_limit = config.rate_limit.unwrap();
        assert_eq!(rate_limit.requests_per_second, 10.0);
        assert_eq!(rate_limit.burst_size, 20);
        assert_eq!(
            config.tls_cert_path,
            Some(PathBuf::from("/tmp/server-cert.pem"))
        );
        assert_eq!(
            config.tls_key_path,
            Some(PathBuf::from("/tmp/server-key.pem"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_config_file_uses_defaults_for_missing_fields() {
        let dir = std::env::temp_dir().join("nexum-server-test-partial");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        {
            let mut f = std::fs::File::create(&config_file).unwrap();
            writeln!(f, "port=9090").unwrap();
            // Only port is set, max_connections and data_dir should use defaults
        }
        let config = ServerConfig::from_file(config_file.to_str().unwrap()).unwrap();
        assert_eq!(config.port, 9090);
        assert_eq!(config.max_connections, 100);
        assert_eq!(config.data_dir, PathBuf::from("./data"));
        assert!(config.tls_cert_path.is_none());
        assert!(config.tls_key_path.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_rejects_incomplete_tls_paths() {
        let dir = std::env::temp_dir().join("nexum-server-test-tls-partial");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        std::fs::write(&config_file, "tls_cert_path=/tmp/server-cert.pem\n").unwrap();
        let config = ServerConfig::from_file(config_file.to_str().unwrap()).unwrap();
        assert!(load_tls_server_config(&config).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_config_file_ignores_comments() {
        let dir = std::env::temp_dir().join("nexum-server-test-comments");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        {
            let mut f = std::fs::File::create(&config_file).unwrap();
            writeln!(f, "# This is a comment").unwrap();
            writeln!(f, "port=4444").unwrap();
        }
        let config = ServerConfig::from_file(config_file.to_str().unwrap()).unwrap();
        assert_eq!(config.port, 4444);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_config_file_returns_error_for_missing_file() {
        let result = ServerConfig::from_file("/nonexistent/path/config.txt");
        assert!(result.is_err());
    }

    #[test]
    fn parse_config_file_rejects_incomplete_rate_limit() {
        let dir =
            std::env::temp_dir().join(format!("nexum-server-rate-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        std::fs::write(&config_file, "rate_limit_rps=10\n").unwrap();
        assert!(ServerConfig::from_file(config_file.to_str().unwrap()).is_err());
        std::fs::write(&config_file, "rate_limit_rps=NaN\nrate_limit_burst=20\n").unwrap();
        assert!(ServerConfig::from_file(config_file.to_str().unwrap()).is_err());
        std::fs::write(&config_file, "rate_limit_rpss=10\nrate_limit_bursts=20\n").unwrap();
        assert!(ServerConfig::from_file(config_file.to_str().unwrap()).is_err());
        std::fs::write(&config_file, "rate_limit_rps 10\nrate_limit_burst=20\n").unwrap();
        assert!(ServerConfig::from_file(config_file.to_str().unwrap()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn configured_credential_requires_a_supported_complete_pair() {
        let mut config = ServerConfig::default();
        assert_eq!(config.configured_credential().unwrap(), None);

        config.auth_scheme = Some("bearer".to_owned());
        config.auth_token = Some("test-secret".to_owned());
        assert_eq!(
            config.configured_credential().unwrap(),
            Some(Credential::Bearer {
                token: "test-secret".to_owned()
            })
        );

        config.auth_scheme = Some("Basic".to_owned());
        assert_eq!(
            config.configured_credential().unwrap_err(),
            "auth_scheme must be Bearer or ApiKey"
        );

        config.auth_scheme = Some("ApiKey".to_owned());
        config.auth_token = Some("  ".to_owned());
        assert_eq!(
            config.configured_credential().unwrap_err(),
            "auth_token must not be empty"
        );
    }

    #[test]
    fn required_auth_rejects_missing_credentials_at_startup_configuration() {
        let config = ServerConfig {
            require_auth: true,
            ..ServerConfig::default()
        };
        assert_eq!(
            AuthenticationConfig::from_server_config(&config)
                .err()
                .unwrap(),
            "require_auth=true requires auth_scheme and a non-empty auth_token"
        );
    }

    #[test]
    fn parse_args_returns_default_config_without_flags() {
        let (config, config_path, show_version, show_help) = parse_cli_args(&[]).unwrap();
        assert_eq!(config.port, 39100);
        assert_eq!(config.max_connections, 100);
        assert!(config_path.as_os_str().is_empty());
        assert!(!show_version);
        assert!(!show_help);
    }

    #[test]
    fn parse_args_rejects_incomplete_rate_limit_and_missing_config_file() {
        let rps_only = ["--rate-limit-rps".to_owned(), "10".to_owned()];
        assert!(parse_cli_args(&rps_only).is_err());
        let invalid_burst = [
            "--rate-limit-rps".to_owned(),
            "10".to_owned(),
            "--rate-limit-burst".to_owned(),
            "0".to_owned(),
        ];
        assert!(parse_cli_args(&invalid_burst).is_err());
        let missing_config = [
            "--config".to_owned(),
            "/nonexistent/path/config.txt".to_owned(),
        ];
        assert!(parse_cli_args(&missing_config).is_err());
        let empty_config = ["--config".to_owned(), String::new()];
        assert!(parse_cli_args(&empty_config).is_err());
        let misspelled_flag = ["--rate-limit-rsp".to_owned(), "10".to_owned()];
        assert!(parse_cli_args(&misspelled_flag).is_err());
    }

    #[test]
    fn cli_rate_limit_pair_overrides_config_file_pair() {
        let dir =
            std::env::temp_dir().join(format!("nexum-server-rate-override-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.txt");
        std::fs::write(&config_file, "rate_limit_rps=10\nrate_limit_burst=20\n").unwrap();
        let args = [
            "--config".to_owned(),
            config_file.to_string_lossy().into_owned(),
            "--rate-limit-rps".to_owned(),
            "5".to_owned(),
            "--rate-limit-burst".to_owned(),
            "7".to_owned(),
        ];
        let (config, _, _, _) = parse_cli_args(&args).unwrap();
        let rate_limit = config.rate_limit.unwrap();
        assert_eq!(rate_limit.requests_per_second, 5.0);
        assert_eq!(rate_limit.burst_size, 7);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn event_hub_broadcasts_sequenced_notifications_and_cleans_closed_subscribers() {
        let mut hub = EventHub::default();
        let (_, first) = hub.subscribe();
        let (_, second) = hub.subscribe();

        hub.publish(vec![EventEnvelope::new(
            "task.created",
            serde_json::json!({"task_id": "one"}),
        )]);

        assert_eq!(first.recv().unwrap().params.sequence, 1);
        assert_eq!(second.recv().unwrap().params.event, "task.created");
        assert_eq!(hub.subscriber_count(), 2);

        drop(first);
        hub.publish(vec![EventEnvelope::new(
            "task.removed",
            serde_json::json!({"task_id": "one"}),
        )]);
        assert_eq!(hub.subscriber_count(), 1);
        assert_eq!(second.recv().unwrap().params.sequence, 2);
    }

    #[test]
    fn the_shutdown_hook_commits_fresh_samples_but_not_paused_ones() {
        // The hook body (D#12): an actively downloading worker's in-memory
        // sample can be newer than the database, while a paused task's sample
        // is frozen older than the progress its pause committed. The hook must
        // commit the former and leave the latter untouched. The integration
        // test only proves the process exits cleanly; this pins what the hook
        // actually writes.
        use nexum_core::nexum_domain::{Destination, DownloadSource, Progress};
        use nexum_core::nexum_task::DownloadTask;
        use recovery_readiness_tests::{RecoveryFixture, state_for};

        const MIB: u64 = 1024 * 1024;
        let fixture = RecoveryFixture::new();
        let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
        let mut state = state_for(&fixture, opened);

        // Seed both tasks after recovery so the database rows and the
        // in-memory states are exactly what this test sets: committed 1 MiB /
        // Downloading and 3 MiB / Paused.
        let mut active = DownloadTask::new(
            "hook-active",
            DownloadSource::new(&fixture.source),
            Destination::new(fixture.destination.to_string_lossy()),
        );
        active.state = TaskState::Downloading;
        active.progress = Progress::new(MIB, Some(64 * MIB));
        state
            .core
            .repository
            .insert(StoredTask::from(active.clone()))
            .unwrap();
        state.core.tasks.restore(active).unwrap();

        let mut paused = DownloadTask::new(
            "hook-paused",
            DownloadSource::new(&fixture.source),
            Destination::new(fixture.destination.to_string_lossy()),
        );
        paused.state = TaskState::Paused;
        paused.progress = Progress::new(3 * MIB, Some(64 * MIB));
        state
            .core
            .repository
            .insert(StoredTask::from(paused.clone()))
            .unwrap();
        state.core.tasks.restore(paused).unwrap();

        // In-memory samples: the downloading worker sampled ahead of its last
        // commit (5 MiB > 1 MiB); the paused worker's sample is stale
        // (2 MiB < the 3 MiB its pause committed).
        let seed_transfer = |id: &str, fallback: Progress| HttpTransfer {
            id: TaskId::from(id),
            source: fixture.source.clone(),
            destination: fixture.destination.to_string_lossy().into_owned(),
            destination_path: fixture.destination.clone(),
            partial_path: resumable_partial_path(&fixture.destination),
            completion_context: CompletionContext::new("hook", &fixture.data),
            control: HttpTransferControl::new(),
            completion: Arc::new(HttpWorkerCompletion::default()),
            fallback_progress: Arc::new(Mutex::new(fallback)),
            pause_resume: Arc::new(Mutex::new(0)),
            remove_requested: Arc::new(AtomicBool::new(false)),
            recovery_only: false,
            session_factory: None,
        };
        state.active_http.insert(
            TaskId::from("hook-active"),
            seed_transfer("hook-active", Progress::new(5 * MIB, Some(64 * MIB))),
        );
        state.active_http.insert(
            TaskId::from("hook-paused"),
            seed_transfer("hook-paused", Progress::new(2 * MIB, Some(64 * MIB))),
        );

        persist_pending_progress(&Arc::new(Mutex::new(state)));

        // Read back through a second connection: the values must have reached
        // the database, not just the in-memory task service.
        let repository = SqliteRepository::open(fixture.data.join(DATABASE_FILE)).unwrap();
        let active_stored = repository
            .get(&TaskId::from("hook-active"))
            .unwrap()
            .unwrap();
        assert_eq!(
            active_stored.progress.downloaded_bytes,
            5 * MIB,
            "the downloading task's newer sample must reach the database"
        );
        let paused_stored = repository
            .get(&TaskId::from("hook-paused"))
            .unwrap()
            .unwrap();
        assert_eq!(
            paused_stored.progress.downloaded_bytes,
            3 * MIB,
            "a paused task's frozen sample must not move the database backwards"
        );
    }
}

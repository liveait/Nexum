//! Single-connection plain FTP reception into a caller-owned file.

mod completion;
mod reply;
mod resume;
pub use completion::{
    FtpCompletionGuard, FtpCompletionProof, FtpCompletionRequest, FtpNamespaceIdentity,
    FtpPublicationError, FtpPublicationPlan, FtpPublicationProtection, FtpPublicationRequest,
    FtpPublishedCompletion, FtpRecoveryObjects, create_reserved_staging, open_download_parent,
    open_held_staging, publish_completion_with_guard, receive_complete,
    reconcile_publication_with_guard, resume_complete, verify_completion,
    verify_completion_with_guard,
};
pub use resume::{
    FtpCheckpointRequest, FtpCredentialBinding, FtpPathMode, FtpPrefixProof, FtpReservedProtection,
    FtpResumeBinding, FtpResumeRequest, FtpStagingProtection, FtpStagingReservation, checkpoint,
    repair_uncommitted_tail, resume,
};

use std::fmt;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, Write};
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nexum_domain::Progress;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::HttpTransferControl;
use crate::{
    EngineTaskState, FtpTransferSession, FtpTransferSessionFactory, FtpTransferSessionOutcome,
};
use reply::{Reply, read_reply};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const DATA_TIMEOUT: Duration = Duration::from_secs(8);
const CONTROL_POLL: Duration = Duration::from_millis(100);

pub enum FtpCredentials<'a> {
    Anonymous,
    Password {
        username: &'a str,
        password: &'a str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FtpStage {
    Connect,
    Greeting,
    Login,
    BinaryMode,
    Size,
    Passive,
    Retrieve,
    Data,
    Completion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FtpReceiveError {
    Cancelled,
    InvalidRequest,
    ControlAlreadyUsed,
    InvalidTarget,
    LocalIo(io::ErrorKind),
    NetworkIo(FtpStage, io::ErrorKind),
    TimedOut(FtpStage),
    InvalidReply(FtpStage),
    Rejected(FtpStage, u16),
    LengthMismatch,
    SourceSizeChanged,
    InvalidProof,
    ResumeBindingMismatch,
    FileIdentityMismatch,
    LocalPrefixMismatch,
    RemotePrefixMismatch,
    UncommittedTail,
    WorkerPanicked,
}

impl fmt::Display for FtpReceiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("FTP receive cancelled"),
            Self::InvalidRequest => formatter.write_str("invalid FTP request"),
            Self::ControlAlreadyUsed => formatter.write_str("FTP control already used"),
            Self::InvalidTarget => formatter.write_str("FTP requires an empty regular file"),
            Self::LocalIo(kind) => write!(formatter, "FTP file I/O failed ({kind})"),
            Self::NetworkIo(stage, kind) => write!(formatter, "FTP {stage:?} I/O failed ({kind})"),
            Self::TimedOut(stage) => write!(formatter, "FTP {stage:?} timed out"),
            Self::InvalidReply(stage) => write!(formatter, "invalid FTP {stage:?} reply"),
            Self::Rejected(stage, code) => write!(formatter, "FTP {stage:?} rejected ({code})"),
            Self::LengthMismatch => formatter.write_str("FTP data length does not match SIZE"),
            Self::SourceSizeChanged => formatter.write_str("FTP source SIZE changed"),
            Self::InvalidProof => formatter.write_str("invalid FTP proof"),
            Self::ResumeBindingMismatch => formatter.write_str("FTP resume binding mismatch"),
            Self::FileIdentityMismatch => formatter.write_str("FTP held file identity mismatch"),
            Self::LocalPrefixMismatch => formatter.write_str("FTP local file does not match proof"),
            Self::RemotePrefixMismatch => formatter.write_str("FTP origin prefix does not match"),
            Self::UncommittedTail => formatter.write_str("FTP file has an uncommitted tail"),
            Self::WorkerPanicked => formatter.write_str("FTP receive worker panicked"),
        }
    }
}

impl std::error::Error for FtpReceiveError {}

pub enum FtpSessionCredentials {
    Anonymous,
    Password { username: String, password: String },
}

impl fmt::Debug for FtpSessionCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Anonymous => formatter.write_str("Anonymous"),
            Self::Password { .. } => formatter.write_str("Password([REDACTED])"),
        }
    }
}

pub struct FtpTransferSessionRequest {
    pub endpoint: SocketAddr,
    pub command_path: String,
    pub credentials: FtpSessionCredentials,
    pub staging: File,
    pub parent: File,
    pub binding: FtpResumeBinding,
    pub owner_generation: String,
    pub prefix_proof: Option<FtpPrefixProof>,
    pub control: FtpTransferControl,
}

impl fmt::Debug for FtpTransferSessionRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpTransferSessionRequest")
            .field("endpoint", &self.endpoint)
            .field("command_path", &"[REDACTED]")
            .field("credentials", &self.credentials)
            .field("staging", &"[HELD FILE]")
            .field("parent", &"[HELD FILE]")
            .field("binding", &"[REDACTED]")
            .field("owner_generation", &"[REDACTED]")
            .field(
                "prefix_proof",
                &self.prefix_proof.as_ref().map(|_| "[PRESENT]"),
            )
            .finish_non_exhaustive()
    }
}

pub struct FtpSessionFactory;

impl FtpTransferSessionFactory for FtpSessionFactory {
    fn start(
        &self,
        request: FtpTransferSessionRequest,
    ) -> Result<Box<dyn FtpTransferSession>, FtpReceiveError> {
        let invalid = request.endpoint.port() == 0
            || request.command_path != request.binding.command_path
            || !valid_arg(&request.command_path, 32768, false)
            || !valid_arg(&request.owner_generation, 256, false)
            || request.prefix_proof.as_ref().is_some_and(|proof| {
                proof.encode().is_err()
                    || proof.binding() != &request.binding
                    || proof.attempt_generation() == request.owner_generation
            });
        if invalid {
            request.control.finish_if_unstarted();
            return Err(FtpReceiveError::InvalidRequest);
        }
        if request.control.is_finished() {
            return Err(FtpReceiveError::ControlAlreadyUsed);
        }
        if let Some(proof) = &request.prefix_proof {
            request.control.record_progress_snapshot(proof.progress());
        }

        let session_control = request.control.clone();
        let worker_control = request.control.clone();
        let state = Arc::new(Mutex::new(SessionStatus::Downloading));
        let error = Arc::new(Mutex::new(None));
        let worker_state = Arc::clone(&state);
        let worker_error = Arc::clone(&error);
        let handle = match thread::Builder::new()
            .name("nexum-ftp-receive".into())
            .spawn(move || {
                let output = run_session(request, worker_control);
                match &output.result {
                    Ok(_) => {
                        *worker_state
                            .lock()
                            .expect("FTP session state mutex poisoned") = SessionStatus::Completed
                    }
                    Err(error_value) => {
                        *worker_state
                            .lock()
                            .expect("FTP session state mutex poisoned") = SessionStatus::Failed;
                        *worker_error
                            .lock()
                            .expect("FTP session error mutex poisoned") = Some(error_value.clone());
                    }
                }
                output
            }) {
            Ok(handle) => handle,
            Err(_) => {
                session_control.finish_if_unstarted();
                return Err(FtpReceiveError::LocalIo(io::ErrorKind::Other));
            }
        };
        Ok(Box::new(FtpSession {
            control: session_control,
            worker: Mutex::new(Some(handle)),
            state,
            error,
            control_transition: Mutex::new(()),
        }))
    }
}

struct WorkerOutput {
    staging: File,
    parent: File,
    progress: Progress,
    result: Result<FtpCompletionProof, FtpReceiveError>,
}

fn run_session(
    mut request: FtpTransferSessionRequest,
    control: FtpTransferControl,
) -> WorkerOutput {
    let initial_progress = request
        .prefix_proof
        .as_ref()
        .map(FtpPrefixProof::progress)
        .unwrap_or_default();
    let operation = catch_unwind(AssertUnwindSafe(|| match request.prefix_proof.as_ref() {
        Some(proof) => resume_complete(
            request.endpoint,
            session_credentials(&request.credentials),
            &mut request.staging,
            &request.parent,
            FtpResumeRequest {
                binding: &request.binding,
                attempt_generation: &request.owner_generation,
                proof,
            },
            &control,
        ),
        None => receive_complete(
            request.endpoint,
            session_credentials(&request.credentials),
            &mut request.staging,
            &request.parent,
            FtpCompletionRequest {
                binding: &request.binding,
                attempt_generation: &request.owner_generation,
            },
            &control,
        ),
    }));
    let result = operation.unwrap_or(Err(FtpReceiveError::WorkerPanicked));
    let progress = match &result {
        Ok(proof) => proof.progress(),
        Err(_) => control.progress().unwrap_or(initial_progress),
    };
    WorkerOutput {
        staging: request.staging,
        parent: request.parent,
        progress,
        result,
    }
}

fn session_credentials(credentials: &FtpSessionCredentials) -> FtpCredentials<'_> {
    match credentials {
        FtpSessionCredentials::Anonymous => FtpCredentials::Anonymous,
        FtpSessionCredentials::Password { username, password } => {
            FtpCredentials::Password { username, password }
        }
    }
}

#[derive(Clone, Copy)]
enum SessionStatus {
    Downloading,
    Paused,
    Completed,
    Failed,
}

struct FtpSession {
    control: FtpTransferControl,
    worker: Mutex<Option<JoinHandle<WorkerOutput>>>,
    state: Arc<Mutex<SessionStatus>>,
    error: Arc<Mutex<Option<FtpReceiveError>>>,
    control_transition: Mutex<()>,
}

impl FtpTransferSession for FtpSession {
    fn progress(&self) -> Progress {
        self.control.progress().unwrap_or_default()
    }

    fn state(&self) -> EngineTaskState {
        match *self.state.lock().expect("FTP session state mutex poisoned") {
            SessionStatus::Downloading => EngineTaskState::Downloading,
            SessionStatus::Paused => EngineTaskState::Paused,
            SessionStatus::Completed => EngineTaskState::Completed,
            SessionStatus::Failed => EngineTaskState::Failed,
        }
    }

    fn error(&self) -> Option<FtpReceiveError> {
        self.error
            .lock()
            .expect("FTP session error mutex poisoned")
            .clone()
    }

    fn pause(&self) -> Result<(), FtpReceiveError> {
        let _transition = self
            .control_transition
            .lock()
            .expect("FTP session control mutex poisoned");
        let mut state = self.state.lock().expect("FTP session state mutex poisoned");
        if self.control.request_pause()? && matches!(*state, SessionStatus::Downloading) {
            *state = SessionStatus::Paused;
        }
        Ok(())
    }

    fn resume(&self) -> Result<(), FtpReceiveError> {
        let _transition = self
            .control_transition
            .lock()
            .expect("FTP session control mutex poisoned");
        let mut state = self.state.lock().expect("FTP session state mutex poisoned");
        self.control.resume()?;
        if matches!(*state, SessionStatus::Paused) {
            *state = SessionStatus::Downloading;
        }
        Ok(())
    }

    fn cancel(&self) {
        self.control.cancel();
    }

    fn wait(self: Box<Self>) -> FtpTransferSessionOutcome {
        let handle = self
            .worker
            .lock()
            .expect("FTP session worker mutex poisoned")
            .take();
        let output = handle
            .expect("FTP worker handle is available until wait")
            .join()
            .expect("FTP worker catches operation panics and returns held handles");
        match &output.result {
            Ok(_) => {
                *self.state.lock().expect("FTP session state mutex poisoned") =
                    SessionStatus::Completed
            }
            Err(error) => {
                *self.state.lock().expect("FTP session state mutex poisoned") =
                    SessionStatus::Failed;
                *self.error.lock().expect("FTP session error mutex poisoned") = Some(error.clone());
            }
        }
        FtpTransferSessionOutcome {
            progress: output.progress,
            result: output.result,
            staging: output.staging,
            parent: output.parent,
        }
    }
}

impl Drop for FtpSession {
    fn drop(&mut self) {
        let handle = self
            .worker
            .get_mut()
            .expect("FTP session worker mutex poisoned")
            .take();
        if let Some(handle) = handle {
            self.control.cancel();
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct ControlState {
    worker: HttpTransferControl,
    started: AtomicBool,
}

/// Shared pause and cancellation state for one receive attempt.
#[derive(Clone, Default)]
pub struct FtpTransferControl(Arc<ControlState>);

impl FtpTransferControl {
    fn record_progress_snapshot(&self, progress: Progress) {
        self.0.worker.record_session_progress(progress);
    }

    /// Waits for the worker to park. Returns false if the attempt finishes or
    /// a concurrent resume clears the pause request before it is observed.
    pub fn request_pause(&self) -> Result<bool, FtpReceiveError> {
        let (lock, wake) = &*self.0.worker.inner;
        let mut state = lock.lock().expect("FTP transfer control mutex poisoned");
        if state.cancelled {
            return Err(FtpReceiveError::Cancelled);
        }
        if state.finished {
            return Ok(false);
        }
        state.pause_requested = true;
        wake.notify_all();
        let state = wake
            .wait_while(state, |state| {
                state.pause_requested && !(state.paused || state.cancelled || state.finished)
            })
            .expect("FTP transfer control mutex poisoned while waiting for pause");
        if state.cancelled {
            return Err(FtpReceiveError::Cancelled);
        }
        Ok(state.paused)
    }

    /// A request can be visible before the worker acknowledges its checkpoint.
    pub fn is_pause_requested(&self) -> bool {
        self.0.worker.is_pause_requested()
    }

    pub fn resume(&self) -> Result<(), FtpReceiveError> {
        self.0
            .worker
            .resume()
            .map_err(|_| FtpReceiveError::Cancelled)
    }

    pub fn cancel(&self) {
        self.0.worker.cancel();
    }

    pub fn progress(&self) -> Option<Progress> {
        self.0.worker.session_progress()
    }

    /// A publication installed or verified the matching final entry, even if
    /// subsequent validation, reservation release, or directory sync failed.
    pub fn is_committed(&self) -> bool {
        self.0.worker.is_committed()
    }

    pub fn is_finished(&self) -> bool {
        self.0.worker.is_finished()
    }

    /// Seal an attempt which ended before entering Engine and wake pause waiters.
    /// A started attempt retains its own finish responsibility.
    pub fn finish_if_unstarted(&self) -> bool {
        if self
            .0
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        self.0.worker.mark_finished();
        true
    }

    fn checkpoint(&self) -> Result<(), FtpReceiveError> {
        self.0
            .worker
            .wait_if_paused()
            .map_err(|_| FtpReceiveError::Cancelled)
    }

    fn finish_success(&self) -> Result<(), FtpReceiveError> {
        self.finish_success_with_progress(None)
    }

    fn finish_success_with_progress(
        &self,
        progress: Option<Progress>,
    ) -> Result<(), FtpReceiveError> {
        self.finish_success_checked(progress, || Ok(()))
    }

    fn finish_success_checked<G: FtpCompletionGuard>(
        &self,
        progress: Option<Progress>,
        check: impl FnOnce() -> Result<G, FtpReceiveError>,
    ) -> Result<(), FtpReceiveError> {
        let (lock, wake) = &*self.0.worker.inner;
        let mut check = Some(check);
        loop {
            self.checkpoint()?;
            let mut state = lock.lock().expect("FTP transfer control mutex poisoned");
            if state.cancelled {
                return Err(FtpReceiveError::Cancelled);
            }
            if !state.pause_requested {
                let guard = check.take().expect("FTP final check is called once")()?;
                if let Some(progress) = progress {
                    self.0.worker.record_session_progress(progress);
                }
                state.finished = true;
                if let Err(error) = guard.release() {
                    *self
                        .0
                        .worker
                        .session_progress
                        .lock()
                        .expect("FTP progress mutex poisoned") = None;
                    return Err(error);
                }
                wake.notify_all();
                return Ok(());
            }
        }
    }

    async fn wait<F, T>(
        &self,
        stage: FtpStage,
        budget: Duration,
        future: F,
    ) -> Result<T, FtpReceiveError>
    where
        F: Future<Output = Result<T, FtpReceiveError>>,
    {
        let mut future = std::pin::pin!(future);
        let mut remaining = budget;
        loop {
            self.checkpoint()?;
            let started = Instant::now();
            let polled = tokio::time::timeout(remaining.min(CONTROL_POLL), future.as_mut()).await;
            remaining = remaining.saturating_sub(started.elapsed());
            self.checkpoint()?;
            if remaining.is_zero() {
                return Err(FtpReceiveError::TimedOut(stage));
            }
            if let Ok(result) = polled {
                return result;
            }
        }
    }
}

struct FinishOnDrop<'a>(&'a HttpTransferControl);

impl Drop for FinishOnDrop<'_> {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

/// Receives one file on a blocking worker owned by the caller.
///
/// The endpoint must already be resolved. The caller owns a writable regular
/// file at offset zero, with zero length and no concurrent writer. On error or
/// cancellation the bytes already written stay in that file. The worker never
/// opens, moves, removes or publishes a path. Join the worker before releasing
/// the file or using its final result. Credentials are sent in plain FTP.
pub fn receive(
    endpoint: SocketAddr,
    path: &str,
    credentials: FtpCredentials<'_>,
    file: &mut File,
    control: &FtpTransferControl,
) -> Result<Progress, FtpReceiveError> {
    let _finish = begin(control)?;
    control.checkpoint()?;
    let metadata = file.metadata().map_err(local_io)?;
    if !metadata.is_file() || metadata.len() != 0 || file.stream_position().map_err(local_io)? != 0
    {
        return Err(FtpReceiveError::InvalidTarget);
    }

    transfer(endpoint, path, credentials, file, control, 0, None)
}

fn begin(control: &FtpTransferControl) -> Result<FinishOnDrop<'_>, FtpReceiveError> {
    if control.0.started.swap(true, Ordering::AcqRel) {
        return Err(FtpReceiveError::ControlAlreadyUsed);
    }
    Ok(FinishOnDrop(&control.0.worker))
}

fn transfer(
    endpoint: SocketAddr,
    path: &str,
    credentials: FtpCredentials<'_>,
    file: &mut File,
    control: &FtpTransferControl,
    prefix: u64,
    expected_total: Option<u64>,
) -> Result<Progress, FtpReceiveError> {
    let progress = transfer_data(
        endpoint,
        path,
        credentials,
        file,
        control,
        prefix,
        expected_total,
    )?;
    control.finish_success()?;
    Ok(progress)
}

fn transfer_data(
    endpoint: SocketAddr,
    path: &str,
    credentials: FtpCredentials<'_>,
    file: &mut File,
    control: &FtpTransferControl,
    prefix: u64,
    expected_total: Option<u64>,
) -> Result<Progress, FtpReceiveError> {
    let login = match credentials {
        FtpCredentials::Anonymous => ("anonymous", "anonymous@"),
        FtpCredentials::Password { username, password } => (username, password),
    };
    if endpoint.port() == 0
        || !valid_arg(path, 32768, false)
        || !valid_arg(login.0, 4096, false)
        || !valid_arg(login.1, 65536, true)
    {
        return Err(FtpReceiveError::InvalidRequest);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(network_io(FtpStage::Connect))?;
    let progress = runtime.block_on(receive_bytes(
        endpoint,
        path,
        login,
        file,
        control,
        prefix,
        expected_total,
    ))?;
    control.checkpoint()?;
    file.sync_all().map_err(local_io)?;
    control.0.worker.record_session_progress(progress.clone());
    Ok(progress)
}

fn valid_arg(value: &str, limit: usize, allow_empty: bool) -> bool {
    (allow_empty || !value.is_empty())
        && value.len() <= limit
        && !value.chars().any(char::is_control)
}

fn local_io(error: io::Error) -> FtpReceiveError {
    FtpReceiveError::LocalIo(error.kind())
}

fn network_io(stage: FtpStage) -> impl FnOnce(io::Error) -> FtpReceiveError {
    move |error| FtpReceiveError::NetworkIo(stage, error.kind())
}

async fn connect(
    address: SocketAddr,
    stage: FtpStage,
    control: &FtpTransferControl,
) -> Result<TcpStream, FtpReceiveError> {
    control
        .wait(stage, CONTROL_TIMEOUT, async {
            TcpStream::connect(address).await.map_err(network_io(stage))
        })
        .await
}

struct Connection<'a> {
    stream: BufReader<TcpStream>,
    control: &'a FtpTransferControl,
}

impl Connection<'_> {
    async fn command(
        &mut self,
        stage: FtpStage,
        verb: &str,
        argument: Option<&str>,
    ) -> Result<Reply, FtpReceiveError> {
        self.control
            .wait(stage, CONTROL_TIMEOUT, async {
                let socket = self.stream.get_mut();
                socket
                    .write_all(verb.as_bytes())
                    .await
                    .map_err(network_io(stage))?;
                if let Some(argument) = argument {
                    socket.write_all(b" ").await.map_err(network_io(stage))?;
                    socket
                        .write_all(argument.as_bytes())
                        .await
                        .map_err(network_io(stage))?;
                }
                socket.write_all(b"\r\n").await.map_err(network_io(stage))?;
                read_reply(&mut self.stream, stage).await
            })
            .await
    }

    async fn login(&mut self, username: &str, password: &str) -> Result<(), FtpReceiveError> {
        let stage = FtpStage::Greeting;
        self.control
            .wait(stage, CONTROL_TIMEOUT, async {
                let mut reply = read_reply(&mut self.stream, stage).await?;
                if reply.code == 120 {
                    reply = read_reply(&mut self.stream, stage).await?;
                }
                reply.expect(stage, &[220])
            })
            .await?;
        let stage = FtpStage::Login;
        let reply = self.command(stage, "USER", Some(username)).await?;
        if reply.code == 331 {
            self.command(stage, "PASS", Some(password))
                .await?
                .expect(stage, &[202, 230])?;
        } else {
            reply.expect(stage, &[230])?;
        }
        self.command(FtpStage::BinaryMode, "TYPE", Some("I"))
            .await?
            .expect(FtpStage::BinaryMode, &[200])
    }

    async fn size(&mut self, path: &str) -> Result<Option<u64>, FtpReceiveError> {
        let stage = FtpStage::Size;
        let reply = self.command(stage, "SIZE", Some(path)).await?;
        if matches!(reply.code, 500 | 502 | 504 | 550) {
            return Ok(None);
        }
        reply.expect(stage, &[213])?;
        reply.size().map(Some)
    }

    async fn passive_address(&mut self) -> Result<SocketAddr, FtpReceiveError> {
        let stage = FtpStage::Passive;
        let mut address = self
            .stream
            .get_ref()
            .peer_addr()
            .map_err(network_io(stage))?;
        if let SocketAddr::V6(peer) = address
            && let Some(ip) = peer.ip().to_ipv4_mapped()
        {
            address = SocketAddr::new(ip.into(), peer.port());
        }
        let reply = self.command(stage, "EPSV", None).await?;
        let port = if matches!(reply.code, 500 | 502) && address.is_ipv4() {
            let reply = self.command(stage, "PASV", None).await?;
            reply.expect(stage, &[227])?;
            reply.pasv_port()?
        } else {
            reply.expect(stage, &[229])?;
            reply.epsv_port()?
        };
        address.set_port(port);
        Ok(address)
    }
}

async fn receive_bytes(
    endpoint: SocketAddr,
    path: &str,
    login: (&str, &str),
    file: &mut File,
    control: &FtpTransferControl,
    prefix: u64,
    expected_total: Option<u64>,
) -> Result<Progress, FtpReceiveError> {
    let mut connection = Connection {
        stream: BufReader::new(connect(endpoint, FtpStage::Connect, control).await?),
        control,
    };
    connection.login(login.0, login.1).await?;
    let total = connection.size(path).await?;
    if expected_total.is_some() && total != expected_total {
        return Err(FtpReceiveError::SourceSizeChanged);
    }
    if total.is_some_and(|total| total < prefix) {
        return Err(FtpReceiveError::RemotePrefixMismatch);
    }
    control
        .0
        .worker
        .record_session_progress(Progress::new(prefix, total));
    let address = connection.passive_address().await?;
    let mut data = connect(address, FtpStage::Passive, control).await?;
    connection
        .command(FtpStage::Retrieve, "RETR", Some(path))
        .await?
        .expect(FtpStage::Retrieve, &[125, 150])?;

    let received = write_data(&mut data, file, control, total, prefix).await?;
    drop(data);
    let stage = FtpStage::Completion;
    control
        .wait(
            stage,
            CONTROL_TIMEOUT,
            read_reply(&mut connection.stream, stage),
        )
        .await?
        .expect(stage, &[226, 250])?;
    if let Some(expected) = total {
        if expected != received {
            return Err(FtpReceiveError::LengthMismatch);
        }
        if connection.size(path).await? != Some(expected) {
            return Err(FtpReceiveError::SourceSizeChanged);
        }
    }
    Ok(Progress::new(received, Some(received)))
}

async fn write_data(
    socket: &mut TcpStream,
    file: &mut File,
    control: &FtpTransferControl,
    total: Option<u64>,
    prefix: u64,
) -> Result<u64, FtpReceiveError> {
    let mut received = 0u64;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let read = control
            .wait(FtpStage::Data, DATA_TIMEOUT, async {
                socket
                    .read(&mut buffer)
                    .await
                    .map_err(network_io(FtpStage::Data))
            })
            .await?;
        if read == 0 {
            if received < prefix {
                return Err(FtpReceiveError::RemotePrefixMismatch);
            }
            return Ok(received);
        }
        let end = received
            .checked_add(read as u64)
            .ok_or(FtpReceiveError::LengthMismatch)?;
        if total.is_some_and(|total| end > total) {
            return Err(FtpReceiveError::LengthMismatch);
        }
        let comparing = (prefix.saturating_sub(received)).min(read as u64) as usize;
        if comparing != 0 {
            control.checkpoint()?;
            let mut saved = [0u8; 32 * 1024];
            file.read_exact(&mut saved[..comparing]).map_err(local_io)?;
            control.checkpoint()?;
            if saved[..comparing] != buffer[..comparing] {
                return Err(FtpReceiveError::RemotePrefixMismatch);
            }
            received += comparing as u64;
        }
        let mut pending = &buffer[comparing..read];
        while !pending.is_empty() {
            control.checkpoint()?;
            match file.write(pending) {
                Ok(0) => return Err(FtpReceiveError::LocalIo(io::ErrorKind::WriteZero)),
                Ok(written) => {
                    received += written as u64;
                    pending = &pending[written..];
                    control
                        .0
                        .worker
                        .record_session_progress(Progress::new(received, total));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(local_io(error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    #[test]
    fn finish_if_unstarted_wakes_pause_and_cannot_finish_started_attempt() {
        const WAIT: Duration = Duration::from_secs(5);

        fn pause_waiter(
            control: &FtpTransferControl,
        ) -> (
            thread::JoinHandle<()>,
            mpsc::Receiver<Result<bool, FtpReceiveError>>,
        ) {
            let waiting = control.clone();
            let (send, result) = mpsc::channel();
            let waiter = thread::spawn(move || send.send(waiting.request_pause()).unwrap());
            let (lock, wake) = &*control.0.worker.inner;
            let (state, _) = wake
                .wait_timeout_while(lock.lock().unwrap(), WAIT, |s| !s.pause_requested)
                .unwrap();
            assert!(state.pause_requested);
            (waiter, result)
        }

        for panic_in_preflight in [false, true] {
            struct SealOnExit<'a>(&'a FtpTransferControl, &'a AtomicBool);
            impl Drop for SealOnExit<'_> {
                fn drop(&mut self) {
                    self.1
                        .store(self.0.finish_if_unstarted(), Ordering::Relaxed);
                }
            }

            let control = FtpTransferControl::default();
            let (waiter, result) = pause_waiter(&control);
            let sealed = AtomicBool::new(false);
            let worker_result = thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let _seal = SealOnExit(&control, &sealed);
                        assert!(!panic_in_preflight, "preflight panicked before begin");
                        Err::<(), _>("preflight rejected")
                    })
                    .join()
            });
            if panic_in_preflight {
                assert!(worker_result.is_err());
            } else {
                assert_eq!(worker_result.unwrap(), Err("preflight rejected"));
            }
            let paused = result.recv_timeout(WAIT);
            if paused.is_err() {
                control.cancel();
            }
            waiter.join().unwrap();
            assert!(sealed.load(Ordering::Relaxed));
            assert_eq!(paused.unwrap(), Ok(false));
            assert!(control.is_finished() && !control.is_committed());
            assert_eq!(
                begin(&control).err(),
                Some(FtpReceiveError::ControlAlreadyUsed)
            );
            assert!(!control.finish_if_unstarted());
        }

        let control = FtpTransferControl::default();
        let started = begin(&control).unwrap();
        let (waiter, result) = pause_waiter(&control);
        assert!(!control.finish_if_unstarted());
        assert!(!control.is_finished());
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(started);
        let paused = result.recv_timeout(WAIT);
        if paused.is_err() {
            control.cancel();
        }
        waiter.join().unwrap();
        assert_eq!(paused.unwrap(), Ok(false));
        assert!(control.is_finished());
    }

    #[test]
    fn resume_releases_a_pause_request_before_the_worker_acknowledges() {
        let control = FtpTransferControl::default();
        let pending = control.clone();
        let (send, result) = mpsc::channel();
        let waiter = thread::spawn(move || send.send(pending.request_pause()));
        let (lock, wake) = &*control.0.worker.inner;
        let state = lock.lock().unwrap();
        let (state, _) = wake
            .wait_timeout_while(state, Duration::from_secs(1), |state| {
                !state.pause_requested
            })
            .unwrap();
        let requested = state.pause_requested;
        drop(state);
        control.resume().unwrap();
        let released = result.recv_timeout(Duration::from_secs(1));
        if released.is_err() {
            control.cancel();
        }
        waiter.join().unwrap().unwrap();
        assert!(requested);
        assert_eq!(released, Ok(Ok(false)));
    }
}

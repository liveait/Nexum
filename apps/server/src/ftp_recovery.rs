//! Offline reconciliation of already observed, durable FTP publication intents.
//! Core owns every task transition. Only the worker opens files and its exact
//! existing-only SQLite reservation; its borrowed evidence never leaves it.
use super::*;
use download_namespace::FtpParentLease;
use nexum_core::{
    CoreError,
    ftp_publication::{ClaimedFtpRecovery, FtpPrefixRecoveryCandidate, FtpRecoverySnapshot},
    nexum_engine::ftp::FtpTransferControl,
    nexum_storage::origin::OriginRecord,
};
use std::sync::mpsc::Sender;

mod controls;
pub(super) use controls::{FtpControlRoute, begin_remove, route_control};

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod tests;

struct Pending {
    candidate: FtpRecoveryCandidate,
    lease: Option<FtpParentLease>,
}

#[derive(Default)]
pub(super) struct FtpRecoveryWorkers {
    pub(super) network: ftp_attempt::Workers,
    pending: HashMap<TaskId, Pending>,
    prefixes: HashMap<TaskId, FtpPrefixRecoveryCandidate>,
    active: HashMap<TaskId, Registration>,
    removing: HashMap<TaskId, OriginRecord>,
    // Retain an observed incarnation after one rejected claim; it cannot become a legacy download.
    rejected: HashMap<TaskId, String>,
    #[cfg(test)]
    hook: Option<TestHook>,
    #[cfg(test)]
    reject_spawn: bool,
    #[cfg(test)]
    check_decision: Option<TestDecision>,
}

#[cfg(test)]
type TestHook = Arc<dyn Fn(&str) + Send + Sync>;
#[cfg(test)]
type TestDecision = Arc<
    dyn Fn(
            &FtpTransferControl,
            &nexum_core::nexum_storage::ftp_publication::FtpPublicationWorkerRepository,
            &nexum_core::nexum_engine::ftp::FtpRecoveryObjects,
        ) -> Result<(), CoreError>
        + Send
        + Sync,
>;

pub(super) struct FtpControlAction {
    worker: Arc<Worker>,
    id: TaskId,
    request: RpcRequest,
}

pub(super) struct FtpRemovalFence {
    origin: OriginRecord,
    worker: Option<Arc<Worker>>,
    network: Option<Arc<ftp_attempt::Owner>>,
}

struct Registration {
    worker: Arc<Worker>,
    // Only successful Core transactions advance these fences.
    downloading: FtpRecoverySnapshot,
    paused: Option<FtpRecoverySnapshot>,
    lease: Option<FtpParentLease>,
    joined: bool,
    terminal: bool,
    unresolved_diagnostic: Option<String>,
}

struct Worker {
    origin: OriginRecord,
    control: FtpTransferControl,
    serialize: Mutex<()>,
    messages: Sender<OwnerMessage>,
    cancel_sent: AtomicBool,
    joined: (Mutex<bool>, Condvar),
}

enum OwnerMessage {
    Cancel,
    Exited,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FtpWorkerOutcome {
    Completed,
    Failed,
    Cancelled,
    Unresolved,
}

impl FtpRecoveryWorkers {
    pub(super) fn from_candidates(
        candidates: Vec<FtpRecoveryCandidate>,
        prefixes: impl Iterator<Item = FtpPrefixRecoveryCandidate>,
    ) -> Self {
        Self {
            prefixes: prefixes
                .map(|candidate| (candidate.task_id().clone(), candidate))
                .collect(),
            pending: candidates
                .into_iter()
                .map(|candidate| {
                    (
                        candidate.task_id().clone(),
                        Pending {
                            candidate,
                            lease: None,
                        },
                    )
                })
                .collect(),
            ..Self::default()
        }
    }
    pub(super) fn reserve(&mut self, namespace: &mut DownloadNamespace) {
        self.pending.retain(|id, pending| {
            let candidate = &pending.candidate;
            match namespace.reserve_ftp_parent(
                candidate.protection().parent_identity(),
                candidate.operation_id(),
            ) {
                Ok(lease) => {
                    pending.lease = Some(lease);
                    true
                }
                Err(e) => {
                    eprintln!("FTP publication recovery: {e}");
                    self.rejected.insert(id.clone(), e.to_string());
                    false
                }
            }
        });
    }
    pub(super) fn publication_owned(&self, id: &TaskId) -> bool {
        self.active.contains_key(id)
            || self.pending.contains_key(id)
            || self.rejected.contains_key(id)
    }

    pub(super) fn removing(&self, id: &TaskId) -> bool {
        self.removing.contains_key(id)
    }

    pub(super) fn prefix_attempt(
        &self,
        id: &TaskId,
    ) -> Option<&nexum_core::ftp_resume::FtpResumeAttempt> {
        self.prefixes
            .get(id)
            .map(FtpPrefixRecoveryCandidate::attempt)
    }
    pub(super) fn observed(&self, id: &TaskId) -> bool {
        self.network.observed(id)
            || self.pending.contains_key(id)
            || self.prefix_attempt(id).is_some()
            || self.active.contains_key(id)
            || self.removing.contains_key(id)
            || self.rejected.contains_key(id)
    }
    pub(super) fn pending(&self, id: &TaskId) -> bool {
        self.pending.contains_key(id)
    }

    pub(super) fn removed(&mut self, namespace: &mut DownloadNamespace, origin: &OriginRecord) {
        let id = TaskId::from(origin.task_id.clone());
        if let Some(lease) = self.pending.remove(&id).and_then(|p| p.lease) {
            namespace.release_ftp_parent(lease);
        }
        self.network.removed(origin);
        self.prefixes.remove(&id);
        namespace.remove_staging_protections(&origin.operation_id);
        self.rejected.remove(&id);
        self.active.remove(&id);
        self.removing.remove(&id);
        namespace.end_prepared_parent_exclusion(&origin.operation_id);
    }
}

pub(super) struct Launch {
    worker: Arc<Worker>,
    claim: ClaimedFtpRecovery,
    messages: Receiver<OwnerMessage>,
}

pub(super) fn claim(
    state: &mut ServerState,
    id: &TaskId,
) -> Result<Option<Launch>, RpcErrorObject> {
    if state.ftp.removing.contains_key(id) {
        return Ok(None);
    }
    let Some(pending) = state.ftp.pending.get(id) else {
        return Ok(None);
    };
    let lease = pending
        .lease
        .as_ref()
        .expect("registered pending FTP writer");
    if state.namespace.activate_ftp_parent(lease).is_err() {
        return Ok(None);
    }
    let mut pending = state.ftp.pending.remove(id).unwrap();
    let result: Result<Launch, RpcErrorObject> = (|| {
        let origin = state
            .core
            .repository
            .active_origin(id)
            .map_err(storage_error)?
            .filter(|o| {
                o.task_id == id.as_str() && o.operation_id == pending.candidate.operation_id()
            })
            .ok_or_else(|| {
                RpcErrorObject::invalid_params("observed FTP publication origin changed")
            })?;
        let claim = state
            .core
            .claim_observed_ftp_publication(&pending.candidate)
            .map_err(core_error)?
            .ok_or_else(|| {
                RpcErrorObject::invalid_params("observed FTP publication no longer queued")
            })?;
        let (messages, rx) = mpsc::channel();
        let worker = Arc::new(Worker {
            origin,
            control: FtpTransferControl::default(),
            serialize: Mutex::new(()),
            messages,
            cancel_sent: AtomicBool::new(false),
            joined: (Mutex::new(false), Condvar::new()),
        });
        state.ftp.active.insert(
            id.clone(),
            Registration {
                worker: worker.clone(),
                downloading: claim.snapshot().clone(),
                paused: None,
                lease: pending.lease.take(),
                joined: false,
                terminal: false,
                unresolved_diagnostic: None,
            },
        );
        refresh_http_bandwidth(state);
        Ok(Launch {
            worker,
            claim,
            messages: rx,
        })
    })();
    if let Some(lease) = pending.lease {
        state.namespace.release_ftp_parent(lease);
    }
    if let Err(error) = &result {
        state.ftp.rejected.insert(id.clone(), error.message.clone());
    }
    result.map(Some)
}

fn storage_error(e: impl std::fmt::Display) -> RpcErrorObject {
    RpcErrorObject::internal_error(format!("FTP provenance unavailable: {e}"))
}
fn core_error(e: CoreError) -> RpcErrorObject {
    RpcErrorObject::internal_error(format!("FTP recovery: {e:?}"))
}
pub(super) fn hook(_state: &Arc<Mutex<ServerState>>, _point: &str) {
    #[cfg(test)]
    {
        let hook = _state.lock_state().ftp.hook.clone();
        if let Some(hook) = hook {
            hook(_point);
        }
    }
}

struct Seal(FtpTransferControl);
impl Drop for Seal {
    fn drop(&mut self) {
        self.0.finish_if_unstarted();
    }
}

struct Exit(Sender<OwnerMessage>);
impl Drop for Exit {
    fn drop(&mut self) {
        let _ = self.0.send(OwnerMessage::Exited);
    }
}

fn spawn_worker(
    _state: &Arc<Mutex<ServerState>>,
    work: impl FnOnce() -> FtpWorkerOutcome + Send + 'static,
) -> io::Result<std::thread::JoinHandle<FtpWorkerOutcome>> {
    #[cfg(test)]
    if _state.lock_state().ftp.reject_spawn {
        return Err(io::Error::other("test worker spawn refusal"));
    }
    std::thread::Builder::new()
        .name("ftp-recovery".into())
        .spawn(work)
}

impl Launch {
    pub(super) fn start(self, state: &Arc<Mutex<ServerState>>) {
        let Self {
            worker,
            claim,
            messages,
        } = self;
        let state_for_owner = state.clone();
        let owner = worker.clone();
        let started = std::thread::Builder::new()
            .name("ftp-recovery-owner".into())
            .spawn(move || {
                let worker_state = state_for_owner.clone();
                let control = owner.control.clone();
                let exited = Exit(owner.messages.clone());
                let (handoff, start) = mpsc::sync_channel(0);
                let result = spawn_worker(&state_for_owner, move || {
                    let _exit = exited;
                    let _seal = Seal(control.clone());
                    if start.recv().is_err() {
                        return FtpWorkerOutcome::Unresolved;
                    }
                    let outcome = run_worker(worker_state.clone(), claim, control);
                    if matches!(
                        outcome,
                        FtpWorkerOutcome::Completed | FtpWorkerOutcome::Failed
                    ) {
                        kick_transfer_dispatch(&worker_state);
                    }
                    hook(&worker_state, "before-exit");
                    outcome
                });
                let outcome = match result {
                    Ok(handle) => {
                        // This owner holds the actual join handle before Engine can run.
                        let _ = handoff.send(());
                        while let Ok(OwnerMessage::Cancel) = messages.recv() {
                            owner.control.cancel();
                            #[cfg(test)]
                            hook(&state_for_owner, "cancel-delivered");
                        }
                        handle.join().ok()
                    }
                    Err(_) => None,
                };
                settle_join(&state_for_owner, &owner, outcome);
            });
        if started.is_err() {
            settle_join(state, &worker, None);
        }
    }
}

fn settle_join(
    state: &Arc<Mutex<ServerState>>,
    worker: &Arc<Worker>,
    outcome: Option<FtpWorkerOutcome>,
) {
    worker.control.finish_if_unstarted();
    let id = TaskId::from(worker.origin.task_id.clone());
    {
        let mut s = state.lock_state();
        let Some(reg) = s
            .ftp
            .active
            .get_mut(&id)
            .filter(|r| Arc::ptr_eq(&r.worker, worker))
        else {
            return;
        };
        reg.joined = true;
        let terminal = reg.terminal;
        let lease = reg.lease.take();
        let fence = reg.paused.as_ref().unwrap_or(&reg.downloading).clone();
        if let Some(lease) = lease {
            s.namespace.release_ftp_parent(lease);
        }
        let removing = s.ftp.removing.contains_key(&id);
        let settled = terminal
            || match outcome {
                Some(FtpWorkerOutcome::Completed | FtpWorkerOutcome::Failed) => true,
                Some(FtpWorkerOutcome::Cancelled | FtpWorkerOutcome::Unresolved) => false,
                None if !removing => {
                    // A panic/spawn failure has no success evidence. Fail only the
                    // exact surviving registration; rejected terminal writes stay owned.
                    persist_failure(
                        &mut s,
                        &id,
                        &fence,
                        "FTP publication worker exited without settlement",
                        None,
                    )
                }
                _ => false,
            };
        if settled && !removing {
            // Without a prior durable intent the failed operation has no publication to
            // resume. Its original inode and both named entries remain protected.
            if !fence.has_publication_intent() {
                s.namespace
                    .end_prepared_parent_exclusion(&worker.origin.operation_id);
            }
            s.ftp.active.remove(&id);
        }
    }
    *worker.joined.0.lock().unwrap() = true;
    worker.joined.1.notify_all();
    kick_transfer_dispatch(state);
}

// Recovery may carry opaque storage text, paths or identifiers inside CoreError.
// Only finite, public error classes enter the retained control response.
fn retained_cause(error: &CoreError) -> &str {
    use nexum_core::nexum_storage::StorageError;
    match error {
        CoreError::Storage(StorageError::Busy) => "database busy",
        CoreError::Storage(StorageError::NotFound(_)) => "task no longer exists",
        CoreError::Storage(StorageError::AlreadyExists(_)) => "task already exists",
        CoreError::Storage(StorageError::Other(message)) => match message.as_str() {
            "FTP attempt conflict" | "FTP publication task changed" => "publication fence changed",
            _ => "storage rejected the operation",
        },
        CoreError::Engine(EngineError::Cancelled) => "worker cancelled",
        CoreError::Engine(EngineError::UnsupportedOperation(_)) => {
            "unsupported platform or operation"
        }
        CoreError::Engine(EngineError::Failed(message)) => match message.as_str() {
            public @ ("FTP local file does not match proof"
            | "FTP held file identity mismatch"
            | "FTP publication authorization mismatch"
            | "invalid FTP publication plan"
            | "FTP publication decision panicked"
            | "invalid FTP proof"
            | "FTP resume binding mismatch") => public,
            _ => {
                // Compare against Engine's own bounded rendering of common local I/O failures.
                use nexum_core::nexum_engine::ftp::FtpPublicationError;
                for kind in [
                    io::ErrorKind::NotFound,
                    io::ErrorKind::AlreadyExists,
                    io::ErrorKind::PermissionDenied,
                    io::ErrorKind::InvalidData,
                    io::ErrorKind::NotADirectory,
                ] {
                    if *message == FtpPublicationError::Namespace(kind).to_string() {
                        return message;
                    }
                }
                "publication evidence or filesystem check failed"
            }
        },
        CoreError::Engine(EngineError::TaskNotFound(_)) => "worker task no longer exists",
        CoreError::Task(_) => "task state rejected the operation",
        CoreError::Scheduler(_) => "scheduler rejected the operation",
        CoreError::Resolver(_) | CoreError::Plugin(_) => "recovery operation failed",
    }
}

fn persist_failure(
    s: &mut ServerState,
    id: &TaskId,
    fence: &FtpRecoverySnapshot,
    stage: &'static str,
    primary: Option<&CoreError>,
) -> bool {
    let diagnostic = primary
        .map(|error| format!("FTP publication recovery: {error:?}"))
        .unwrap_or_else(|| stage.to_owned());
    match s.core.fail_ftp_recovery(fence, &diagnostic) {
        Ok(()) => {
            refresh_http_bandwidth(s);
            true
        }
        Err(settlement) => {
            let reason = primary.map(retained_cause).unwrap_or("worker unavailable");
            let detail = format!(
                "FTP recovery unresolved while {stage} ({reason}) and saving Failed ({})",
                retained_cause(&settlement)
            );
            let registration = s
                .ftp
                .active
                .get_mut(id)
                .expect("worker retains its exact registration through settlement");
            // Task IDs are caller supplied. Bind this detail to the live origin
            // and expose it by task control without echoing a raw ID or URL.
            eprintln!("{detail}");
            registration.unresolved_diagnostic = Some(detail);
            false
        }
    }
}

pub(super) fn run_worker(
    state: Arc<Mutex<ServerState>>,
    claim: ClaimedFtpRecovery,
    control: FtpTransferControl,
) -> FtpWorkerOutcome {
    let (id, worker, data) = {
        let s = state.lock_state();
        let Some((id, r)) = s
            .ftp
            .active
            .iter()
            .find(|(_, r)| r.downloading == *claim.snapshot())
        else {
            return FtpWorkerOutcome::Unresolved;
        };
        (id.clone(), r.worker.clone(), s.data_dir.clone())
    };
    let result: Result<_, (&'static str, CoreError)> = (|| {
        if !cfg!(target_os = "macos") {
            return Err((
                "checking platform support",
                EngineError::UnsupportedOperation(
                    "offline FTP publication recovery requires macOS",
                )
                .into(),
            ));
        }
        hook(&state, "before-open");
        let database = claim
            .open_worker(&data.join(DATABASE_FILE))
            .map_err(|e| ("opening worker storage", e))?;
        let objects = claim
            .locate(&data)
            .map_err(|e| ("locating publication files", e))?;
        let rearm = claim
            .plan_rearm(&objects)
            .map_err(|e| ("planning publication rearm", e))?;
        hook(&state, "before-rearm");
        let prepared = {
            let mut s = state.lock_state();
            if s.ftp.removing.contains_key(&id) {
                return Ok(FtpWorkerOutcome::Cancelled);
            }
            let prepared = s
                .core
                .persist_ftp_recovery_rearm(&claim, rearm)
                .map_err(|e| ("saving publication rearm", e))?;
            s.ftp
                .active
                .get_mut(&id)
                .expect("unjoined claim")
                .downloading = prepared.recovery_snapshot();
            prepared
        };
        hook(&state, "before-reconcile");
        #[cfg(test)]
        {
            let check = state.lock_state().ftp.check_decision.clone();
            if let Some(check) = check {
                check(&control, &database, &objects).map_err(|e| ("verifying publication", e))?;
            }
        }
        let published = prepared
            .reconcile_on_worker(&database, &objects, &control)
            .map_err(|e| ("verifying publication", e))?;
        hook(&state, "before-complete");
        let mut s = state.lock_state();
        s.core
            .complete_ftp_publication(&published)
            .map_err(|e| ("saving Completed", e))?;
        s.ftp.active.get_mut(&id).unwrap().terminal = true;
        s.namespace
            .end_prepared_parent_exclusion(&worker.origin.operation_id);
        refresh_http_bandwidth(&s);
        Ok(FtpWorkerOutcome::Completed)
    })();
    match result {
        Ok(outcome) => outcome,
        Err((stage, error)) => {
            let mut s = state.lock_state();
            if s.ftp.removing.contains_key(&id) {
                return FtpWorkerOutcome::Cancelled;
            }
            let r = s.ftp.active.get(&id).expect("unjoined claim");
            let fence = r.paused.as_ref().unwrap_or(&r.downloading).clone();
            if persist_failure(&mut s, &id, &fence, stage, Some(&error)) {
                s.ftp.active.get_mut(&id).unwrap().terminal = true;
                FtpWorkerOutcome::Failed
            } else {
                FtpWorkerOutcome::Unresolved
            }
        }
    }
}

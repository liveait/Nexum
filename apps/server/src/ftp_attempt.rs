//! Scheduler-owned network attempts. Offline publication recovery has its own owner.
use super::*;
use nexum_core::{
    ftp_resume::{FtpPauseCommit, FtpResumeAttempt, FtpStagingView},
    nexum_domain::Progress,
    nexum_engine::{
        FtpTransferSessionFactory,
        ftp::{self, FtpStagingReservation, FtpTransferControl},
    },
    nexum_scheduler::Priority,
    nexum_storage::{
        TaskRepository,
        origin::{OriginRecord, random_id},
    },
};
use std::net::ToSocketAddrs;

mod adapter;
mod worker;
pub(super) use adapter::Adapter;

fn busy() -> RpcErrorObject {
    RpcErrorObject::invalid_params("FTP transfer owner or durable state changed")
}
fn storage() -> RpcErrorObject {
    RpcErrorObject::internal_error("FTP transfer storage unavailable")
}

#[derive(Default)]
pub(super) struct Workers {
    entries: HashMap<TaskId, Entry>,
}
struct Entry {
    origin: OriginRecord,
    reservation: FtpStagingReservation,
    expected: Option<FtpResumeAttempt>,
    owner: Option<Arc<Owner>>,
}

impl Workers {
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn test_control(&self, id: &TaskId) -> FtpTransferControl {
        self.entries[id]
            .owner
            .as_ref()
            .unwrap()
            .control
            .lock()
            .unwrap()
            .clone()
    }

    pub(super) fn observed(&self, id: &TaskId) -> bool {
        self.entries.contains_key(id)
    }

    pub(super) fn begin_remove(
        &self,
        origin: &OriginRecord,
    ) -> Result<Option<Arc<Owner>>, RpcErrorObject> {
        let Some(entry) = self.entries.get(&TaskId::from(origin.task_id.clone())) else {
            return Ok(None);
        };
        if &entry.origin != origin {
            return Err(busy());
        }
        Ok(entry.owner.clone())
    }
    pub(super) fn removed(&mut self, origin: &OriginRecord) {
        let id = TaskId::from(origin.task_id.clone());
        if self
            .entries
            .get(&id)
            .is_some_and(|entry| entry.origin == *origin)
        {
            self.entries.remove(&id);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Settlement {
    Completed,
    Failed,
    Paused,
    Removing,
    Unresolved,
}
pub(super) struct Owner {
    origin: OriginRecord,
    pause: mpsc::Sender<()>,
    pause_requested: AtomicBool,
    cancelled: AtomicBool,
    control: Mutex<FtpTransferControl>,
    joined: (Mutex<Option<Settlement>>, Condvar),
}

impl Owner {
    fn next_control(&self) -> Result<FtpTransferControl, Failure> {
        let mut live = self.control.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Failure::Removing);
        }
        *live = FtpTransferControl::default();
        Ok(live.clone())
    }
    fn wait(&self, deadline: Instant) -> Result<Settlement, RpcErrorObject> {
        let (lock, changed) = &self.joined;
        let joined = lock.lock().unwrap();
        let (joined, _) = changed
            .wait_timeout_while(
                joined,
                deadline.saturating_duration_since(Instant::now()),
                |status| status.is_none(),
            )
            .unwrap();
        joined.ok_or_else(|| {
            RpcErrorObject::internal_error("FTP worker join timed out; retry the control operation")
        })
    }
    pub(super) fn cancel_and_wait(&self, deadline: Instant) -> Result<(), RpcErrorObject> {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return self.wait(deadline).map(|_| ());
        }
        let control = self.control.lock().unwrap().clone();
        // Cancel can wait on Engine's SQLite/namespace decision; it must never
        // monopolize the RPC deadline or the global Server mutex.
        std::thread::Builder::new()
            .name("ftp-cancel".into())
            .spawn(move || control.cancel())
            .map_err(|_| {
                self.cancelled.store(false, Ordering::Release);
                RpcErrorObject::internal_error("could not deliver FTP cancellation; retry removal")
            })?;
        self.wait(deadline).map(|_| ())
    }
}

fn reservation(attempt: &FtpResumeAttempt) -> Result<&FtpStagingReservation, RpcErrorObject> {
    match attempt.staging() {
        Some(
            FtpStagingView::Reserved(token)
            | FtpStagingView::Held {
                reservation: token, ..
            },
        ) => Ok(token),
        None => Err(busy()),
    }
}

fn typed_origin(state: &ServerState, id: &TaskId) -> Result<Option<OriginRecord>, RpcErrorObject> {
    if !cfg!(target_os = "macos")
        || state.ftp.publication_owned(id)
        || state
            .core
            .engines
            .ftp_session_factory_for_protocol("ftp")
            .is_err()
    {
        return Ok(None);
    }
    let observed = state.ftp.network.entries.get(id);
    let Some(origin) = state
        .core
        .repository
        .active_origin(id)
        .map_err(|_| storage())?
    else {
        return if observed.is_some() {
            Err(busy())
        } else {
            Ok(None)
        };
    };
    if observed.is_some_and(|entry| entry.origin != origin) {
        return Err(busy());
    }
    if state.ftp.removing(id) {
        return Err(busy());
    }
    // Reparse the canonical public input so an origin/command path that changed
    // independently of the visible task is never used to select an endpoint.
    let task = state.core.tasks.get(id).ok_or_else(busy)?;
    let auth = if origin.authenticated {
        serde_json::json!({"kind":"password","username":"validation","password":""})
    } else {
        serde_json::json!({"kind":"anonymous"})
    };
    let input = serde_json::json!({"version":1,"id":id.as_str(),"destination":task.destination.as_str(),"source":{"kind":"ftp","source_url":task.source.as_str(),"security":origin.security,"path_mode":origin.path_mode,"authentication":auth}});
    let checked = nexum_protocol::transfer::CreateTransferRequest::parse(&input)?;
    if !origin.same_input(&checked.origin) || origin.authenticated != origin.credential.is_some() {
        return Err(busy());
    }
    Ok(Some(origin))
}

fn install_pending(
    state: &Arc<Mutex<ServerState>>,
    id: &TaskId,
    origin: &OriginRecord,
    queue: bool,
) -> Result<(), RpcErrorObject> {
    let (binding, data, confinement) = {
        let s = state.lock_state();
        if typed_origin(&s, id)?.as_ref() != Some(origin) || s.ftp.network.entries.contains_key(id)
        {
            return Err(busy());
        }
        let expected_state = if queue {
            TaskState::Created
        } else {
            TaskState::Queued
        };
        if s.core
            .tasks
            .get(id)
            .is_none_or(|task| task.state != expected_state)
            || s.core.load_ftp_attempt(id).map_err(|_| busy())?.is_some()
        {
            return Err(busy());
        }
        (
            s.core.ftp_binding_for_origin(origin).map_err(|_| busy())?,
            s.data_dir.clone(),
            s.confinement.clone(),
        )
    };
    // ADR 0009 decision 7: FTP output paths share the HTTP confinement; a
    // recovered install (install_recovered) stays exempt.
    if let Err(rejection) =
        crate::resolve_download_path(&binding.destination, &data, false, Some(&confinement))
    {
        eprintln!("FTP destination rejected: {rejection}");
        return Err(RpcErrorObject::invalid_params(
            "FTP destination requires an existing safe directory inside the allowed save directories",
        ));
    }
    let directory = ftp::open_download_parent(&binding, &data).map_err(|_| {
        RpcErrorObject::invalid_params(
            "FTP destination requires an existing safe directory outside server data",
        )
    })?;
    let leaf = format!(".nexum-ftp-{}.part", random_id().map_err(|_| storage())?);
    let token = FtpStagingReservation::new(&binding, &directory, &leaf).map_err(|_| busy())?;
    let mut s = state.lock_state();
    if typed_origin(&s, id)?.as_ref() != Some(origin)
        || s.ftp.network.entries.contains_key(id)
        || s.core.load_ftp_attempt(id).map_err(|_| busy())?.is_some()
    {
        return Err(busy());
    }
    s.namespace
        .reserve_staging(&binding, &token)
        .map_err(namespace_error)?;
    if queue && s.core.queue_task(id, Priority::NORMAL).is_err() {
        s.namespace.remove_staging_protections(&origin.operation_id);
        return Err(storage());
    }
    s.ftp.network.entries.insert(
        id.clone(),
        Entry {
            origin: origin.clone(),
            reservation: token,
            expected: None,
            owner: None,
        },
    );
    Ok(())
}

fn install_recovered(
    s: &mut ServerState,
    id: &TaskId,
    origin: OriginRecord,
) -> Result<(), RpcErrorObject> {
    if s.ftp.network.entries.contains_key(id) {
        return Ok(());
    }
    let attempt = s.ftp.prefix_attempt(id).ok_or_else(busy)?.clone();
    if attempt.binding().operation_id != origin.operation_id || attempt.completion().is_some() {
        return Err(busy());
    }
    let token = reservation(&attempt)?.clone();
    s.ftp.network.entries.insert(
        id.clone(),
        Entry {
            origin,
            reservation: token,
            expected: Some(attempt),
            owner: None,
        },
    );
    Ok(())
}

pub(super) fn dispatch_candidate(
    state: &Arc<Mutex<ServerState>>,
    id: &TaskId,
) -> Result<bool, RpcErrorObject> {
    let origin = {
        let mut s = state.lock_state();
        let Some(origin) = typed_origin(&s, id)? else {
            return Ok(false);
        };
        if !s.ftp.network.entries.contains_key(id) && s.ftp.prefix_attempt(id).is_some() {
            install_recovered(&mut s, id, origin.clone())?;
        }
        origin
    };
    if !state.lock_state().ftp.network.entries.contains_key(id) {
        install_pending(state, id, &origin, false)?;
    }
    let launch = claim(&mut state.lock_state(), id, false)?;
    if let Some(launch) = launch {
        launch.start(state)
    }
    Ok(true)
}

fn claim(s: &mut ServerState, id: &TaskId, resume: bool) -> Result<Option<Launch>, RpcErrorObject> {
    let origin = typed_origin(s, id)?.ok_or_else(busy)?;
    let factory = s
        .core
        .engines
        .ftp_session_factory_for_protocol("ftp")
        .map_err(|_| busy())?;
    let entry = s.ftp.network.entries.get(id).ok_or_else(busy)?;
    if entry.origin != origin {
        return Err(busy());
    }
    if let Some(owner) = &entry.owner
        && (!resume || *owner.joined.0.lock().unwrap() != Some(Settlement::Paused))
    {
        return Err(busy());
    }
    // ADR 0009 decisions 5/7: every fresh FTP claim — dispatch or user resume —
    // re-checks confinement, mirroring HTTP; the passive recovery paths
    // (install_recovered, publication) stay exempt.
    if let Some(destination) = s
        .core
        .tasks
        .get(id)
        .map(|task| task.destination.as_str().to_owned())
        && let Err(rejection) =
            crate::resolve_download_path(&destination, &s.data_dir, false, Some(&s.confinement))
    {
        eprintln!("FTP destination rejected: {rejection}");
        return Err(RpcErrorObject::invalid_params(
            "FTP destination requires an existing safe directory inside the allowed save directories",
        ));
    }
    let token = entry.reservation.clone();
    let expected = entry.expected.clone();
    match s.namespace.activate_staging(&origin.operation_id) {
        Ok(()) => {}
        Err(NamespaceConflict::Busy) => return Ok(None),
        Err(error) => return Err(namespace_error(error)),
    }
    let claimed = if resume {
        let parked = expected.as_ref().ok_or_else(busy)?;
        let result = s.core.resume_ftp_checkpoint(parked);
        if result.is_err()
            && s.core
                .repository
                .get(id)
                .ok()
                .flatten()
                .is_some_and(|task| task.state == TaskState::Paused)
            && s.core
                .load_ftp_attempt(id)
                .ok()
                .flatten()
                .is_some_and(|a| a.matches_snapshot(parked))
        {
            s.namespace.deactivate_staging(&origin.operation_id);
        }
        result
    } else {
        s.core
            .claim_queued_ftp_staging(&origin, expected.as_ref(), &token)
    }
    .map_err(|_| storage())?;
    let Some(attempt) = claimed else {
        if resume {
            s.namespace.deactivate_staging(&origin.operation_id);
        }
        return Ok(None);
    };
    let (pause, requests) = mpsc::channel();
    let owner = Arc::new(Owner {
        origin,
        pause,
        pause_requested: AtomicBool::new(false),
        control: Mutex::default(),
        cancelled: AtomicBool::new(false),
        joined: (Mutex::new(None), Condvar::new()),
    });
    let entry = s.ftp.network.entries.get_mut(id).unwrap();
    entry.owner = Some(owner.clone());
    entry.expected = Some(attempt.clone());
    refresh_http_bandwidth(s);
    Ok(Some(Launch {
        owner,
        attempt,
        factory,
        requests,
        data: s.data_dir.clone(),
    }))
}

pub(super) fn route(
    state: &Arc<Mutex<ServerState>>,
    request: &RpcRequest,
    id: &TaskId,
) -> Option<Result<bool, RpcErrorObject>> {
    let mut s = state.lock_state();
    let origin = match typed_origin(&s, id) {
        Ok(origin) => origin?,
        Err(e) => return Some(Err(e)),
    };
    Some((|| {
        let task_state = s.core.tasks.get(id).ok_or_else(busy)?.state;
        if request.method == "task.queue" {
            if task_state != TaskState::Created {
                return Err(busy());
            }
            drop(s);
            install_pending(state, id, &origin, true)?;
            dispatch_available_http_tasks(state);
            return Ok(true);
        }
        if !s.ftp.network.entries.contains_key(id) && s.ftp.prefix_attempt(id).is_some() {
            install_recovered(&mut s, id, origin.clone())?;
        }
        let entry = s
            .ftp
            .network
            .entries
            .get(id)
            .filter(|entry| entry.origin == origin)
            .ok_or_else(busy)?;
        if request.method == "task.resume" {
            let owner = entry.owner.clone();
            if let Some(owner) = &owner
                && owner.pause_requested.load(Ordering::Acquire)
            {
                drop(s);
                match owner.wait(Instant::now() + HTTP_CONTROL_WAIT_TIMEOUT)? {
                    Settlement::Paused => {}
                    Settlement::Completed => return Ok(false),
                    _ => return Err(busy()),
                }
                s = state.lock_state();
                if typed_origin(&s, id)?.as_ref() != Some(&origin) {
                    return Err(busy());
                }
                let entry = s.ftp.network.entries.get(id).ok_or_else(busy)?;
                if !entry
                    .owner
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, owner))
                {
                    return Ok(false);
                }
            }
            match s.core.tasks.get(id).ok_or_else(busy)?.state {
                TaskState::Downloading
                    if owner.as_ref().is_some_and(|o| {
                        *o.joined.0.lock().unwrap() == Some(Settlement::Unresolved)
                    }) =>
                {
                    return Err(RpcErrorObject::internal_error(
                        "FTP worker exited with an unresolved durable disposition; inspect staging before removal",
                    ));
                }
                TaskState::Downloading => return Ok(false),
                TaskState::Paused => {}
                _ => return Err(busy()),
            }
            let launch = claim(&mut s, id, true)?;
            drop(s);
            if let Some(launch) = launch {
                launch.start(state);
                return Ok(true);
            }
            return Ok(false);
        }
        let owner = entry.owner.clone();
        if task_state == TaskState::Paused
            && owner
                .as_ref()
                .is_none_or(|o| *o.joined.0.lock().unwrap() == Some(Settlement::Paused))
        {
            return Ok(true);
        }
        let owner = owner.ok_or_else(busy)?;
        if !owner.pause_requested.swap(true, Ordering::AcqRel) {
            let _ = owner.pause.send(());
        }
        drop(s);
        let deadline = Instant::now() + HTTP_CONTROL_WAIT_TIMEOUT;
        match owner.wait(deadline)? {
            Settlement::Paused => Ok(true),
            Settlement::Completed => Ok(false),
            _ => Err(busy()),
        }
    })())
}

struct Launch {
    owner: Arc<Owner>,
    attempt: FtpResumeAttempt,
    factory: Arc<dyn FtpTransferSessionFactory>,
    requests: Receiver<()>,
    data: PathBuf,
}

enum Failure {
    Removing,
    Failed(String),
    Unresolved(&'static str),
}

//! Server-owned origin credentials. Provider operations never hold ServerState.
use super::*;
use nexum_core::{
    nexum_domain::{Destination, DownloadSource},
    nexum_storage::{
        StoredTask,
        origin::{CredentialRef, OriginRecord, Reservation, random_id},
    },
    nexum_task::DownloadTask,
};
use nexum_protocol::{
    TaskView,
    transfer::{CreateTransferRequest, OriginSecret},
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderError {
    #[cfg(any(target_os = "macos", test))]
    Missing,
    #[cfg(any(target_os = "macos", test))]
    Locked,
    #[cfg(any(target_os = "macos", test))]
    Denied,
    Unavailable,
    #[cfg(any(target_os = "macos", test))]
    Exists,
}

pub trait CredentialProvider: Send + Sync {
    fn durable(&self) -> bool;
    // Add writes the operation owner atomically. Get/remove match that owner
    // in the same provider query, including cleanup after an interrupted add.
    fn put(
        &self,
        reference: &CredentialRef,
        owner: &str,
        secret: &OriginSecret,
    ) -> Result<(), ProviderError>;
    fn get(&self, reference: &CredentialRef, owner: &str) -> Result<OriginSecret, ProviderError>;
    fn remove(&self, reference: &CredentialRef, owner: &str) -> Result<(), ProviderError>;
}

pub struct Coordinator {
    mutation: Mutex<()>,
    provider: Arc<dyn CredentialProvider>,
    instance_id: String,
}

fn internal() -> RpcErrorObject {
    RpcErrorObject::internal_error("origin storage operation failed")
}
fn conflict() -> RpcErrorObject {
    RpcErrorObject {
        code: -32009,
        message: "transfer id conflicts with existing input".into(),
        data: None,
    }
}
fn provider_error(error: ProviderError) -> RpcErrorObject {
    let message = match error {
        #[cfg(any(target_os = "macos", test))]
        ProviderError::Missing => "origin credential missing; explicitly reimport the task",
        #[cfg(any(target_os = "macos", test))]
        ProviderError::Locked => "origin credential locked; unlock Keychain and retry",
        #[cfg(any(target_os = "macos", test))]
        ProviderError::Denied => "origin credential access denied; grant access and retry",
        ProviderError::Unavailable => "origin credential provider unavailable",
        #[cfg(any(target_os = "macos", test))]
        ProviderError::Exists => "origin credential reference already exists",
    };
    RpcErrorObject::internal_error(message)
}

impl Coordinator {
    pub fn production(repository: &SqliteRepository) -> io::Result<Arc<Self>> {
        Self::with_provider(repository, Arc::new(SystemProvider))
    }

    pub(super) fn with_provider(
        repository: &SqliteRepository,
        provider: Arc<dyn CredentialProvider>,
    ) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            mutation: Mutex::new(()),
            provider,
            instance_id: repository
                .instance_id()
                .map_err(|_| io::Error::other("origin identity unavailable"))?,
        }))
    }

    pub fn create(
        &self,
        state: &Arc<Mutex<ServerState>>,
        params: &Value,
        tls: bool,
    ) -> Result<Value, RpcErrorObject> {
        let input = CreateTransferRequest::parse(params)?;
        if input.secret.is_some() && !tls {
            return Err(RpcErrorObject::invalid_params(
                "password credentials require TLS",
            ));
        }
        if input.secret.is_some() && !self.provider.durable() {
            return Err(provider_error(ProviderError::Unavailable));
        }
        let _mutation = self
            .mutation
            .lock()
            .expect("origin mutation mutex poisoned");
        let mut record = input.origin;
        record.operation_id = random_id().map_err(|_| internal())?;
        if input.secret.is_some() {
            record.credential = Some(CredentialRef {
                instance_id: self.instance_id.clone(),
                origin: record.origin.clone(),
                credential_id: random_id().map_err(|_| internal())?,
                revision: 1,
            });
        }
        let reservation = {
            let mut locked = state.lock_state();
            if locked
                .namespace
                .mutation_busy(&TaskId::from(record.task_id.clone()))
            {
                return Err(namespace_error(NamespaceConflict::Busy));
            }
            locked
                .core
                .repository
                .reserve_origin(&record)
                .map_err(|_| internal())?
        };
        match reservation {
            Reservation::Existing(existing) => {
                if !record.same_input(&existing) {
                    return Err(conflict());
                }
                if let Some(secret) = input.secret.as_ref() {
                    let reference = existing
                        .credential
                        .as_ref()
                        .filter(|reference| self.owns(&existing, reference))
                        .ok_or_else(internal)?;
                    if self
                        .provider
                        .get(reference, &existing.operation_id)
                        .map_err(provider_error)?
                        != *secret
                    {
                        return Err(conflict());
                    }
                }
                let locked = state.lock_state();
                let task = locked
                    .core
                    .tasks
                    .get(&TaskId::from(record.task_id))
                    .ok_or_else(internal)?;
                return Ok(project(&locked, task));
            }
            Reservation::Conflict | Reservation::Pending(_) => return Err(conflict()),
            Reservation::New => {}
        }
        if let (Some(reference), Some(secret)) = (&record.credential, &input.secret)
            && let Err(error) = self.provider.put(reference, &record.operation_id, secret)
        {
            // Failed adds own no item. If this pending discard also fails, the
            // durable operation marker fences any later recovery deletion.
            let _ = state.lock_state().core.repository.discard_pending(&record);
            return Err(provider_error(error));
        }
        let activation = (|| {
            let mut locked = state.lock_state();
            let mut candidate = locked.core.tasks.clone();
            let task = candidate
                .create(
                    record.task_id.clone(),
                    DownloadSource::new(record.canonical_url.clone()),
                    Destination::new(record.destination.clone()),
                )
                .map_err(|_| internal())?
                .clone();
            locked
                .core
                .repository
                .activate_origin(&record, StoredTask::from(task.clone()))
                .map_err(|_| internal())
                .map(|()| {
                    locked.core.tasks = candidate;
                    project(&locked, &task)
                })
        })();
        match activation {
            Ok(value) => Ok(value),
            Err(_) => {
                self.abandon(state, &record);
                Err(internal())
            }
        }
    }

    /// The caller fences this active origin and attempt before and after the
    /// off-lock provider access. Only a TLS creation can own a password item.
    pub(super) fn transfer_credentials(
        &self,
        origin: &OriginRecord,
    ) -> Result<nexum_core::nexum_engine::ftp::FtpSessionCredentials, RpcErrorObject> {
        use nexum_core::nexum_engine::ftp::FtpSessionCredentials;
        match (origin.authenticated, &origin.credential) {
            (false, None) => Ok(FtpSessionCredentials::Anonymous),
            (true, Some(reference)) if self.owns(origin, reference) && self.provider.durable() => {
                let secret = self
                    .provider
                    .get(reference, &origin.operation_id)
                    .map_err(provider_error)?;
                Ok(FtpSessionCredentials::Password {
                    username: secret.username,
                    password: secret.password,
                })
            }
            _ => Err(internal()),
        }
    }

    fn owns(&self, record: &OriginRecord, reference: &CredentialRef) -> bool {
        reference.instance_id == self.instance_id
            && reference.origin == record.origin
            && reference.revision == 1
            && reference.credential_id.len() == 32
            && reference
                .credential_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
    }

    fn abandon(&self, state: &Arc<Mutex<ServerState>>, record: &OriginRecord) {
        let abandoned = state
            .lock_state()
            .core
            .repository
            .abandon_origin(record)
            .is_ok();
        if abandoned {
            self.cleanup(state);
        }
    }

    fn cleanup(&self, state: &Arc<Mutex<ServerState>>) {
        let records = state.lock_state().core.repository.cleanup_records();
        let Ok(records) = records else {
            return;
        };
        for record in records {
            let Some(reference) = record
                .credential
                .as_ref()
                .filter(|reference| self.owns(&record, reference))
            else {
                continue;
            };
            let removed = match self.provider.remove(reference, &record.operation_id) {
                Ok(()) => true,
                #[cfg(any(target_os = "macos", test))]
                Err(ProviderError::Missing) => true,
                Err(_) => false,
            };
            if removed {
                let _ = state.lock_state().core.repository.ack_cleanup(&record);
            }
        }
    }

    pub fn recover(&self, state: &Arc<Mutex<ServerState>>) {
        let _mutation = self
            .mutation
            .lock()
            .expect("origin mutation mutex poisoned");
        // Fetch after acquiring the mutation gate. An earlier startup snapshot may
        // have become active while a request was committing.
        let pending = state.lock_state().core.repository.pending_origins();
        if let Ok(pending) = pending {
            for record in pending {
                let _ = state.lock_state().core.repository.abandon_origin(&record);
            }
        }
        self.cleanup(state);
    }

    pub fn remove(
        &self,
        state: &Arc<Mutex<ServerState>>,
        request: &RpcRequest,
        id: &TaskId,
    ) -> Option<RpcResponse> {
        // A live legacy task already prevents typed reservation of its ID.
        // Keep unrelated HTTP controls independent of a waiting provider.
        let original = {
            let mut locked = state.lock_state();
            match locked.core.repository.has_origin(id) {
                Ok(false) => {
                    if locked.core.tasks.get(id).is_none() {
                        return reply_error(
                            request,
                            RpcErrorObject::task_not_found("task not found"),
                        );
                    }
                    let mutation = match begin_legacy_http_mutation(&mut locked, id) {
                        Ok(m) => m,
                        Err(e) => return reply_error(request, e),
                    };
                    if let Some(active) = locked.active_http.get(id) {
                        active.remove_requested.store(true, Ordering::Release);
                    }
                    drop(locked);
                    return remove_active_http_task(state, request, mutation);
                }
                Ok(true) => match locked.core.repository.active_origin(id) {
                    Ok(Some(origin)) if origin.task_id == id.as_str() => origin,
                    Ok(_) => return reply_error(request, conflict()),
                    Err(_) => return reply_error(request, internal()),
                },
                Err(_) => return reply_error(request, internal()),
            }
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let fence = {
            let _mutation = self
                .mutation
                .lock()
                .expect("origin mutation mutex poisoned");
            let mut s = state.lock_state();
            match s.core.repository.active_origin(id) {
                Ok(Some(current)) if current == original => {}
                Ok(_) => return reply_error(request, conflict()),
                Err(_) => return reply_error(request, internal()),
            }
            match ftp_recovery::begin_remove(&mut s, &original) {
                Ok(fence) => fence,
                Err(error) => return reply_error(request, error),
            }
        };
        if let Err(error) = fence.cancel_and_wait(deadline) {
            return reply_error(request, error);
        }
        #[cfg(test)]
        ftp_recovery::hook(state, "after-remove-join");
        let mutation = self
            .mutation
            .lock()
            .expect("origin mutation mutex poisoned");
        {
            let mut state = state.lock_state();
            let s = &mut *state;
            match s.core.repository.active_origin(id) {
                Ok(Some(current)) if &current == fence.origin() => {}
                Ok(_) => return reply_error(request, conflict()),
                Err(_) => return reply_error(request, internal()),
            }
            if let Err(e) = s.core.remove_ftp_operation(fence.origin()) {
                return reply_error(
                    request,
                    RpcErrorObject::internal_error(format!("FTP removal failed: {e:?}")),
                );
            }
            s.ftp.removed(&mut s.namespace, fence.origin());
            refresh_http_bandwidth(s);
        }
        kick_transfer_dispatch(state);
        self.cleanup(state);
        drop(mutation);
        reply_bool(request, true)
    }
}

pub fn project(state: &ServerState, task: &DownloadTask) -> Value {
    let mut view = TaskView::from(task);
    if let Ok(Some(record)) = state.core.repository.active_origin(&task.id) {
        let authentication = if record.authenticated {
            json!({"kind":"password","username":"validation","password":""})
        } else {
            json!({"kind":"anonymous"})
        };
        let input = json!({"version":record.version,"id":task.id.as_str(),"destination":task.destination.as_str(),"source":{"kind":"ftp","source_url":task.source.as_str(),"security":record.security,"path_mode":record.path_mode,"authentication":authentication}});
        if let Ok(validated) = CreateTransferRequest::parse(&input)
            && record.same_input(&validated.origin)
            && record.authenticated == record.credential.is_some()
            && record
                .credential
                .as_ref()
                .is_none_or(|reference| state.origins.owns(&record, reference))
        {
            view.source = record.canonical_url;
            view.error = task.last_error.clone();
        }
    }
    serde_json::to_value(view).expect("task view serializes")
}

pub fn capabilities(tls: bool, ftp_dispatcher_registered: bool) -> Value {
    json!({
        "create_transfer": {"versions": [1]},
        "ftp": {
            "metadata_create": true,
            "durable_credentials": tls && SystemProvider.durable(),
            "security": ["plain"],
            "transfer": cfg!(target_os = "macos") && ftp_dispatcher_registered,
            "transfer_preview": cfg!(target_os = "macos") && ftp_dispatcher_registered
        }
    })
}

pub fn spawn_recovery(state: &Arc<Mutex<ServerState>>) {
    let state = Arc::clone(state);
    let origins = Arc::clone(&state.lock_state().origins);
    if std::thread::Builder::new()
        .name("origin-cleanup".into())
        .spawn(move || origins.recover(&state))
        .is_err()
    {
        eprintln!("origin cleanup worker unavailable, durable cleanup retained");
    }
}

struct SystemProvider;
#[cfg(not(target_os = "macos"))]
impl CredentialProvider for SystemProvider {
    fn durable(&self) -> bool {
        false
    }
    fn put(&self, _: &CredentialRef, _: &str, _: &OriginSecret) -> Result<(), ProviderError> {
        Err(ProviderError::Unavailable)
    }
    fn get(&self, _: &CredentialRef, _: &str) -> Result<OriginSecret, ProviderError> {
        Err(ProviderError::Unavailable)
    }
    fn remove(&self, _: &CredentialRef, _: &str) -> Result<(), ProviderError> {
        Err(ProviderError::Unavailable)
    }
}

#[cfg(target_os = "macos")]
#[path = "origin_keychain.rs"]
mod keychain;
#[cfg(test)]
#[path = "origin_credentials_tests.rs"]
mod tests;

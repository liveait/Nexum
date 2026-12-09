//! Engine-aware FTP checkpoint persistence. File writers remain caller-owned.

mod pause;
pub use pause::{FtpPauseCheckpoint, FtpPauseCommit, FtpPauseRepair, FtpRepairedCheckpoint};

use nexum_domain::TaskId;
use nexum_engine::{
    EngineError,
    ftp::{
        self, FtpCompletionProof, FtpCompletionRequest, FtpCredentialBinding, FtpPathMode,
        FtpPrefixProof, FtpReservedProtection, FtpResumeBinding, FtpStagingProtection,
        FtpStagingReservation, FtpTransferControl,
    },
};
use nexum_storage::{
    SqliteRepository, StorageError, TaskRepository,
    ftp_resume::{FtpAttempt, FtpCheckpoint, FtpCompletion, FtpLocatorState},
    origin::OriginRecord,
};

use crate::{Core, CoreError};

pub(super) struct CompletionGuard<'a> {
    inner: nexum_storage::ftp_resume::FtpAttemptGuard<'a>,
    failure: &'a std::cell::RefCell<Option<StorageError>>,
}
impl<'a> CompletionGuard<'a> {
    pub(super) fn capture(
        guard: Result<nexum_storage::ftp_resume::FtpAttemptGuard<'a>, StorageError>,
        failure: &'a std::cell::RefCell<Option<StorageError>>,
    ) -> Result<Self, ftp::FtpReceiveError> {
        guard.map(|inner| Self { inner, failure }).map_err(|error| {
            failure.replace(Some(error));
            ftp::FtpReceiveError::ResumeBindingMismatch
        })
    }
}
impl ftp::FtpCompletionGuard for CompletionGuard<'_> {
    fn release(self) -> Result<(), ftp::FtpReceiveError> {
        self.inner.release().map_err(|error| {
            self.failure.replace(Some(error));
            ftp::FtpReceiveError::ResumeBindingMismatch
        })
    }
}

#[derive(Clone)]
pub struct FtpResumeAttempt {
    pub(super) stored: FtpAttempt,
    binding: FtpResumeBinding,
    proof: Option<FtpPrefixProof>,
    completion: Option<FtpCompletionProof>,
    staging: Option<FtpStagingView>,
}

#[derive(Clone)]
pub enum FtpStagingView {
    Reserved(FtpStagingReservation),
    Held {
        reservation: FtpStagingReservation,
        proof_generation: String,
    },
}

impl std::fmt::Debug for FtpResumeAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FtpResumeAttempt")
            .field("revision", &self.revision())
            .finish_non_exhaustive()
    }
}

impl FtpResumeAttempt {
    pub fn matches_snapshot(&self, other: &Self) -> bool {
        self.stored == other.stored
    }

    pub fn generation(&self) -> &str {
        &self.stored.generation
    }
    pub fn revision(&self) -> u64 {
        self.stored.revision
    }
    pub fn binding(&self) -> &FtpResumeBinding {
        &self.binding
    }
    pub fn proof(&self) -> Option<&FtpPrefixProof> {
        self.proof.as_ref()
    }
    pub fn completion(&self) -> Option<&FtpCompletionProof> {
        self.completion.as_ref()
    }
    pub fn completion_generation(&self) -> Option<&str> {
        self.stored
            .completion
            .as_ref()
            .map(|c| c.producing_generation.as_str())
    }

    pub fn staging(&self) -> Option<&FtpStagingView> {
        self.staging.as_ref()
    }

    pub fn staging_owner_generation(&self) -> Option<&str> {
        self.stored
            .locator
            .as_ref()
            .map(|locator| locator.owner_generation.as_str())
    }

    pub fn staging_proof_generation(&self) -> Option<&str> {
        self.stored
            .locator
            .as_ref()
            .and_then(|locator| locator.proof_generation.as_deref())
    }

    fn checkpoint_record(&self, proof: &FtpPrefixProof) -> Result<FtpCheckpoint, CoreError> {
        if proof.binding() != self.binding()
            || proof.attempt_generation() != self.generation()
            || self
                .proof()
                .is_some_and(|previous| !proof.same_staging_objects(previous))
        {
            return Err(invalid());
        }
        if matches!(self.staging(), Some(FtpStagingView::Reserved(reservation)) if !proof.matches_staging_reservation(reservation))
        {
            return Err(invalid());
        }
        let progress = proof.progress();
        Ok(FtpCheckpoint {
            proof: proof.encode().map_err(|_| invalid())?,
            trusted_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
        })
    }

    pub fn reserved_staging_protection(&self) -> Result<FtpReservedProtection, CoreError> {
        let Some(FtpStagingView::Reserved(reservation)) = &self.staging else {
            return Err(invalid());
        };
        reservation
            .reserved_protection(&self.binding)
            .map_err(|_| invalid())
    }

    pub fn held_staging_protection(&self) -> Result<FtpStagingProtection, CoreError> {
        let Some(FtpStagingView::Held { reservation, .. }) = &self.staging else {
            return Err(invalid());
        };
        let proof = self.proof.as_ref().ok_or_else(invalid)?;
        proof
            .staging_protection(reservation, &self.binding, self.generation())
            .map_err(|_| invalid())
    }
}

fn invalid() -> CoreError {
    CoreError::Engine(EngineError::Failed("invalid FTP checkpoint binding".into()))
}

pub(super) fn binding(
    origin: &OriginRecord,
    instance: &str,
) -> Result<FtpResumeBinding, CoreError> {
    if origin.version != 1
        || origin.security != "plain"
        || origin.authenticated != origin.credential.is_some()
    {
        return Err(invalid());
    }
    let path_mode = match origin.path_mode.as_str() {
        "login_relative" => FtpPathMode::LoginRelative,
        "absolute" => FtpPathMode::Absolute,
        _ => return Err(invalid()),
    };
    if origin.credential.as_ref().is_some_and(|credential| {
        credential.instance_id != instance
            || credential.origin != origin.origin
            || credential.revision == 0
    }) {
        return Err(invalid());
    }
    Ok(FtpResumeBinding {
        server_instance_id: instance.into(),
        task_id: origin.task_id.clone(),
        operation_id: origin.operation_id.clone(),
        source_origin: origin.origin.clone(),
        command_path: origin.command_path.clone(),
        path_mode,
        destination: origin.destination.clone(),
        credential: origin
            .credential
            .as_ref()
            .map(|credential| FtpCredentialBinding {
                credential_id: credential.credential_id.clone(),
                revision: credential.revision,
            }),
    })
}

pub(super) fn typed(stored: FtpAttempt) -> Result<FtpResumeAttempt, CoreError> {
    let binding = binding(&stored.origin, &stored.instance_id)?;
    let proof = stored
        .checkpoint
        .as_ref()
        .map(|checkpoint| {
            let proof = FtpPrefixProof::decode(&checkpoint.proof).map_err(|_| invalid())?;
            if proof.binding() != &binding
                || proof.progress().downloaded_bytes != checkpoint.trusted_bytes
                || proof.progress().total_bytes != checkpoint.total_bytes
            {
                return Err(invalid());
            }
            Ok(proof)
        })
        .transpose()?;
    let completion = stored
        .completion
        .as_ref()
        .map(|record| {
            let proof = FtpCompletionProof::decode(&record.proof).map_err(|_| invalid())?;
            if proof.binding() != &binding
                || proof.attempt_generation() != record.producing_generation
                || proof.progress().downloaded_bytes != record.trusted_bytes
                || proof.progress().total_bytes != Some(record.trusted_bytes)
            {
                return Err(invalid());
            }
            Ok(proof)
        })
        .transpose()?;
    let staging = match (&stored.locator, stored.locator_expected) {
        (None, false) => None,
        (Some(locator), true) => {
            if locator.owner_generation != stored.generation {
                return Err(invalid());
            }
            let reservation =
                FtpStagingReservation::decode(&locator.token).map_err(|_| invalid())?;
            match locator.state {
                FtpLocatorState::Reserved => {
                    if locator.proof_generation.is_some() || stored.checkpoint.is_some() {
                        return Err(invalid());
                    }
                    reservation
                        .reserved_protection(&binding)
                        .map_err(|_| invalid())?;
                    Some(FtpStagingView::Reserved(reservation))
                }
                FtpLocatorState::Held => {
                    let proof = proof.as_ref().ok_or_else(invalid)?;
                    let proof_generation =
                        locator.proof_generation.as_deref().ok_or_else(invalid)?;
                    if proof_generation != proof.attempt_generation()
                        || !proof.matches_staging_reservation(&reservation)
                    {
                        return Err(invalid());
                    }
                    reservation
                        .reserved_protection(&binding)
                        .map_err(|_| invalid())?;
                    Some(FtpStagingView::Held {
                        reservation,
                        proof_generation: proof_generation.to_owned(),
                    })
                }
            }
        }
        _ => return Err(invalid()),
    };
    Ok(FtpResumeAttempt {
        stored,
        binding,
        proof,
        completion,
        staging,
    })
}

impl Core<SqliteRepository> {
    pub fn ftp_binding_for_origin(
        &self,
        origin: &OriginRecord,
    ) -> Result<FtpResumeBinding, CoreError> {
        let id = TaskId::from(origin.task_id.clone());
        if self.repository.active_origin(&id)?.as_ref() != Some(origin) {
            return Err(invalid());
        }
        binding(origin, &self.repository.instance_id()?)
    }

    /// Claim only the selected origin and locator after Server has acquired
    /// the parent lease. No filesystem or network work runs in this method.
    pub fn claim_queued_ftp_staging(
        &mut self,
        origin: &OriginRecord,
        expected: Option<&FtpResumeAttempt>,
        reservation: &FtpStagingReservation,
    ) -> Result<Option<FtpResumeAttempt>, CoreError> {
        let binding = self.ftp_binding_for_origin(origin)?;
        reservation
            .reserved_protection(&binding)
            .map_err(|_| invalid())?;
        let id = TaskId::from(origin.task_id.clone());
        let current = self
            .tasks
            .get(&id)
            .ok_or_else(|| StorageError::NotFound(id.clone()))?;
        let progress = expected
            .and_then(FtpResumeAttempt::proof)
            .map(FtpPrefixProof::progress)
            .unwrap_or_default();
        let mut scheduler = self.scheduler.clone();
        let mut tasks = self.tasks.clone();
        if !scheduler.claim_queued(&mut tasks, &id)? {
            return Ok(None);
        }
        tasks.set_error(&id, None)?;
        if current.progress != progress {
            tasks.update_progress(&id, progress)?;
        }
        let stored = self.repository.claim_queued_ftp_staging(
            &current.clone().into(),
            origin,
            expected.map(|attempt| &attempt.stored),
            &reservation.encode().map_err(|_| invalid())?,
        )?;
        let claimed = typed(stored)?;
        scheduler.reset_retry_count(&id);
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(Some(claimed))
    }

    /// Issue at most one reconnect to the current writer without releasing its slot.
    pub fn retry_ftp_staging(&mut self, attempt: &FtpResumeAttempt) -> Result<bool, CoreError> {
        let id = TaskId::from(attempt.binding().task_id.clone());
        let task = self.tasks.get(&id).ok_or_else(invalid)?;
        if task.state != nexum_task::TaskState::Downloading
            || !matches!(attempt.staging(), Some(FtpStagingView::Held { .. }))
            || attempt.completion().is_some()
        {
            return Err(invalid());
        }
        let guard = self.repository.guard_ftp_attempt(&attempt.stored)?;
        if self.repository.get(&id)? != Some(task.clone().into()) {
            return Err(invalid());
        }
        let mut scheduler = self.scheduler.clone();
        let granted = scheduler.record_retry(&id, 1);
        guard.release()?;
        self.scheduler = scheduler;
        Ok(granted)
    }

    /// Call after the transfer and its writer have stopped.
    pub fn fail_ftp_staging(
        &mut self,
        attempt: &FtpResumeAttempt,
        diagnostic: &str,
    ) -> Result<(), CoreError> {
        let id = TaskId::from(attempt.binding().task_id.clone());
        let current = self
            .tasks
            .get(&id)
            .ok_or_else(|| StorageError::NotFound(id.clone()))?;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        tasks.set_error(&id, Some(diagnostic.to_owned()))?;
        scheduler.fail_without_retry(&mut tasks, &id)?;
        self.repository
            .fail_ftp_staging(&current.clone().into(), &attempt.stored, diagnostic)?;
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(())
    }

    pub fn load_ftp_attempt(&self, id: &TaskId) -> Result<Option<FtpResumeAttempt>, CoreError> {
        let origin = self.repository.active_origin(id)?.ok_or_else(invalid)?;
        self.repository.ftp_attempt(&origin)?.map(typed).transpose()
    }

    /// Claims database commit ownership only. The caller must hold the Server
    /// data-directory lock, stop/join any old writer and serialize file access.
    pub fn claim_ftp_attempt(
        &mut self,
        id: &TaskId,
        expected: Option<&FtpResumeAttempt>,
    ) -> Result<FtpResumeAttempt, CoreError> {
        let origin = self.repository.active_origin(id)?.ok_or_else(invalid)?;
        if self.tasks.get(id).is_none() {
            return Err(StorageError::NotFound(id.clone()).into());
        }
        let stored = self
            .repository
            .claim_ftp_attempt(&origin, expected.map(|attempt| &attempt.stored))?;
        typed(stored)
    }

    /// Creates a locator-backed reserved attempt from an Engine reservation token.
    pub fn claim_ftp_attempt_with_staging_reservation(
        &mut self,
        id: &TaskId,
        expected: Option<&FtpResumeAttempt>,
        token: Vec<u8>,
    ) -> Result<FtpResumeAttempt, CoreError> {
        if expected.is_some() {
            return Err(invalid());
        }
        let origin = self.repository.active_origin(id)?.ok_or_else(invalid)?;
        let instance = self.repository.instance_id()?;
        let binding = binding(&origin, &instance)?;
        let reservation = FtpStagingReservation::decode(&token).map_err(|_| invalid())?;
        reservation
            .reserved_protection(&binding)
            .map_err(|_| invalid())?;
        if self.tasks.get(id).is_none() {
            return Err(StorageError::NotFound(id.clone()).into());
        }
        let stored = self
            .repository
            .claim_ftp_attempt_with_locator(&origin, None, Some(token))?;
        typed(stored)
    }

    /// CAS-rearms a reserved or held attempt, retaining any checkpoint producer.
    pub fn rearm_ftp_attempt(
        &mut self,
        id: &TaskId,
        expected: &FtpResumeAttempt,
    ) -> Result<FtpResumeAttempt, CoreError> {
        if expected.binding().task_id != id.as_str()
            || expected.staging().is_none()
            || expected.completion().is_some()
        {
            return Err(invalid());
        }
        let origin = self.repository.active_origin(id)?.ok_or_else(invalid)?;
        let stored = self.repository.claim_ftp_attempt_with_locator(
            &origin,
            Some(&expected.stored),
            None,
        )?;
        typed(stored)
    }

    /// The Engine must have synced the proof's held file after its writer was
    /// joined. The transaction fences this commit and atomically saves proof
    /// and task progress before any in-memory task/event change is published.
    pub fn save_ftp_checkpoint(
        &mut self,
        attempt: &FtpResumeAttempt,
        proof: &FtpPrefixProof,
    ) -> Result<FtpResumeAttempt, CoreError> {
        let checkpoint = attempt.checkpoint_record(proof)?;
        let id = TaskId::from(attempt.stored.origin.task_id.clone());
        let mut tasks = self.tasks.clone();
        tasks.update_progress(&id, proof.progress())?;
        let saved = self
            .repository
            .save_ftp_checkpoint(&attempt.stored, &checkpoint)?;
        let saved = typed(saved)?;
        self.tasks = tasks;
        Ok(saved)
    }

    /// The producer has completed and synced its held file; this commits proof
    /// and progress only, and grants no pathname or publication ownership.
    pub fn save_ftp_completion(
        &mut self,
        attempt: &FtpResumeAttempt,
        proof: &FtpCompletionProof,
    ) -> Result<FtpResumeAttempt, CoreError> {
        if proof.binding() != attempt.binding()
            || proof.attempt_generation() != attempt.generation()
        {
            return Err(invalid());
        }
        let id = TaskId::from(attempt.stored.origin.task_id.clone());
        let mut tasks = self.tasks.clone();
        tasks.update_progress(&id, proof.progress())?;
        let record = FtpCompletion {
            proof: proof.encode().map_err(|_| invalid())?,
            producing_generation: attempt.generation().to_owned(),
            trusted_bytes: proof.progress().downloaded_bytes,
        };
        let saved = self
            .repository
            .save_ftp_completion(&attempt.stored, &record)?;
        let saved = typed(saved)?;
        self.tasks = tasks;
        Ok(saved)
    }

    /// Caller owns and joins all writers and retains namespace reservations.
    /// This returns verification evidence, not an authorization to publish.
    pub fn verify_ftp_completion(
        &self,
        attempt: &FtpResumeAttempt,
        file: &mut std::fs::File,
        directory: &std::fs::File,
        control: &FtpTransferControl,
    ) -> Result<nexum_domain::Progress, CoreError> {
        let id = TaskId::from(attempt.stored.origin.task_id.clone());
        let current = self.repository.ftp_attempt(&attempt.stored.origin)?;
        if current.as_ref() != Some(&attempt.stored) || self.tasks.get(&id).is_none() {
            return Err(invalid());
        }
        let proof = attempt.completion.as_ref().ok_or_else(invalid)?;
        let producing_generation = attempt.completion_generation().ok_or_else(invalid)?;
        let failure = std::cell::RefCell::new(None);
        let result = ftp::verify_completion_with_guard(
            file,
            directory,
            FtpCompletionRequest {
                binding: attempt.binding(),
                attempt_generation: producing_generation,
            },
            proof,
            control,
            || {
                CompletionGuard::capture(
                    self.repository.guard_ftp_attempt(&attempt.stored),
                    &failure,
                )
            },
        );
        if let Some(error) = failure.into_inner() {
            return Err(error.into());
        }
        result.map_err(|error| match error {
            ftp::FtpReceiveError::Cancelled => CoreError::Engine(EngineError::Cancelled),
            _ => CoreError::Engine(EngineError::Failed(error.to_string())),
        })
    }
}

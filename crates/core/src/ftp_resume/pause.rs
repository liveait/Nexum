use std::fs::File;

use super::*;
use nexum_domain::Progress;
use nexum_scheduler::Scheduler;
use nexum_storage::{StoredTask, ftp_resume::FTP_REPAIRED_PAUSE_DIAGNOSTIC};
use nexum_task::{TaskService, TaskState};

/// Same-boundary proof obtained by verifying the previous durable prefix on
/// the joined handles. An ordinary newly hashed file cannot create this receipt.
pub struct FtpPauseCheckpoint {
    attempt: FtpResumeAttempt,
    proof: FtpPrefixProof,
}

impl FtpPauseCheckpoint {
    pub fn proof(&self) -> &FtpPrefixProof {
        &self.proof
    }
}

impl FtpResumeAttempt {
    /// Does all file I/O outside Core or ServerState locks before pause commit.
    pub fn checkpoint_joined_tail(
        &self,
        file: &mut File,
        parent: &File,
        progress: Progress,
        control: &FtpTransferControl,
    ) -> Result<FtpPauseCheckpoint, ftp::FtpReceiveError> {
        let previous = self.proof().ok_or(ftp::FtpReceiveError::InvalidProof)?;
        let request = ftp::FtpCheckpointRequest {
            binding: self.binding(),
            attempt_generation: self.generation(),
            trusted_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
        };
        let proof = previous.checkpoint_joined_tail(request, file, parent, control)?;
        Ok(FtpPauseCheckpoint {
            attempt: self.clone(),
            proof,
        })
    }
}

#[derive(Debug)]
#[must_use]
pub enum FtpPauseCommit {
    Paused(Box<FtpResumeAttempt>),
    /// The disk still contains the exact old task and held proof. The caller
    /// owns the joined handles and must verify, truncate and sync the tail.
    RepairPrevious(Box<FtpPauseRepair>),
}

/// Exact Downloading snapshot that survived a rejected pause checkpoint.
pub struct FtpPauseRepair {
    task: StoredTask,
    attempt: FtpResumeAttempt,
    rejected: FtpPrefixProof,
}

/// The joined owner's previous prefix was verified, the tail truncated and
/// the held file synced. Constructed only by a successful Engine repair.
#[must_use]
pub struct FtpRepairedCheckpoint<'a>(&'a FtpPauseRepair);

impl FtpPauseRepair {
    /// Run outside Core and ServerState locks on the stopped writer's original
    /// handles. No SQLite transaction is held while verifying and syncing.
    pub fn repair_joined_tail(
        &self,
        file: &mut File,
        parent: &File,
        control: &FtpTransferControl,
    ) -> Result<FtpRepairedCheckpoint<'_>, ftp::FtpReceiveError> {
        let attempt = self.attempt();
        self.rejected.repair_joined_tail(
            file,
            parent,
            ftp::FtpResumeRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
                proof: attempt.proof().ok_or(ftp::FtpReceiveError::InvalidProof)?,
            },
            control,
        )?;
        Ok(FtpRepairedCheckpoint(self))
    }

    pub fn attempt(&self) -> &FtpResumeAttempt {
        &self.attempt
    }
}

impl std::fmt::Debug for FtpPauseRepair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FtpPauseRepair")
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl Core<SqliteRepository> {
    fn prefix_task(
        &self,
        attempt: &FtpResumeAttempt,
        state: TaskState,
    ) -> Result<StoredTask, CoreError> {
        let id = TaskId::from(attempt.binding().task_id.clone());
        let task = self
            .tasks
            .get(&id)
            .ok_or_else(|| StorageError::NotFound(id.clone()))?;
        if task.state != state
            || !matches!(attempt.staging(), Some(FtpStagingView::Held { .. }))
            || attempt.completion().is_some()
        {
            return Err(invalid());
        }
        Ok(task.clone().into())
    }

    pub fn update_ftp_staging_progress(
        &mut self,
        attempt: &FtpResumeAttempt,
        progress: &Progress,
    ) -> Result<(), CoreError> {
        let current = self.prefix_task(attempt, TaskState::Downloading)?;
        if current.progress != *progress {
            let mut tasks = self.tasks.clone();
            tasks.update_progress(&current.id, progress.clone())?;
            self.repository
                .update_ftp_staging_progress(&current, &attempt.stored, progress)?;
            self.tasks = tasks;
        }
        Ok(())
    }

    fn paused_prefix(
        &self,
        id: &TaskId,
        progress: Progress,
        diagnostic: Option<&str>,
    ) -> Result<(TaskService, Scheduler), CoreError> {
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        tasks.update_progress(id, progress)?;
        tasks.set_error(id, diagnostic.map(str::to_owned))?;
        scheduler.pause(&mut tasks, id)?;
        Ok((tasks, scheduler))
    }

    /// Caller has observed the pause acknowledgement, joined the stopped writer
    /// and generated this synced proof on its original handles.
    pub fn pause_ftp_checkpoint(
        &mut self,
        joined: &FtpPauseCheckpoint,
    ) -> Result<FtpPauseCommit, CoreError> {
        let FtpPauseCheckpoint { attempt, proof } = joined;
        let current = self.prefix_task(attempt, TaskState::Downloading)?;
        let checkpoint = attempt.checkpoint_record(proof)?;
        let (tasks, scheduler) = self.paused_prefix(&current.id, proof.progress(), None)?;
        let Some(saved) =
            self.repository
                .pause_ftp_checkpoint(&current, &attempt.stored, &checkpoint)?
        else {
            return Ok(FtpPauseCommit::RepairPrevious(Box::new(FtpPauseRepair {
                task: current,
                attempt: attempt.clone(),
                rejected: proof.clone(),
            })));
        };
        let paused = typed(saved)?;
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(FtpPauseCommit::Paused(Box::new(paused)))
    }

    /// Called only after RepairPrevious and a successful Engine tail repair
    /// against that exact proof. Any state-persistence error retains the slot.
    pub fn pause_ftp_at_repaired_checkpoint(
        &mut self,
        receipt: &FtpRepairedCheckpoint<'_>,
    ) -> Result<(), CoreError> {
        let attempt = receipt.0.attempt();
        let current = self.prefix_task(attempt, TaskState::Downloading)?;
        if current != receipt.0.task {
            return Err(invalid());
        }
        let proof = attempt.proof().ok_or_else(invalid)?;
        let (tasks, scheduler) = self.paused_prefix(
            &current.id,
            proof.progress(),
            Some(FTP_REPAIRED_PAUSE_DIAGNOSTIC),
        )?;
        self.repository
            .pause_ftp_at_repaired_checkpoint(&current, &attempt.stored)?;
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(())
    }

    /// Reserve capacity and install a new prefix writer before returning its
    /// authority. A full scheduler leaves the paused task and attempt untouched.
    pub fn resume_ftp_checkpoint(
        &mut self,
        paused: &FtpResumeAttempt,
    ) -> Result<Option<FtpResumeAttempt>, CoreError> {
        let current = self.prefix_task(paused, TaskState::Paused)?;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        if !scheduler.resume(&mut tasks, &current.id)? {
            return Ok(None);
        }
        tasks.set_error(&current.id, None)?;
        let resumed = typed(
            self.repository
                .resume_ftp_checkpoint(&current, &paused.stored)?,
        )?;
        scheduler.reset_retry_count(&current.id);
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(Some(resumed))
    }
}

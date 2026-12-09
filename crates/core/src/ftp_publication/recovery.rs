//! The main Core owns scheduler/task changes. The worker owns its own exact
//! SQLite guard, the opened files and the stack-borrowed publication result.
use super::catalog::{FtpRecoveryCandidate, RecoverySource};
use super::*;
use nexum_engine::ftp::FtpRecoveryObjects;
use nexum_scheduler::Scheduler;
use nexum_storage::{ftp_publication::FtpPublicationWorkerRepository, origin::OriginRecord};
use nexum_task::{DownloadTask, TaskService};
use std::path::Path;

#[derive(Clone, PartialEq, Eq)]
pub struct FtpRecoverySnapshot {
    task: StoredTask,
    attempt: FtpAttempt,
}
impl FtpRecoverySnapshot {
    pub fn has_publication_intent(&self) -> bool {
        self.attempt.publication.is_some()
    }
}

pub struct ClaimedFtpRecovery {
    snapshot: FtpRecoverySnapshot,
    completion: Completion,
    source: RecoverySource,
}

pub struct FtpRecoveryRearm {
    previous: FtpRecoverySnapshot,
    authorization: String,
    plan: FtpPublicationPlan,
}

impl ClaimedFtpRecovery {
    pub fn snapshot(&self) -> &FtpRecoverySnapshot {
        &self.snapshot
    }
    pub fn open_worker(
        &self,
        database: &Path,
    ) -> Result<FtpPublicationWorkerRepository, CoreError> {
        Ok(FtpPublicationWorkerRepository::open_existing(
            database,
            &self.snapshot.attempt.instance_id,
        )?)
    }
    pub fn locate(&self, data_dir: &Path) -> Result<FtpRecoveryObjects, CoreError> {
        match &self.source {
            RecoverySource::Prepared(plan) => {
                let previous = self
                    .snapshot
                    .attempt
                    .publication
                    .as_ref()
                    .ok_or_else(invalid)?;
                plan.open_recovery_objects(
                    &self
                        .completion
                        .request(&previous.owner_generation, &previous.authorization),
                    data_dir,
                )
            }
            RecoverySource::Staged(staged) => staged.open_recovery_objects(data_dir),
        }
        .map_err(engine_error)
    }
    pub fn plan_rearm(&self, objects: &FtpRecoveryObjects) -> Result<FtpRecoveryRearm, CoreError> {
        let authorization = random_id()?;
        let request = self
            .completion
            .request(&self.snapshot.attempt.generation, &authorization);
        let plan = match &self.source {
            RecoverySource::Prepared(plan) => {
                plan.rearm(objects.file(), objects.directory(), request)
            }
            RecoverySource::Staged(staged) => staged.prepare(objects, request),
        }
        .map_err(engine_error)?;
        Ok(FtpRecoveryRearm {
            previous: self.snapshot.clone(),
            authorization,
            plan,
        })
    }
}

impl PreparedFtpPublication {
    pub fn recovery_snapshot(&self) -> FtpRecoverySnapshot {
        FtpRecoverySnapshot {
            task: self.task.clone(),
            attempt: self.attempt.clone(),
        }
    }
    pub fn publish_on_worker<'p>(
        &'p self,
        worker: &FtpPublicationWorkerRepository,
        directory: &File,
        control: &FtpTransferControl,
    ) -> Result<PublishedFtpCompletion<'p>, CoreError> {
        let failure = RefCell::new(None);
        let result = ftp::publish_completion_with_guard(
            directory,
            &self.plan,
            self.completion
                .request(&self.attempt.generation, &self.authorization),
            control,
            || {
                CompletionGuard::capture(
                    worker.guard_ftp_publication(&self.task, &self.attempt),
                    &failure,
                )
            },
        );
        if let Some(error) = failure.into_inner() {
            return Err(error.into());
        }
        Ok(PublishedFtpCompletion {
            prepared: self,
            evidence: result.map_err(engine_error)?,
        })
    }

    pub fn reconcile_on_worker<'p>(
        &'p self,
        worker: &FtpPublicationWorkerRepository,
        objects: &FtpRecoveryObjects,
        control: &FtpTransferControl,
    ) -> Result<PublishedFtpCompletion<'p>, CoreError> {
        let failure = RefCell::new(None);
        let publish = if self.rearmed {
            ftp::reconcile_publication_with_guard
        } else {
            ftp::publish_completion_with_guard
        };
        let result = publish(
            objects.directory(),
            &self.plan,
            self.completion
                .request(&self.attempt.generation, &self.authorization),
            control,
            || {
                CompletionGuard::capture(
                    worker.guard_ftp_publication(&self.task, &self.attempt),
                    &failure,
                )
            },
        );
        if let Some(error) = failure.into_inner() {
            return Err(error.into());
        }
        Ok(PublishedFtpCompletion {
            prepared: self,
            evidence: result.map_err(engine_error)?,
        })
    }
}

impl Core<SqliteRepository> {
    pub fn claim_observed_ftp_publication(
        &mut self,
        candidate: &FtpRecoveryCandidate,
    ) -> Result<Option<ClaimedFtpRecovery>, CoreError> {
        self.match_publication_task(&candidate.task)?;
        let Some(claimed) = self.claim_queued_ftp_completion(&candidate.attempt)? else {
            return Ok(None);
        };
        let completion = Completion::from_attempt(&claimed)?;
        Ok(Some(ClaimedFtpRecovery {
            snapshot: FtpRecoverySnapshot {
                task: self.publication_task(candidate.task_id())?,
                attempt: claimed.stored,
            },
            completion,
            source: candidate.source.clone(),
        }))
    }
    pub fn persist_ftp_recovery_rearm(
        &mut self,
        claim: &ClaimedFtpRecovery,
        rearm: FtpRecoveryRearm,
    ) -> Result<PreparedFtpPublication, CoreError> {
        if claim.snapshot != rearm.previous {
            return Err(invalid());
        }
        let previous = &claim.snapshot;
        self.match_publication_task(&previous.task)?;
        let plan = rearm.plan.encode().map_err(engine_error)?;
        let attempt = match &claim.source {
            RecoverySource::Prepared(_) => self.repository.rearm_ftp_publication(
                &previous.task,
                &previous.attempt,
                &rearm.authorization,
                &plan,
            ),
            RecoverySource::Staged(_) => self.repository.prepare_ftp_publication(
                &previous.task,
                &previous.attempt,
                &rearm.authorization,
                &plan,
            ),
        }?;
        Ok(PreparedFtpPublication {
            rearmed: previous.has_publication_intent(),
            task: previous.task.clone(),
            attempt,
            completion: claim.completion.clone(),
            authorization: rearm.authorization,
            plan: rearm.plan,
        })
    }

    fn commit_recovery_state(
        &mut self,
        previous: &FtpRecoverySnapshot,
        tasks: TaskService,
        scheduler: Scheduler,
    ) -> Result<FtpRecoverySnapshot, CoreError> {
        let updated: StoredTask = tasks
            .get(&previous.task.id)
            .ok_or_else(invalid)?
            .clone()
            .into();
        self.repository
            .update_ftp_recovery_task(&previous.task, &previous.attempt, &updated)?;
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(FtpRecoverySnapshot {
            task: updated,
            attempt: previous.attempt.clone(),
        })
    }
    pub fn pause_ftp_recovery(
        &mut self,
        downloading: &FtpRecoverySnapshot,
    ) -> Result<FtpRecoverySnapshot, CoreError> {
        self.match_publication_task(&downloading.task)?;
        let id = &downloading.task.id;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        let bytes = downloading
            .attempt
            .completion
            .as_ref()
            .ok_or_else(invalid)?
            .trusted_bytes;
        tasks.update_progress(id, nexum_domain::Progress::new(bytes, Some(bytes)))?;
        scheduler.pause(&mut tasks, id)?;
        self.commit_recovery_state(downloading, tasks, scheduler)
    }

    pub fn resume_ftp_recovery(
        &mut self,
        paused: &FtpRecoverySnapshot,
        downloading: &FtpRecoverySnapshot,
    ) -> Result<bool, CoreError> {
        if paused.task.state != TaskState::Paused
            || downloading.task.state != TaskState::Downloading
            || paused.task.id != downloading.task.id
            || paused.attempt != downloading.attempt
        {
            return Err(invalid());
        }
        self.match_publication_task(&paused.task)?;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        let id = &paused.task.id;
        if !scheduler.resume(&mut tasks, id)? {
            return Ok(false);
        }
        tasks.update_progress(id, downloading.task.progress.clone())?;
        tasks.set_error(id, downloading.task.last_error.clone())?;
        self.commit_recovery_state(paused, tasks, scheduler)?;
        Ok(true)
    }

    pub fn fail_ftp_recovery(
        &mut self,
        expected: &FtpRecoverySnapshot,
        diagnostic: &str,
    ) -> Result<(), CoreError> {
        self.match_publication_task(&expected.task)?;
        let id = &expected.task.id;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        tasks.set_error(id, Some(diagnostic.into()))?;
        match expected.task.state {
            TaskState::Paused => tasks.fail_parked_recovery(id)?,
            TaskState::Downloading => {
                tasks.transition(id, TaskState::Failed)?;
                scheduler.forget_task(id, TaskState::Downloading);
            }
            _ => return Err(invalid()),
        }
        self.commit_recovery_state(expected, tasks, scheduler)?;
        Ok(())
    }
    pub fn remove_ftp_operation(
        &mut self,
        origin: &OriginRecord,
    ) -> Result<DownloadTask, CoreError> {
        let id = TaskId::from(origin.task_id.clone());
        let expected = self.publication_task(&id)?;
        let mut tasks = self.tasks.clone();
        let mut scheduler = self.scheduler.clone();
        let removed = tasks.remove(&id)?;
        scheduler.forget_task(&id, expected.state);
        if self
            .repository
            .remove_ftp_operation(&expected, origin)?
            .is_none()
        {
            return Err(StorageError::NotFound(id).into());
        }
        self.tasks = tasks;
        self.scheduler = scheduler;
        Ok(removed)
    }
}

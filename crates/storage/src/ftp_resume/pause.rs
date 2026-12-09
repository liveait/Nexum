//! A serialized, joined prefix writer may release its slot only after an exact
//! Downloading snapshot and its checkpoint have moved to Paused together.
use super::*;
use crate::{Progress, StoredTask, TaskState};

pub const FTP_REPAIRED_PAUSE_DIAGNOSTIC: &str =
    "FTP checkpoint save failed. Restored the last verified prefix. Resume to continue.";

fn held_prefix(attempt: &FtpAttempt) -> Result<&FtpCheckpoint, StorageError> {
    if !attempt.locator_expected
        || !matches!(
            attempt.locator.as_ref().map(|locator| locator.state),
            Some(FtpLocatorState::Held)
        )
        || attempt.completion.is_some()
        || attempt.publication.is_some()
    {
        return Err(conflict());
    }
    attempt.checkpoint.as_ref().ok_or_else(conflict)
}

fn matches_task(db: &Connection, task: &StoredTask) -> Result<bool, StorageError> {
    // Compare in SQLite so a changed source or diagnostic never needs to be loaded.
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND source=?2 AND destination=?3
             AND state=?4 AND downloaded_bytes=?5 AND total_bytes IS ?6
             AND speed_bytes_per_second=?7 AND eta_seconds IS ?8 AND last_error IS ?9)",
        params![
            task.id.as_str(),
            task.source.as_str(),
            task.destination.as_str(),
            SqliteRepository::state_to_str(task.state),
            task.progress.downloaded_bytes,
            task.progress.total_bytes,
            task.progress.speed_bytes_per_second,
            task.progress.eta_seconds,
            task.last_error
        ],
        |r| r.get(0),
    )
    .map_err(origin::database_error)
}

fn current_attempt(db: &Connection, origin: &OriginRecord) -> Result<FtpAttempt, StorageError> {
    let instance = verify_origin(db, origin)?;
    read_attempt(db, origin, &instance)?.ok_or_else(conflict)
}

fn match_prefix(
    db: &Connection,
    task: &StoredTask,
    attempt: &FtpAttempt,
) -> Result<(), StorageError> {
    if task.id.as_str() != attempt.origin.task_id
        || !matches_task(db, task)?
        || current_attempt(db, &attempt.origin)? != *attempt
    {
        return Err(conflict());
    }
    Ok(())
}

fn paused_task(
    task: &StoredTask,
    checkpoint: &FtpCheckpoint,
    diagnostic: Option<&str>,
) -> Result<StoredTask, StorageError> {
    if task.state != TaskState::Downloading {
        return Err(conflict());
    }
    let mut paused = task.clone();
    paused.state = TaskState::Paused;
    paused.progress = Progress::new(checkpoint.trusted_bytes, checkpoint.total_bytes);
    paused.last_error = diagnostic.map(str::to_owned);
    Ok(paused)
}

fn write_pause(db: &Connection, task: &StoredTask) -> Result<(), StorageError> {
    let changed = db.execute(
        "UPDATE tasks SET state='paused',downloaded_bytes=?2,total_bytes=?3,speed_bytes_per_second=0,eta_seconds=NULL,last_error=?4 WHERE id=?1",
        params![task.id.as_str(), task.progress.downloaded_bytes, task.progress.total_bytes, task.last_error]
    ).map_err(origin::database_error)?;
    if changed != 1 {
        return Err(conflict());
    }
    Ok(())
}

impl SqliteRepository {
    fn prefix_transition(
        &mut self,
        before: (&StoredTask, &FtpAttempt),
        after: (&StoredTask, &FtpAttempt),
        write: impl FnOnce(&Connection) -> Result<(), StorageError>,
    ) -> Result<(), StorageError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        match_prefix(&tx, before.0, before.1)?;
        write(&tx)?;
        match_prefix(&tx, after.0, after.1)?;
        tx.commit().map_err(origin::database_error)
    }

    /// Write live or verified-repair progress only for the current held writer.
    pub fn update_ftp_staging_progress(
        &mut self,
        task: &StoredTask,
        attempt: &FtpAttempt,
        progress: &Progress,
    ) -> Result<(), StorageError> {
        let checkpoint = held_prefix(attempt)?;
        if task.state != TaskState::Downloading
            || progress.downloaded_bytes < checkpoint.trusted_bytes
            || progress
                .total_bytes
                .is_some_and(|n| n < progress.downloaded_bytes)
            || (checkpoint.total_bytes.is_some() && checkpoint.total_bytes != progress.total_bytes)
        {
            return Err(conflict());
        }
        let mut updated = task.clone();
        updated.progress = progress.clone();
        self.prefix_transition((task, attempt), (&updated, attempt), |db| {
            let changed = db.execute(
                "UPDATE tasks SET downloaded_bytes=?2,total_bytes=?3,speed_bytes_per_second=?4,eta_seconds=?5 WHERE id=?1",
                params![task.id.as_str(),progress.downloaded_bytes,progress.total_bytes,progress.speed_bytes_per_second,progress.eta_seconds],
            ).map_err(origin::database_error)?;
            if changed != 1 {
                return Err(conflict());
            }
            Ok(())
        })
    }

    /// Some means the exact new Paused/proof pair is durable. None means a
    /// write failed and a fresh, consistent read proved the old pair survived.
    /// Only this latter answer lets the joined owner repair against the old proof.
    pub fn pause_ftp_checkpoint(
        &mut self,
        task: &StoredTask,
        attempt: &FtpAttempt,
        checkpoint: &FtpCheckpoint,
    ) -> Result<Option<FtpAttempt>, StorageError> {
        let prior = held_prefix(attempt)?;
        if task.id.as_str() != attempt.origin.task_id {
            return Err(conflict());
        }
        if prior.total_bytes.is_some() && prior.total_bytes != checkpoint.total_bytes {
            return Err(invalid());
        }
        let saved = attempt.with_checkpoint(checkpoint)?;
        let paused = paused_task(task, checkpoint, None)?;
        if let Err(error) = self.prefix_transition((task, attempt), (&paused, &saved), |db| {
            write_checkpoint(db, &saved)?;
            write_pause(db, &paused)
        }) {
            let tx = self
                .connection
                .unchecked_transaction()
                .map_err(origin::database_error)?;
            let observed = current_attempt(&tx, &attempt.origin)?;
            let old = observed == *attempt && matches_task(&tx, task)?;
            let committed = observed == saved && matches_task(&tx, &paused)?;
            tx.commit().map_err(origin::database_error)?;
            if old {
                return Ok(None);
            }
            if !committed {
                return Err(error);
            }
        }
        Ok(Some(saved))
    }

    /// Caller verified and synced the previous proof's tail repair. Its proof,
    /// both generations and revision stay authoritative.
    pub fn pause_ftp_at_repaired_checkpoint(
        &mut self,
        task: &StoredTask,
        attempt: &FtpAttempt,
    ) -> Result<(), StorageError> {
        let paused = paused_task(
            task,
            held_prefix(attempt)?,
            Some(FTP_REPAIRED_PAUSE_DIAGNOSTIC),
        )?;
        self.prefix_transition((task, attempt), (&paused, attempt), |db| {
            write_pause(db, &paused)
        })
    }

    /// The scheduler already admitted this resume. Preserve the paused proof
    /// and install a fresh owner generation and Downloading atomically.
    pub fn resume_ftp_checkpoint(
        &mut self,
        task: &StoredTask,
        attempt: &FtpAttempt,
    ) -> Result<FtpAttempt, StorageError> {
        let proof = held_prefix(attempt)?;
        if task.state != TaskState::Paused
            || task.progress != Progress::new(proof.trusted_bytes, proof.total_bytes)
        {
            return Err(conflict());
        }
        let mut resumed = task.clone();
        resumed.state = TaskState::Downloading;
        resumed.last_error = None;
        let mut claimed = attempt.clone();
        claimed.generation = origin::random_id()?;
        let locator = claimed.locator.as_mut().ok_or_else(invalid)?;
        locator.owner_generation = claimed.generation.clone();
        let blob = locator.encode()?;
        self.prefix_transition((task, attempt), (&resumed, &claimed), |db| {
            let changed = db
                .execute(
                    "UPDATE ftp_attempts SET generation=?2, staging_locator=?3 WHERE task_id=?1",
                    params![task.id.as_str(), claimed.generation, blob],
                )
                .map_err(origin::database_error)?;
            if changed != 1 {
                return Err(conflict());
            }
            let changed = db
                .execute(
                    "UPDATE tasks SET state='downloading',last_error=NULL WHERE id=?1",
                    [task.id.as_str()],
                )
                .map_err(origin::database_error)?;
            if changed != 1 {
                return Err(conflict());
            }
            Ok(())
        })?;
        Ok(claimed)
    }
}

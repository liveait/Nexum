//! Short-lived transactions for publication recovery.
use super::*;
use rusqlite::OpenFlags;
use std::{path::Path, time::Duration};

pub struct FtpPublicationWorkerRepository {
    connection: Connection,
    instance_id: String,
}

pub(super) fn checked_instance(db: &Connection) -> Result<String, StorageError> {
    let valid = db
        .query_row(
            "SELECT count(*)=1 AND min(version)=7 FROM schema_version",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(database_error)?;
    if !valid {
        return Err(StorageError::Other("FTP recovery requires schema 7".into()));
    }
    db.query_row(
        "SELECT identity FROM origin_instance WHERE singleton=1",
        [],
        |r| r.get(0),
    )
    .map_err(database_error)
}

impl FtpPublicationWorkerRepository {
    pub fn open_existing(path: &Path, instance_id: &str) -> Result<Self, StorageError> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(database_error)?;
        connection
            .busy_timeout(Duration::from_millis(250))
            .map_err(database_error)?;
        if checked_instance(&connection)? != instance_id {
            return Err(conflict());
        }
        Ok(Self {
            connection,
            instance_id: instance_id.to_owned(),
        })
    }

    pub fn guard_ftp_publication(
        &self,
        task: &StoredTask,
        attempt: &FtpAttempt,
    ) -> Result<FtpAttemptGuard<'_>, StorageError> {
        let tx = immediate(&self.connection)?;
        if attempt.instance_id != self.instance_id || checked_instance(&tx)? != self.instance_id {
            return Err(conflict());
        }
        prepared_guard(tx, task, attempt)
    }
}

pub(crate) fn match_origin(db: &Connection, origin: &OriginRecord) -> Result<(), StorageError> {
    let operation: Option<String> = db
        .query_row(
            "SELECT operation_id FROM task_origins WHERE task_id=?1 AND status='active'",
            [&origin.task_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(database_error)?;
    if operation.as_deref() != Some(&origin.operation_id)
        || crate::origin::read_record(db, &origin.task_id, "active")?.as_ref() != Some(origin)
    {
        return Err(conflict());
    }
    Ok(())
}

impl SqliteRepository {
    pub fn remove_ftp_operation(
        &mut self,
        task: &StoredTask,
        origin: &OriginRecord,
    ) -> Result<Option<StoredTask>, StorageError> {
        self.remove_with_origin(&task.id, Some((task, origin)))
    }

    pub fn fail_unclaimed_ftp_publication(
        &mut self,
        task: &StoredTask,
        origin: &OriginRecord,
        diagnostic: &str,
    ) -> Result<StoredTask, StorageError> {
        if task.state == TaskState::Completed || task.id.as_str() != origin.task_id {
            return Err(conflict());
        }
        let tx = immediate(&self.connection)?;
        match_task(&tx, task)?;
        match_origin(&tx, origin)?;
        let mut failed = task.clone();
        failed.state = TaskState::Failed;
        failed.last_error = Some(diagnostic.to_owned());
        changed_one(tx.execute(
            "UPDATE tasks SET state='failed', last_error=?2 WHERE id=?1",
            params![task.id.as_str(), diagnostic],
        ))?;
        match_task(&tx, &failed)?;
        match_origin(&tx, origin)?;
        tx.commit().map_err(database_error)?;
        Ok(failed)
    }

    pub fn update_ftp_recovery_task(
        &mut self,
        expected: &StoredTask,
        attempt: &FtpAttempt,
        updated: &StoredTask,
    ) -> Result<(), StorageError> {
        if !matches!(
            (expected.state, updated.state),
            (
                TaskState::Downloading,
                TaskState::Paused | TaskState::Failed
            ) | (
                TaskState::Paused,
                TaskState::Downloading | TaskState::Failed
            )
        ) || (attempt.publication.is_none()
            && !(attempt.completion.is_some()
                && attempt.locator.as_ref().is_some_and(|locator| {
                    locator.state == crate::ftp_resume::FtpLocatorState::Held
                })))
            || expected.id != updated.id
            || expected.source != updated.source
            || expected.destination != updated.destination
            || expected.progress.downloaded_bytes != updated.progress.downloaded_bytes
            || expected.progress.total_bytes != updated.progress.total_bytes
        {
            return Err(conflict());
        }
        let tx = immediate(&self.connection)?;
        match_snapshot(&tx, expected, attempt, expected.state)?;
        changed_one(tx.execute(
            "UPDATE tasks SET state=?2,speed_bytes_per_second=?3,eta_seconds=?4,last_error=?5 WHERE id=?1",
            params![
                expected.id.as_str(),
                Self::state_to_str(updated.state),
                updated.progress.speed_bytes_per_second,
                updated.progress.eta_seconds,
                updated.last_error
            ],
        ))?;
        match_snapshot(&tx, updated, attempt, updated.state)?;
        tx.commit().map_err(database_error)
    }
}

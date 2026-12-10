//! Atomic FTP attempt claims and opaque, bounded Engine checkpoints.

mod pause;
pub use pause::FTP_REPAIRED_PAUSE_DIAGNOSTIC;

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::{
    SqliteRepository, StorageError,
    ftp_publication::{self, FtpPublicationIntent, FtpPublicationPhase},
    origin::{self, OriginRecord},
};

const MAX_PROOF: usize = 64 * 1024;
const MAX_LOCATOR_TOKEN: usize = 64 * 1024;
const MAX_LOCATOR_BYTES: usize = 320 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FtpLocatorState {
    Reserved,
    Held,
}

#[derive(Clone, Eq, PartialEq, Serialize)]
/// Persisted locator metadata. Decode persisted bytes through Storage's bounded reader.
///
/// ```compile_fail
/// use serde::de::DeserializeOwned;
/// use nexum_storage::ftp_resume::FtpStagingLocator;
///
/// fn requires_deserialize<T: DeserializeOwned>() {}
/// requires_deserialize::<FtpStagingLocator>();
/// ```
pub struct FtpStagingLocator {
    pub version: u8,
    pub token: Vec<u8>,
    pub state: FtpLocatorState,
    pub owner_generation: String,
    pub proof_generation: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FtpStagingLocatorWire {
    version: u8,
    token: Vec<u8>,
    state: FtpLocatorState,
    owner_generation: String,
    proof_generation: Option<String>,
}

impl From<FtpStagingLocatorWire> for FtpStagingLocator {
    fn from(wire: FtpStagingLocatorWire) -> Self {
        Self {
            version: wire.version,
            token: wire.token,
            state: wire.state,
            owner_generation: wire.owner_generation,
            proof_generation: wire.proof_generation,
        }
    }
}

impl fmt::Debug for FtpStagingLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FtpStagingLocator")
            .field("version", &self.version)
            .field("state", &self.state)
            .field("owner_generation", &self.owner_generation)
            .field("proof_generation", &self.proof_generation)
            .finish_non_exhaustive()
    }
}

impl FtpStagingLocator {
    fn validate(&self) -> Result<(), StorageError> {
        let generation_valid = |value: &str| !value.is_empty() && value.len() <= 256;
        if self.version != 1
            || self.token.is_empty()
            || self.token.len() > MAX_LOCATOR_TOKEN
            || !generation_valid(&self.owner_generation)
            || self
                .proof_generation
                .as_deref()
                .is_some_and(|g| !generation_valid(g))
            || matches!(
                (self.state, self.proof_generation.as_deref()),
                (FtpLocatorState::Reserved, Some(_)) | (FtpLocatorState::Held, None)
            )
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, StorageError> {
        self.validate()?;
        let encoded = serde_json::to_vec(self).map_err(|_| invalid())?;
        if encoded.is_empty() || encoded.len() > MAX_LOCATOR_BYTES {
            return Err(invalid());
        }
        Ok(encoded)
    }

    fn decode(encoded: &[u8]) -> Result<Self, StorageError> {
        if encoded.is_empty() || encoded.len() > MAX_LOCATOR_BYTES {
            return Err(invalid());
        }
        let wire: FtpStagingLocatorWire = serde_json::from_slice(encoded).map_err(|_| invalid())?;
        let locator = Self::from(wire);
        locator.validate()?;
        Ok(locator)
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct FtpCheckpoint {
    pub proof: Vec<u8>,
    pub trusted_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct FtpCompletion {
    pub proof: Vec<u8>,
    pub producing_generation: String,
    pub trusted_bytes: u64,
}

/// A snapshot for compare-and-swap. Reclaim only after the prior writer exits.
#[derive(Clone, Eq, PartialEq)]
pub struct FtpAttempt {
    pub instance_id: String,
    pub origin: OriginRecord,
    pub generation: String,
    pub revision: u64,
    pub checkpoint: Option<FtpCheckpoint>,
    pub completion: Option<FtpCompletion>,
    pub publication: Option<FtpPublicationIntent>,
    /// False when the attempt has no required locator, including migrated v6 rows.
    pub locator_expected: bool,
    pub locator: Option<FtpStagingLocator>,
}

impl fmt::Debug for FtpCheckpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FtpCheckpoint")
            .field("trusted_bytes", &self.trusted_bytes)
            .field("total_bytes", &self.total_bytes)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FtpCompletion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FtpCompletion")
            .field("trusted_bytes", &self.trusted_bytes)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FtpAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FtpAttempt")
            .field("revision", &self.revision)
            .field("checkpoint", &self.checkpoint)
            .field("completion", &self.completion)
            .field("publication", &self.publication)
            .field("locator_expected", &self.locator_expected)
            .field("locator", &self.locator)
            .finish_non_exhaustive()
    }
}

/// Holds the SQLite writer reservation until a caller publishes its decision.
/// Drop promptly; callers must not perform network or long-running work.
pub struct FtpAttemptGuard<'a> {
    pub(super) _transaction: rusqlite::Transaction<'a>,
}

impl FtpAttemptGuard<'_> {
    /// Ends this read-only reservation and reports SQLite release errors.
    pub fn release(self) -> Result<(), StorageError> {
        self._transaction.rollback().map_err(origin::database_error)
    }
}

pub(super) fn conflict() -> StorageError {
    StorageError::Other("FTP attempt conflict".into())
}
pub(super) fn invalid() -> StorageError {
    StorageError::Other("invalid FTP checkpoint".into())
}

fn validate_checkpoint(checkpoint: &FtpCheckpoint) -> Result<(), StorageError> {
    if checkpoint.proof.is_empty()
        || checkpoint.proof.len() > MAX_PROOF
        || checkpoint.trusted_bytes > i64::MAX as u64
        || checkpoint
            .total_bytes
            .is_some_and(|total| total < checkpoint.trusted_bytes || total > i64::MAX as u64)
    {
        return Err(invalid());
    }
    Ok(())
}

fn verify_origin(connection: &Connection, record: &OriginRecord) -> Result<String, StorageError> {
    verify_origin_for_phase(connection, record, FtpPublicationPhase::Prepared)
}

pub(super) fn verify_origin_for_phase(
    connection: &Connection,
    record: &OriginRecord,
    phase: FtpPublicationPhase,
) -> Result<String, StorageError> {
    if record.version != 1
        || record.security != "plain"
        || record.authenticated != record.credential.is_some()
        || origin::read_record(connection, &record.task_id, "active")?.as_ref() != Some(record)
    {
        return Err(conflict());
    }
    let instance: String = connection
        .query_row(
            "SELECT identity FROM origin_instance WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(origin::database_error)?;
    if record.credential.as_ref().is_some_and(|credential| {
        credential.instance_id != instance
            || credential.origin != record.origin
            || credential.revision == 0
    }) {
        return Err(conflict());
    }
    let matches: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks t JOIN task_origins o ON o.task_id=t.id
         WHERE t.id=?1 AND t.source=?2 AND t.destination=?3 AND o.operation_id=?4 AND o.status='active'
         AND (t.state='completed')=?5)",
            params![
                record.task_id,
                record.canonical_url,
                record.destination,
                record.operation_id,
                phase == FtpPublicationPhase::Completed,
            ],
            |row| row.get(0),
        )
        .map_err(origin::database_error)?;
    if !matches {
        return Err(conflict());
    }
    Ok(instance)
}

fn read_attempt(
    connection: &Connection,
    record: &OriginRecord,
    instance: &str,
) -> Result<Option<FtpAttempt>, StorageError> {
    read_attempt_for_phase(connection, record, instance, FtpPublicationPhase::Prepared)
}

pub(super) fn read_attempt_for_phase(
    connection: &Connection,
    record: &OriginRecord,
    instance: &str,
    phase: FtpPublicationPhase,
) -> Result<Option<FtpAttempt>, StorageError> {
    let encoded = serde_json::to_string(record).map_err(|_| invalid())?;
    let publication = ftp_publication::read_intent(connection, record, instance, phase)?;
    // Completion and locator blobs are projected to bounded values before
    // Rust materializes them. X'' keeps malformed presence distinguishable.
    let row = connection.query_row(
        "SELECT CASE WHEN typeof(version)='integer' THEN version END,
                CASE WHEN typeof(instance_id)='text' AND octet_length(instance_id)=octet_length(?3)
                     THEN instance_id=?3 ELSE 0 END,
                CASE WHEN typeof(origin_record)='text' AND octet_length(origin_record)=octet_length(?4)
                     THEN origin_record=?4 ELSE 0 END,
                CASE WHEN typeof(generation)='text' AND octet_length(generation) BETWEEN 1 AND 256
                     THEN generation ELSE '' END,
                CASE WHEN typeof(revision)='integer' THEN revision END,
                CASE WHEN proof IS NULL THEN NULL
                     WHEN typeof(proof)='blob' AND length(proof) BETWEEN 1 AND ?2
                     THEN proof ELSE X'' END,
                CASE WHEN typeof(trusted_bytes) IN ('integer','null') THEN trusted_bytes ELSE X'' END,
                CASE WHEN typeof(total_bytes) IN ('integer','null') THEN total_bytes ELSE X'' END,
                CASE WHEN typeof(completion_version) IN ('integer','null') THEN completion_version ELSE X'' END,
                CASE WHEN completion_proof IS NULL THEN NULL
                     WHEN typeof(completion_proof)='blob' AND length(completion_proof) BETWEEN 1 AND ?2
                     THEN completion_proof ELSE X'' END,
                CASE WHEN completion_generation IS NULL THEN NULL
                     WHEN typeof(completion_generation)='text' AND octet_length(completion_generation) BETWEEN 1 AND 256
                     THEN completion_generation ELSE X'' END,
                CASE WHEN typeof(completion_bytes) IN ('integer','null') THEN completion_bytes ELSE X'' END,
                CASE WHEN typeof(completion_seen)='integer' THEN completion_seen END,
                CASE WHEN typeof(publication_seen)='integer' THEN publication_seen END,
                CASE WHEN publication_authorization IS NULL THEN NULL
                     WHEN typeof(publication_authorization)='text' AND octet_length(publication_authorization)=32
                     THEN publication_authorization ELSE X'' END,
                CASE WHEN typeof(staging_locator_seen)='integer' THEN staging_locator_seen END,
                CASE WHEN staging_locator IS NULL THEN NULL
                     WHEN typeof(staging_locator)='blob' AND length(staging_locator) BETWEEN 1 AND ?5
                     THEN staging_locator ELSE X'' END
         FROM ftp_attempts WHERE task_id=?1",
        params![record.task_id, MAX_PROOF, instance, encoded, MAX_LOCATOR_BYTES],
        |r| Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, bool>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, u64>(4)?,
            r.get::<_, Option<Vec<u8>>>(5)?,
            r.get::<_, Option<u64>>(6)?,
            r.get::<_, Option<u64>>(7)?,
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<Vec<u8>>>(9)?,
            r.get::<_, Option<String>>(10)?,
            r.get::<_, Option<u64>>(11)?,
            r.get::<_, i64>(12)?,
            r.get::<_, i64>(13)?,
            r.get::<_, Option<String>>(14)?,
            r.get::<_, i64>(15)?,
            r.get::<_, Option<Vec<u8>>>(16)?,
        ))
    ).optional().map_err(super::ftp_publication::attempt_read_error)?;
    if row.is_none() && publication.is_some() {
        return Err(conflict());
    }
    row.map(
        |(
            version,
            matching_instance,
            matching_origin,
            generation,
            revision,
            proof,
            trusted,
            total,
            completion_version,
            completion_proof,
            completion_generation,
            completion_bytes,
            completion_seen,
            publication_seen,
            publication_authorization,
            locator_marker,
            locator_blob,
        )| {
            if version != 1 || !matching_instance || !matching_origin {
                return Err(conflict());
            }
            let checkpoint = match (proof, trusted) {
                (Some(proof), Some(trusted_bytes)) => {
                    let value = FtpCheckpoint {
                        proof,
                        trusted_bytes,
                        total_bytes: total,
                    };
                    validate_checkpoint(&value)?;
                    Some(value)
                }
                (None, None) if total.is_none() => None,
                _ => return Err(invalid()),
            };
            if generation.is_empty() || generation.len() > 256 {
                return Err(invalid());
            }
            let completion = match (
                completion_seen,
                completion_version,
                completion_proof,
                completion_generation,
                completion_bytes,
            ) {
                (0, None, None, None, None) => None,
                (1, Some(1), Some(proof), Some(producing_generation), Some(trusted_bytes))
                    if !proof.is_empty()
                        && proof.len() <= MAX_PROOF
                        && !producing_generation.is_empty()
                        && producing_generation.len() <= 256
                        && trusted_bytes <= i64::MAX as u64 =>
                {
                    Some(FtpCompletion {
                        proof,
                        producing_generation,
                        trusted_bytes,
                    })
                }
                _ => return Err(invalid()),
            };
            if let Some(ref completion) = completion {
                let progress: (u64, Option<u64>) = connection
                    .query_row(
                        "SELECT downloaded_bytes,total_bytes FROM tasks WHERE id=?1",
                        [&record.task_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(origin::database_error)?;
                if progress != (completion.trusted_bytes, Some(completion.trusted_bytes))
                    || checkpoint.as_ref().is_some_and(|p| {
                        p.trusted_bytes > completion.trusted_bytes
                            || p.total_bytes
                                .is_some_and(|total| total != completion.trusted_bytes)
                    })
                {
                    return Err(invalid());
                }
            }
            match (&publication, publication_seen, publication_authorization) {
                (None, 0, None) => {}
                (Some(intent), 1, Some(marker))
                    if marker == intent.authorization
                        && intent.revision == revision
                        && completion.is_some() => {}
                _ => return Err(conflict()),
            }
            let (locator_expected, locator) = match (locator_marker, locator_blob) {
                (0, None) => (false, None),
                (1, Some(blob)) => (true, Some(FtpStagingLocator::decode(&blob)?)),
                _ => return Err(invalid()),
            };
            if locator.as_ref().is_some_and(|locator| {
                locator.owner_generation != generation
                    || (locator.state == FtpLocatorState::Reserved
                        && (checkpoint.is_some() || completion.is_some() || publication.is_some()))
                    || (locator.state == FtpLocatorState::Held && checkpoint.is_none())
            }) {
                return Err(invalid());
            }
            Ok(FtpAttempt {
                instance_id: instance.to_owned(),
                origin: record.clone(),
                generation,
                revision,
                checkpoint,
                completion,
                publication,
                locator_expected,
                locator,
            })
        },
    )
    .transpose()
}

impl FtpAttempt {
    fn with_checkpoint(&self, checkpoint: &FtpCheckpoint) -> Result<Self, StorageError> {
        validate_checkpoint(checkpoint)?;
        if self.completion.is_some()
            || self
                .checkpoint
                .as_ref()
                .is_some_and(|prior| prior.trusted_bytes > checkpoint.trusted_bytes)
            || self.locator_expected != self.locator.is_some()
        {
            return Err(conflict());
        }
        let mut saved = self.clone();
        saved.revision = self
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= i64::MAX as u64)
            .ok_or_else(invalid)?;
        saved.checkpoint = Some(checkpoint.clone());
        if let Some(locator) = &mut saved.locator {
            locator.state = FtpLocatorState::Held;
            locator.proof_generation = Some(self.generation.clone());
        }
        Ok(saved)
    }
}

fn write_checkpoint(db: &Connection, saved: &FtpAttempt) -> Result<(), StorageError> {
    let checkpoint = saved.checkpoint.as_ref().ok_or_else(invalid)?;
    let locator = saved
        .locator
        .as_ref()
        .map(FtpStagingLocator::encode)
        .transpose()?;
    let changed = db.execute(
        "UPDATE ftp_attempts SET revision=?2,proof=?3,trusted_bytes=?4,total_bytes=?5,
             staging_locator_seen=?8,staging_locator=?9 WHERE task_id=?1 AND generation=?6 AND revision=?7",
        params![saved.origin.task_id, saved.revision, checkpoint.proof, checkpoint.trusted_bytes,
            checkpoint.total_bytes, saved.generation, saved.revision - 1, locator.is_some(), locator]
    ).map_err(origin::database_error)?;
    if changed != 1 {
        return Err(conflict());
    }
    Ok(())
}

impl SqliteRepository {
    /// Fence claims/removal while a previously read attempt is used to publish
    /// a synchronous in-memory decision. This does not authorize future I/O.
    pub fn guard_ftp_attempt(
        &self,
        expected: &FtpAttempt,
    ) -> Result<FtpAttemptGuard<'_>, StorageError> {
        let transaction =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
                .map_err(origin::database_error)?;
        let instance = verify_origin(&transaction, &expected.origin)?;
        if read_attempt(&transaction, &expected.origin, &instance)?.as_ref() != Some(expected) {
            return Err(conflict());
        }
        Ok(FtpAttemptGuard {
            _transaction: transaction,
        })
    }
    pub(crate) fn migrate_ftp_completion(&mut self) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        let version: i64 = transaction
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })
            .map_err(origin::database_error)?;
        if (5..=6).contains(&version) {
            return transaction.commit().map_err(origin::database_error);
        }
        if version != 4 {
            return Err(invalid());
        }
        transaction
            .execute_batch(
                "ALTER TABLE ftp_attempts ADD COLUMN completion_seen INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE ftp_attempts ADD COLUMN completion_version INTEGER;
            ALTER TABLE ftp_attempts ADD COLUMN completion_proof BLOB;
            ALTER TABLE ftp_attempts ADD COLUMN completion_generation TEXT;
            ALTER TABLE ftp_attempts ADD COLUMN completion_bytes INTEGER;
            UPDATE schema_version SET version=5;",
            )
            .map_err(origin::database_error)?;
        transaction.commit().map_err(origin::database_error)
    }

    pub(crate) fn migrate_ftp_staging_locator(&mut self) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        let version: i64 = transaction
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .map_err(origin::database_error)?;
        if version == 7 {
            return transaction.commit().map_err(origin::database_error);
        }
        if version != 6 {
            return Err(invalid());
        }
        transaction
            .execute_batch(
                "ALTER TABLE ftp_attempts ADD COLUMN staging_locator_seen INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE ftp_attempts ADD COLUMN staging_locator BLOB;
                 UPDATE schema_version SET version=7;",
            )
            .map_err(origin::database_error)?;
        let stamped: bool = transaction
            .query_row(
                "SELECT COUNT(*)=1 AND MIN(version)=7 FROM schema_version",
                [],
                |row| row.get(0),
            )
            .map_err(origin::database_error)?;
        if !stamped {
            return Err(invalid());
        }
        transaction.commit().map_err(origin::database_error)
    }

    pub(crate) fn migrate_ftp_resume(&mut self) -> Result<(), StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        let version: i64 = transaction
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })
            .map_err(origin::database_error)?;
        if version >= 4 {
            return transaction.commit().map_err(origin::database_error);
        }
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS ftp_attempts(
                task_id TEXT PRIMARY KEY,
                version INTEGER NOT NULL CHECK(version=1),
                instance_id TEXT NOT NULL,
                origin_record TEXT NOT NULL,
                generation TEXT NOT NULL,
                revision INTEGER NOT NULL CHECK(revision>=0),
                proof BLOB,
                trusted_bytes INTEGER,
                total_bytes INTEGER,
                CHECK(proof IS NULL OR (length(proof)>0 AND length(proof)<=65536)),
                CHECK((proof IS NULL AND trusted_bytes IS NULL AND total_bytes IS NULL) OR
                      (proof IS NOT NULL AND trusted_bytes>=0 AND (total_bytes IS NULL OR total_bytes>=trusted_bytes)))
            );
            UPDATE schema_version SET version=4;"
        ).map_err(origin::database_error)?;
        transaction.commit().map_err(origin::database_error)
    }

    pub fn ftp_attempt(&self, record: &OriginRecord) -> Result<Option<FtpAttempt>, StorageError> {
        // A read transaction binds the origin and attempt to one snapshot.
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(origin::database_error)?;
        let instance = verify_origin(&transaction, record)?;
        let attempt = read_attempt(&transaction, record, &instance)?;
        transaction.commit().map_err(origin::database_error)?;
        Ok(attempt)
    }

    /// Reserves database commit ownership, preserving the old proof unchanged.
    /// This does not acquire a file writer or a scheduler slot.
    pub fn claim_ftp_attempt(
        &mut self,
        record: &OriginRecord,
        expected: Option<&FtpAttempt>,
    ) -> Result<FtpAttempt, StorageError> {
        self.claim_ftp_attempt_inner(record, expected, None, None)
    }

    /// Atomically claims a new attempt with an Engine-created reservation token.
    pub fn claim_ftp_attempt_with_locator(
        &mut self,
        record: &OriginRecord,
        expected: Option<&FtpAttempt>,
        reservation_token: Option<Vec<u8>>,
    ) -> Result<FtpAttempt, StorageError> {
        match (expected, reservation_token.as_deref()) {
            (None, Some(token)) if !token.is_empty() && token.len() <= MAX_LOCATOR_TOKEN => {}
            (Some(attempt), None) if attempt.locator_expected && attempt.locator.is_some() => {}
            _ => return Err(invalid()),
        }
        self.claim_ftp_attempt_inner(record, expected, reservation_token, None)
    }

    /// Commit the selected queued task and its writer generation together.
    pub fn claim_queued_ftp_staging(
        &mut self,
        queued: &crate::StoredTask,
        origin: &OriginRecord,
        expected: Option<&FtpAttempt>,
        token: &[u8],
    ) -> Result<FtpAttempt, StorageError> {
        if queued.id.as_str() != origin.task_id
            || queued.state != nexum_task::TaskState::Queued
            || token.is_empty()
            || token.len() > MAX_LOCATOR_TOKEN
        {
            return Err(conflict());
        }
        if let Some(attempt) = expected
            && (!attempt.locator_expected
                || attempt
                    .locator
                    .as_ref()
                    .is_none_or(|locator| locator.token != token)
                || attempt.completion.is_some()
                || attempt.publication.is_some())
        {
            return Err(conflict());
        }
        self.claim_ftp_attempt_inner(
            origin,
            expected,
            expected.is_none().then(|| token.to_vec()),
            Some(queued),
        )
    }

    pub fn fail_ftp_staging(
        &mut self,
        downloading: &crate::StoredTask,
        attempt: &FtpAttempt,
        diagnostic: &str,
    ) -> Result<(), StorageError> {
        if downloading.state != nexum_task::TaskState::Downloading
            || downloading.id.as_str() != attempt.origin.task_id
            || diagnostic.is_empty()
            || diagnostic.len() > 4096
            || !attempt.locator_expected
            || attempt.publication.is_some()
        {
            return Err(conflict());
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        ftp_publication::match_task(&tx, downloading)?;
        let check_attempt = |db: &Connection| -> Result<(), StorageError> {
            let instance = verify_origin(db, &attempt.origin)?;
            if read_attempt(db, &attempt.origin, &instance)?.as_ref() != Some(attempt) {
                return Err(conflict());
            }
            Ok(())
        };
        check_attempt(&tx)?;
        let mut failed = downloading.clone();
        failed.state = nexum_task::TaskState::Failed;
        failed.last_error = Some(diagnostic.to_owned());
        if tx
            .execute(
                "UPDATE tasks SET state='failed',last_error=?2 WHERE id=?1",
                params![downloading.id.as_str(), diagnostic],
            )
            .map_err(origin::database_error)?
            != 1
        {
            return Err(conflict());
        }
        ftp_publication::match_task(&tx, &failed)?;
        check_attempt(&tx)?;
        tx.commit().map_err(origin::database_error)
    }

    fn claim_ftp_attempt_inner(
        &mut self,
        record: &OriginRecord,
        expected: Option<&FtpAttempt>,
        reservation_token: Option<Vec<u8>>,
        queued: Option<&crate::StoredTask>,
    ) -> Result<FtpAttempt, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        if let Some(task) = queued {
            ftp_publication::match_task(&transaction, task)?;
        }
        let instance = verify_origin(&transaction, record)?;
        let current = read_attempt(&transaction, record, &instance)?;
        if current.as_ref() != expected {
            return Err(conflict());
        }
        if current.is_some() && reservation_token.is_some() {
            return Err(conflict());
        }
        let generation = origin::random_id()?;
        let locator = match (
            current.as_ref().and_then(|attempt| attempt.locator.clone()),
            reservation_token,
        ) {
            (Some(mut previous), None) => {
                previous.owner_generation = generation.clone();
                Some(previous)
            }
            (None, Some(token)) => Some(FtpStagingLocator {
                version: 1,
                token,
                state: FtpLocatorState::Reserved,
                owner_generation: generation.clone(),
                proof_generation: None,
            }),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(conflict()),
        };
        let locator_blob = locator
            .as_ref()
            .map(FtpStagingLocator::encode)
            .transpose()?;
        let encoded = serde_json::to_string(record).map_err(|_| invalid())?;
        let changed = transaction.execute(
            "INSERT INTO ftp_attempts(task_id,version,instance_id,origin_record,generation,revision,staging_locator_seen,staging_locator)
             VALUES(?1,1,?2,?3,?4,0,?5,?6)
             ON CONFLICT(task_id) DO UPDATE SET generation=excluded.generation,
                 staging_locator_seen=excluded.staging_locator_seen,staging_locator=excluded.staging_locator",
            params![record.task_id,instance,encoded,generation,locator.is_some(),locator_blob]
        ).map_err(origin::database_error)?;
        if changed != 1 {
            return Err(conflict());
        }
        let claimed = match current {
            Some(previous) => FtpAttempt {
                generation,
                locator_expected: locator.is_some(),
                locator,
                ..previous
            },
            None => FtpAttempt {
                instance_id: instance.clone(),
                origin: record.clone(),
                generation,
                revision: 0,
                checkpoint: None,
                completion: None,
                publication: None,
                locator_expected: locator.is_some(),
                locator,
            },
        };
        if let Some(queued) = queued {
            let mut downloading = queued.clone();
            downloading.state = nexum_task::TaskState::Downloading;
            downloading.last_error = None;
            // A live progress sample can survive a crash ahead of the synced prefix.
            downloading.progress = claimed
                .checkpoint
                .as_ref()
                .map(|checkpoint| {
                    nexum_domain::Progress::new(checkpoint.trusted_bytes, checkpoint.total_bytes)
                })
                .unwrap_or_default();
            if transaction
                .execute(
                    "UPDATE tasks SET state='downloading',last_error=NULL,downloaded_bytes=?2,total_bytes=?3,speed_bytes_per_second=0,eta_seconds=NULL WHERE id=?1",
                    params![queued.id.as_str(), downloading.progress.downloaded_bytes, downloading.progress.total_bytes],
                )
                .map_err(origin::database_error)?
                != 1
            {
                return Err(conflict());
            }
            ftp_publication::match_task(&transaction, &downloading)?;
        }
        let after = verify_origin(&transaction, record)?;
        if read_attempt(&transaction, record, &after)?.as_ref() != Some(&claimed) {
            return Err(conflict());
        }
        transaction.commit().map_err(origin::database_error)?;
        Ok(claimed)
    }

    /// Commits proof and normalized task progress in the same transaction.
    /// The Engine-aware consumer validates the opaque proof's metadata first.
    pub fn save_ftp_checkpoint(
        &mut self,
        attempt: &FtpAttempt,
        checkpoint: &FtpCheckpoint,
    ) -> Result<FtpAttempt, StorageError> {
        let saved = attempt.with_checkpoint(checkpoint)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        let instance = verify_origin(&transaction, &attempt.origin)?;
        let current = read_attempt(&transaction, &attempt.origin, &instance)?;
        if current.as_ref() != Some(attempt) {
            return Err(conflict());
        }
        write_checkpoint(&transaction, &saved)?;
        let changed=transaction.execute(
            "UPDATE tasks SET downloaded_bytes=?2,total_bytes=?3,speed_bytes_per_second=0,eta_seconds=NULL WHERE id=?1",
            params![attempt.origin.task_id,checkpoint.trusted_bytes,checkpoint.total_bytes]
        ).map_err(origin::database_error)?;
        if changed != 1 {
            return Err(conflict());
        }
        if read_attempt(&transaction, &attempt.origin, &instance)?.as_ref() != Some(&saved) {
            return Err(conflict());
        }
        transaction.commit().map_err(origin::database_error)?;
        Ok(saved)
    }

    /// Atomically records opaque completion evidence and complete-file progress.
    pub fn save_ftp_completion(
        &mut self,
        attempt: &FtpAttempt,
        completion: &FtpCompletion,
    ) -> Result<FtpAttempt, StorageError> {
        if completion.proof.is_empty()
            || completion.proof.len() > MAX_PROOF
            || completion.producing_generation != attempt.generation
            || completion.trusted_bytes > i64::MAX as u64
            || attempt.checkpoint.as_ref().is_some_and(|p| {
                p.trusted_bytes > completion.trusted_bytes
                    || p.total_bytes
                        .is_some_and(|total| total != completion.trusted_bytes)
            })
        {
            return Err(invalid());
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(origin::database_error)?;
        let instance = verify_origin(&transaction, &attempt.origin)?;
        let current = read_attempt(&transaction, &attempt.origin, &instance)?;
        if current.as_ref() != Some(attempt) || attempt.completion.is_some() {
            return Err(conflict());
        }
        let next = attempt
            .revision
            .checked_add(1)
            .filter(|r| *r <= i64::MAX as u64)
            .ok_or_else(invalid)?;
        let changed=transaction.execute("UPDATE ftp_attempts SET revision=?2,completion_seen=1,completion_version=1,completion_proof=?3,completion_generation=?4,completion_bytes=?5 WHERE task_id=?1 AND generation=?6 AND revision=?7",params![attempt.origin.task_id,next,completion.proof,completion.producing_generation,completion.trusted_bytes,attempt.generation,attempt.revision]).map_err(origin::database_error)?;
        if changed != 1 {
            return Err(conflict());
        }
        let changed=transaction.execute("UPDATE tasks SET downloaded_bytes=?2,total_bytes=?2,speed_bytes_per_second=0,eta_seconds=NULL WHERE id=?1",params![attempt.origin.task_id,completion.trusted_bytes]).map_err(origin::database_error)?;
        if changed != 1 {
            return Err(conflict());
        }
        let saved = read_attempt(&transaction, &attempt.origin, &instance)?.ok_or_else(conflict)?;
        transaction.commit().map_err(origin::database_error)?;
        Ok(saved)
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    #[test]
    fn oversized_completion_is_rejected_without_materializing_it_in_the_reader() {
        let mut repo = SqliteRepository::open_in_memory().unwrap();
        let origin = OriginRecord {
            version: 1,
            task_id: "ftp".into(),
            operation_id: origin::random_id().unwrap(),
            canonical_url: "ftp://example.com/file".into(),
            origin: "ftp://example.com:21".into(),
            destination: "/downloads/file".into(),
            command_path: "file".into(),
            security: "plain".into(),
            path_mode: "login_relative".into(),
            authenticated: false,
            credential: None,
        };
        repo.reserve_origin(&origin).unwrap();
        repo.activate_origin(
            &origin,
            nexum_task::DownloadTask::new(
                "ftp",
                nexum_domain::DownloadSource::new(&origin.canonical_url),
                nexum_domain::Destination::new(&origin.destination),
            )
            .into(),
        )
        .unwrap();
        repo.claim_ftp_attempt(&origin, None).unwrap();
        // This schema permits a present completion blob even when its marker is clear.
        repo.connection
            .execute(
                "UPDATE ftp_attempts SET completion_proof=zeroblob(?1)",
                [MAX_PROOF + 1],
            )
            .unwrap();

        // SAFETY: the limit belongs to this live, private in-memory connection.
        // No statements are in flight. Its handle is only borrowed for this call.
        unsafe {
            rusqlite::ffi::sqlite3_limit(
                repo.connection.handle(),
                rusqlite::ffi::SQLITE_LIMIT_LENGTH,
                MAX_PROOF as i32,
            );
        }
        let raw = repo
            .connection
            .query_row("SELECT completion_proof FROM ftp_attempts", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .unwrap_err();
        assert_eq!(raw.sqlite_error_code(), Some(rusqlite::ErrorCode::TooBig));
        // The real reader can still classify the invalid attempt. Fetching raw
        // bytes first would instead fail in SQLite before reaching validation.
        assert_eq!(repo.ftp_attempt(&origin), Err(invalid()));
    }
}

#[cfg(test)]
mod completion_guard_tests {
    use super::*;
    #[test]
    fn actual_sqlite_rollback_failure_is_reported() {
        let connection = Connection::open_in_memory().unwrap();
        let transaction =
            rusqlite::Transaction::new_unchecked(&connection, TransactionBehavior::Immediate)
                .unwrap();
        transaction.execute_batch("ROLLBACK").unwrap();
        let guard = FtpAttemptGuard {
            _transaction: transaction,
        };
        assert!(guard.release().is_err());
    }
}

#[cfg(test)]
mod locator_tests {
    use super::*;

    #[test]
    fn oversized_locator_is_projected_before_materialization() {
        let mut repo = SqliteRepository::open_in_memory().unwrap();
        let origin = OriginRecord {
            version: 1,
            task_id: "ftp".into(),
            operation_id: origin::random_id().unwrap(),
            canonical_url: "ftp://example.com/file".into(),
            origin: "ftp://example.com:21".into(),
            destination: "/downloads/file".into(),
            command_path: "file".into(),
            security: "plain".into(),
            path_mode: "login_relative".into(),
            authenticated: false,
            credential: None,
        };
        repo.reserve_origin(&origin).unwrap();
        repo.activate_origin(
            &origin,
            nexum_task::DownloadTask::new(
                "ftp",
                nexum_domain::DownloadSource::new(&origin.canonical_url),
                nexum_domain::Destination::new(&origin.destination),
            )
            .into(),
        )
        .unwrap();
        repo.claim_ftp_attempt_with_locator(&origin, None, Some(b"opaque-token".to_vec()))
            .unwrap();
        repo.connection
            .execute(
                "UPDATE ftp_attempts SET staging_locator=zeroblob(?1)",
                [MAX_LOCATOR_BYTES + 1],
            )
            .unwrap();

        unsafe {
            rusqlite::ffi::sqlite3_limit(
                repo.connection.handle(),
                rusqlite::ffi::SQLITE_LIMIT_LENGTH,
                MAX_LOCATOR_BYTES as i32,
            );
        }
        let raw = repo
            .connection
            .query_row("SELECT staging_locator FROM ftp_attempts", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .unwrap_err();
        assert_eq!(raw.sqlite_error_code(), Some(rusqlite::ErrorCode::TooBig));
        assert_eq!(repo.ftp_attempt(&origin), Err(invalid()));
    }
}

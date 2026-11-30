//! Read-only evidence. Decode failures belong to the observed row. Statement,
//! I/O and transaction failures abort the whole snapshot.
use super::*;
use crate::ftp_resume::FtpCompletion;
use nexum_domain::TaskId;
use std::collections::HashMap;

#[derive(Clone)]
pub struct FtpPublicationJournalHeader {
    instance_id: String,
    operation_id: String,
    task_id: String,
    version: u32,
    owner_generation: String,
    authorization: String,
    revision: u64,
    phase: FtpPublicationPhase,
}
impl FtpPublicationJournalHeader {
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn task_id(&self) -> &str {
        &self.task_id
    }
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn owner_generation(&self) -> &str {
        &self.owner_generation
    }
    pub fn authorization(&self) -> &str {
        &self.authorization
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn phase(&self) -> FtpPublicationPhase {
        self.phase
    }

    fn read(row: &rusqlite::Row<'_>) -> Option<Self> {
        let header = Self {
            instance_id: row.get(0).ok()?,
            operation_id: row.get(1).ok()?,
            task_id: row.get(2).ok()?,
            version: row.get(3).ok()?,
            owner_generation: row.get(4).ok()?,
            authorization: row.get(5).ok()?,
            revision: row.get(6).ok()?,
            phase: match row.get::<_, String>(7).ok()?.as_str() {
                "prepared" => FtpPublicationPhase::Prepared,
                "completed" => FtpPublicationPhase::Completed,
                _ => return None,
            },
        };
        (header.version == 1
            && header.revision > 0
            && valid_token(&header.owner_generation)
            && valid_token(&header.authorization)
            && !header.instance_id.is_empty()
            && !header.operation_id.is_empty()
            && !header.task_id.is_empty())
        .then_some(header)
    }
}

pub enum FtpPublicationWitness<'a> {
    Active {
        task: &'a StoredTask,
        origin: &'a OriginRecord,
    },
    Orphan {
        instance_id: &'a str,
        operation_id: &'a str,
    },
    Unbound {
        task_id: Option<&'a str>,
        operation_id: Option<&'a str>,
    },
}
enum Witness {
    Active(Box<(StoredTask, OriginRecord)>),
    Orphan(String, String),
    Unbound(Option<String>, Option<String>),
}

struct Journal {
    header: Option<FtpPublicationJournalHeader>,
    plan: Option<Vec<u8>>,
}

pub struct FtpPublicationObservation {
    witness: Witness,
    journal: Option<Journal>,
    attempt: Result<Option<FtpAttempt>, &'static str>,
    completion: Option<FtpCompletion>,
}
impl FtpPublicationObservation {
    pub fn witness(&self) -> FtpPublicationWitness<'_> {
        match &self.witness {
            Witness::Active(pair) => FtpPublicationWitness::Active {
                task: &pair.0,
                origin: &pair.1,
            },
            Witness::Orphan(instance_id, operation_id) => FtpPublicationWitness::Orphan {
                instance_id,
                operation_id,
            },
            Witness::Unbound(task, operation) => FtpPublicationWitness::Unbound {
                task_id: task.as_deref(),
                operation_id: operation.as_deref(),
            },
        }
    }
    pub fn journal_header(&self) -> Result<Option<&FtpPublicationJournalHeader>, &str> {
        self.journal
            .as_ref()
            .map(|j| {
                j.header
                    .as_ref()
                    .ok_or("invalid FTP publication journal header")
            })
            .transpose()
    }
    pub fn phase(&self) -> Result<Option<FtpPublicationPhase>, &str> {
        Ok(self.journal_header()?.map(|h| h.phase))
    }
    pub fn plan_bytes(&self) -> Result<Option<&[u8]>, &str> {
        self.journal
            .as_ref()
            .map(|j| {
                j.plan
                    .as_deref()
                    .ok_or("invalid FTP publication plan bytes")
            })
            .transpose()
    }
    pub fn active_attempt(&self) -> Result<Option<&FtpAttempt>, &str> {
        self.attempt.as_ref().map(Option::as_ref).map_err(|e| *e)
    }
    pub fn independent_completion(&self) -> Option<&FtpCompletion> {
        self.completion.as_ref()
    }
}

fn independent_completion(
    db: &Connection,
    origin: &OriginRecord,
    instance: &str,
) -> Result<Option<FtpCompletion>, StorageError> {
    let encoded = serde_json::to_string(origin).map_err(|_| conflict())?;
    let row = db.query_row(
        "SELECT completion_proof,completion_generation,completion_bytes FROM ftp_attempts
         WHERE task_id=?1 AND CASE WHEN typeof(version)='integer' THEN version=1 ELSE 0 END
           AND CASE WHEN typeof(instance_id)='text' AND octet_length(instance_id)=octet_length(?2)
                    THEN instance_id=?2 ELSE 0 END
           AND CASE WHEN typeof(origin_record)='text' AND octet_length(origin_record)=octet_length(?3)
                    THEN origin_record=?3 ELSE 0 END
           AND CASE WHEN typeof(completion_seen)='integer' THEN completion_seen=1 ELSE 0 END
           AND CASE WHEN typeof(completion_version)='integer' THEN completion_version=1 ELSE 0 END
           AND typeof(completion_proof)='blob' AND length(completion_proof) BETWEEN 1 AND 65536
           AND typeof(completion_generation)='text' AND octet_length(completion_generation) BETWEEN 1 AND 256
           AND CASE WHEN typeof(completion_bytes)='integer' THEN completion_bytes>=0 ELSE 0 END",
        params![origin.task_id,instance,encoded],
        |row| {
            let Ok(producing_generation) = row.get::<_,String>(1) else { return Ok(None); };
            Ok(Some(FtpCompletion {
                proof:row.get(0)?, producing_generation, trusted_bytes:row.get(2)?,
            }))
        },
    ).optional().map_err(database_error)?;
    Ok(row.flatten())
}

// A Server RPC frame is at most 1 MiB. The stored JSON also carries a
// percent-encoded URL, its decoded command path, repeated authority, escaped
// strings and generated IDs. 32 frame lengths conservatively cover those
// projections. This limit applies only to the read-only observation, never
// to insertion or to the independent 64 KiB Engine formats.
const MAX_OBSERVED_ORIGIN_BYTES: usize = 32 * 1024 * 1024;

fn observed_origin(db: &Connection, rowid: i64) -> Result<Option<OriginRecord>, StorageError> {
    let record = db
        .query_row(
            "SELECT record FROM task_origins WHERE rowid=?1 AND typeof(record)='text'
         AND octet_length(record) BETWEEN 1 AND ?2",
            params![rowid, MAX_OBSERVED_ORIGIN_BYTES],
            |row| {
                Ok(row
                    .get_ref(0)?
                    .as_str()
                    .ok()
                    .and_then(|text| serde_json::from_str(text).ok()))
            },
        )
        .optional();
    match record {
        Ok(value) => Ok(value.flatten()),
        // The connection can enforce a lower SQLite length limit. Only this
        // individual record was selected; other rows remain observable.
        Err(error) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::TooBig) => Ok(None),
        Err(error) => Err(database_error(error)),
    }
}

fn active_observation(
    db: &Connection,
    instance: &str,
    task_id: Option<String>,
    operation: Option<String>,
    origin: Option<OriginRecord>,
    journal: Option<Journal>,
) -> Result<FtpPublicationObservation, StorageError> {
    let mut observation = FtpPublicationObservation {
        witness: Witness::Unbound(task_id.clone(), operation.clone()),
        journal,
        attempt: Err("unbound FTP publication origin or attempt"),
        completion: None,
    };
    let Some(task_id) = task_id else {
        return Ok(observation);
    };
    let Some(origin) =
        origin.filter(|o| o.task_id == task_id && Some(&o.operation_id) == operation.as_ref())
    else {
        return Ok(observation);
    };
    let task = db.query_row(
        "SELECT id,source,destination,state,downloaded_bytes,total_bytes,speed_bytes_per_second,eta_seconds,last_error
         FROM tasks WHERE id=?1",
        [&task_id],
        SqliteRepository::row_to_task,
    ).optional().map_err(database_error)?;
    let Some(task) = task else {
        return Ok(observation);
    };
    observation.completion = independent_completion(db, &origin, instance)?;
    // An origin without an attempt or a journal also establishes typed
    // provenance, including FTPS metadata for which no transfer path exists.
    let has_attempt = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM ftp_attempts WHERE task_id=?1)",
            [&task_id],
            |r| r.get::<_, bool>(0),
        )
        .map_err(database_error)?;
    observation.attempt = if !origin.valid_for_instance(instance)
        || task.source.as_str() != origin.canonical_url
        || task.destination.as_str() != origin.destination
    {
        Err("FTP origin metadata or active task binding is inconsistent")
    } else if observation.journal_header().is_err() || observation.plan_bytes().is_err() {
        Err("invalid FTP publication journal")
    } else if !has_attempt && observation.journal.is_none() {
        Ok(None)
    } else if origin.security != "plain" {
        Err("unsupported FTP publication attempt security mode")
    } else {
        // The same read transaction already matched the active relational
        // keys, decoded origin, instance and task. A fresh authorization
        // guard rechecks all of these when an executable candidate is used.
        let phase = FtpPublicationPhase::for_task(task.state);
        match read_attempt_for_phase(db, &origin, instance, phase) {
            Ok(attempt) => Ok(attempt),
            Err(e) if e == conflict() || e == crate::ftp_resume::invalid() => {
                Err("inconsistent FTP attempt, completion or publication journal")
            }
            Err(e) => return Err(e),
        }
    };
    observation.witness = Witness::Active(Box::new((task, origin)));
    Ok(observation)
}

impl SqliteRepository {
    pub fn has_ftp_provenance(&self, id: &TaskId) -> Result<bool, StorageError> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM task_origins WHERE task_id=?1 AND status='active')
            OR EXISTS(SELECT 1 FROM ftp_attempts WHERE task_id=?1)",
                [id.as_str()],
                |r| r.get(0),
            )
            .map_err(database_error)
    }
    pub fn observe_ftp_publications(&self) -> Result<Vec<FtpPublicationObservation>, StorageError> {
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(database_error)?;
        let instance = super::recovery::checked_instance(&tx)?;
        let mut result = Vec::new();
        let mut journals = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT
                CASE WHEN octet_length(instance_id) BETWEEN 1 AND 256 THEN instance_id END,
                CASE WHEN octet_length(operation_id) BETWEEN 1 AND 256 THEN operation_id END,
                CASE WHEN octet_length(task_id) BETWEEN 1 AND 256 THEN task_id END,
                CASE WHEN typeof(version)='integer' THEN version END,
                CASE WHEN octet_length(owner_generation)=32 THEN owner_generation END,
                CASE WHEN octet_length(authorization)=32 THEN authorization END,
                CASE WHEN typeof(revision)='integer' THEN revision END,
                CASE WHEN octet_length(phase) BETWEEN 1 AND 9 THEN phase END,
                CASE WHEN typeof(plan)='blob' AND length(plan) BETWEEN 1 AND 65536 THEN plan END FROM ftp_publications ORDER BY rowid",
            ).map_err(database_error)?;
            let mut rows = stmt.query([]).map_err(database_error)?;
            while let Some(row) = rows.next().map_err(database_error)? {
                let journal = Journal {
                    header: FtpPublicationJournalHeader::read(row),
                    plan: row.get(8).map_err(database_error)?,
                };
                match (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    (Ok(db), Ok(op)) => {
                        journals.insert((db, op), journal);
                    }
                    _ => result.push(FtpPublicationObservation {
                        witness: Witness::Unbound(None, None),
                        journal: Some(journal),
                        attempt: Ok(None),
                        completion: None,
                    }),
                }
            }
        }
        {
            let mut stmt = tx.prepare(
                "SELECT rowid,
                        CASE WHEN typeof(task_id)='text' AND octet_length(task_id) BETWEEN 1 AND 256 THEN task_id END,
                        CASE WHEN typeof(operation_id)='text' AND octet_length(operation_id) BETWEEN 1 AND 256 THEN operation_id END
                 FROM task_origins WHERE status='active'
                 UNION ALL
                 SELECT NULL, CASE WHEN typeof(a.task_id)='text' AND octet_length(a.task_id) BETWEEN 1 AND 256 THEN a.task_id END, NULL
                 FROM ftp_attempts a
                 WHERE CASE WHEN typeof(a.task_id)='text' AND octet_length(a.task_id) BETWEEN 1 AND 256 THEN
                       NOT EXISTS(SELECT 1 FROM task_origins o WHERE o.task_id=a.task_id AND o.status='active')
                       ELSE 1 END",
            ).map_err(database_error)?;
            let mut rows = stmt.query([]).map_err(database_error)?;
            while let Some(row) = rows.next().map_err(database_error)? {
                let rowid = row.get::<_, Option<i64>>(0).map_err(database_error)?;
                let origin = match rowid {
                    Some(key) => observed_origin(&tx, key)?,
                    None => None,
                };
                let operation = row.get::<_, String>(2).ok();
                let journal = operation
                    .as_ref()
                    .and_then(|op| journals.remove(&(instance.clone(), op.clone())));
                result.push(active_observation(
                    &tx,
                    &instance,
                    row.get(1).ok(),
                    operation,
                    origin,
                    journal,
                )?);
            }
        }
        for ((journal_instance, op), journal) in journals {
            result.push(FtpPublicationObservation {
                witness: Witness::Orphan(journal_instance, op),
                journal: Some(journal),
                attempt: Ok(None),
                completion: None,
            });
        }
        tx.commit().map_err(database_error)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ftp_recovery_sql_bounds_active_text_and_preserves_healthy_neighbors() {
        use nexum_domain::{Destination, DownloadSource};
        use nexum_task::DownloadTask;
        // Each corrupted field is tested separately. The lower SQLite limit
        // makes a raw projection of any of them fail before Rust conversion.
        for (table, column, bytes) in [
            ("ftp_attempts", "generation", 131072),
            ("ftp_attempts", "completion_generation", 131072),
            ("ftp_attempts", "publication_authorization", 131072),
            ("ftp_attempts", "origin_record", 131072),
            ("ftp_attempts", "instance_id", 131072),
            ("ftp_attempts", "version", 131072),
            ("ftp_attempts", "revision", 131072),
            ("ftp_attempts", "trusted_bytes", 131072),
            ("ftp_attempts", "total_bytes", 131072),
            ("ftp_attempts", "completion_bytes", 131072),
            ("ftp_attempts", "completion_seen", 131072),
            ("ftp_attempts", "completion_version", 131072),
            ("ftp_attempts", "publication_seen", 131072),
            ("task_origins", "record", 131072),
            ("task_origins", "record", 33 * 1024 * 1024),
            ("task_origins", "operation_id", 131072),
        ] {
            let mut repo = SqliteRepository::open_in_memory().unwrap();
            for id in ["healthy", "damaged"] {
                let origin = OriginRecord {
                    version: 1,
                    task_id: id.into(),
                    destination: format!("/downloads/{id}"),
                    canonical_url: "ftp://example.com/file".into(),
                    origin: "ftp://example.com:21".into(),
                    command_path: "file".into(),
                    security: "plain".into(),
                    path_mode: "login_relative".into(),
                    authenticated: false,
                    operation_id: random_id().unwrap(),
                    credential: None,
                };
                repo.reserve_origin(&origin).unwrap();
                repo.activate_origin(
                    &origin,
                    DownloadTask::new(
                        id,
                        DownloadSource::new(&origin.canonical_url),
                        Destination::new(&origin.destination),
                    )
                    .into(),
                )
                .unwrap();
                repo.claim_ftp_attempt(&origin, None).unwrap();
            }

            repo.connection
                .execute_batch("PRAGMA ignore_check_constraints=ON")
                .unwrap();
            repo.connection
                .execute(
                    &format!(
                        "UPDATE {table} SET {column}=printf('%.*c',?1,'x') WHERE task_id='damaged'"
                    ),
                    [bytes],
                )
                .unwrap();
            // SAFETY: private connection, no live statements; restore the
            // original connection setting before disposing of this fixture.
            let prior = unsafe {
                rusqlite::ffi::sqlite3_limit(
                    repo.connection.handle(),
                    rusqlite::ffi::SQLITE_LIMIT_LENGTH,
                    65536,
                )
            };
            let raw = repo
                .connection
                .query_row(
                    &format!("SELECT {column} FROM {table} WHERE task_id='damaged'"),
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap_err();
            assert_eq!(raw.sqlite_error_code(), Some(rusqlite::ErrorCode::TooBig));
            let rows = repo
                .observe_ftp_publications()
                .unwrap_or_else(|error| panic!("{table}.{column}: {error}"));
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().any(|o| {
                o.active_attempt()
                    .ok()
                    .flatten()
                    .is_some_and(|a| a.origin.task_id == "healthy")
            }));
            assert!(
                rows.iter().any(|o| o.active_attempt().is_err()),
                "{table}.{column}"
            );
            unsafe {
                rusqlite::ffi::sqlite3_limit(
                    repo.connection.handle(),
                    rusqlite::ffi::SQLITE_LIMIT_LENGTH,
                    prior,
                )
            };
        }
    }

    #[test]
    fn ftp_recovery_sql_projects_oversized_header_before_loading_row() {
        let repo = SqliteRepository::open_in_memory().unwrap();
        repo.connection
            .execute_batch(
                "INSERT INTO ftp_publications
             SELECT identity,'orphan','task',1,hex(zeroblob(65536)),lower(hex(randomblob(16))),
                    1,'prepared',X'01' FROM origin_instance",
            )
            .unwrap();
        // This connection is private to the test and owns no live statements.
        unsafe {
            rusqlite::ffi::sqlite3_limit(
                repo.connection.handle(),
                rusqlite::ffi::SQLITE_LIMIT_LENGTH,
                65536,
            );
        }
        let raw = repo
            .connection
            .query_row("SELECT owner_generation FROM ftp_publications", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap_err();
        assert_eq!(raw.sqlite_error_code(), Some(rusqlite::ErrorCode::TooBig));
        let rows = repo.observe_ftp_publications().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].journal_header().is_err());
    }
}

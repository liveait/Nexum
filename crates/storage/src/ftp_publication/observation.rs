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
         WHERE task_id=?1 AND instance_id=?2 AND origin_record=?3 AND version=1
           AND completion_seen=1 AND completion_version=1
           AND typeof(completion_proof)='blob' AND length(completion_proof) BETWEEN 1 AND 65536
           AND typeof(completion_generation)='text' AND octet_length(completion_generation) BETWEEN 1 AND 256
           AND typeof(completion_bytes)='integer' AND completion_bytes>=0",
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

fn active_observation(
    db: &Connection,
    instance: &str,
    task_id: Option<String>,
    operation: Option<String>,
    encoded: Option<String>,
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
    let Some(origin) = encoded
        .as_deref()
        .and_then(|s| serde_json::from_str::<OriginRecord>(s).ok())
        .filter(|o| o.task_id == task_id && Some(&o.operation_id) == operation.as_ref())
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
    observation.attempt =
        if observation.journal_header().is_err() || observation.plan_bytes().is_err() {
            Err("invalid FTP publication journal")
        } else if !has_attempt && observation.journal.is_none() {
            Ok(None)
        } else {
            let phase = FtpPublicationPhase::for_task(task.state);
            match verify_origin_for_phase(db, &origin, phase)
                .and_then(|id| read_attempt_for_phase(db, &origin, &id, phase))
            {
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
                "SELECT ids.task_id,o.operation_id,o.record FROM
                (SELECT task_id FROM task_origins WHERE status='active' UNION SELECT task_id FROM ftp_attempts) ids
                LEFT JOIN task_origins o ON o.task_id=ids.task_id AND o.status='active' ORDER BY ids.task_id",
            ).map_err(database_error)?;
            let mut rows = stmt.query([]).map_err(database_error)?;
            while let Some(row) = rows.next().map_err(database_error)? {
                let operation = row.get::<_, String>(1).ok();
                let journal = operation
                    .as_ref()
                    .and_then(|op| journals.remove(&(instance.clone(), op.clone())));
                result.push(active_observation(
                    &tx,
                    &instance,
                    row.get(0).ok(),
                    operation,
                    row.get(2).ok(),
                    journal,
                )?);
            }
        }
        for ((_, op), journal) in journals {
            result.push(FtpPublicationObservation {
                witness: Witness::Orphan(instance.clone(), op),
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

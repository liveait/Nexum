use std::{fs, path::PathBuf};

use nexum_domain::{Destination, DownloadSource};
use nexum_storage::{
    SqliteRepository, TaskRepository,
    ftp_resume::{FtpCheckpoint, FtpCompletion, FtpLocatorState},
    origin::{OriginRecord, random_id},
};
use nexum_task::{DownloadTask, TaskState};
use rusqlite::Connection;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("nexum-ftp-locator-{}", random_id().unwrap()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> PathBuf {
        self.0.join("db")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn create(repo: &mut SqliteRepository) -> OriginRecord {
    let origin = OriginRecord {
        version: 1,
        task_id: "ftp".into(),
        destination: "/tmp/ftp".into(),
        canonical_url: "ftp://example.com/pub/a.bin".into(),
        origin: "ftp://example.com:21".into(),
        command_path: "pub/a.bin".into(),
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
            "ftp",
            DownloadSource::new(&origin.canonical_url),
            Destination::new(&origin.destination),
        )
        .into(),
    )
    .unwrap();
    origin
}

fn checkpoint() -> FtpCheckpoint {
    FtpCheckpoint {
        proof: b"opaque-engine-proof".to_vec(),
        trusted_bytes: 5,
        total_bytes: Some(8),
    }
}

#[test]
fn locator_claim_checkpoint_and_rearm_preserve_distinct_generations() {
    let fixture = Fixture::new();
    let mut repo = SqliteRepository::open(fixture.db()).unwrap();
    let origin = create(&mut repo);
    let reserved = repo
        .claim_ftp_attempt_with_locator(&origin, None, Some(b"opaque-engine-token".to_vec()))
        .unwrap();
    let locator = reserved.locator.as_ref().unwrap();
    assert!(reserved.locator_expected);
    assert_eq!(locator.token, b"opaque-engine-token");
    assert_eq!(locator.state, FtpLocatorState::Reserved);
    assert_eq!(locator.owner_generation, reserved.generation);
    assert_eq!(locator.proof_generation, None);

    let held = repo.save_ftp_checkpoint(&reserved, &checkpoint()).unwrap();
    let held_locator = held.locator.as_ref().unwrap();
    assert_eq!(held_locator.state, FtpLocatorState::Held);
    assert_eq!(held_locator.owner_generation, reserved.generation);
    assert_eq!(
        held_locator.proof_generation.as_deref(),
        Some(reserved.generation.as_str())
    );
    assert_eq!(
        repo.get(&"ftp".into())
            .unwrap()
            .unwrap()
            .progress
            .downloaded_bytes,
        checkpoint().trusted_bytes
    );

    let rearmed = repo
        .claim_ftp_attempt_with_locator(&origin, Some(&held), None)
        .unwrap();
    assert_ne!(rearmed.generation, held.generation);
    let rearmed_locator = rearmed.locator.as_ref().unwrap();
    assert_eq!(rearmed_locator.token, held_locator.token);
    assert_eq!(rearmed_locator.owner_generation, rearmed.generation);
    assert_eq!(
        rearmed_locator.proof_generation,
        held_locator.proof_generation
    );
    assert_eq!(rearmed.checkpoint, held.checkpoint);
}

#[test]
fn locator_payloads_with_unknown_or_malformed_data_are_rejected() {
    for payload in [
        br#"{"version":9,"token":[1],"state":"reserved","owner_generation":"g","proof_generation":null}"#.as_slice(),
        br#"{"version":1,"token":[1],"state":"reserved","owner_generation":"g","proof_generation":null,"extra":true}"#.as_slice(),
        b"{\"version\":1",
        b"",
    ] {
        let fixture = Fixture::new();
        let mut repo = SqliteRepository::open(fixture.db()).unwrap();
        let origin = create(&mut repo);
        repo.claim_ftp_attempt_with_locator(&origin, None, Some(b"token".to_vec()))
            .unwrap();
        Connection::open(fixture.db())
            .unwrap()
            .execute(
                "UPDATE ftp_attempts SET staging_locator=?1 WHERE task_id='ftp'",
                [payload],
            )
            .unwrap();
        assert!(repo.ftp_attempt(&origin).is_err());
    }
}

#[test]
fn locator_marker_must_match_a_bounded_blob() {
    for statement in [
        "UPDATE ftp_attempts SET staging_locator=NULL WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET staging_locator_seen=0 WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET staging_locator=zeroblob(400000) WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET staging_locator=7 WHERE task_id='ftp'",
    ] {
        let fixture = Fixture::new();
        let mut repo = SqliteRepository::open(fixture.db()).unwrap();
        let origin = create(&mut repo);
        repo.claim_ftp_attempt_with_locator(&origin, None, Some(b"token".to_vec()))
            .unwrap();
        Connection::open(fixture.db())
            .unwrap()
            .execute_batch(statement)
            .unwrap();
        assert!(repo.ftp_attempt(&origin).is_err(), "{statement}");
    }
}

#[test]
fn engine_reservation_token_is_bounded_before_claim() {
    let fixture = Fixture::new();
    let mut repo = SqliteRepository::open(fixture.db()).unwrap();
    let origin = create(&mut repo);
    assert!(
        repo.claim_ftp_attempt_with_locator(&origin, None, Some(vec![7; 65_537]))
            .is_err()
    );
    assert!(repo.ftp_attempt(&origin).unwrap().is_none());
}

#[test]
fn locator_claim_and_checkpoint_updates_roll_back_with_their_transactions() {
    let fixture = Fixture::new();
    let mut repo = SqliteRepository::open(fixture.db()).unwrap();
    let origin = create(&mut repo);
    let db = Connection::open(fixture.db()).unwrap();
    db.execute_batch("CREATE TRIGGER reject_locator BEFORE INSERT ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject locator'); END").unwrap();
    assert!(
        repo.claim_ftp_attempt_with_locator(&origin, None, Some(b"token".to_vec()))
            .is_err()
    );
    assert!(repo.ftp_attempt(&origin).unwrap().is_none());
    db.execute_batch("DROP TRIGGER reject_locator").unwrap();
    let reserved = repo
        .claim_ftp_attempt_with_locator(&origin, None, Some(b"token".to_vec()))
        .unwrap();
    db.execute_batch("CREATE TRIGGER reject_locator BEFORE UPDATE OF staging_locator ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject locator'); END").unwrap();
    assert!(repo.save_ftp_checkpoint(&reserved, &checkpoint()).is_err());
    assert_eq!(repo.ftp_attempt(&origin).unwrap(), Some(reserved));
    assert_eq!(
        repo.get(&"ftp".into())
            .unwrap()
            .unwrap()
            .progress
            .downloaded_bytes,
        0
    );
}

#[test]
fn publication_claim_updates_locator_owner_and_keeps_proof_generation() {
    let fixture = Fixture::new();
    let mut repo = SqliteRepository::open(fixture.db()).unwrap();
    let origin = create(&mut repo);
    let reserved = repo
        .claim_ftp_attempt_with_locator(&origin, None, Some(b"opaque-engine-token".to_vec()))
        .unwrap();
    let held = repo
        .save_ftp_checkpoint(
            &reserved,
            &FtpCheckpoint {
                proof: b"held-proof".to_vec(),
                trusted_bytes: 5,
                total_bytes: Some(8),
            },
        )
        .unwrap();
    let completed = repo
        .save_ftp_completion(
            &held,
            &FtpCompletion {
                proof: b"completion-proof".to_vec(),
                producing_generation: held.generation.clone(),
                trusted_bytes: 8,
            },
        )
        .unwrap();
    let mut task = repo.get(&"ftp".into()).unwrap().unwrap();
    task.state = TaskState::Downloading;
    repo.update(task.clone()).unwrap();
    let prepared = repo
        .prepare_ftp_publication(&task, &completed, &random_id().unwrap(), b"plan")
        .unwrap();
    let proof_generation = prepared.locator.as_ref().unwrap().proof_generation.clone();
    task.state = TaskState::Queued;
    repo.update(task.clone()).unwrap();
    let db = Connection::open(fixture.db()).unwrap();
    db.execute_batch("CREATE TRIGGER reject_publication_claim BEFORE UPDATE OF state ON tasks WHEN NEW.state='downloading' BEGIN SELECT RAISE(ABORT,'reject publication claim'); END").unwrap();
    assert!(repo.claim_ftp_publication(&task, &prepared).is_err());
    assert_eq!(repo.ftp_attempt(&origin).unwrap(), Some(prepared.clone()));
    db.execute_batch("DROP TRIGGER reject_publication_claim")
        .unwrap();

    let (downloading, claimed) = repo.claim_ftp_publication(&task, &prepared).unwrap();
    let locator = claimed.locator.as_ref().unwrap();
    assert_ne!(claimed.generation, prepared.generation);
    assert_eq!(locator.owner_generation, claimed.generation);
    assert_eq!(locator.proof_generation, proof_generation);
    assert_eq!(claimed.checkpoint, prepared.checkpoint);
    assert_eq!(claimed.completion, prepared.completion);

    let rebound = repo
        .rearm_ftp_publication(
            &downloading,
            &claimed,
            &random_id().unwrap(),
            b"rearmed plan",
        )
        .unwrap();
    assert_eq!(
        rebound.locator.as_ref().unwrap().proof_generation,
        proof_generation
    );
    let db = Connection::open(fixture.db()).unwrap();
    let locator_before_completion: Vec<u8> = db
        .query_row(
            "SELECT staging_locator FROM ftp_attempts WHERE task_id='ftp'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    repo.complete_ftp_publication(&downloading, &rebound)
        .unwrap();
    let locator_after_completion: Vec<u8> = db
        .query_row(
            "SELECT staging_locator FROM ftp_attempts WHERE task_id='ftp'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(locator_after_completion, locator_before_completion);
}

#[test]
fn typed_remove_rolls_back_or_clears_the_locator_with_the_attempt() {
    let fixture = Fixture::new();
    let mut repo = SqliteRepository::open(fixture.db()).unwrap();
    let origin = create(&mut repo);
    let reserved = repo
        .claim_ftp_attempt_with_locator(&origin, None, Some(b"opaque-engine-token".to_vec()))
        .unwrap();
    let task = repo.get(&"ftp".into()).unwrap().unwrap();
    let db = Connection::open(fixture.db()).unwrap();
    db.execute_batch("CREATE TRIGGER reject_remove BEFORE DELETE ON tasks BEGIN SELECT RAISE(ABORT,'reject removal'); END").unwrap();
    assert!(repo.remove_ftp_operation(&task, &origin).is_err());
    assert_eq!(repo.ftp_attempt(&origin).unwrap(), Some(reserved.clone()));
    db.execute_batch("DROP TRIGGER reject_remove").unwrap();

    repo.remove_ftp_operation(&task, &origin).unwrap();
    assert!(repo.ftp_attempt(&origin).is_err());
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM ftp_attempts WHERE task_id='ftp'",
            [],
            |row| { row.get::<_, i64>(0) }
        )
        .unwrap(),
        0
    );
}

#[path = "support/ftp_server.rs"]
mod ftp_server;
use ftp_server::origin;
use std::fs::{self, File};
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use nexum_core::{Core, ftp_resume::FtpResumeAttempt};
use nexum_domain::{Destination, DownloadSource, Progress, TaskId};
use nexum_engine::ftp::{
    self, FtpCheckpointRequest, FtpCredentials, FtpPathMode, FtpPrefixProof, FtpReceiveError,
    FtpResumeBinding, FtpResumeRequest, FtpStagingReservation, FtpTransferControl,
};
use nexum_scheduler::SchedulerConfig;
use nexum_storage::{
    SqliteRepository, TaskRepository,
    origin::{OriginRecord, Reservation, random_id},
};
use nexum_task::DownloadTask;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("nexum-ftp-persistence-{}", random_id().unwrap()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn db(&self) -> PathBuf {
        self.0.join("nexum.sqlite")
    }
    fn file(&self) -> File {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.0.join("partial"))
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn core(path: PathBuf) -> Core<SqliteRepository> {
    Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(path).unwrap(),
    )
    .unwrap()
}
fn create(core: &mut Core<SqliteRepository>) -> OriginRecord {
    let record = OriginRecord {
        version: 1,
        task_id: "ftp".into(),
        destination: "/test/file.bin".into(),
        canonical_url: "ftp://example.com/pub/a.bin".into(),
        origin: "ftp://example.com:21".into(),
        command_path: "pub/a.bin".into(),
        path_mode: "login_relative".into(),
        security: "plain".into(),
        authenticated: false,
        operation_id: random_id().unwrap(),
        credential: None,
    };
    assert_eq!(
        core.repository.reserve_origin(&record).unwrap(),
        Reservation::New
    );
    core.repository
        .activate_origin(
            &record,
            DownloadTask::new(
                "ftp",
                DownloadSource::new(&record.canonical_url),
                Destination::new(&record.destination),
            )
            .into(),
        )
        .unwrap();
    core.recover().unwrap();
    core.drain_task_events();
    record
}
fn proof(
    file: &mut File,
    directory: &File,
    attempt: &FtpResumeAttempt,
    bytes: u64,
) -> FtpPrefixProof {
    ftp::checkpoint(
        FtpCheckpointRequest {
            binding: attempt.binding(),
            attempt_generation: attempt.generation(),
            trusted_bytes: bytes,
            total_bytes: Some(8),
        },
        file,
        directory,
        &FtpTransferControl::default(),
    )
    .unwrap()
}

#[test]
fn locator_claim_projects_a_reserved_name_without_claiming_leaf_absence() {
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    create(&mut core);
    let id = TaskId::from("ftp");
    let binding = FtpResumeBinding {
        server_instance_id: core.repository.instance_id().unwrap(),
        task_id: "ftp".into(),
        operation_id: core
            .repository
            .active_origin(&id)
            .unwrap()
            .unwrap()
            .operation_id,
        source_origin: "ftp://example.com:21".into(),
        command_path: "pub/a.bin".into(),
        path_mode: FtpPathMode::LoginRelative,
        destination: "/test/file.bin".into(),
        credential: None,
    };
    let dir = File::open(&fixture.0).unwrap();
    let reservation = FtpStagingReservation::new(&binding, &dir, "partial").unwrap();
    let original = reservation.reserved_protection(&binding).unwrap();
    let attempt = core
        .claim_ftp_attempt_with_staging_reservation(&id, None, reservation.encode().unwrap())
        .unwrap();
    let reserved = attempt.reserved_staging_protection().unwrap();
    assert_eq!(reserved.parent_identity(), original.parent_identity());
    #[cfg(target_os = "macos")]
    assert_eq!(
        reserved.parent_identity(),
        &ftp::FtpNamespaceIdentity::of_directory(&dir).unwrap()
    );
    assert_eq!(reserved.staging_leaf(), "partial");
    assert!(!fixture.0.join("partial").exists());
    assert_eq!(
        attempt.generation(),
        attempt.staging_owner_generation().unwrap()
    );
    assert!(attempt.proof().is_none());
}

#[test]
fn locator_claim_rejects_a_reservation_bound_to_another_destination() {
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    create(&mut core);
    let id = TaskId::from("ftp");
    let origin = core.repository.active_origin(&id).unwrap().unwrap();
    let binding = FtpResumeBinding {
        server_instance_id: core.repository.instance_id().unwrap(),
        task_id: origin.task_id,
        operation_id: origin.operation_id,
        source_origin: origin.origin,
        command_path: origin.command_path,
        path_mode: FtpPathMode::LoginRelative,
        destination: "/other/file.bin".into(),
        credential: None,
    };
    let token = FtpStagingReservation::new(&binding, &File::open(&fixture.0).unwrap(), "partial")
        .unwrap()
        .encode()
        .unwrap();
    assert!(
        core.claim_ftp_attempt_with_staging_reservation(&id, None, token)
            .is_err()
    );
    assert!(core.load_ftp_attempt(&id).unwrap().is_none());
    assert!(core.drain_task_events().is_empty());
}

#[test]
fn held_owner_handoff_keeps_the_old_proof_generation_until_checkpoint() {
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    create(&mut core);
    let id = TaskId::from("ftp");
    let origin = core.repository.active_origin(&id).unwrap().unwrap();
    let binding = FtpResumeBinding {
        server_instance_id: core.repository.instance_id().unwrap(),
        task_id: origin.task_id.clone(),
        operation_id: origin.operation_id.clone(),
        source_origin: origin.origin.clone(),
        command_path: origin.command_path.clone(),
        path_mode: FtpPathMode::LoginRelative,
        destination: origin.destination.clone(),
        credential: None,
    };
    let token = FtpStagingReservation::new(&binding, &File::open(&fixture.0).unwrap(), "partial")
        .unwrap()
        .encode()
        .unwrap();
    let first = core
        .claim_ftp_attempt_with_staging_reservation(&id, None, token)
        .unwrap();
    let mut file = fixture.file();
    file.write_all(b"first").unwrap();
    let other = Fixture::new();
    let other_parent = File::open(&other.0).unwrap();
    let mismatched = proof(&mut file, &other_parent, &first, 5);
    assert!(core.save_ftp_checkpoint(&first, &mismatched).is_err());
    assert!(
        core.load_ftp_attempt(&id)
            .unwrap()
            .unwrap()
            .proof()
            .is_none()
    );
    let proof = proof(&mut file, &File::open(&fixture.0).unwrap(), &first, 5);
    let saved = core.save_ftp_checkpoint(&first, &proof).unwrap();
    let handed = core.rearm_ftp_attempt(&id, &saved).unwrap();
    assert!(core.rearm_ftp_attempt(&id, &saved).is_err());
    assert_ne!(handed.generation(), proof.attempt_generation());
    assert_eq!(
        handed.staging_proof_generation(),
        Some(proof.attempt_generation())
    );
    assert_eq!(
        handed.proof().unwrap().attempt_generation(),
        proof.attempt_generation()
    );
    assert_eq!(
        handed.held_staging_protection().unwrap().staging_leaf(),
        "partial"
    );
}

#[test]
fn core_saves_exact_engine_proof_and_progress_and_reclaims_with_the_old_proof() {
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    create(&mut core);
    let id = TaskId::from("ftp");
    let first = core.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    file.write_all(b"first").unwrap();
    let directory = File::open(&fixture.0).unwrap();
    let proof = proof(&mut file, &directory, &first, 5);
    let saved = core.save_ftp_checkpoint(&first, &proof).unwrap();
    assert_eq!(saved.revision(), 1);
    assert_eq!(
        saved.proof().unwrap().encode().unwrap(),
        proof.encode().unwrap()
    );
    assert_eq!(
        core.tasks.get(&id).unwrap().progress,
        Progress::new(5, Some(8))
    );
    assert_eq!(
        core.repository.get(&id).unwrap().unwrap().progress,
        Progress::new(5, Some(8))
    );
    core.drain_task_events();
    assert!(core.save_ftp_checkpoint(&first, &proof).is_err());
    assert!(core.drain_task_events().is_empty());
    let next = core.claim_ftp_attempt(&id, Some(&saved)).unwrap();
    assert_ne!(next.generation(), saved.generation());
    assert_eq!(
        next.proof().unwrap().attempt_generation(),
        saved.generation()
    );
    assert!(core.save_ftp_checkpoint(&saved, &proof).is_err());
    assert_eq!(
        core.load_ftp_attempt(&id).unwrap().unwrap().generation(),
        next.generation()
    );
}

#[test]
fn database_failures_roll_back_checkpoint_progress_and_core_events() {
    for statement in [
        "CREATE TRIGGER reject_save BEFORE UPDATE OF proof ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject checkpoint'); END",
        "CREATE TRIGGER reject_save BEFORE UPDATE OF downloaded_bytes ON tasks BEGIN SELECT RAISE(ABORT,'reject task'); END",
    ] {
        let fixture = Fixture::new();
        let mut core = core(fixture.db());
        create(&mut core);
        let id = TaskId::from("ftp");
        let attempt = core.claim_ftp_attempt(&id, None).unwrap();
        let mut file = fixture.file();
        file.write_all(b"first").unwrap();
        let proof = proof(&mut file, &File::open(&fixture.0).unwrap(), &attempt, 5);
        rusqlite::Connection::open(fixture.db())
            .unwrap()
            .execute_batch(statement)
            .unwrap();
        assert!(core.save_ftp_checkpoint(&attempt, &proof).is_err());
        let stored = core.load_ftp_attempt(&id).unwrap().unwrap();
        assert_eq!(stored.revision(), 0);
        assert!(stored.proof().is_none());
        assert_eq!(core.tasks.get(&id).unwrap().progress, Progress::default());
        assert_eq!(
            core.repository.get(&id).unwrap().unwrap().progress,
            Progress::default()
        );
        assert!(core.drain_task_events().is_empty());
        assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"first");
    }
}

#[test]
fn only_one_database_connection_can_reclaim_the_same_snapshot() {
    let fixture = Fixture::new();
    let mut owner = core(fixture.db());
    let record = create(&mut owner);
    let original = owner.repository.claim_ftp_attempt(&record, None).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let mut repository = SqliteRepository::open(fixture.db()).unwrap();
            let record = record.clone();
            let original = original.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                repository.claim_ftp_attempt(&record, Some(&original))
            })
        })
        .collect::<Vec<_>>();
    let outcomes = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_err()).count(),
        1
    );
    let current = owner.repository.ftp_attempt(&record).unwrap().unwrap();
    assert_ne!(current.generation, original.generation);
}

#[test]
fn failed_checkpoint_preserves_old_proof_and_rejects_the_unsaved_tail() {
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    create(&mut core);
    let id = TaskId::from("ftp");
    let first = core.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    file.write_all(b"first").unwrap();
    let directory = File::open(&fixture.0).unwrap();
    let first_proof = proof(&mut file, &directory, &first, 5);
    let saved = core.save_ftp_checkpoint(&first, &first_proof).unwrap();
    use std::io::Seek;
    file.seek(std::io::SeekFrom::End(0)).unwrap();
    file.write_all(b"end").unwrap();
    let unsaved = proof(&mut file, &directory, &saved, 8);
    rusqlite::Connection::open(fixture.db()).unwrap().execute_batch("CREATE TRIGGER reject_save BEFORE UPDATE OF proof ON ftp_attempts BEGIN SELECT RAISE(ABORT,'save rejected'); END").unwrap();
    assert!(core.save_ftp_checkpoint(&saved, &unsaved).is_err());
    let current = core.load_ftp_attempt(&id).unwrap().unwrap();
    assert_eq!(current.revision(), saved.revision());
    let next = core.claim_ftp_attempt(&id, Some(&current)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let result = ftp::resume(
        listener.local_addr().unwrap(),
        FtpCredentials::Anonymous,
        &mut file,
        &directory,
        FtpResumeRequest {
            binding: next.binding(),
            attempt_generation: next.generation(),
            proof: next.proof().unwrap(),
        },
        &FtpTransferControl::default(),
    );
    assert_eq!(result, Err(FtpReceiveError::UncommittedTail));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
    assert_eq!(
        core.repository.get(&id).unwrap().unwrap().progress,
        Progress::new(5, Some(8))
    );
}

#[test]
fn repairs_a_rejected_checkpoint_tail_then_resumes_using_the_sqlite_proof() {
    let fixture = Fixture::new();
    let mut owner = core(fixture.db());
    create(&mut owner);
    let id = TaskId::from("ftp");
    let first = owner.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    file.write_all(b"first").unwrap();
    let directory = File::open(&fixture.0).unwrap();
    let first_proof = proof(&mut file, &directory, &first, 5);
    let saved = owner.save_ftp_checkpoint(&first, &first_proof).unwrap();
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::End(0)).unwrap();
    file.write_all(b"end").unwrap();
    let unsaved = proof(&mut file, &directory, &saved, 8);
    let connection = rusqlite::Connection::open(fixture.db()).unwrap();
    connection.execute_batch("CREATE TRIGGER reject_save BEFORE UPDATE OF proof ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject save'); END").unwrap();
    assert!(owner.save_ftp_checkpoint(&saved, &unsaved).is_err());
    drop(owner);
    let mut owner = core(fixture.db());
    owner.recover().unwrap();
    let old = owner.load_ftp_attempt(&id).unwrap().unwrap();
    let next = owner.claim_ftp_attempt(&id, Some(&old)).unwrap();
    let request = || FtpResumeRequest {
        binding: next.binding(),
        attempt_generation: next.generation(),
        proof: next.proof().unwrap(),
    };
    let repaired = ftp::repair_uncommitted_tail(
        &mut file,
        &directory,
        request(),
        &FtpTransferControl::default(),
    )
    .unwrap();
    assert_eq!(repaired, Progress::new(5, Some(8)));
    assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"first");
    let unchanged = owner.load_ftp_attempt(&id).unwrap().unwrap();
    assert_eq!(unchanged.generation(), next.generation());
    assert_eq!(unchanged.revision(), saved.revision());
    assert_eq!(
        unchanged.proof().unwrap().encode().unwrap(),
        first_proof.encode().unwrap()
    );
    assert_eq!(
        owner.repository.get(&id).unwrap().unwrap().progress,
        repaired
    );
    connection
        .execute_batch("DROP TRIGGER reject_save")
        .unwrap();
    let (endpoint, origin) = origin(false);
    let complete = ftp::resume(
        endpoint,
        FtpCredentials::Anonymous,
        &mut file,
        &directory,
        request(),
        &FtpTransferControl::default(),
    )
    .unwrap();
    origin.join().unwrap();
    assert_eq!(complete, Progress::new(8, Some(8)));
    let final_proof = proof(&mut file, &directory, &next, 8);
    let committed = owner.save_ftp_checkpoint(&next, &final_proof).unwrap();
    assert_eq!(committed.revision(), 2);
    assert_eq!(
        owner.repository.get(&id).unwrap().unwrap().progress,
        complete
    );
    assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
    assert!(owner.save_ftp_checkpoint(&saved, &first_proof).is_err());
}

#[test]
fn restarts_a_real_ftp_download_through_the_core_persistence_consumer() {
    const CHILD: &str = "NEXUM_FTP_SQLITE_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = PathBuf::from(path);
        let mut owner = core(root.join("nexum.sqlite"));
        owner.recover().unwrap();
        let attempt = owner.claim_ftp_attempt(&TaskId::from("ftp"), None).unwrap();
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.join("partial"))
            .unwrap();
        let endpoint = std::env::var("NEXUM_FTP_SQLITE_ENDPOINT")
            .unwrap()
            .parse()
            .unwrap();
        let control = FtpTransferControl::default();
        assert_eq!(
            ftp::receive(
                endpoint,
                "pub/a.bin",
                FtpCredentials::Anonymous,
                &mut file,
                &control
            ),
            Err(FtpReceiveError::InvalidReply(ftp::FtpStage::Completion))
        );
        assert_eq!(control.progress().unwrap().downloaded_bytes, 5);
        let proof = proof(&mut file, &File::open(&root).unwrap(), &attempt, 5);
        owner.save_ftp_checkpoint(&attempt, &proof).unwrap();
        return;
    }
    let fixture = Fixture::new();
    let mut original = core(fixture.db());
    create(&mut original);
    drop(original);
    let (endpoint, first_origin) = origin(true);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restarts_a_real_ftp_download_through_the_core_persistence_consumer",
            "--nocapture",
        ])
        .env(CHILD, &fixture.0)
        .env("NEXUM_FTP_SQLITE_ENDPOINT", endpoint.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    first_origin.join().unwrap();
    let mut owner = core(fixture.db());
    owner.recover().unwrap();
    let id = TaskId::from("ftp");
    let old = owner.load_ftp_attempt(&id).unwrap().unwrap();
    assert_eq!(old.proof().unwrap().progress(), Progress::new(5, Some(8)));
    let next = owner.claim_ftp_attempt(&id, Some(&old)).unwrap();
    let mut file = File::options()
        .read(true)
        .write(true)
        .open(fixture.0.join("partial"))
        .unwrap();
    let directory = File::open(&fixture.0).unwrap();
    let (endpoint, second_origin) = origin(false);
    let result = ftp::resume(
        endpoint,
        FtpCredentials::Anonymous,
        &mut file,
        &directory,
        FtpResumeRequest {
            binding: next.binding(),
            attempt_generation: next.generation(),
            proof: next.proof().unwrap(),
        },
        &FtpTransferControl::default(),
    )
    .unwrap();
    second_origin.join().unwrap();
    assert_eq!(result, Progress::new(8, Some(8)));
    let final_proof = proof(&mut file, &directory, &next, 8);
    owner.drain_task_events();
    assert!(owner.save_ftp_checkpoint(&old, &final_proof).is_err());
    assert!(owner.drain_task_events().is_empty());
    let saved = owner.save_ftp_checkpoint(&next, &final_proof).unwrap();
    assert_eq!(saved.revision(), 2);
    assert_eq!(owner.repository.get(&id).unwrap().unwrap().progress, result);
    assert_eq!(owner.tasks.get(&id).unwrap().progress, result);
    assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
    assert_eq!(
        owner.tasks.get(&id).unwrap().state,
        nexum_task::TaskState::Created
    );
    drop(owner);
    let mut restarted = core(fixture.db());
    restarted.recover().unwrap();
    assert_eq!(
        restarted
            .load_ftp_attempt(&id)
            .unwrap()
            .unwrap()
            .proof()
            .unwrap()
            .encode()
            .unwrap(),
        final_proof.encode().unwrap()
    );
}

#[test]
fn completion_proof_survives_a_core_consumer_process_and_verifies_with_the_origin_offline() {
    use ftp::{FtpCompletionProof, FtpCompletionRequest};
    const CHILD: &str = "NEXUM_FTP_COMPLETION_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = PathBuf::from(path);
        let mut owner = core(root.join("nexum.sqlite"));
        owner.recover().unwrap();
        let id = TaskId::from("ftp");
        let old = owner.load_ftp_attempt(&id).unwrap();
        let attempt = owner.claim_ftp_attempt(&id, old.as_ref()).unwrap();
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(root.join("partial"))
            .unwrap();
        let directory = File::open(&root).unwrap();
        // Fixture-owned journal, already open before production APIs run.
        // This is not a product journal-publication implementation.
        let mut journal = File::options()
            .write(true)
            .create_new(true)
            .open(root.join("complete-proof.json"))
            .unwrap();
        let endpoint = std::env::var("NEXUM_FTP_COMPLETION_ENDPOINT")
            .unwrap()
            .parse()
            .unwrap();
        let control = FtpTransferControl::default();
        let complete = if let Some(prefix) = attempt.proof() {
            ftp::resume_complete(
                endpoint,
                FtpCredentials::Anonymous,
                &mut file,
                &directory,
                FtpResumeRequest {
                    binding: attempt.binding(),
                    attempt_generation: attempt.generation(),
                    proof: prefix,
                },
                &control,
            )
        } else {
            ftp::receive_complete(
                endpoint,
                FtpCredentials::Anonymous,
                &mut file,
                &directory,
                FtpCompletionRequest {
                    binding: attempt.binding(),
                    attempt_generation: attempt.generation(),
                },
                &control,
            )
        }
        .unwrap();
        assert!(control.is_finished());
        assert_eq!(complete.progress(), Progress::new(8, Some(8)));
        assert_eq!(complete.attempt_generation(), attempt.generation());
        journal.write_all(&complete.encode().unwrap()).unwrap();
        journal.sync_all().unwrap();
        return;
    }
    for resumed in [false, true] {
        let fixture = Fixture::new();
        let mut original = core(fixture.db());
        create(&mut original);
        let mut file = fixture.file();
        if resumed {
            let attempt = original
                .claim_ftp_attempt(&TaskId::from("ftp"), None)
                .unwrap();
            file.write_all(b"first").unwrap();
            let prefix = proof(&mut file, &File::open(&fixture.0).unwrap(), &attempt, 5);
            original.save_ftp_checkpoint(&attempt, &prefix).unwrap();
        }
        drop(file);
        drop(original);
        let (endpoint, origin) = origin(false);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","completion_proof_survives_a_core_consumer_process_and_verifies_with_the_origin_offline","--nocapture"])
            .env(CHILD,&fixture.0).env("NEXUM_FTP_COMPLETION_ENDPOINT",endpoint.to_string()).output().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        origin.join().unwrap();
        assert!(std::net::TcpStream::connect(endpoint).is_err());
        let mut restarted = core(fixture.db());
        restarted.recover().unwrap();
        let id = TaskId::from("ftp");
        let attempt = restarted.load_ftp_attempt(&id).unwrap().unwrap();
        let encoded = fs::read(fixture.0.join("complete-proof.json")).unwrap();
        assert!(encoded.len() <= 65536);
        let complete = FtpCompletionProof::decode(&encoded).unwrap();
        let mut file = File::open(fixture.0.join("partial")).unwrap();
        let directory = File::open(&fixture.0).unwrap();
        let verified = ftp::verify_completion(
            &mut file,
            &directory,
            FtpCompletionRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
            },
            &complete,
            &FtpTransferControl::default(),
        )
        .unwrap();
        assert_eq!(verified, Progress::new(8, Some(8)));
        assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
        assert_eq!(complete.encode().unwrap(), encoded);
        let expected = Progress::new(
            if resumed { 5 } else { 0 },
            if resumed { Some(8) } else { None },
        );
        assert_eq!(
            restarted.repository.get(&id).unwrap().unwrap().progress,
            expected
        );
        assert_eq!(
            restarted.tasks.get(&id).unwrap().state,
            nexum_task::TaskState::Created
        );
        let next = restarted.claim_ftp_attempt(&id, Some(&attempt)).unwrap();
        assert_eq!(
            ftp::verify_completion(
                &mut file,
                &directory,
                FtpCompletionRequest {
                    binding: next.binding(),
                    attempt_generation: next.generation()
                },
                &complete,
                &FtpTransferControl::default()
            ),
            Err(FtpReceiveError::ResumeBindingMismatch)
        );
    }
}

#[test]
fn sqlite_completion_survives_real_ftp_process_restart_and_offline_reclaim() {
    use ftp::FtpCompletionRequest;
    const CHILD: &str = "NEXUM_FTP_DURABLE_COMPLETION_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = PathBuf::from(path);
        let mut owner = core(root.join("nexum.sqlite"));
        owner.recover().unwrap();
        let id = TaskId::from("ftp");
        let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(root.join("partial"))
            .unwrap();
        let directory = File::open(&root).unwrap();
        let endpoint = std::env::var("NEXUM_FTP_DURABLE_ENDPOINT")
            .unwrap()
            .parse()
            .unwrap();
        let proof = ftp::receive_complete(
            endpoint,
            FtpCredentials::Anonymous,
            &mut file,
            &directory,
            FtpCompletionRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
            },
            &FtpTransferControl::default(),
        )
        .unwrap();
        let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
        assert_eq!(saved.completion_generation(), Some(attempt.generation()));
        assert_eq!(
            owner.repository.get(&id).unwrap().unwrap().progress,
            Progress::new(8, Some(8))
        );
        return;
    }
    let fixture = Fixture::new();
    let mut initial = core(fixture.db());
    create(&mut initial);
    drop(fixture.file());
    drop(initial);
    let (endpoint, source) = origin(false);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sqlite_completion_survives_real_ftp_process_restart_and_offline_reclaim",
            "--nocapture",
        ])
        .env(CHILD, &fixture.0)
        .env("NEXUM_FTP_DURABLE_ENDPOINT", endpoint.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    source.join().unwrap();
    assert!(std::net::TcpStream::connect(endpoint).is_err());
    let mut restarted = core(fixture.db());
    restarted.recover().unwrap();
    let id = TaskId::from("ftp");
    let previous = restarted.load_ftp_attempt(&id).unwrap().unwrap();
    assert_eq!(
        previous.completion_generation(),
        Some(previous.generation())
    );
    let claimed = restarted.claim_ftp_attempt(&id, Some(&previous)).unwrap();
    assert_ne!(
        claimed.generation(),
        claimed.completion_generation().unwrap()
    );
    assert_eq!(
        restarted.repository.get(&id).unwrap().unwrap().progress,
        Progress::new(8, Some(8))
    );
    assert_eq!(
        restarted.tasks.get(&id).unwrap().state,
        nexum_task::TaskState::Created
    );
    let directory = File::open(&fixture.0).unwrap();
    let mut file = File::open(fixture.0.join("partial")).unwrap();
    let cancelled = FtpTransferControl::default();
    cancelled.cancel();
    assert!(matches!(
        restarted.verify_ftp_completion(&claimed, &mut file, &directory, &cancelled),
        Err(nexum_core::CoreError::Engine(
            nexum_engine::EngineError::Cancelled
        ))
    ));
    assert_eq!(cancelled.progress(), None);
    assert!(
        restarted
            .verify_ftp_completion(
                &previous,
                &mut file,
                &directory,
                &FtpTransferControl::default()
            )
            .is_err()
    );
    let successful_control = FtpTransferControl::default();
    assert_eq!(
        restarted
            .verify_ftp_completion(&claimed, &mut file, &directory, &successful_control)
            .unwrap(),
        Progress::new(8, Some(8))
    );
    assert_eq!(successful_control.progress(), None);
    fs::rename(fixture.0.join("partial"), fixture.0.join("original")).unwrap();
    fs::write(fixture.0.join("partial"), b"firstend").unwrap();
    let mut replacement = File::open(fixture.0.join("partial")).unwrap();
    assert!(
        restarted
            .verify_ftp_completion(
                &claimed,
                &mut replacement,
                &directory,
                &FtpTransferControl::default()
            )
            .is_err()
    );
    assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
}

#[test]
fn completion_save_failure_preserves_core_memory_events_and_sqlite_until_retry() {
    for statement in [
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF completion_proof ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject completion'); END",
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF downloaded_bytes ON tasks BEGIN SELECT RAISE(ABORT,'reject task'); END",
    ] {
        let fixture = Fixture::new();
        let mut owner = core(fixture.db());
        create(&mut owner);
        let id = TaskId::from("ftp");
        let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
        let mut file = fixture.file();
        let directory = File::open(&fixture.0).unwrap();
        let (endpoint, source) = origin(false);
        let proof = ftp::receive_complete(
            endpoint,
            FtpCredentials::Anonymous,
            &mut file,
            &directory,
            ftp::FtpCompletionRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
            },
            &FtpTransferControl::default(),
        )
        .unwrap();
        source.join().unwrap();
        let before_memory = owner.tasks.get(&id).unwrap().clone();
        let before_sqlite = owner.repository.get(&id).unwrap().unwrap();
        let db = rusqlite::Connection::open(fixture.db()).unwrap();
        db.execute_batch(statement).unwrap();
        assert!(owner.save_ftp_completion(&attempt, &proof).is_err());
        let current = owner.load_ftp_attempt(&id).unwrap().unwrap();
        assert_eq!(current.generation(), attempt.generation());
        assert_eq!(current.revision(), attempt.revision());
        assert!(current.completion().is_none());
        assert_eq!(owner.tasks.get(&id).unwrap(), &before_memory);
        assert_eq!(owner.repository.get(&id).unwrap().unwrap(), before_sqlite);
        assert!(owner.drain_task_events().is_empty());
        assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
        db.execute_batch("DROP TRIGGER reject_completion").unwrap();
        let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
        assert_eq!(
            saved.completion().unwrap().encode().unwrap(),
            proof.encode().unwrap()
        );
        assert_eq!(
            owner.tasks.get(&id).unwrap().progress,
            Progress::new(8, Some(8))
        );
        assert_eq!(
            owner.repository.get(&id).unwrap().unwrap().progress,
            Progress::new(8, Some(8))
        );
    }
}

#[test]
fn sqlite_immediate_lock_allows_read_but_final_fence_times_out_and_bounds_cancel() {
    use ftp::{FtpCompletionRequest, FtpReceiveError};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    struct Guard<'a>(nexum_storage::ftp_resume::FtpAttemptGuard<'a>);
    impl ftp::FtpCompletionGuard for Guard<'_> {
        fn release(self) -> Result<(), FtpReceiveError> {
            self.0
                .release()
                .map_err(|_| FtpReceiveError::ResumeBindingMismatch)
        }
    }
    let fixture = Fixture::new();
    let mut owner = core(fixture.db());
    let record = create(&mut owner);
    let id = TaskId::from("ftp");
    let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    let directory = File::open(&fixture.0).unwrap();
    let (endpoint, source) = origin(false);
    let proof = ftp::receive_complete(
        endpoint,
        FtpCredentials::Anonymous,
        &mut file,
        &directory,
        FtpCompletionRequest {
            binding: attempt.binding(),
            attempt_generation: attempt.generation(),
        },
        &FtpTransferControl::default(),
    )
    .unwrap();
    source.join().unwrap();
    let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
    let locker = rusqlite::Connection::open(fixture.db()).unwrap();
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let snapshot = owner.repository.ftp_attempt(&record).unwrap().unwrap();
    let check = FtpTransferControl::default();
    let began = Instant::now();
    assert!(matches!(
        owner.verify_ftp_completion(&saved, &mut file, &directory, &check),
        Err(nexum_core::CoreError::Storage(
            nexum_storage::StorageError::Busy
        ))
    ));
    assert!(began.elapsed() < Duration::from_secs(2));
    assert_eq!(check.progress(), None);
    let (tx, rx) = mpsc::channel();
    let control = FtpTransferControl::default();
    let worker_control = control.clone();
    let worker = thread::spawn(move || {
        ftp::verify_completion_with_guard(
            &mut file,
            &directory,
            FtpCompletionRequest {
                binding: saved.binding(),
                attempt_generation: saved.completion_generation().unwrap(),
            },
            saved.completion().unwrap(),
            &worker_control,
            || {
                tx.send(()).unwrap();
                owner
                    .repository
                    .guard_ftp_attempt(&snapshot)
                    .map(Guard)
                    .map_err(|_| FtpReceiveError::ResumeBindingMismatch)
            },
        )
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let began = Instant::now();
    control.cancel();
    let elapsed = began.elapsed();
    let result = worker.join().unwrap();
    assert_eq!(result, Err(FtpReceiveError::ResumeBindingMismatch));
    assert_eq!(control.progress(), None);
    assert!(
        elapsed < Duration::from_secs(2),
        "cancel remained blocked for {elapsed:?}"
    );
    locker.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn damaged_or_missing_sqlite_completion_never_authorizes_reclaim_or_changes_files() {
    use ftp::FtpCompletionRequest;
    for mutation in [
        "UPDATE ftp_attempts SET completion_proof=x'00' WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET completion_generation='forged' WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET completion_version=9 WHERE task_id='ftp'",
        "UPDATE ftp_attempts SET completion_version=NULL,completion_proof=NULL,completion_generation=NULL,completion_bytes=NULL WHERE task_id='ftp'",
        "UPDATE tasks SET downloaded_bytes=7 WHERE id='ftp'",
    ] {
        let fixture = Fixture::new();
        let mut owner = core(fixture.db());
        create(&mut owner);
        let id = TaskId::from("ftp");
        let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
        let mut file = fixture.file();
        let directory = File::open(&fixture.0).unwrap();
        let (endpoint, source) = origin(false);
        let proof = ftp::receive_complete(
            endpoint,
            FtpCredentials::Anonymous,
            &mut file,
            &directory,
            FtpCompletionRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
            },
            &FtpTransferControl::default(),
        )
        .unwrap();
        source.join().unwrap();
        let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
        owner.drain_task_events();
        let db = rusqlite::Connection::open(fixture.db()).unwrap();
        db.execute_batch(mutation).unwrap();
        assert!(owner.load_ftp_attempt(&id).is_err(), "{mutation}");
        assert!(
            owner.claim_ftp_attempt(&id, Some(&saved)).is_err(),
            "{mutation}"
        );
        assert!(owner.drain_task_events().is_empty());
        assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"firstend");
        assert_eq!(
            db.query_row(
                "SELECT completion_seen FROM ftp_attempts WHERE task_id='ftp'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
}

#[test]
fn sqlite_claim_is_fenced_until_guarded_verification_decision() {
    use ftp::{FtpCompletionRequest, FtpReceiveError};
    use nexum_storage::ftp_resume::FtpAttemptGuard;
    use std::sync::mpsc;
    use std::time::Duration;
    struct ObservedGuard<'a> {
        _held: FtpAttemptGuard<'a>,
        control: FtpTransferControl,
        observed: mpsc::Sender<Option<Progress>>,
    }
    impl ftp::FtpCompletionGuard for ObservedGuard<'_> {
        fn release(self) -> Result<(), ftp::FtpReceiveError> {
            self.observed.send(self.control.progress()).unwrap();
            self._held
                .release()
                .map_err(|_| ftp::FtpReceiveError::ResumeBindingMismatch)
        }
    }
    let fixture = Fixture::new();
    let mut owner = core(fixture.db());
    let origin_record = create(&mut owner);
    let id = TaskId::from("ftp");
    let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    let directory = File::open(&fixture.0).unwrap();
    let (endpoint, source) = origin(false);
    let proof = ftp::receive_complete(
        endpoint,
        FtpCredentials::Anonymous,
        &mut file,
        &directory,
        FtpCompletionRequest {
            binding: attempt.binding(),
            attempt_generation: attempt.generation(),
        },
        &FtpTransferControl::default(),
    )
    .unwrap();
    source.join().unwrap();
    let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
    let snapshot = owner
        .repository
        .ftp_attempt(&origin_record)
        .unwrap()
        .unwrap();
    let mut contender = SqliteRepository::open(fixture.db()).unwrap();
    let (start_tx, start_rx) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let record = origin_record.clone();
    let previous = snapshot.clone();
    let worker = thread::spawn(move || {
        start_rx.recv().unwrap();
        entered_tx.send(()).unwrap();
        result_tx
            .send(contender.claim_ftp_attempt(&record, Some(&previous)))
            .unwrap();
    });
    let control = FtpTransferControl::default();
    let (observed_tx, observed_rx) = mpsc::channel();
    let result = ftp::verify_completion_with_guard(
        &mut file,
        &directory,
        FtpCompletionRequest {
            binding: saved.binding(),
            attempt_generation: saved.completion_generation().unwrap(),
        },
        saved.completion().unwrap(),
        &control,
        || {
            let held = owner
                .repository
                .guard_ftp_attempt(&snapshot)
                .map_err(|_| FtpReceiveError::ResumeBindingMismatch)?;
            start_tx.send(()).unwrap();
            entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(
                matches!(
                    result_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                    Err(nexum_storage::StorageError::Busy)
                ),
                "claim must reach SQLite and fail busy while guard is held"
            );
            Ok(ObservedGuard {
                _held: held,
                control: control.clone(),
                observed: observed_tx,
            })
        },
    );
    assert_eq!(result.unwrap(), Progress::new(8, Some(8)));
    assert_eq!(
        observed_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        None
    );
    worker.join().unwrap();
    let reclaimed = owner
        .repository
        .claim_ftp_attempt(&origin_record, Some(&snapshot))
        .unwrap();
    assert_ne!(reclaimed.generation, snapshot.generation);
    assert_eq!(reclaimed.completion, snapshot.completion);
}

#[test]
fn corrupted_or_unknown_engine_proof_is_retained_and_rejected_by_the_consumer() {
    for unknown in [false, true] {
        let fixture = Fixture::new();
        let mut owner = core(fixture.db());
        create(&mut owner);
        let id = TaskId::from("ftp");
        let attempt = owner.claim_ftp_attempt(&id, None).unwrap();
        let mut file = fixture.file();
        file.write_all(b"first").unwrap();
        let proof = proof(&mut file, &File::open(&fixture.0).unwrap(), &attempt, 5);
        let saved = owner.save_ftp_checkpoint(&attempt, &proof).unwrap();
        let bad = if unknown {
            String::from_utf8(proof.encode().unwrap())
                .unwrap()
                .replace("ftp-held-prefix/v1", "ftp-held-prefix/v9")
                .into_bytes()
        } else {
            b"corrupted-proof".to_vec()
        };
        let connection = rusqlite::Connection::open(fixture.db()).unwrap();
        connection
            .execute(
                "UPDATE ftp_attempts SET proof=?1 WHERE task_id='ftp'",
                [&bad],
            )
            .unwrap();
        owner.drain_task_events();
        assert!(owner.load_ftp_attempt(&id).is_err());
        assert!(owner.claim_ftp_attempt(&id, Some(&saved)).is_err());
        assert!(owner.drain_task_events().is_empty());
        assert_eq!(
            connection
                .query_row(
                    "SELECT proof FROM ftp_attempts WHERE task_id='ftp'",
                    [],
                    |row| row.get::<_, Vec<u8>>(0)
                )
                .unwrap(),
            bad
        );
        assert_eq!(
            owner.repository.get(&id).unwrap().unwrap().progress,
            Progress::new(5, Some(8))
        );
        assert_eq!(fs::read(fixture.0.join("partial")).unwrap(), b"first");
    }
}

#[test]
fn a_rejected_reclaim_retains_the_previous_generation_and_proof() {
    let fixture = Fixture::new();
    let mut owner = core(fixture.db());
    create(&mut owner);
    let id = TaskId::from("ftp");
    let first = owner.claim_ftp_attempt(&id, None).unwrap();
    let mut file = fixture.file();
    file.write_all(b"first").unwrap();
    let proof = proof(&mut file, &File::open(&fixture.0).unwrap(), &first, 5);
    let saved = owner.save_ftp_checkpoint(&first, &proof).unwrap();
    owner.drain_task_events();
    rusqlite::Connection::open(fixture.db()).unwrap().execute_batch(
        "CREATE TRIGGER reject_claim BEFORE UPDATE OF generation ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject claim'); END"
    ).unwrap();
    assert!(owner.claim_ftp_attempt(&id, Some(&saved)).is_err());
    let retained = owner.load_ftp_attempt(&id).unwrap().unwrap();
    assert_eq!(retained.generation(), saved.generation());
    assert_eq!(retained.revision(), saved.revision());
    assert_eq!(
        retained.proof().unwrap().encode().unwrap(),
        proof.encode().unwrap()
    );
    assert!(owner.drain_task_events().is_empty());
    assert_eq!(
        owner.repository.get(&id).unwrap().unwrap().progress,
        Progress::new(5, Some(8))
    );
}

struct RunningPrefix {
    fixture: Fixture,
    owner: Core<SqliteRepository>,
    attempt: FtpResumeAttempt,
    file: File,
    directory: File,
    id: TaskId,
}

impl RunningPrefix {
    fn new() -> Self {
        Self::with_checkpoint(b"abc", true)
    }

    fn with_checkpoint(prefix: &[u8], rearm: bool) -> Self {
        let fixture = Fixture::new();
        let mut owner = Core::with_repository(
            SchedulerConfig {
                max_concurrent_tasks: 1,
                ..Default::default()
            },
            SqliteRepository::open(fixture.db()).unwrap(),
        )
        .unwrap();
        let origin = create(&mut owner);
        let id = TaskId::from("ftp");
        owner
            .queue_task(&id, nexum_scheduler::Priority::NORMAL)
            .unwrap();
        assert!(owner.claim_queued(&id).unwrap());
        let binding = FtpResumeBinding {
            server_instance_id: owner.repository.instance_id().unwrap(),
            task_id: origin.task_id,
            operation_id: origin.operation_id,
            source_origin: origin.origin,
            command_path: origin.command_path,
            path_mode: FtpPathMode::LoginRelative,
            destination: origin.destination,
            credential: None,
        };
        let directory = File::open(&fixture.0).unwrap();
        let token = FtpStagingReservation::new(&binding, &directory, "partial")
            .unwrap()
            .encode()
            .unwrap();
        let reserved = owner
            .claim_ftp_attempt_with_staging_reservation(&id, None, token)
            .unwrap();
        let mut file = fixture.file();
        file.write_all(prefix).unwrap();
        let previous = proof(&mut file, &directory, &reserved, prefix.len() as u64);
        let held = owner.save_ftp_checkpoint(&reserved, &previous).unwrap();
        let attempt = if rearm {
            owner.rearm_ftp_attempt(&id, &held).unwrap()
        } else {
            held
        };
        std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0)).unwrap();
        file.write_all(&b"abcde"[prefix.len()..]).unwrap();
        owner
            .update_progress(&id, Progress::with_rate(5, Some(8), 3, Some(1)))
            .unwrap();
        owner.drain_task_events();
        owner.drain_scheduler_events();
        Self {
            fixture,
            owner,
            attempt,
            file,
            directory,
            id,
        }
    }

    fn synced(&mut self) -> nexum_core::ftp_resume::FtpPauseCheckpoint {
        self.attempt
            .checkpoint_joined_tail(
                &mut self.file,
                &self.directory,
                Progress::new(5, Some(8)),
                &FtpTransferControl::default(),
            )
            .unwrap()
    }

    fn stored(&self) -> nexum_storage::StoredTask {
        self.owner.repository.get(&self.id).unwrap().unwrap()
    }

    fn database(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.fixture.db()).unwrap()
    }
}

#[test]
fn joined_pause_commits_exact_proof_then_resume_checks_capacity_and_fences_owner() {
    use nexum_core::ftp_resume::FtpPauseCommit;
    use nexum_task::TaskState;
    let mut p = RunningPrefix::new();
    let synced = p.synced();
    let FtpPauseCommit::Paused(paused) = p.owner.pause_ftp_checkpoint(&synced).unwrap() else {
        panic!("expected a durable pause")
    };
    let task = p.stored();
    assert_eq!(task.state, TaskState::Paused);
    assert_eq!(task.progress, Progress::new(5, Some(8)));
    assert_eq!(p.owner.tasks.get(&p.id).unwrap().clone(), task.into_task());
    assert_eq!(p.owner.scheduler.active_len(), 0);
    assert_eq!(
        paused.staging_proof_generation(),
        Some(p.attempt.generation())
    );
    assert_eq!(
        paused.proof().unwrap().encode().unwrap(),
        synced.proof().encode().unwrap()
    );
    let other = TaskId::from("other");
    p.owner
        .create_task(
            other.clone(),
            DownloadSource::new("https://example.test/other"),
            Destination::new("other"),
        )
        .unwrap();
    p.owner
        .queue_task(&other, nexum_scheduler::Priority::NORMAL)
        .unwrap();
    assert!(p.owner.claim_queued(&other).unwrap());
    assert!(p.owner.resume_ftp_checkpoint(&paused).unwrap().is_none());
    assert_eq!(p.stored().state, TaskState::Paused);
    assert_eq!(
        p.owner
            .load_ftp_attempt(&p.id)
            .unwrap()
            .unwrap()
            .generation(),
        paused.generation()
    );
    p.owner.pause_task(&other).unwrap();
    let trigger = p.database();
    trigger.execute_batch("CREATE TRIGGER reject_resume BEFORE UPDATE OF state ON tasks WHEN NEW.state='downloading' BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
    assert!(p.owner.resume_ftp_checkpoint(&paused).is_err());
    assert_eq!(p.stored().state, TaskState::Paused);
    assert_eq!(
        p.owner
            .load_ftp_attempt(&p.id)
            .unwrap()
            .unwrap()
            .generation(),
        paused.generation()
    );
    assert_eq!(p.owner.scheduler.active_len(), 0);
    trigger.execute_batch("DROP TRIGGER reject_resume").unwrap();
    let active = p.owner.resume_ftp_checkpoint(&paused).unwrap().unwrap();
    assert_eq!(p.stored().state, TaskState::Downloading);
    assert_eq!(p.stored().progress, synced.proof().progress());
    assert_eq!(p.owner.scheduler.active_len(), 1);
    assert_ne!(active.generation(), paused.generation());
    assert_eq!(active.staging_owner_generation(), Some(active.generation()));
    assert_eq!(active.staging_proof_generation(), Some(paused.generation()));
    assert_eq!(
        active.proof().unwrap().encode().unwrap(),
        synced.proof().encode().unwrap()
    );
    assert!(p.owner.pause_ftp_checkpoint(&synced).is_err());
}

#[test]
fn joined_pause_rolls_back_then_settles_only_after_repair_with_old_generation() {
    use nexum_core::ftp_resume::FtpPauseCommit;
    use nexum_task::TaskState;
    let mut p = RunningPrefix::new();
    let synced = p.synced();
    let original = p.stored();
    let db = p.database();
    db.execute_batch("CREATE TRIGGER reject_pause BEFORE UPDATE OF state ON tasks BEGIN SELECT RAISE(ABORT,'reject'); END").unwrap();
    let FtpPauseCommit::RepairPrevious(receipt) = p.owner.pause_ftp_checkpoint(&synced).unwrap()
    else {
        panic!("expected old proof")
    };
    assert_eq!(receipt.attempt().generation(), p.attempt.generation());
    assert_eq!(p.stored(), original);
    assert_eq!(p.owner.scheduler.active_len(), 1);
    let stored = p.owner.load_ftp_attempt(&p.id).unwrap().unwrap();
    assert_eq!(stored.revision(), p.attempt.revision());
    assert_eq!(
        stored.proof().unwrap().encode().unwrap(),
        p.attempt.proof().unwrap().encode().unwrap()
    );
    assert!(p.owner.drain_task_events().is_empty());
    assert!(p.owner.drain_scheduler_events().is_empty());
    let wrong_parent = Fixture::new();
    assert!(matches!(
        receipt.repair_joined_tail(
            &mut p.file,
            &File::open(&wrong_parent.0).unwrap(),
            &FtpTransferControl::default()
        ),
        Err(FtpReceiveError::FileIdentityMismatch)
    ));
    assert_eq!(fs::read(p.fixture.0.join("partial")).unwrap(), b"abcde");
    assert_eq!(p.stored(), original);
    assert_eq!(p.owner.scheduler.active_len(), 1);
    let receipt = receipt
        .repair_joined_tail(&mut p.file, &p.directory, &FtpTransferControl::default())
        .unwrap();
    assert_eq!(fs::read(p.fixture.0.join("partial")).unwrap(), b"abc");
    assert!(p.owner.pause_ftp_at_repaired_checkpoint(&receipt).is_err());
    assert_eq!(p.owner.scheduler.active_len(), 1);
    assert_eq!(p.stored(), original);
    db.execute_batch("DROP TRIGGER reject_pause").unwrap();
    p.owner.pause_ftp_at_repaired_checkpoint(&receipt).unwrap();
    let task = p.stored();
    assert_eq!(task.state, TaskState::Paused);
    assert_eq!(task.progress, Progress::new(3, Some(8)));
    assert!(task.last_error.as_deref().unwrap().contains("checkpoint"));
    assert_eq!(p.owner.scheduler.active_len(), 0);
    let unchanged = p.owner.load_ftp_attempt(&p.id).unwrap().unwrap();
    assert_eq!(unchanged.revision(), stored.revision());
    assert_eq!(unchanged.generation(), stored.generation());
    assert_eq!(
        unchanged.staging_proof_generation(),
        stored.staging_proof_generation()
    );
    assert_eq!(
        unchanged.proof().unwrap().encode().unwrap(),
        stored.proof().unwrap().encode().unwrap()
    );
    let resumed = p.owner.resume_ftp_checkpoint(&unchanged).unwrap().unwrap();
    assert_ne!(resumed.generation(), unchanged.generation());
    assert_eq!(p.stored().last_error, None);
}

#[test]
fn joined_pause_reconciles_exact_durable_result_and_rejects_task_or_attempt_drift() {
    use nexum_core::ftp_resume::FtpPauseCommit;
    use nexum_task::TaskState;
    for drift in ["none", "error", "rate", "owner"] {
        let mut p = RunningPrefix::new();
        let synced = p.synced();
        // Commit through another owner of the same snapshot. The first Core models
        // a process that lost the commit acknowledgement and still holds the slot.
        let mut second = core(p.fixture.db());
        second.tasks = p.owner.tasks.clone();
        second.scheduler = p.owner.scheduler.clone();
        let FtpPauseCommit::Paused(paused) = second.pause_ftp_checkpoint(&synced).unwrap() else {
            panic!("second connection failed to pause")
        };
        match drift {
            "error" => p
                .database()
                .execute_batch("UPDATE tasks SET last_error='other owner'")
                .unwrap(),
            "rate" => p
                .database()
                .execute_batch("UPDATE tasks SET speed_bytes_per_second=9")
                .unwrap(),
            "owner" => {
                second.rearm_ftp_attempt(&p.id, &paused).unwrap();
            }
            _ => {}
        }
        let reconciled = p.owner.pause_ftp_checkpoint(&synced);
        if drift == "none" {
            assert!(matches!(reconciled.unwrap(), FtpPauseCommit::Paused(_)));
            assert_eq!(p.owner.tasks.get(&p.id).unwrap().state, TaskState::Paused);
            assert_eq!(p.owner.scheduler.active_len(), 0);
        } else {
            assert!(reconciled.is_err());
            assert_eq!(
                p.owner.tasks.get(&p.id).unwrap().state,
                TaskState::Downloading
            );
            assert_eq!(p.owner.scheduler.active_len(), 1);
            assert!(p.owner.drain_task_events().is_empty());
        }
    }
    let mut p = RunningPrefix::new();
    let synced = p.synced();
    p.database()
        .execute_batch("UPDATE tasks SET eta_seconds=777")
        .unwrap();
    assert!(p.owner.pause_ftp_checkpoint(&synced).is_err());
    assert_eq!(p.owner.scheduler.active_len(), 1);
    assert_eq!(
        p.owner.load_ftp_attempt(&p.id).unwrap().unwrap().revision(),
        p.attempt.revision()
    );
}

#[test]
fn joined_pause_rejects_a_proof_from_another_file_before_mutating_state() {
    let p = RunningPrefix::new();
    let mut wrong = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(p.fixture.0.join("unrelated"))
        .unwrap();
    wrong.write_all(b"abcde").unwrap();
    assert!(matches!(
        p.attempt.checkpoint_joined_tail(
            &mut wrong,
            &p.directory,
            Progress::new(5, Some(8)),
            &FtpTransferControl::default()
        ),
        Err(FtpReceiveError::FileIdentityMismatch)
    ));
    assert_eq!(p.owner.scheduler.active_len(), 1);
    let attempt = p.owner.load_ftp_attempt(&p.id).unwrap().unwrap();
    assert_eq!(attempt.revision(), p.attempt.revision());
}

#[test]
fn joined_pause_repair_receipt_rejects_a_task_updated_during_tail_repair() {
    use nexum_core::ftp_resume::FtpPauseCommit;
    let mut p = RunningPrefix::new();
    let synced = p.synced();
    let db = p.database();
    db.execute_batch("CREATE TRIGGER reject_pause BEFORE UPDATE OF state ON tasks BEGIN SELECT RAISE(ABORT,'reject'); END").unwrap();
    let FtpPauseCommit::RepairPrevious(receipt) = p.owner.pause_ftp_checkpoint(&synced).unwrap()
    else {
        panic!("expected old proof")
    };
    let receipt = receipt
        .repair_joined_tail(&mut p.file, &p.directory, &FtpTransferControl::default())
        .unwrap();
    db.execute_batch("DROP TRIGGER reject_pause").unwrap();
    p.owner
        .update_progress(&p.id, Progress::new(6, Some(8)))
        .unwrap();
    let updated = p.stored();
    assert!(p.owner.pause_ftp_at_repaired_checkpoint(&receipt).is_err());
    assert_eq!(p.stored(), updated);
    assert_eq!(p.owner.scheduler.active_len(), 1);
}

#[test]
fn queued_locator_claim_and_failed_worker_settlement_commit_only_at_the_current_owner() {
    use nexum_scheduler::Priority;
    use nexum_task::TaskState;
    let fixture = Fixture::new();
    let mut core = core(fixture.db());
    let origin = create(&mut core);
    let id = TaskId::from(origin.task_id.clone());
    let token = FtpStagingReservation::new(
        &core.ftp_binding_for_origin(&origin).unwrap(),
        &File::open(&fixture.0).unwrap(),
        "partial",
    )
    .unwrap();
    core.queue_task(&id, Priority::NORMAL).unwrap();
    let db = rusqlite::Connection::open(fixture.db()).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_start BEFORE UPDATE OF state ON tasks BEGIN SELECT RAISE(ABORT,'refuse'); END").unwrap();
    assert!(
        core.claim_queued_ftp_staging(&origin, None, &token)
            .is_err()
    );
    assert!(core.load_ftp_attempt(&id).unwrap().is_none());
    assert_eq!(core.tasks.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(core.scheduler.active_len(), 0);
    db.execute_batch("DROP TRIGGER refuse_start").unwrap();
    let claim = core
        .claim_queued_ftp_staging(&origin, None, &token)
        .unwrap()
        .unwrap();
    assert_eq!(core.tasks.get(&id).unwrap().state, TaskState::Downloading);
    assert_eq!(core.scheduler.active_len(), 1);
    let parent = File::open(&fixture.0).unwrap();
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(fixture.0.join("partial"))
        .unwrap();
    let initial = proof(&mut file, &parent, &claim, 0);
    let claim = core.save_ftp_checkpoint(&claim, &initial).unwrap();
    core.drain_scheduler_events();
    assert!(core.retry_ftp_staging(&claim).unwrap());
    assert!(!core.retry_ftp_staging(&claim).unwrap());
    assert_eq!(
        core.drain_scheduler_events(),
        vec![nexum_scheduler::SchedulerEvent::Retrying {
            task_id: id.clone(),
            attempt: 1
        }]
    );
    assert_eq!(core.scheduler.active_len(), 1);
    // A later durable owner invalidates a pending failure from this worker.
    core.repository
        .claim_ftp_attempt_with_locator(
            &origin,
            core.repository.ftp_attempt(&origin).unwrap().as_ref(),
            None,
        )
        .unwrap();
    assert!(core.retry_ftp_staging(&claim).is_err());
    assert!(core.fail_ftp_staging(&claim, "transfer stopped").is_err());
    assert!(core.drain_scheduler_events().is_empty());
    assert_eq!(core.scheduler.active_len(), 1);
    let current = core.load_ftp_attempt(&id).unwrap().unwrap();
    core.fail_ftp_staging(&current, "transfer stopped").unwrap();
    assert_eq!(
        core.drain_scheduler_events(),
        vec![nexum_scheduler::SchedulerEvent::Failed {
            task_id: id.clone()
        }]
    );
    assert_eq!(core.scheduler.active_len(), 0);
    assert_eq!(
        core.repository.get(&id).unwrap().unwrap().state,
        TaskState::Failed
    );
}

#[test]
fn queued_restart_claim_rolls_back_live_progress_to_its_held_proof() {
    use nexum_scheduler::Priority;
    let fixture = Fixture::new();
    let mut writer = core(fixture.db());
    let origin = create(&mut writer);
    let id = TaskId::from(origin.task_id.clone());
    let dir = File::open(&fixture.0).unwrap();
    let token = FtpStagingReservation::new(
        &writer.ftp_binding_for_origin(&origin).unwrap(),
        &dir,
        "partial",
    )
    .unwrap();
    writer.queue_task(&id, Priority::NORMAL).unwrap();
    let attempt = writer
        .claim_queued_ftp_staging(&origin, None, &token)
        .unwrap()
        .unwrap();
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(fixture.0.join("partial"))
        .unwrap();
    let proof = ftp::checkpoint(
        FtpCheckpointRequest {
            binding: attempt.binding(),
            attempt_generation: attempt.generation(),
            trusted_bytes: 0,
            total_bytes: None,
        },
        &mut file,
        &dir,
        &FtpTransferControl::default(),
    )
    .unwrap();
    writer.save_ftp_checkpoint(&attempt, &proof).unwrap();
    file.write_all(b"first").unwrap();
    drop(writer);
    let db = rusqlite::Connection::open(fixture.db()).unwrap();
    db.execute(
        "UPDATE tasks SET downloaded_bytes=5,total_bytes=8 WHERE id='ftp'",
        [],
    )
    .unwrap();
    let mut restarted = core(fixture.db());
    let recovered = restarted.recover_server_publications(|_| false).unwrap();
    let previous = recovered.prefix_candidates.first().unwrap().attempt();
    let claim = restarted
        .claim_queued_ftp_staging(&origin, Some(previous), &token)
        .unwrap()
        .unwrap();
    assert_ne!(claim.generation(), previous.generation());
    assert_eq!(claim.proof().unwrap().progress(), proof.progress());
    assert_eq!(restarted.tasks.get(&id).unwrap().progress, proof.progress());
    assert_eq!(
        restarted.repository.get(&id).unwrap().unwrap().progress,
        proof.progress()
    );
    assert_eq!(file.metadata().unwrap().len(), 5);
}

#[test]
fn joined_owner_repairs_its_own_last_durable_checkpoint_after_a_failed_pause() {
    use nexum_core::ftp_resume::FtpPauseCommit;
    for prefix in [b"".as_slice(), b"abc"] {
        let mut p = RunningPrefix::with_checkpoint(prefix, false);
        let synced = p.synced();
        p.database().execute_batch("CREATE TRIGGER reject_checkpoint BEFORE UPDATE OF proof ON ftp_attempts BEGIN SELECT RAISE(ABORT,'reject'); END").unwrap();
        let FtpPauseCommit::RepairPrevious(repair) = p.owner.pause_ftp_checkpoint(&synced).unwrap()
        else {
            panic!("expected old proof")
        };
        assert_eq!(
            repair.attempt().generation(),
            repair.attempt().proof().unwrap().attempt_generation()
        );
        let receipt = repair
            .repair_joined_tail(&mut p.file, &p.directory, &FtpTransferControl::default())
            .unwrap();
        p.owner.pause_ftp_at_repaired_checkpoint(&receipt).unwrap();
        assert_eq!(fs::read(p.fixture.0.join("partial")).unwrap(), prefix);
        assert_eq!(p.stored().state, nexum_task::TaskState::Paused);
        assert_eq!(p.stored().progress.downloaded_bytes, prefix.len() as u64);
        let saved = p.owner.load_ftp_attempt(&p.id).unwrap().unwrap();
        assert_eq!(
            saved.proof().unwrap().encode().unwrap(),
            p.attempt.proof().unwrap().encode().unwrap()
        );
        assert_eq!(saved.generation(), p.attempt.generation());
        assert_eq!(saved.revision(), p.attempt.revision());
    }
}

#[test]
fn joined_pause_never_blesses_changed_committed_bytes_on_the_same_file() {
    use std::io::{Seek, SeekFrom};
    for boundary in [3, 5] {
        let mut p = RunningPrefix::new();
        p.file.set_len(boundary).unwrap();
        p.file.seek(SeekFrom::Start(0)).unwrap();
        p.file.write_all(b"X").unwrap();
        assert!(matches!(
            p.attempt.checkpoint_joined_tail(
                &mut p.file,
                &p.directory,
                Progress::new(boundary, Some(8)),
                &FtpTransferControl::default()
            ),
            Err(FtpReceiveError::LocalPrefixMismatch)
        ));
        assert_eq!(p.owner.scheduler.active_len(), 1);
        assert_eq!(p.stored().state, nexum_task::TaskState::Downloading);
        assert_eq!(
            p.owner.load_ftp_attempt(&p.id).unwrap().unwrap().revision(),
            p.attempt.revision()
        );
    }
}

#[test]
fn ftp_staging_progress_checks_task_owner_and_sqlite_before_replacing_live_progress() {
    let mut p = RunningPrefix::new();
    let db = p.database();
    let repair = p.attempt.proof().unwrap().progress();
    let before = p.stored();
    db.execute_batch("CREATE TRIGGER interfere AFTER UPDATE OF downloaded_bytes ON tasks BEGIN UPDATE tasks SET downloaded_bytes=4 WHERE id=NEW.id; END").unwrap();
    assert!(
        p.owner
            .update_ftp_staging_progress(&p.attempt, &repair)
            .is_err()
    );
    assert_eq!(p.stored(), before);
    assert_eq!(p.owner.tasks.get(&p.id).unwrap().progress, before.progress);
    assert!(p.owner.drain_task_events().is_empty());
    db.execute_batch("DROP TRIGGER interfere").unwrap();
    p.owner
        .update_ftp_staging_progress(&p.attempt, &repair)
        .unwrap();
    assert_eq!(p.stored().progress, repair);
    assert_eq!(p.owner.tasks.get(&p.id).unwrap().progress, repair);

    p.owner.rearm_ftp_attempt(&p.id, &p.attempt).unwrap();
    assert!(
        p.owner
            .update_ftp_staging_progress(&p.attempt, &before.progress)
            .is_err()
    );
    assert_eq!(p.stored().progress, repair);
}

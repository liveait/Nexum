//! Produce real Engine/Core publication evidence in a private test directory.
#[path = "../../../../crates/core/tests/support/ftp_server.rs"]
mod ftp_server;

use nexum_core::{
    Core,
    ftp_publication::FtpProtectionCatalog,
    ftp_resume::FtpResumeAttempt,
    nexum_domain::{Destination, DownloadSource, TaskId},
    nexum_engine::ftp::{self, FtpCompletionRequest, FtpCredentials, FtpTransferControl},
    nexum_scheduler::{Priority, SchedulerConfig},
    nexum_storage::{
        SqliteRepository,
        origin::{OriginRecord, Reservation, random_id},
    },
    nexum_task::DownloadTask,
};
use std::{fs::File, net::SocketAddr, path::Path};
type Owner = Core<SqliteRepository>;
fn id() -> TaskId {
    "ftp".into()
}
fn create(owner: &mut Owner, destination: &Path, endpoint: SocketAddr) -> OriginRecord {
    let origin = format!("ftp://{endpoint}");
    let record = OriginRecord {
        version: 1,
        task_id: id().as_str().into(),
        destination: destination.to_str().unwrap().into(),
        canonical_url: format!("{origin}/pub/a.bin"),
        origin,
        command_path: "pub/a.bin".into(),
        path_mode: "login_relative".into(),
        security: "plain".into(),
        authenticated: false,
        operation_id: random_id().unwrap(),
        credential: None,
    };
    assert_eq!(
        owner.repository.reserve_origin(&record).unwrap(),
        Reservation::New
    );
    owner
        .repository
        .activate_origin(
            &record,
            DownloadTask::new(
                id(),
                DownloadSource::new(&record.canonical_url),
                Destination::new(&record.destination),
            )
            .into(),
        )
        .unwrap();
    record
}
fn receive(
    owner: &mut Owner,
    destination: &Path,
    leaf: &str,
    endpoint: SocketAddr,
) -> FtpResumeAttempt {
    create(owner, destination, endpoint);
    owner.recover().unwrap();
    owner.queue_task(&id(), Priority::NORMAL).unwrap();
    assert!(owner.claim_queued(&id()).unwrap());
    let attempt = owner.claim_ftp_attempt(&id(), None).unwrap();
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(destination.with_file_name(leaf))
        .unwrap();
    let dir = File::open(destination.parent().unwrap()).unwrap();
    let source: SocketAddr = attempt
        .binding()
        .source_origin
        .strip_prefix("ftp://")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(source, endpoint);
    let proof = ftp::receive_complete(
        source,
        FtpCredentials::Anonymous,
        &mut file,
        &dir,
        FtpCompletionRequest {
            binding: attempt.binding(),
            attempt_generation: attempt.generation(),
        },
        &FtpTransferControl::default(),
    )
    .unwrap();
    let saved = owner.save_ftp_completion(&attempt, &proof).unwrap();
    assert_eq!(saved.completion_generation(), Some(attempt.generation()));
    owner.drain_task_events();
    owner.drain_scheduler_events();
    saved
}

pub fn prepare(database: &Path, destination: &Path, leaf: &str) -> (FtpProtectionCatalog, String) {
    seed(database, destination, leaf, false)
}

pub fn seed(
    database: &Path,
    destination: &Path,
    leaf: &str,
    completed: bool,
) -> (FtpProtectionCatalog, String) {
    let destination = destination
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap()
        .join(destination.file_name().unwrap());
    let mut owner = Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(database).unwrap(),
    )
    .unwrap();
    let (endpoint, server) = ftp_server::origin(false);
    let attempt = receive(&mut owner, &destination, leaf, endpoint);
    server.join().unwrap();
    let file = File::open(destination.with_file_name(leaf)).unwrap();
    let dir = File::open(destination.parent().unwrap()).unwrap();
    let prepared = owner
        .prepare_ftp_publication(&attempt, &file, &dir, leaf)
        .unwrap();
    if completed {
        let published = owner
            .publish_ftp_completion(&prepared, &dir, &FtpTransferControl::default())
            .unwrap();
        owner.complete_ftp_publication(&published).unwrap();
    }
    drop(owner);
    let mut owner = Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(database).unwrap(),
    )
    .unwrap();
    let recovery = owner.recover_server_publications(|_| false).unwrap();
    (recovery.protections, attempt.binding().operation_id.clone())
}

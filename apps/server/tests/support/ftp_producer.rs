//! Produce real Engine/Core publication evidence in a private test directory.
#[path = "../../../../crates/core/tests/support/ftp_server.rs"]
pub(super) mod ftp_server;

use nexum_core::{
    Core,
    ftp_publication::PreparedFtpPublication,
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
pub(super) type Owner = Core<SqliteRepository>;
pub(super) fn create(
    id: &TaskId,
    owner: &mut Owner,
    destination: &Path,
    endpoint: SocketAddr,
) -> OriginRecord {
    let origin = format!("ftp://{endpoint}");
    let record = OriginRecord {
        version: 1,
        task_id: id.as_str().into(),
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
                id.clone(),
                DownloadSource::new(&record.canonical_url),
                Destination::new(&record.destination),
            )
            .into(),
        )
        .unwrap();
    record
}
pub(super) fn receive(
    id: &TaskId,
    owner: &mut Owner,
    destination: &Path,
    leaf: &str,
    endpoint: SocketAddr,
) -> FtpResumeAttempt {
    receive_inner(id, owner, destination, leaf, endpoint, false)
}

pub(super) fn receive_with_locator(
    id: &TaskId,
    owner: &mut Owner,
    destination: &Path,
    leaf: &str,
    endpoint: SocketAddr,
) -> FtpResumeAttempt {
    receive_inner(id, owner, destination, leaf, endpoint, true)
}

fn receive_inner(
    id: &TaskId,
    owner: &mut Owner,
    destination: &Path,
    leaf: &str,
    endpoint: SocketAddr,
    with_locator: bool,
) -> FtpResumeAttempt {
    let origin = create(id, owner, destination, endpoint);
    owner.recover().unwrap();
    owner.queue_task(id, Priority::NORMAL).unwrap();
    assert!(owner.claim_queued(id).unwrap());

    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(destination.with_file_name(leaf))
        .unwrap();
    let dir = File::open(destination.parent().unwrap()).unwrap();
    let attempt = if with_locator {
        let binding = ftp::FtpResumeBinding {
            server_instance_id: owner.repository.instance_id().unwrap(),
            task_id: origin.task_id,
            operation_id: origin.operation_id,
            source_origin: origin.origin,
            command_path: origin.command_path,
            path_mode: ftp::FtpPathMode::LoginRelative,
            destination: origin.destination,
            credential: None,
        };
        let token = ftp::FtpStagingReservation::new(&binding, &dir, leaf).unwrap();
        let attempt = owner
            .claim_ftp_attempt_with_staging_reservation(id, None, token.encode().unwrap())
            .unwrap();
        let initial = ftp::checkpoint(
            ftp::FtpCheckpointRequest {
                binding: &binding,
                attempt_generation: attempt.generation(),
                trusted_bytes: 0,
                total_bytes: None,
            },
            &mut file,
            &dir,
            &FtpTransferControl::default(),
        )
        .unwrap();
        owner.save_ftp_checkpoint(&attempt, &initial).unwrap()
    } else {
        owner.claim_ftp_attempt(id, None).unwrap()
    };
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

pub(super) fn with_prepared<T>(
    database: &Path,
    destination: &Path,
    leaf: &str,
    id: &TaskId,
    endpoint: SocketAddr,
    action: impl FnOnce(&mut Owner, &PreparedFtpPublication, &File) -> T,
) -> (String, T) {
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
    let attempt = receive(id, &mut owner, &destination, leaf, endpoint);
    let file = File::open(destination.with_file_name(leaf)).unwrap();
    let dir = File::open(destination.parent().unwrap()).unwrap();
    let prepared = owner
        .prepare_ftp_publication(&attempt, &file, &dir, leaf)
        .unwrap();
    (
        attempt.binding().operation_id.clone(),
        action(&mut owner, &prepared, &dir),
    )
}

//! Produce real Engine/Core publication evidence in a private test directory.
use crate::ftp_producer as producer;
use nexum_core::{
    Core, ftp_publication::FtpProtectionCatalog, nexum_engine::ftp::FtpTransferControl,
    nexum_scheduler::SchedulerConfig, nexum_storage::SqliteRepository,
};
use std::path::Path;

pub fn prepare(database: &Path, destination: &Path, leaf: &str) -> (FtpProtectionCatalog, String) {
    seed(database, destination, leaf, false)
}

pub fn seed(
    database: &Path,
    destination: &Path,
    leaf: &str,
    completed: bool,
) -> (FtpProtectionCatalog, String) {
    let (endpoint, server) = producer::ftp_server::origin(false);
    let (operation, ()) = producer::with_prepared(
        database,
        destination,
        leaf,
        &"ftp".into(),
        endpoint,
        |owner, prepared, dir| {
            if completed {
                let published = owner
                    .publish_ftp_completion(prepared, dir, &FtpTransferControl::default())
                    .unwrap();
                owner.complete_ftp_publication(&published).unwrap();
            }
        },
    );
    server.join().unwrap();
    let mut owner = Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(database).unwrap(),
    )
    .unwrap();
    let recovery = owner.recover_server_publications(|_| false).unwrap();
    (recovery.protections, operation)
}

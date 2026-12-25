//! Gate A: a piece-completion storage failure must not be reported as a finished download.
//!
//! Upstream librqbit 9.1.0 logs the error from `TorrentStorage::on_piece_completed` and
//! carries on, so the engine still completes. This test reproduces that, then shows the
//! wrapper's completion gate refusing the result.

use std::sync::Arc;
use std::time::Duration;

use nexum_librqbit_qualification::fixture::Seeder;
use nexum_librqbit_qualification::gate::CompletionGate;
use nexum_librqbit_qualification::owner::{OwnerEvent, TransferOwner, TransferStart};
use nexum_librqbit_qualification::storage::{GuardedStorageFactory, WriteGate};

const INJECTED: &str = "injected piece-completion storage failure";

/// Generous: the fixture is small, but transfer timing is not something to race.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(180);

#[test]
fn piece_completion_error_blocks_completion() {
    let seeder = Seeder::start().expect("seeder starts");

    let writes = Arc::new(WriteGate::new());
    writes.arm();
    let factory = Arc::new(GuardedStorageFactory::new(
        Arc::new(CompletionGate::new()),
        writes.clone(),
    ));
    *factory.injected_failure().lock().expect("injection lock") = Some(INJECTED.to_owned());

    let output = tempfile::tempdir().expect("output dir");
    let (owner, events) = TransferOwner::start(
        TransferStart {
            output_dir: output.path().to_path_buf(),
            torrent_bytes: seeder.torrent_bytes(),
            initial_peers: vec![seeder.addr],
            factory: factory.clone(),
        },
        writes.clone(),
    )
    .expect("transfer owner starts");

    let gate = factory.gate();

    assert!(
        matches!(
            events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Started)
        ),
        "transfer should start"
    );
    assert!(
        matches!(
            events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Completed)
        ),
        "upstream should report the transfer as completed"
    );

    let report = owner.stop_and_join().expect("owner should stop and join");

    // The defect, observed: upstream reported completion even though a durable write failed.
    assert!(
        report.completed_before_stop,
        "expected upstream to report completion despite the swallowed storage error"
    );

    // The barrier: the wrapper refuses that result.
    let failure = gate
        .failure()
        .expect("the piece-completion failure should have been latched");
    assert!(
        failure.message.contains(INJECTED),
        "latched cause should name the injected failure, got: {}",
        failure.message
    );

    let verdict = gate
        .completion_verdict()
        .expect_err("a latched piece-completion failure must block completion");
    assert!(
        verdict.to_string().contains(INJECTED),
        "verdict should carry the cause, got: {verdict}"
    );

    // And nothing was left writing behind the barrier.
    assert_eq!(report.active_when_quiet, 0);
    assert_eq!(report.entered_at_quiet, writes.entered());
}

/// The control: with no injected failure the same path completes and the gate stays clean.
/// Without this, the test above could pass for the wrong reason.
#[test]
fn clean_transfer_allows_completion() {
    let seeder = Seeder::start().expect("seeder starts");

    let writes = Arc::new(WriteGate::new());
    writes.arm();
    let factory = Arc::new(GuardedStorageFactory::new(
        Arc::new(CompletionGate::new()),
        writes.clone(),
    ));

    let output = tempfile::tempdir().expect("output dir");
    let (owner, events) = TransferOwner::start(
        TransferStart {
            output_dir: output.path().to_path_buf(),
            torrent_bytes: seeder.torrent_bytes(),
            initial_peers: vec![seeder.addr],
            factory: factory.clone(),
        },
        writes.clone(),
    )
    .expect("transfer owner starts");

    assert!(
        matches!(
            events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Started)
        ),
        "transfer should start"
    );
    assert!(
        matches!(
            events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Completed)
        ),
        "clean transfer should complete"
    );

    let report = owner.stop_and_join().expect("owner should stop and join");
    assert!(report.completed_before_stop);
    assert!(
        factory.gate().is_clean(),
        "no storage failure should have been latched"
    );
    factory
        .gate()
        .completion_verdict()
        .expect("clean gate allows completion");

    // The transfer really moved bytes, so the barrier was not trivially satisfied.
    assert!(
        writes.entered() > 0,
        "a completed transfer should have written pieces"
    );
    assert_eq!(report.active_when_quiet, 0);
}

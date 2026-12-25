//! Gate B: stopping a transfer must not report done while a worker is still writing.
//!
//! Upstream `Session::stop` cancels, sleeps one second and returns without joining anything
//! (`src/session.rs`). This test parks a storage write, runs the stop sequence, and shows:
//!
//! * `Session::stop` returns while the write is still in flight — the defect;
//! * the wrapper's join does not return until the write finishes — the barrier;
//! * nothing writes after quiescence;
//! * the seeder is untouched, and a fresh owner still downloads the correct payload.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexum_librqbit_qualification::fixture::{self, Seeder};
use nexum_librqbit_qualification::gate::CompletionGate;
use nexum_librqbit_qualification::owner::{OwnerEvent, TransferOwner, TransferStart};
use nexum_librqbit_qualification::storage::{GuardedStorageFactory, WriteGate};

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to wait for a parked write to appear before calling it a failure.
const PARK_TIMEOUT: Duration = Duration::from_secs(120);

/// Gives the owner thread a chance to reach the barrier before asserting it is still there.
const BARRIER_SETTLE: Duration = Duration::from_millis(250);

#[test]
fn stop_does_not_return_until_writers_are_joined() {
    let seeder = Seeder::start().expect("seeder starts");

    let writes = Arc::new(WriteGate::new());
    writes.arm();
    writes.close();

    let factory = Arc::new(GuardedStorageFactory::new(
        Arc::new(CompletionGate::new()),
        writes.clone(),
    ));
    let gate = factory.gate();

    let output = tempfile::tempdir().expect("output dir");
    let (owner, events) = TransferOwner::start(
        TransferStart {
            output_dir: output.path().to_path_buf(),
            torrent_bytes: seeder.torrent_bytes(),
            initial_peers: vec![seeder.addr],
            factory,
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

    // Wait for a real piece write to park on the closed gate.
    let parked_deadline = Instant::now() + PARK_TIMEOUT;
    while writes.parked() == 0 {
        assert!(
            Instant::now() < parked_deadline,
            "no write parked; entered={} active={}",
            writes.entered(),
            writes.active()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Stop from another thread: the barrier is supposed to hold this call open.
    let joining = std::thread::Builder::new()
        .name("qual-gate-b-join".to_owned())
        .spawn(move || owner.stop_and_join())
        .expect("spawning join thread");

    let stop_event = events
        .recv_timeout(TRANSFER_TIMEOUT)
        .expect("stop sequence should report");
    let (active_when_stop_returned, stop_elapsed) = match stop_event {
        OwnerEvent::StopReturned { active, elapsed } => (active, elapsed),
        other => panic!("expected StopReturned, got {other:?}"),
    };

    // The defect, observed: stop returned with a durable write still running.
    assert!(
        active_when_stop_returned >= 1,
        "expected Session::stop to return with a write in flight, got {active_when_stop_returned}"
    );
    assert!(
        stop_elapsed < Duration::from_secs(30),
        "stop should not have waited for the writer; took {stop_elapsed:?}"
    );

    // The barrier: the join is still open while that write is parked.
    std::thread::sleep(BARRIER_SETTLE);
    assert!(
        !joining.is_finished(),
        "stop_and_join returned while a write was still parked"
    );
    assert_eq!(writes.parked(), 1, "the write should still be parked");

    // Let it finish; the join must now be able to return.
    writes.release();

    // The barrier ran, and it ran over real work: it saw a write in flight when it started
    // waiting, rather than returning immediately over an already-quiet store. Asserted on the
    // event so it is checked against the barrier's own report, not inferred from the outcome.
    let barrier = events.recv_timeout(TRANSFER_TIMEOUT).unwrap_or_else(|e| {
        panic!("the barrier never reported returning ({e}); quiescence was not observed")
    });
    let active_at_barrier_start = match barrier {
        OwnerEvent::BarrierReturned { active_at_start } => active_at_start,
        other => panic!("expected BarrierReturned, got {other:?}"),
    };
    assert!(
        active_at_barrier_start >= 1,
        "the barrier started waiting over an idle store; it never waited for anything"
    );

    let report = joining
        .join()
        .expect("join thread panicked")
        .expect("owner should stop and join once quiet");

    assert_eq!(
        report.active_at_barrier_start, active_at_barrier_start,
        "the report and the barrier event should agree on what was in flight"
    );
    assert_eq!(
        report.active_when_quiet, 0,
        "storage should be quiet when the barrier returns"
    );
    assert_eq!(
        report.entered_at_quiet,
        writes.entered(),
        "no write should have started after quiescence"
    );
    assert_eq!(writes.active(), 0);

    // A stopped transfer is not a completed one, and nothing was claimed as complete.
    assert!(
        !report.completed_before_stop,
        "a stopped transfer must not report completion"
    );
    assert!(
        gate.is_clean(),
        "a stopped transfer should not have latched a piece-completion failure"
    );

    // The seeder survived, and a fresh owner still gets the right bytes.
    let verified = tempfile::tempdir().expect("second output dir");
    let clean_writes = Arc::new(WriteGate::new());
    clean_writes.arm();
    let clean_factory = Arc::new(GuardedStorageFactory::new(
        Arc::new(CompletionGate::new()),
        clean_writes.clone(),
    ));
    let (second, second_events) = TransferOwner::start(
        TransferStart {
            output_dir: verified.path().to_path_buf(),
            torrent_bytes: seeder.torrent_bytes(),
            initial_peers: vec![seeder.addr],
            factory: clean_factory.clone(),
        },
        clean_writes.clone(),
    )
    .expect("second transfer owner starts");

    assert!(
        matches!(
            second_events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Started)
        ),
        "second transfer should start"
    );
    assert!(
        matches!(
            second_events.recv_timeout(TRANSFER_TIMEOUT),
            Ok(OwnerEvent::Completed)
        ),
        "second transfer should complete"
    );
    let second_report = second.stop_and_join().expect("second owner joins");
    assert!(second_report.completed_before_stop);
    assert!(clean_factory.gate().is_clean());

    assert_payload_matches(verified.path(), "second transfer output");
}

/// Walks `dir` and asserts every fixture file is present with exactly the expected bytes.
fn assert_payload_matches(dir: &Path, what: &str) {
    let mut found = BTreeMap::new();
    collect_files(dir, &mut found);

    assert!(
        !found.is_empty(),
        "{what}: no files were written under {}",
        dir.display()
    );
    for relative in fixture::FILES {
        let name = Path::new(relative)
            .file_name()
            .and_then(|n| n.to_str())
            .expect("fixture file names are valid UTF-8");
        let actual = found.get(name).unwrap_or_else(|| {
            panic!(
                "{what}: {} is missing from the output",
                Path::new(relative).display()
            )
        });
        let expected = fixture::expected_bytes(relative);
        assert_eq!(
            actual.len(),
            expected.len(),
            "{what}: {} length differs",
            Path::new(relative).display()
        );
        assert_eq!(
            actual.as_slice(),
            expected.as_slice(),
            "{what}: {} content differs from the source",
            Path::new(relative).display()
        );
    }
}

fn collect_files(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                out.insert(name.to_owned(), bytes);
            }
        }
    }
}

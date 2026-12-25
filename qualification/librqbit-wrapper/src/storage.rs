//! Storage that reports what upstream hides, and that the harness can hold still.
//!
//! [`GuardedStorage`] delegates to librqbit's own filesystem storage and adds two things:
//!
//! * every piece-completion outcome is reported to a [`CompletionGate`], so a failure the
//!   engine discards is still recorded here;
//! * every write passes through a [`WriteGate`], which lets a test park one write mid-flight
//!   and count what is still in flight — the observation the quiescence barrier needs.

use std::io::IoSlice;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use anyhow::Context;
use librqbit::storage::filesystem::FilesystemStorage;
use librqbit::storage::{StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};
use librqbit_core::lengths::ValidPieceIndex;

use crate::gate::CompletionGate;

/// What the quiescence barrier needs to observe: how many writes are in flight, and the
/// ability to park one of them on purpose.
///
/// Writes are synchronous inside librqbit's blocking pool, so this uses `std` primitives
/// rather than Tokio's.
#[derive(Default)]
pub struct WriteGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    /// When false, writes pass straight through and nothing parks.
    gating: bool,
    /// While gating, writes park until this becomes true again.
    open: bool,
    /// Writes currently inside [`WriteGate::enter`], parked or not.
    active: usize,
    /// Writes parked on the condvar right now.
    parked: usize,
    /// Cumulative writes that entered.
    entered: usize,
    /// Cumulative writes that finished.
    finished: usize,
}

impl WriteGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts gating and leaves writes open, so arming alone does not stall a transfer.
    pub fn arm(&self) {
        let mut state = self.lock();
        state.gating = true;
        state.open = true;
        self.changed.notify_all();
    }

    /// Closes the gate: writes that arrive now park until [`WriteGate::release`].
    pub fn close(&self) {
        let mut state = self.lock();
        state.open = false;
        self.changed.notify_all();
    }

    /// Reopens the gate and wakes whatever was parked.
    pub fn release(&self) {
        let mut state = self.lock();
        state.open = true;
        self.changed.notify_all();
    }

    /// Marks a write as in flight, parking here when the gate is closed.
    ///
    /// The increment happens *before* the wait so an observer can never miss a write that is
    /// about to block, which is the whole point of counting.
    pub fn enter(&self) {
        let mut state = self.lock();
        state.entered += 1;
        state.active += 1;
        self.changed.notify_all();

        if state.gating && !state.open {
            state.parked += 1;
            self.changed.notify_all();
            while state.gating && !state.open {
                state = self
                    .changed
                    .wait(state)
                    .expect("write gate condvar not poisoned");
            }
            state.parked -= 1;
        }
    }

    /// Marks a write as finished and wakes quiescence waiters.
    pub fn exit(&self) {
        let mut state = self.lock();
        state.active = state.active.saturating_sub(1);
        state.finished += 1;
        self.changed.notify_all();
    }

    /// Writes in flight right now.
    pub fn active(&self) -> usize {
        self.lock().active
    }

    /// Writes parked on the gate right now.
    pub fn parked(&self) -> usize {
        self.lock().parked
    }

    /// Cumulative writes that entered.
    pub fn entered(&self) -> usize {
        self.lock().entered
    }

    /// Cumulative writes that finished.
    pub fn finished(&self) -> usize {
        self.lock().finished
    }

    /// Waits until no write is in flight, or `timeout` elapses.
    ///
    /// Returns the number still active, so a caller can tell "quiet" from "gave up waiting".
    /// Uses `std` timing because storage callbacks are synchronous and this must work with
    /// no Tokio runtime in scope.
    pub fn wait_until_quiet(&self, timeout: std::time::Duration) -> usize {
        let mut state = self.lock();
        let deadline = std::time::Instant::now() + timeout;
        while state.active > 0 {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, remaining)
                .expect("write gate condvar not poisoned");
            state = next;
        }
        state.active
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// `TorrentStorage` over librqbit's filesystem storage, reporting piece-completion outcomes
/// to a [`CompletionGate`] and routing writes through a [`WriteGate`].
pub struct GuardedStorage {
    delegate: Mutex<Option<FilesystemStorage>>,
    gate: Arc<CompletionGate>,
    writes: Arc<WriteGate>,
    /// When set, the next piece completion fails with this message instead of succeeding.
    /// Shared so a replacement storage from `take` keeps the same injection.
    injected_failure: Arc<Mutex<Option<String>>>,
}

impl GuardedStorage {
    fn new(
        delegate: FilesystemStorage,
        gate: Arc<CompletionGate>,
        writes: Arc<WriteGate>,
        injected_failure: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            delegate: Mutex::new(Some(delegate)),
            gate,
            writes,
            injected_failure,
        }
    }

    fn with_delegate<R>(
        &self,
        what: &str,
        f: impl FnOnce(&FilesystemStorage) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let guard = self
            .delegate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let delegate = guard
            .as_ref()
            .with_context(|| format!("{what}: storage was taken and no delegate remains"))?;
        f(delegate)
    }
}

impl TorrentStorage for GuardedStorage {
    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.with_delegate("pread_exact", |d| d.pread_exact(file_id, offset, buf))
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        // Counted around the whole call, including the park, so an in-flight write is
        // visible to the quiescence barrier even while it is blocked.
        self.writes.enter();
        let result = self.with_delegate("pwrite_all", |d| d.pwrite_all(file_id, offset, buf));
        self.writes.exit();
        result
    }

    fn pwrite_all_vectored(
        &self,
        file_id: usize,
        offset: u64,
        bufs: [IoSlice<'_>; 2],
    ) -> anyhow::Result<usize> {
        self.writes.enter();
        let result = self.with_delegate("pwrite_all_vectored", |d| {
            d.pwrite_all_vectored(file_id, offset, bufs)
        });
        self.writes.exit();
        result
    }

    fn remove_file(&self, file_id: usize, filename: &Path) -> anyhow::Result<()> {
        self.with_delegate("remove_file", |d| d.remove_file(file_id, filename))
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        self.with_delegate("remove_directory_if_empty", |d| {
            d.remove_directory_if_empty(path)
        })
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        self.with_delegate("ensure_file_length", |d| {
            d.ensure_file_length(file_id, length)
        })
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        // Pause semantics: hand the live delegate to a fresh storage and leave this one a
        // dummy, so nothing writes through a paused torrent.
        let taken = {
            let mut guard = self
                .delegate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take().context("storage already taken")?
        };
        Ok(Box::new(GuardedStorage::new(
            taken,
            self.gate.clone(),
            self.writes.clone(),
            self.injected_failure.clone(),
        )))
    }

    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let mut guard = self
            .delegate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .context("init: storage was taken")?
            .init(shared, metadata)
    }

    fn on_piece_completed(&self, piece_index: ValidPieceIndex) -> anyhow::Result<()> {
        let observed = self.delegate_on_piece_completed(piece_index);

        let injected = self
            .injected_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(message) = injected {
            let error = anyhow::anyhow!("{message}");
            self.gate.latch(piece_index.get(), &error);
            return Err(error);
        }

        if let Err(error) = &observed {
            self.gate.latch(piece_index.get(), error);
        }
        observed
    }
}

impl GuardedStorage {
    fn delegate_on_piece_completed(&self, piece_index: ValidPieceIndex) -> anyhow::Result<()> {
        let guard = self
            .delegate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(delegate) => delegate.on_piece_completed(piece_index),
            None => Ok(()),
        }
    }
}

/// Builds a [`GuardedStorage`] per torrent, sharing one gate and one write counter.
#[derive(Clone)]
pub struct GuardedStorageFactory {
    gate: Arc<CompletionGate>,
    writes: Arc<WriteGate>,
    injected_failure: Arc<Mutex<Option<String>>>,
}

impl GuardedStorageFactory {
    #[must_use]
    pub fn new(gate: Arc<CompletionGate>, writes: Arc<WriteGate>) -> Self {
        Self {
            gate,
            writes,
            injected_failure: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn gate(&self) -> Arc<CompletionGate> {
        self.gate.clone()
    }

    #[must_use]
    pub fn writes(&self) -> Arc<WriteGate> {
        self.writes.clone()
    }

    /// Shared handle for arming the injected piece-completion failure.
    #[must_use]
    pub fn injected_failure(&self) -> Arc<Mutex<Option<String>>> {
        self.injected_failure.clone()
    }
}

impl StorageFactory for GuardedStorageFactory {
    type Storage = GuardedStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<GuardedStorage> {
        let delegate = librqbit::storage::filesystem::FilesystemStorageFactory::default()
            .create(shared, metadata)?;
        Ok(GuardedStorage::new(
            delegate,
            self.gate.clone(),
            self.writes.clone(),
            self.injected_failure.clone(),
        ))
    }

    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        // `boxed` consumes its receiver, and the trait only hands us a shared reference.
        self.clone().boxed()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::WriteGate;

    /// An idle gate is quiet at once, so the barrier never blocks a clean shutdown.
    #[test]
    fn idle_gate_is_immediately_quiet() {
        let gate = WriteGate::new();
        gate.arm();

        assert_eq!(gate.wait_until_quiet(Duration::from_secs(5)), 0);
        assert_eq!(gate.active(), 0);
    }

    /// The barrier waits: it does not return over a write that is still in flight.
    #[test]
    fn barrier_waits_for_an_in_flight_write() {
        let gate = Arc::new(WriteGate::new());
        gate.arm();
        gate.close();

        let waiting = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                gate.enter();
                gate.exit();
            })
        };
        wait_until_parked(&gate);

        let waiter = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || gate.wait_until_quiet(Duration::from_secs(30)))
        };
        // Nothing can lower the active count before the release below, so once the waiter has
        // had a moment to run it must still be waiting. Without this the assertion would only
        // show that a thread had not been polled yet.
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !waiter.is_finished(),
            "the barrier returned over a parked write"
        );

        gate.release();
        waiting.join().expect("write thread panicked");

        assert_eq!(
            waiter.join().expect("waiter thread panicked"),
            0,
            "the barrier should report quiet once the write finished"
        );
        assert_eq!(gate.active(), 0);
    }

    /// A write that never finishes makes the barrier report failure instead of hanging.
    ///
    /// This is the property the barrier adds over letting the runtime's own teardown wait:
    /// that wait has no deadline and no way to say no.
    #[test]
    fn barrier_reports_failure_rather_than_hanging() {
        let gate = Arc::new(WriteGate::new());
        gate.arm();
        gate.close();

        let stuck = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                gate.enter();
                gate.exit();
            })
        };
        wait_until_parked(&gate);

        let started = std::time::Instant::now();
        let still_active = gate.wait_until_quiet(Duration::from_millis(200));
        let elapsed = started.elapsed();

        assert_eq!(still_active, 1, "the parked write should still be counted");
        assert!(
            elapsed < Duration::from_secs(5),
            "the barrier should give up on its own, took {elapsed:?}"
        );

        gate.release();
        stuck.join().expect("write thread panicked");
        assert_eq!(gate.active(), 0);
    }

    /// Blocks until a write has parked on the closed gate, so later assertions are not racing
    /// the writer's arrival.
    fn wait_until_parked(gate: &WriteGate) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while gate.parked() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the write never parked on the closed gate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

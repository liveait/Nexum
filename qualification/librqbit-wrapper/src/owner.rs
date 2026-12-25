//! The worker-quiescence barrier.
//!
//! Upstream `Session::stop` cancels, sleeps one second and returns; it does not join the
//! workers it started (`src/session.rs`). A transfer can therefore look stopped while a
//! storage write is still running.
//!
//! [`TransferOwner`] gives one transfer its own OS thread and its own Tokio runtime, runs the
//! stop sequence, and then refuses to report completion until storage is quiet. That wait is
//! the barrier: [`TransferOwner::stop_and_join`] returning *is* the quiescence guarantee,
//! because upstream provides no `JoinHandle` to wait on.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use bytes::Bytes;
use librqbit::storage::StorageFactoryExt;
use librqbit::{AddTorrent, AddTorrentOptions, ConnectionOptions, Session, SessionOptions};
use tokio::sync::oneshot;

use crate::storage::{GuardedStorageFactory, WriteGate};

/// How long the barrier waits for an in-flight write to finish before reporting failure.
///
/// Deliberately far above the ~1.3s the recorded prototype observed, so a slow machine is
/// not mistaken for a missing barrier.
pub const QUIESCE_TIMEOUT: Duration = Duration::from_secs(60);

/// What the owner reports once it has stopped and joined.
#[derive(Clone, Debug)]
pub struct OwnerReport {
    /// Writes still in flight when `Session::stop` returned.
    ///
    /// A non-zero value here is the recorded upstream defect reproduced: `stop` completed
    /// while a durable write had not finished.
    pub active_when_stop_returned: usize,
    /// How long `Session::stop` itself took.
    pub stop_duration: Duration,
    /// Writes in flight at the instant the barrier began waiting.
    ///
    /// A non-zero value is what shows the barrier actually waited for something, rather than
    /// returning immediately over an already-quiet store.
    pub active_at_barrier_start: usize,
    /// Writes still in flight after the barrier waited. Zero on success.
    pub active_when_quiet: usize,
    /// Cumulative writes that had entered by the time the barrier returned.
    pub entered_at_quiet: usize,
    /// Whether the transfer finished on its own instead of being stopped.
    pub completed_before_stop: bool,
}

/// Reported to the test as the transfer progresses.
#[derive(Clone, Debug)]
pub enum OwnerEvent {
    /// The torrent was added and the transfer is running.
    Started,
    /// Upstream reported the transfer finished.
    ///
    /// Emitted before the wrapper's completion gate is consulted, so a test can wait for the
    /// engine's own signal and only then ask whether the result should stand.
    Completed,
    /// `Session::stop` returned. `active` is the write count at that instant.
    StopReturned { active: usize, elapsed: Duration },
    /// The barrier finished waiting and reported the store quiet.
    ///
    /// Sent before the runtime is dropped, so a test can tell the barrier's own wait apart
    /// from the wait that happens implicitly when the runtime goes away.
    BarrierReturned { active_at_start: usize },
}

/// What is needed to start one transfer.
pub struct TransferStart {
    /// Directory this transfer writes into. Each owner gets its own.
    pub output_dir: PathBuf,
    /// The torrent file bytes.
    pub torrent_bytes: Bytes,
    /// Loopback seeder addresses to connect to.
    pub initial_peers: Vec<SocketAddr>,
    /// Storage factory carrying the completion gate and the write gate.
    pub factory: Arc<GuardedStorageFactory>,
}

/// One BT transfer on a dedicated thread with a dedicated Tokio runtime.
pub struct TransferOwner {
    stop_tx: Option<oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<anyhow::Result<OwnerReport>>>,
}

impl TransferOwner {
    /// Starts the transfer.
    ///
    /// Returns the owner plus a receiver of [`OwnerEvent`]. The runtime is created inside the
    /// owner thread, never in the caller's, so dropping the runtime cannot take down
    /// anything else in the test.
    pub fn start(
        start: TransferStart,
        writes: Arc<WriteGate>,
    ) -> anyhow::Result<(Self, std::sync::mpsc::Receiver<OwnerEvent>)> {
        let (stop_tx, stop_rx) = oneshot::channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let factory = start.factory.clone();

        let join = std::thread::Builder::new()
            .name("nexum-qual-transfer".to_owned())
            .spawn(move || run_transfer(start, writes, factory, stop_rx, event_tx))
            .context("spawning transfer owner thread")?;

        Ok((
            Self {
                stop_tx: Some(stop_tx),
                join: Some(join),
            },
            event_rx,
        ))
    }

    /// Signals the transfer to stop, then joins the owner thread.
    ///
    /// Returning `Ok` means the owner is gone **and** storage reported quiet — the
    /// quiescence guarantee. Because upstream exposes no worker `JoinHandle`s, this wait is
    /// the only place that guarantee can come from.
    pub fn stop_and_join(mut self) -> anyhow::Result<OwnerReport> {
        if let Some(stop_tx) = self.stop_tx.take() {
            // A closed receiver means the transfer already finished on its own.
            let _ = stop_tx.send(());
        }
        let join = self.join.take().context("transfer owner already joined")?;
        match join.join() {
            Ok(inner) => inner.context("transfer owner thread reported failure"),
            Err(panic) => {
                // JoinError is not an error type; surface what the thread actually said.
                let detail = panic
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "<no panic message>".to_owned());
                anyhow::bail!("transfer owner thread panicked: {detail}")
            }
        }
    }
}

fn run_transfer(
    start: TransferStart,
    writes: Arc<WriteGate>,
    factory: Arc<GuardedStorageFactory>,
    stop_rx: oneshot::Receiver<()>,
    events: std::sync::mpsc::Sender<OwnerEvent>,
) -> anyhow::Result<OwnerReport> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building transfer runtime")?;

    let report = runtime.block_on(async move {
        let session = Session::new_with_opts(
            start.output_dir.clone(),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                connect: Some(ConnectionOptions {
                    enable_tcp: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .context("starting transfer session")?;

        let handle = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(start.torrent_bytes.clone()),
                Some(AddTorrentOptions {
                    initial_peers: Some(start.initial_peers.clone()),
                    // `boxed` consumes, so clone out of the Arc rather than moving it.
                    storage_factory: Some(factory.as_ref().clone().boxed()),
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .context("transfer add_torrent")?
            .into_handle()
            .context("transfer into_handle")?;

        let _ = events.send(OwnerEvent::Started);

        let completed_before_stop = tokio::select! {
            // A disconnected sender also counts as "stop requested".
            _ = stop_rx => false,
            result = handle.wait_until_completed() => {
                result.context("transfer completed with an error")?;
                let _ = events.send(OwnerEvent::Completed);
                true
            }
        };

        if !completed_before_stop {
            session
                .pause(&handle)
                .await
                .context("pausing torrent before stop")?;
        }

        let started = Instant::now();
        session.stop().await;
        let stop_duration = started.elapsed();
        let active_when_stop_returned = writes.active();
        let _ = events.send(OwnerEvent::StopReturned {
            active: active_when_stop_returned,
            elapsed: stop_duration,
        });

        // The barrier. Runs off the async worker so the parked write is not the thing being
        // waited on by the same thread that must release it.
        let active_at_barrier_start = writes.active();
        let writes_for_wait = writes.clone();
        let active_when_quiet =
            tokio::task::spawn_blocking(move || writes_for_wait.wait_until_quiet(QUIESCE_TIMEOUT))
                .await
                .context("joining quiescence wait")?;

        // Sent before the runtime is dropped, so a test can tell the barrier's own wait apart
        // from the wait that happens implicitly when the runtime goes away.
        let _ = events.send(OwnerEvent::BarrierReturned {
            active_at_start: active_at_barrier_start,
        });

        if active_when_quiet != 0 {
            anyhow::bail!(
                "storage was still active {active_when_quiet} write(s) after {:?}",
                QUIESCE_TIMEOUT
            );
        }

        Ok(OwnerReport {
            active_when_stop_returned,
            stop_duration,
            active_at_barrier_start,
            active_when_quiet,
            entered_at_quiet: writes.entered(),
            completed_before_stop,
        })
    })?;

    // Dropped only after quiescence, so no task can still be running underneath it.
    drop(runtime);
    Ok(report)
}

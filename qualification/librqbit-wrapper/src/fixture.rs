//! Deterministic torrent content and a loopback seeder.
//!
//! The seeder holds the finished torrent and listens on `127.0.0.1` on its own thread with
//! its own runtime. Downloads are pointed at it with `initial_peers`, so no tracker, DHT or
//! multicast is involved — the upstream suite's multicast fixtures are a known source of
//! timeouts and this harness deliberately does not depend on them.

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{
    create_torrent, AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode,
    ListenerOptions, Session, SessionOptions,
};
use tempfile::TempDir;

/// Piece size for the fixture torrent.
pub const PIECE_LENGTH: u32 = 16 * 1024;

/// Files in the fixture torrent, one of them in a subdirectory so multi-file torrents are
/// exercised rather than assumed.
pub const FILES: [&str; 2] = ["alpha.bin", "nested/beta.bin"];

/// Size of each fixture file. With [`PIECE_LENGTH`] that is 5 pieces per file.
pub const FILE_SIZE: usize = 40 * 1024;

/// How long to wait for the seeder to hold the whole torrent before giving up.
pub const SEEDER_READY_TIMEOUT: Duration = Duration::from_secs(90);

/// Deterministic content for `relative`, so a test can rebuild the expected bytes on demand
/// instead of carrying a fixture blob.
#[must_use]
pub fn expected_bytes(relative: &str) -> Vec<u8> {
    let seed: u64 = relative.bytes().map(u64::from).sum();
    (0..FILE_SIZE)
        .map(|index| {
            let mixed = (index as u64)
                .wrapping_mul(2_862_933_555_777_941_757)
                .wrapping_add(seed)
                .wrapping_mul(3_037_000_493);
            (((mixed >> 33) ^ mixed) % 251) as u8
        })
        .collect()
}

/// Writes the fixture content under `dir` and returns the files it wrote.
pub fn write_content(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for relative in FILES {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating parent of {}", path.display()))?;
        }
        let mut file =
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        file.write_all(&expected_bytes(relative))
            .with_context(|| format!("writing {}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}

/// A built torrent plus a running loopback seeder that already holds it.
pub struct Seeder {
    /// Address the downloader should connect to.
    pub addr: SocketAddr,
    /// The torrent file, for `AddTorrent::TorrentFileBytes`.
    pub torrent_bytes: Bytes,
    /// Torrent info hash.
    pub info_hash: String,
    shutdown: Option<mpsc::Sender<()>>,
    join: Option<JoinHandle<anyhow::Result<()>>>,
    /// Kept alive so the seeded content outlives the torrent build.
    _content: TempDir,
}

impl Seeder {
    /// Builds the torrent from freshly written content and starts a seeder for it.
    pub fn start() -> anyhow::Result<Self> {
        let content = TempDir::with_prefix("nexum-qual-seed")?;
        write_content(content.path())?;

        let created = {
            // block_on is safe here: this runs on the caller's thread, before any owner.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("building torrent-creation runtime")?;
            runtime.block_on(async {
                create_torrent(
                    content.path(),
                    CreateTorrentOptions {
                        piece_length: Some(PIECE_LENGTH),
                        ..Default::default()
                    },
                    &BlockingSpawner::new(1),
                )
                .await
                .context("creating torrent")
            })?
        };

        let info_hash = created.info_hash().as_string();
        let torrent_bytes = created.as_bytes()?;

        let (ready_tx, ready_rx) = mpsc::channel();
        let (shutdown_tx, shutdown_rx) = mpsc::channel();
        // Captured by value so the thread owns them; the Seeder keeps its own copies and the
        // TempDir alive for the seeder's lifetime.
        let seeder_content = content.path().to_path_buf();
        let seeder_torrent = torrent_bytes.clone();
        let join = std::thread::Builder::new()
            .name("nexum-qual-seeder".to_owned())
            .spawn(move || run_seeder(seeder_content, seeder_torrent, ready_tx, shutdown_rx))
            .context("spawning seeder thread")?;

        let addr = ready_rx
            .recv_timeout(SEEDER_READY_TIMEOUT)
            .context("seeder did not become ready")?;

        Ok(Self {
            addr,
            torrent_bytes,
            info_hash,
            shutdown: Some(shutdown_tx),
            join: Some(join),
            _content: content,
        })
    }

    #[must_use]
    pub fn torrent_bytes(&self) -> Bytes {
        self.torrent_bytes.clone()
    }
}

impl Drop for Seeder {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_seeder(
    content: PathBuf,
    torrent_bytes: Bytes,
    ready: mpsc::Sender<SocketAddr>,
    shutdown: mpsc::Receiver<()>,
) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building seeder runtime")?;

    runtime.block_on(async move {
        // Port 0 lets the OS pick, so concurrent tests never collide.
        let session = Session::new_with_opts(
            std::env::temp_dir().join("nexum-qual-seeder-unused"),
            SessionOptions {
                dht: None,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .context("starting seeder session")?;

        let handle = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(torrent_bytes),
                Some(AddTorrentOptions {
                    overwrite: true,
                    output_folder: Some(content.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .context("seeder add_torrent")?
            .into_handle()
            .context("seeder into_handle")?;

        wait_until_finished(&handle).await?;

        let addr = session
            .listen_addr()
            .context("seeder listen_addr unavailable")?;
        ready.send(addr).context("sending seeder address")?;

        // Stay alive holding the torrent until the test drops the Seeder.
        let _ = shutdown.recv();
        Ok(())
    })
}

/// Polls until the torrent reports itself finished, using the public stats snapshot.
///
/// `ManagedTorrentState::Live::is_finished` is not public, and `torrent_state` is a private
/// module, so `TorrentStats::finished` is the observable signal available to a downstream
/// crate.
pub async fn wait_until_finished(handle: &librqbit::ManagedTorrent) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + SEEDER_READY_TIMEOUT;
    loop {
        let stats = handle.stats();
        if let Some(error) = stats.error.as_deref() {
            anyhow::bail!("torrent errored while seeding: {error}");
        }
        if stats.finished {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "torrent did not finish within {:?} (progress {}/{} bytes)",
                SEEDER_READY_TIMEOUT,
                stats.progress_bytes,
                stats.total_bytes
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

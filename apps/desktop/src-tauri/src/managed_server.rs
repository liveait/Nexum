//! Supervises only the bundled process owned by this App. Secrets and process
//! handles remain here; status is the only value intended for the WebView.

use super::{RpcRoute, process_launch};
use nexum_protocol::ProtocolVersion;
use nexum_protocol::managed::{
    MANAGED_TLS_CONTROL_VERSION, ManagedControl, ManagedStartup, ManagedTlsReady,
    ManagedTlsStartup, read_managed_frame, write_managed_frame,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(6);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_RESTARTS: u32 = 3;
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ManagedServerStatus {
    pub state: String,
    pub generation: u64,
    pub error: Option<String>,
}

struct SharedState {
    status: ManagedServerStatus,
    route: Option<RpcRoute>,
}

struct Configuration {
    binary: PathBuf,
    expected_digest: String,
    data_dir: PathBuf,
    /// The App-resolved download directory injected as the Server's allowed
    /// save directory and managed default (ADR 0009 decision 6); `None`
    /// leaves the Server unconfigured, which confines it to its own default.
    download_directory: Option<PathBuf>,
}

enum SupervisorCommand {
    Enable,
    /// Re-points `download_directory` and restarts a running Server (ADR 0009
    /// decision 6); commands are applied in order, so an Enable queued after
    /// an update launches with the new configuration.
    UpdateDownloadDirectory(Option<PathBuf>),
    Disable(mpsc::Sender<()>),
}

#[derive(Clone)]
pub struct ManagedServer {
    commands: mpsc::Sender<SupervisorCommand>,
    state: Arc<Mutex<SharedState>>,
    enabled: Arc<AtomicBool>,
}

impl ManagedServer {
    pub fn new(
        binary: PathBuf,
        expected_digest: String,
        data_dir: PathBuf,
        download_directory: Option<PathBuf>,
    ) -> Self {
        let state = Arc::new(Mutex::new(SharedState {
            status: ManagedServerStatus {
                state: "stopped".to_owned(),
                generation: 0,
                error: None,
            },
            route: None,
        }));
        let enabled = Arc::new(AtomicBool::new(false));
        let (commands, receiver) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker_enabled = Arc::clone(&enabled);
        if std::thread::Builder::new()
            .name("nexum-managed-server".to_owned())
            .spawn(move || {
                supervise(
                    Configuration {
                        binary,
                        expected_digest,
                        data_dir,
                        download_directory,
                    },
                    receiver,
                    worker_state,
                    worker_enabled,
                )
            })
            .is_err()
        {
            update_state(
                &state,
                "failed",
                Some("Could not start the local service supervisor.".to_owned()),
                None,
            );
        }
        Self {
            commands,
            state,
            enabled,
        }
    }

    /// Starts asynchronously. Status exposes progress without blocking the UI.
    pub fn enable(&self) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Local service state is unavailable.".to_owned())?;
        if self.enabled.load(Ordering::Acquire)
            && matches!(
                state.status.state.as_str(),
                "starting" | "running" | "restarting"
            )
        {
            return Ok(());
        }
        self.enabled.store(true, Ordering::Release);
        state.status.state = "starting".to_owned();
        state.status.error = None;
        state.route = None;
        if self.commands.send(SupervisorCommand::Enable).is_err() {
            self.enabled.store(false, Ordering::Release);
            let error =
                "Local service supervisor is unavailable. Restart Nexum to retry.".to_owned();
            state.status.state = "failed".to_owned();
            state.status.error = Some(error.clone());
            return Err(error);
        }
        Ok(())
    }

    pub fn retry(&self) -> Result<(), String> {
        self.enable()
    }

    /// Re-points the injected download directory and restarts a running
    /// Server so it enforces the new directory (ADR 0009 decision 6). Like
    /// `enable`, this is asynchronous; the supervisor applies queued commands
    /// in order, so an `Enable` sent afterwards launches with the new value.
    pub fn update_download_directory(&self, directory: Option<PathBuf>) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Local service state is unavailable.".to_owned())?;
        let active = self.enabled.load(Ordering::Acquire)
            && matches!(
                state.status.state.as_str(),
                "starting" | "running" | "restarting"
            );
        if active {
            state.status.state = "starting".to_owned();
            state.status.error = None;
            state.route = None;
        }
        if self
            .commands
            .send(SupervisorCommand::UpdateDownloadDirectory(directory))
            .is_err()
        {
            if active {
                let error =
                    "Local service supervisor is unavailable. Restart Nexum to retry.".to_owned();
                state.status.state = "failed".to_owned();
                state.status.error = Some(error.clone());
                return Err(error);
            }
            // No Server is running to reconfigure; a disconnected supervisor
            // means the App itself must restart, and the next enable()
            // surfaces that failure.
            return Ok(());
        }
        Ok(())
    }

    pub fn disable(&self) -> Result<(), String> {
        self.enabled.store(false, Ordering::Release);
        update_state(&self.state, "stopped", None, None);
        let (sender, receiver) = mpsc::channel();
        if self
            .commands
            .send(SupervisorCommand::Disable(sender))
            .is_err()
        {
            // A disconnected worker has already dropped its owned child (or
            // failed before spawning it). External mode must remain usable.
            return Ok(());
        }
        receiver
            .recv_timeout(STARTUP_TIMEOUT + SHUTDOWN_TIMEOUT + Duration::from_secs(2))
            .map_err(|_| "Local service shutdown timed out.".to_owned())
    }

    pub fn shutdown(&self) -> Result<(), String> {
        self.disable()
    }

    pub fn status(&self) -> ManagedServerStatus {
        self.state
            .lock()
            .expect("managed service state mutex poisoned")
            .status
            .clone()
    }

    pub fn route(&self) -> Result<RpcRoute, String> {
        if !self.enabled.load(Ordering::Acquire) {
            return Err("Local service is stopped.".to_owned());
        }
        self.state
            .lock()
            .map_err(|_| "Local service state is unavailable.".to_owned())?
            .route
            .clone()
            .ok_or_else(|| "Local service is not ready. Check Settings to retry.".to_owned())
    }
}

fn update_state(
    state: &Mutex<SharedState>,
    name: &str,
    error: Option<String>,
    route: Option<RpcRoute>,
) {
    let mut state = state.lock().expect("managed service state mutex poisoned");
    if route.is_some() {
        state.status.generation = state.status.generation.saturating_add(1);
    }
    state.status.state = name.to_owned();
    state.status.error = error;
    state.route = route;
}

fn managed_server_args(data_dir: &Path, ftp_transfer_preview: bool) -> Vec<OsString> {
    let mut args = vec![OsString::from("--managed")];
    if ftp_transfer_preview {
        args.push(OsString::from("--ftp-transfer-preview"));
    }
    args.push(OsString::from("--data-dir"));
    args.push(data_dir.as_os_str().to_owned());
    args
}

fn supervise(
    mut config: Configuration,
    commands: mpsc::Receiver<SupervisorCommand>,
    state: Arc<Mutex<SharedState>>,
    enabled: Arc<AtomicBool>,
) {
    let mut child: Option<OwnedChild> = None;
    let mut restarts = 0;
    let mut retry_at = None;
    loop {
        match commands.recv_timeout(POLL_INTERVAL) {
            Ok(SupervisorCommand::Enable) => {
                if let Some(mut previous) = child.take() {
                    previous.stop();
                }
                restarts = 0;
                retry_at = None;
                if !enabled.load(Ordering::Acquire) {
                    continue;
                }
                launch(&config, &state, &enabled, &mut child);
            }
            Ok(SupervisorCommand::UpdateDownloadDirectory(directory)) => {
                config.download_directory = directory;
                if let Some(mut previous) = child.take() {
                    previous.stop();
                }
                restarts = 0;
                retry_at = None;
                if !enabled.load(Ordering::Acquire) {
                    continue;
                }
                launch(&config, &state, &enabled, &mut child);
            }
            Ok(SupervisorCommand::Disable(reply)) => {
                if let Some(mut previous) = child.take() {
                    previous.stop();
                }
                retry_at = None;
                update_state(&state, "stopped", None, None);
                let _ = reply.send(());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(mut previous) = child.take() {
                    previous.stop();
                }
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !enabled.load(Ordering::Acquire) {
            continue;
        }
        if let Some(process) = child.as_mut() {
            match process.child.try_wait() {
                Ok(None) => {}
                Ok(Some(_)) | Err(_) => {
                    // Clear the old endpoint before attempting another launch.
                    child.take();
                    retry_at = schedule_restart(&state, &mut restarts);
                }
            }
        }
        if retry_at.is_some_and(|deadline| Instant::now() >= deadline) {
            retry_at = None;
            if !launch(&config, &state, &enabled, &mut child) && enabled.load(Ordering::Acquire) {
                retry_at = schedule_restart(&state, &mut restarts);
            }
        }
    }
}

fn schedule_restart(state: &Mutex<SharedState>, restarts: &mut u32) -> Option<Instant> {
    if *restarts >= MAX_RESTARTS {
        update_state(
            state,
            "failed",
            Some("The local service stopped repeatedly. Open Settings and retry.".to_owned()),
            None,
        );
        None
    } else {
        *restarts += 1;
        update_state(
            state,
            "restarting",
            Some("The local service stopped unexpectedly and is restarting.".to_owned()),
            None,
        );
        Some(Instant::now() + Duration::from_millis(250 * (1u64 << (*restarts - 1))))
    }
}

fn launch(
    config: &Configuration,
    state: &Mutex<SharedState>,
    enabled: &Arc<AtomicBool>,
    child: &mut Option<OwnedChild>,
) -> bool {
    match spawn_owned(config, enabled) {
        Ok((mut process, route)) => {
            if !enabled.load(Ordering::Acquire) {
                process.stop();
                return false;
            }
            update_state(state, "running", None, Some(route));
            *child = Some(process);
            true
        }
        Err(error) => {
            if enabled.load(Ordering::Acquire) {
                update_state(state, "failed", Some(error), None);
            }
            false
        }
    }
}

fn verify_binary(config: &Configuration) -> Result<(), String> {
    if !config.binary.is_absolute() || !config.data_dir.is_absolute() {
        return Err(
            "The bundled local service and its data directory must use absolute paths.".to_owned(),
        );
    }
    if config.expected_digest.len() != 64
        || !config
            .expected_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("The App is missing its bundled local service verification data. Rebuild or reinstall Nexum.".to_owned());
    }
    let actual = binary_digest(&config.binary)?;
    if !actual.eq_ignore_ascii_case(&config.expected_digest) {
        return Err(
            "The bundled local service has changed. Rebuild or reinstall Nexum.".to_owned(),
        );
    }
    Ok(())
}

fn binary_digest(path: &Path) -> Result<String, String> {
    // Inspect without following links before open. Unix open flags also close
    // the replacement race: a newly substituted FIFO cannot block startup,
    // and a newly substituted symlink cannot redirect executable verification.
    let metadata = std::fs::symlink_metadata(path).map_err(|_| {
        "The bundled local service is missing or unreadable. Rebuild or reinstall Nexum.".to_owned()
    })?;
    if !metadata.is_file() || metadata.len() > MAX_BINARY_BYTES {
        return Err("The bundled local service is not a regular executable file.".to_owned());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|_| {
        "The bundled local service is missing or unreadable. Rebuild or reinstall Nexum.".to_owned()
    })?;
    let opened_metadata = file
        .metadata()
        .map_err(|_| "Cannot inspect the bundled local service.".to_owned())?;
    if !opened_metadata.is_file() || opened_metadata.len() > MAX_BINARY_BYTES {
        return Err("The bundled local service is not a regular executable file.".to_owned());
    }
    let mut file = file.take(MAX_BINARY_BYTES + 1);
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes_read = 0u64;
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|_| "Cannot verify the bundled local service.".to_owned())?;
        if count == 0 {
            break;
        }
        bytes_read += count as u64;
        if bytes_read > MAX_BINARY_BYTES {
            return Err("The bundled local service exceeds the executable size limit.".to_owned());
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| "Cannot generate a secure local service credential.".to_owned())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn validate_ready(ready: &ManagedTlsReady, child_id: u32, generation: &str) -> Result<(), String> {
    if ready.control_version != MANAGED_TLS_CONTROL_VERSION
        || ready.server_version != env!("CARGO_PKG_VERSION")
        || ready.protocol_version != ProtocolVersion::CURRENT.as_str()
        || ready.process_id != child_id
        || ready.endpoint.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST)
        || ready.endpoint.port() == 0
        || ready.generation != generation
    {
        return Err(
            "The bundled local service returned an incompatible startup response.".to_owned(),
        );
    }
    Ok(())
}

struct OwnedChild {
    child: Child,
    stdin: Option<ChildStdin>,
    _stdout: Option<ChildStdout>,
}

impl OwnedChild {
    fn stop(&mut self) {
        if let Some(mut input) = self.stdin.take() {
            let _ = write_managed_frame(
                &mut input,
                &ManagedControl::Shutdown {
                    control_version: MANAGED_TLS_CONTROL_VERSION,
                },
            );
        }
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(POLL_INTERVAL),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_owned(
    config: &Configuration,
    enabled: &Arc<AtomicBool>,
) -> Result<(OwnedChild, RpcRoute), String> {
    verify_binary(config)?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let token = random_token()?;
    let generation = random_token()?;
    let mut command = Command::new(&config.binary);
    command
        .args(managed_server_args(
            &config.data_dir,
            cfg!(target_os = "macos"),
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // ADR 0009 decision 6: the App owns the download directory and the Server
    // learns it only through this injection; the same directory is both the
    // only allowed save directory and the managed default.
    if let Some(directory) = &config.download_directory {
        command.env("NEXUM_ALLOWED_SAVE_DIRS", directory);
        command.env("NEXUM_DOWNLOAD_DIR", directory);
    }
    let child = process_launch::spawn_managed(&mut command, deadline, enabled).map_err(
        |error| match error.kind() {
            std::io::ErrorKind::ConnectionAborted => {
                "Local service startup was cancelled.".to_owned()
            }
            std::io::ErrorKind::TimedOut => {
                "Local service startup timed out. Open Settings and retry.".to_owned()
            }
            _ => "Cannot launch the bundled local service. Rebuild or reinstall Nexum.".to_owned(),
        },
    )?;
    let mut owned = OwnedChild {
        child,
        stdin: None,
        _stdout: None,
    };
    owned.stdin = owned.child.stdin.take();
    let stdout = owned
        .child
        .stdout
        .take()
        .ok_or_else(|| "Local service readiness pipe is unavailable.".to_owned())?;
    let input = owned
        .stdin
        .as_mut()
        .ok_or_else(|| "Local service control pipe is unavailable.".to_owned())?;
    write_managed_frame(
        input,
        &ManagedControl::StartTls(ManagedTlsStartup {
            startup: ManagedStartup {
                control_version: MANAGED_TLS_CONTROL_VERSION,
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
                protocol_version: ProtocolVersion::CURRENT.as_str().to_owned(),
                bearer_token: token.clone(),
            },
            generation: generation.clone(),
        }),
    )
    .map_err(|_| "Cannot initialize the bundled local service.".to_owned())?;
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("nexum-managed-ready".to_owned())
        .spawn(move || {
            let mut stdout = stdout;
            let ready = read_managed_frame::<ManagedTlsReady>(&mut stdout);
            let _ = sender.send((stdout, ready));
        })
        .map_err(|_| "Cannot read local service startup.".to_owned())?;
    let response = loop {
        if !enabled.load(Ordering::Acquire) {
            break Err("Local service startup was cancelled.".to_owned());
        }
        if Instant::now() >= deadline {
            break Err("Local service startup timed out. Open Settings and retry.".to_owned());
        }
        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok((stdout, ready)) => {
                owned._stdout = Some(stdout);
                break ready
                .map_err(|_| "The bundled local service returned an invalid startup response.".to_owned())?
                .ok_or_else(|| "Cannot start the local service. Another Nexum instance may already be using its data directory; close it and retry.".to_owned());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("The bundled local service stopped during startup.".to_owned());
            }
        }
    };
    if response.is_err() {
        owned.stop();
    }
    let _ = reader.join();
    let ready = response?;
    validate_ready(&ready, owned.child.id(), &generation)?;
    let route = RpcRoute::managed_tls(ready.endpoint.to_string(), token, ready.certificate_der)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("Local service startup timed out. Open Settings and retry.".to_owned());
    }
    if route
        .startup_probe(
            remaining.min(Duration::from_millis(1500)),
            Arc::clone(enabled),
        )?
        .as_str()
        != Some(ProtocolVersion::CURRENT.as_str())
    {
        return Err("The bundled local service uses an incompatible RPC protocol.".to_owned());
    }
    Ok((owned, route))
}

#[cfg(all(test, unix))]
#[path = "native_launch_tests.rs"]
mod native_launch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    pub(super) struct FixtureDirectory(pub(super) PathBuf);
    impl FixtureDirectory {
        pub(super) fn new(mode: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "nexum-supervisor-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("mode"), mode).unwrap();
            // A real download directory exists so injected confinement
            // environment stays valid for production Server binaries.
            std::fs::create_dir(path.join("downloads")).unwrap();
            Self(path)
        }
        pub(super) fn config(&self) -> Configuration {
            let binary = fixture_binary();
            Configuration {
                expected_digest: binary_digest(&binary).unwrap(),
                binary,
                data_dir: self.0.clone(),
                download_directory: Some(self.0.join("downloads")),
            }
        }
        fn supervisor(&self) -> ManagedServer {
            let config = self.config();
            ManagedServer::new(
                config.binary,
                config.expected_digest,
                config.data_dir,
                config.download_directory,
            )
        }
    }
    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wait_state(
        server: &ManagedServer,
        expected: &str,
        timeout: Duration,
    ) -> ManagedServerStatus {
        let deadline = Instant::now() + timeout;
        loop {
            let status = server.status();
            if status.state == expected {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected}, got {status:?}"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    #[test]
    fn managed_server_preview_argument_is_opt_in_for_platform_launches() {
        let data_dir = PathBuf::from("/tmp/nexum-data");
        let disabled = managed_server_args(&data_dir, false);
        assert_eq!(disabled[0], "--managed");
        assert!(!disabled.iter().any(|arg| arg == "--ftp-transfer-preview"));
        assert_eq!(disabled[1], "--data-dir");
        assert_eq!(disabled[2], data_dir.as_os_str());

        let enabled = managed_server_args(&data_dir, true);
        assert_eq!(enabled[0], "--managed");
        assert_eq!(enabled[1], "--ftp-transfer-preview");
        assert_eq!(enabled[2], "--data-dir");
        assert_eq!(enabled[3], data_dir.as_os_str());
    }

    /// Tests compile a standalone child, with no shell or fixture dependencies.
    /// The product supervisor still executes only its verified absolute path.
    fn fixture_binary() -> PathBuf {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY
            .get_or_init(|| {
                let dir = std::env::temp_dir()
                    .join(format!("nexum-supervisor-child-{}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                let source_dir = dir.join("src");
                std::fs::create_dir_all(&source_dir).unwrap();
                let source = source_dir.join("main.rs");
                let binary = dir.join("target/debug/nexum-managed-test-child");
                std::fs::write(
                    &source,
                    FIXTURE_SOURCE.replace("__VERSION__", env!("CARGO_PKG_VERSION")),
                )
                .unwrap();
                std::fs::write(
                    dir.join("Cargo.toml"),
                    r#"
[package]
name = "nexum-managed-test-child"
version = "0.0.0"
edition = "2024"
[dependencies]
rustls = { version = "0.23", default-features = false, features = ["std", "ring", "tls12"] }
rcgen = "0.13"
serde_json = "1"
"#,
                )
                .unwrap();
                // A private target avoids waiting for the workspace Cargo test lock.
                std::fs::copy(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Cargo.lock"),
                    dir.join("Cargo.lock"),
                )
                .unwrap();
                let output = process_launch::spawn(
                    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
                        .arg("build")
                        .arg("--offline")
                        .arg("--manifest-path")
                        .arg(dir.join("Cargo.toml"))
                        .env("CARGO_TARGET_DIR", dir.join("target"))
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped()),
                )
                .unwrap()
                .wait_with_output()
                .unwrap();
                assert!(
                    output.status.success(),
                    "fixture compilation failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                binary
            })
            .clone()
    }

    const FIXTURE_SOURCE: &str = include_str!("../tests/fixtures/managed_child.rs");
    #[test]
    fn readiness_requires_child_identity_versions_and_ipv4_loopback() {
        let generation = "a".repeat(64);
        let valid = ManagedTlsReady {
            control_version: MANAGED_TLS_CONTROL_VERSION,
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: "1".to_owned(),
            process_id: 42,
            endpoint: "127.0.0.1:12345".parse().unwrap(),
            generation: generation.clone(),
            certificate_der: Vec::new(),
        };
        assert!(validate_ready(&valid, 42, &generation).is_ok());
        assert!(validate_ready(&valid, 43, &generation).is_err());
        assert!(validate_ready(&valid, 42, &"b".repeat(64)).is_err());
        for endpoint in [
            "127.0.0.1:0",
            "127.0.0.2:12345",
            "192.0.2.1:12345",
            "[::1]:12345",
        ] {
            let mut ready = valid.clone();
            ready.endpoint = endpoint.parse().unwrap();
            assert!(validate_ready(&ready, 42, &generation).is_err());
        }
        let mut wrong = valid.clone();
        wrong.server_version = "other".to_owned();
        assert!(validate_ready(&wrong, 42, &generation).is_err());
        wrong = valid.clone();
        wrong.protocol_version = "other".to_owned();
        assert!(validate_ready(&wrong, 42, &generation).is_err());
        wrong = valid;
        wrong.control_version += 1;
        assert!(validate_ready(&wrong, 42, &generation).is_err());
    }

    #[test]
    fn status_contains_no_credential_or_endpoint() {
        let status = ManagedServerStatus {
            state: "running".to_owned(),
            generation: 1,
            error: None,
        };
        let value = serde_json::to_value(status).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 3);
        assert_eq!(value["generation"], 1);
    }

    #[test]
    fn random_launch_credentials_are_distinct_complete_hexadecimal() {
        let one = random_token().unwrap();
        let two = random_token().unwrap();
        assert_ne!(one, two);
        assert_eq!(one.len(), 64);
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn restart_budget_is_finite_and_manual_enable_resets_it() {
        let state = Mutex::new(SharedState {
            status: ManagedServerStatus {
                state: "running".to_owned(),
                generation: 1,
                error: None,
            },
            route: None,
        });
        let mut restarts = 0;
        for _ in 0..MAX_RESTARTS {
            assert!(schedule_restart(&state, &mut restarts).is_some());
        }
        assert!(schedule_restart(&state, &mut restarts).is_none());
        assert_eq!(state.lock().unwrap().status.state, "failed");
    }

    #[test]
    fn missing_changed_and_relative_binaries_fail_before_spawning() {
        let fixture = FixtureDirectory::new("normal");
        let mut config = fixture.config();
        config.expected_digest = "0".repeat(64);
        assert!(verify_binary(&config).unwrap_err().contains("changed"));
        config.binary = fixture.0.join("absent");
        assert!(verify_binary(&config).unwrap_err().contains("missing"));
        config.binary = PathBuf::from("nexum-server");
        assert!(verify_binary(&config).unwrap_err().contains("absolute"));
        assert!(!fixture.0.join("pid").exists());
    }

    #[cfg(unix)]
    #[test]
    fn verification_rejects_fifo_symlink_and_oversized_file_without_blocking() {
        use std::os::unix::fs::symlink;
        let fixture = FixtureDirectory::new("normal");
        let fifo = fixture.0.join("fifo");
        assert!(
            process_launch::spawn(Command::new("mkfifo").arg(&fifo))
                .unwrap()
                .wait()
                .unwrap()
                .success()
        );
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(binary_digest(&fifo));
        });
        assert!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("FIFO verification must not block")
                .is_err()
        );

        let link = fixture.0.join("link");
        symlink(fixture_binary(), &link).unwrap();
        assert!(binary_digest(&link).is_err());

        let large = fixture.0.join("large");
        std::fs::File::create(&large)
            .unwrap()
            .set_len(MAX_BINARY_BYTES + 1)
            .unwrap();
        assert!(binary_digest(&large).is_err());
    }

    #[test]
    fn owned_child_authenticates_and_gracefully_stops_with_private_status() {
        let fixture = FixtureDirectory::new("normal");
        let server = fixture.supervisor();
        server.enable().unwrap();
        let status = wait_state(&server, "running", Duration::from_secs(3));
        assert_eq!(status.generation, 1);
        assert_eq!(
            server
                .route()
                .unwrap()
                .call("server.version", None, 1000)
                .unwrap(),
            "1"
        );
        let before = Instant::now();
        server.disable().unwrap();
        assert!(before.elapsed() < SHUTDOWN_TIMEOUT);
        assert_eq!(server.status().state, "stopped");
        assert!(server.route().is_err());
    }

    #[test]
    fn cancelled_startup_does_not_create_a_child() {
        let fixture = FixtureDirectory::new("normal");
        let config = fixture.config();
        let before = Instant::now();
        let error = spawn_owned(&config, &Arc::new(AtomicBool::new(false)))
            .err()
            .expect("cancelled startup must fail");
        assert!(error.contains("cancelled"));
        assert!(before.elapsed() < Duration::from_millis(750));
        assert!(!fixture.0.join("pid").exists());
    }

    #[test]
    fn restarting_rotates_identity_and_rejects_stale_routes() {
        let fixture = FixtureDirectory::new("normal");
        let server = fixture.supervisor();
        server.enable().unwrap();
        wait_state(&server, "running", Duration::from_secs(3));
        let old_route = server.route().unwrap();
        server.disable().unwrap();
        assert!(old_route.call("server.version", None, 300).is_err());
        server.enable().unwrap();
        let status = wait_state(&server, "running", Duration::from_secs(3));
        assert_eq!(status.generation, 2);
        assert_eq!(
            server
                .route()
                .unwrap()
                .call("server.version", None, 1000)
                .unwrap(),
            "1"
        );
        // Applying a previous certificate even to the new endpoint fails.
        let mut stale = old_route;
        stale.server = server.route().unwrap().server;
        assert!(stale.call("server.version", None, 1000).is_err());
        server.shutdown().unwrap();
    }

    #[test]
    fn download_directory_update_restarts_and_rotates_the_route() {
        let fixture = FixtureDirectory::new("normal");
        let server = fixture.supervisor();
        server.enable().unwrap();
        wait_state(&server, "running", Duration::from_secs(3));
        let old_route = server.route().unwrap();
        server
            .update_download_directory(Some(fixture.0.join("downloads")))
            .unwrap();
        let status = wait_state(&server, "running", Duration::from_secs(3));
        assert_eq!(status.generation, 2);
        assert_eq!(
            server
                .route()
                .unwrap()
                .call("server.version", None, 1000)
                .unwrap(),
            "1"
        );
        // The replaced process is gone; its route no longer serves.
        assert!(old_route.call("server.version", None, 300).is_err());
        server.shutdown().unwrap();
    }

    #[test]
    fn download_directory_injection_reaches_the_child_environment() {
        let fixture = FixtureDirectory::new("normal");
        let server = fixture.supervisor();
        server.enable().unwrap();
        wait_state(&server, "running", Duration::from_secs(3));
        // The fixture child dumps the confinement environment it actually
        // received, proving the injection crosses the process boundary.
        let expected = fixture.0.join("downloads");
        let dumped = std::fs::read_to_string(fixture.0.join("child-env")).unwrap();
        assert_eq!(
            dumped,
            format!(
                "{:?}|{:?}",
                Some(expected.to_string_lossy().into_owned()),
                Some(expected.to_string_lossy().into_owned())
            )
        );
        // A changed directory restarts the child with the new injection.
        let replaced = fixture.0.join("replaced");
        std::fs::create_dir(&replaced).unwrap();
        server
            .update_download_directory(Some(replaced.clone()))
            .unwrap();
        let status = wait_state(&server, "running", Duration::from_secs(3));
        assert_eq!(status.generation, 2);
        let dumped = std::fs::read_to_string(fixture.0.join("child-env")).unwrap();
        assert_eq!(
            dumped,
            format!(
                "{:?}|{:?}",
                Some(replaced.to_string_lossy().into_owned()),
                Some(replaced.to_string_lossy().into_owned())
            )
        );
        server.shutdown().unwrap();
    }

    #[test]
    fn startup_probe_rejects_incomplete_tls_and_slow_responses_within_shared_budget() {
        for mode in [
            "stall-handshake",
            "trickle-handshake",
            "trickle-probe",
            "late-probe",
        ] {
            let fixture = FixtureDirectory::new(mode);
            let server = fixture.supervisor();
            server.enable().unwrap();
            let marker_deadline = Instant::now() + STARTUP_TIMEOUT;
            while !fixture.0.join("probe-started").exists() {
                assert!(Instant::now() < marker_deadline);
                std::thread::sleep(POLL_INTERVAL);
            }
            let probe_started = Instant::now();
            let probe_limit = if mode == "late-probe" {
                // Ready consumed 5.2 s, leaving about 0.8 s of the original budget.
                // A fresh 1.5 s probe budget must fail this assertion.
                Duration::from_millis(1200)
            } else {
                // Distinguish the 1.5 s probe cap from the six-second startup budget.
                Duration::from_millis(2200)
            };
            let status = wait_state(&server, "failed", probe_limit);
            assert!(probe_started.elapsed() < probe_limit);
            assert_eq!(status.generation, 0);
            assert!(server.route().is_err());
            assert!(fixture.0.join("probe-started").exists());
            assert_fixture_exited(&fixture);
            server.shutdown().unwrap();
        }
    }

    #[test]
    fn disabling_during_tls_or_probe_response_reclaims_only_owned_child() {
        for mode in ["stall-handshake", "trickle-probe"] {
            let fixture = FixtureDirectory::new(mode);
            let server = fixture.supervisor();
            server.enable().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !fixture.0.join("probe-started").exists() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(POLL_INTERVAL);
            }
            let before = Instant::now();
            server.disable().unwrap();
            // Removing cancellation must fail before the natural 1.5 s timeout.
            assert!(before.elapsed() < Duration::from_millis(750));
            assert_eq!(server.status().generation, 0);
            assert_eq!(server.status().state, "stopped");
            assert!(server.route().is_err());
            assert_fixture_exited(&fixture);
        }
    }

    fn assert_fixture_exited(fixture: &FixtureDirectory) {
        let pid = std::fs::read_to_string(fixture.0.join("pid")).unwrap();
        let result = process_launch::spawn(
            Command::new("kill")
                .args(["-0", pid.trim()])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .unwrap()
        .wait_with_output()
        .unwrap();
        assert!(
            !result.status.success(),
            "owned fixture child was not reaped"
        );
    }

    #[test]
    fn startup_rejects_wrong_identity_version_and_auth_without_leaking_secret() {
        for mode in [
            "wrong-pid",
            "wrong-version",
            "wrong-generation",
            "reject-auth",
        ] {
            let fixture = FixtureDirectory::new(mode);
            let server = fixture.supervisor();
            server.enable().unwrap();
            let status = wait_state(&server, "failed", Duration::from_secs(3));
            assert_eq!(status.generation, 0);
            assert!(server.route().is_err());
            let message = status.error.unwrap();
            assert!(
                !message
                    .as_bytes()
                    .windows(64)
                    .any(|part| part.iter().all(u8::is_ascii_hexdigit)),
                "possible secret in error"
            );
            server.shutdown().unwrap();
        }
    }

    #[test]
    fn incomplete_startup_times_out_and_can_be_cancelled() {
        let fixture = FixtureDirectory::new("timeout");
        let server = fixture.supervisor();
        server.enable().unwrap();
        let status = wait_state(
            &server,
            "failed",
            STARTUP_TIMEOUT + SHUTDOWN_TIMEOUT + Duration::from_secs(2),
        );
        assert!(status.error.unwrap().contains("timed out"));
        server.shutdown().unwrap();
        server.enable().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let before = Instant::now();
        server.disable().unwrap();
        assert!(before.elapsed() < SHUTDOWN_TIMEOUT + Duration::from_secs(1));
        assert!(server.route().is_err());
    }

    #[test]
    fn stalled_shutdown_is_bounded_and_only_owned_child_is_terminated() {
        let unrelated = FixtureDirectory::new("normal");
        let (mut unrelated_child, unrelated_route) =
            spawn_owned(&unrelated.config(), &Arc::new(AtomicBool::new(true))).unwrap();
        let fixture = FixtureDirectory::new("stall-shutdown");
        let server = fixture.supervisor();
        server.enable().unwrap();
        wait_state(&server, "running", Duration::from_secs(3));
        let before = Instant::now();
        server.shutdown().unwrap();
        assert!(before.elapsed() < SHUTDOWN_TIMEOUT + Duration::from_secs(1));
        assert_eq!(server.status().state, "stopped");
        assert_eq!(
            unrelated_route.call("server.version", None, 1000).unwrap(),
            "1"
        );
        unrelated_child.stop();
    }

    #[test]
    fn crash_restarts_exhaust_budget_and_manual_retry_recovers() {
        let fixture = FixtureDirectory::new("crash");
        let server = fixture.supervisor();
        server.enable().unwrap();
        let status = wait_state(&server, "failed", Duration::from_secs(6));
        assert_eq!(status.generation, u64::from(MAX_RESTARTS) + 1);
        assert!(status.error.unwrap().contains("repeatedly"));
        std::fs::write(fixture.0.join("mode"), "normal").unwrap();
        server.retry().unwrap();
        let status = wait_state(&server, "running", Duration::from_secs(3));
        assert_eq!(status.generation, u64::from(MAX_RESTARTS) + 2);
        server.shutdown().unwrap();
    }

    #[test]
    fn last_supervisor_handle_drop_closes_parent_pipe_and_stops_child() {
        let fixture = FixtureDirectory::new("normal");
        let server = fixture.supervisor();
        server.enable().unwrap();
        wait_state(&server, "running", Duration::from_secs(3));
        let status = Arc::clone(&server.state);
        drop(server);
        // The worker has no Sender; dropping the final owner disconnects it.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&status) > 1 && Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
        assert_eq!(Arc::strong_count(&status), 1);
    }
}

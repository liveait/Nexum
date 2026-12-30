//! Private desktop process bootstrap. Stdout contains one framed readiness message.

use super::{
    AuthenticationConfig, CompletionReconciler, ConnectionLimiter, EventHub, ServerConfig,
    ServerState, SharedStream, configured_core, handle_connection, kick_transfer_dispatch,
    lock_data_dir, reconcile_http_transfer, spawn_event_pump,
};
use nexum_protocol::RpcDispatcher;
use nexum_protocol::managed::{
    MANAGED_CONTROL_VERSION, MANAGED_TLS_CONTROL_VERSION, ManagedControl, ManagedReady,
    ManagedStartup, ManagedTlsReady, read_managed_frame, write_managed_frame,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig as TlsServerConfig, ServerConnection, StreamOwned};
use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpListener};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_POLL_INTERVAL: Duration = Duration::from_millis(25);

pub(super) fn parse_args(args: &[String]) -> Result<ServerConfig, String> {
    let mut managed = false;
    let mut ftp_transfer_preview = false;
    let mut data_dir = None;
    let mut max_connections = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--managed" if !managed => managed = true,
            "--ftp-transfer-preview" if !ftp_transfer_preview => ftp_transfer_preview = true,
            "--data-dir" if data_dir.is_none() => {
                index += 1;
                let path = args
                    .get(index)
                    .ok_or("managed mode requires --data-dir PATH")?;
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    return Err("managed mode requires an absolute data directory".to_owned());
                }
                data_dir = Some(path);
            }
            "--max-connections" if max_connections.is_none() => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--max-connections requires a positive integer")?;
                let limit = value
                    .parse::<usize>()
                    .ok()
                    .filter(|limit| *limit > 0)
                    .ok_or("--max-connections requires a positive integer")?;
                max_connections = Some(limit);
            }
            _ => {
                // Never echo arguments: rejected values can contain credentials.
                return Err(
                    "managed mode accepts only --managed, --data-dir, --max-connections, and --ftp-transfer-preview"
                        .to_owned(),
                );
            }
        }
        index += 1;
    }
    if !managed {
        return Err("managed mode requires --managed".to_owned());
    }
    Ok(ServerConfig {
        ftp_transfer_preview,
        port: 0,
        data_dir: data_dir.ok_or("managed mode requires an explicit --data-dir PATH")?,
        max_connections: max_connections.unwrap_or(ServerConfig::default().max_connections),
        require_auth: true,
        auth_scheme: Some("Bearer".to_owned()),
        ..ServerConfig::default()
    })
}

enum ControlEvent {
    Frame(ManagedControl),
    Closed,
    Invalid,
}

fn input_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn read_controls(reader: &mut impl io::Read, sender: SyncSender<ControlEvent>) {
    loop {
        let event = match read_managed_frame::<ManagedControl>(reader) {
            Ok(Some(frame)) => ControlEvent::Frame(frame),
            Ok(None) => ControlEvent::Closed,
            Err(_) => ControlEvent::Invalid,
        };
        let finished = !matches!(event, ControlEvent::Frame(_));
        if sender.send(event).is_err() || finished {
            return;
        }
    }
}

fn start_control_reader() -> io::Result<Receiver<ControlEvent>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("nexum-managed-control".to_owned())
        .spawn(move || read_controls(&mut io::stdin().lock(), sender))?;
    Ok(receiver)
}

#[derive(Debug)]
struct Startup {
    config: ManagedStartup,
    generation: Option<String>,
}

fn receive_start(receiver: &Receiver<ControlEvent>) -> io::Result<Startup> {
    let startup = match receiver.recv_timeout(STARTUP_TIMEOUT) {
        Ok(ControlEvent::Frame(ManagedControl::Start(startup))) => {
            startup.validate(env!("CARGO_PKG_VERSION"), RpcDispatcher::version())?;
            Startup {
                config: startup,
                generation: None,
            }
        }
        Ok(ControlEvent::Frame(ManagedControl::StartTls(startup))) => {
            startup.validate(env!("CARGO_PKG_VERSION"), RpcDispatcher::version())?;
            Startup {
                config: startup.startup,
                generation: Some(startup.generation),
            }
        }
        Ok(ControlEvent::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(input_error("managed control pipe closed before startup"));
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "managed startup deadline exceeded",
            ));
        }
        Ok(ControlEvent::Frame(ManagedControl::Shutdown { .. }) | ControlEvent::Invalid) => {
            return Err(input_error("managed startup frame is invalid"));
        }
    };
    Ok(startup)
}

/// EOF and an explicit Shutdown both end the child. All other post-start input fails closed.
fn should_stop(receiver: &Receiver<ControlEvent>, version: u32) -> io::Result<bool> {
    match receiver.try_recv() {
        Ok(ControlEvent::Frame(ManagedControl::Shutdown { control_version }))
            if control_version == version =>
        {
            Ok(true)
        }
        Ok(ControlEvent::Closed) | Err(mpsc::TryRecvError::Disconnected) => Ok(true),
        Err(mpsc::TryRecvError::Empty) => Ok(false),
        Ok(ControlEvent::Frame(_) | ControlEvent::Invalid) => {
            Err(input_error("managed control frame is invalid"))
        }
    }
}

fn ephemeral_tls() -> io::Result<(Arc<TlsServerConfig>, Vec<u8>)> {
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])
        .map_err(|_| input_error("cannot generate managed TLS identity"))?;
    let der = certificate.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(certificate.key_pair.serialize_der());
    let config = TlsServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key.into())
        .map_err(|_| input_error("cannot configure managed TLS identity"))?;
    Ok((Arc::new(config), der.to_vec()))
}

pub(super) fn run(args: &[String]) -> io::Result<()> {
    run_with(args, reconcile_http_transfer, &mut io::stdout().lock())
}

pub(super) fn run_with(
    args: &[String],
    reconcile_completion: CompletionReconciler,
    ready_output: &mut impl io::Write,
) -> io::Result<()> {
    run_with_origins(
        args,
        reconcile_completion,
        ready_output,
        crate::origin_credentials::Coordinator::production,
    )
}

pub(super) fn run_with_origins(
    args: &[String],
    reconcile_completion: CompletionReconciler,
    ready_output: &mut impl io::Write,
    origins: impl FnOnce(
        &super::SqliteRepository,
    ) -> io::Result<Arc<crate::origin_credentials::Coordinator>>,
) -> io::Result<()> {
    let mut config =
        parse_args(args).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let controls = start_control_reader()?;
    let startup = receive_start(&controls)?;
    let control_version = startup.config.control_version;
    let tls = startup
        .generation
        .as_ref()
        .map(|_| ephemeral_tls())
        .transpose()?;
    config.auth_token = Some(startup.config.bearer_token);
    let authentication = AuthenticationConfig::from_server_config(&config)
        .map_err(|_| input_error("managed authentication configuration is invalid"))?;
    if should_stop(&controls, control_version)? {
        return Ok(());
    }
    // Fail fast on an invalid allow list before touching the data directory
    // (ADR 0009 decision 1); Desktop injects the resolved directories through
    // NEXUM_ALLOWED_SAVE_DIRS / NEXUM_DOWNLOAD_DIR.
    let confinement = crate::download_confinement::DownloadConfinement::resolve(&config)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

    let data_dir_lock = lock_data_dir(&config.data_dir)?;
    let opened = configured_core(&config)?;
    let inspections = Arc::new(crate::torrent_inspection::Inspector::new()?);
    let _inspection_shutdown = inspections.shutdown_guard();
    let origins = origins(&opened.core.repository)?;
    let state = Arc::new(Mutex::new(ServerState {
        origins,
        core: opened.core,
        pending_completions: opened.pending_completions,
        namespace: opened.namespace,
        worker_leases: HashMap::new(),
        queued_namespace_errors: HashMap::new(),
        ftp: opened.ftp,
        completed_cleanup: opened.completed_cleanup,
        _data_dir_lock: data_dir_lock,
        data_dir: std::fs::canonicalize(&config.data_dir)?,
        confinement,
        active_http: HashMap::new(),
        stopped_http: HashMap::new(),
        reconcile_completion,
        events: EventHub::default(),
        authentication,
        rate_limiter: None,
        inspections,
    }));
    #[cfg(all(test, target_os = "macos"))]
    crate::ftp_recovery::tests::configure_bootstrap(&state);
    // A termination signal reaches the managed child too (terminal Ctrl-C,
    // kill); the watcher's hook persists progress exactly like the control
    // channel's stop path below.
    let hook_state = Arc::clone(&state);
    crate::shutdown::register_shutdown_hook(move || crate::persist_pending_progress(&hook_state));
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let endpoint = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let connection_limiter = ConnectionLimiter::new(config.max_connections);

    spawn_event_pump(Arc::clone(&state));
    if should_stop(&controls, control_version)? {
        return Ok(());
    }
    let ready = ManagedReady {
        control_version: MANAGED_CONTROL_VERSION,
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: RpcDispatcher::version().to_string(),
        process_id: std::process::id(),
        endpoint,
    };
    if let Some((_, certificate_der)) = &tls {
        let ready = ManagedTlsReady {
            control_version: MANAGED_TLS_CONTROL_VERSION,
            server_version: ready.server_version,
            protocol_version: ready.protocol_version,
            process_id: ready.process_id,
            endpoint,
            generation: startup.generation.expect("TLS startup has a generation"),
            certificate_der: certificate_der.clone(),
        };
        write_managed_frame(ready_output, &ready)?;
    } else {
        write_managed_frame(ready_output, &ready)?;
    }
    eprintln!("Nexum managed server is ready");
    crate::origin_credentials::spawn_recovery(&state);
    kick_transfer_dispatch(&state);
    crate::spawn_orphan_scan(Arc::clone(&state));

    loop {
        if crate::shutdown::received() {
            // The shutdown watcher already ran the persistence hook before
            // raising the flag; just stop serving.
            return Ok(());
        }
        if should_stop(&controls, control_version)? {
            // Returning from main terminates all workers. Do not join network reads or
            // cancel/remove downloads; their persisted partials are recovered on restart.
            crate::persist_pending_progress(&state);
            return Ok(());
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // macOS inherits the listener's nonblocking mode on accepted sockets.
                stream.set_nonblocking(false)?;
                let Some(permit) = connection_limiter.try_acquire() else {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                };
                let state = Arc::clone(&state);
                let tls_config = tls.as_ref().map(|(config, _)| Arc::clone(config));
                let result = std::thread::Builder::new()
                    .name("nexum-managed-rpc".to_owned())
                    .spawn(move || {
                        let _permit = permit;
                        let stream = match tls_config {
                            Some(config) => {
                                // A client that stalls before TLS must release its connection slot.
                                if stream.set_read_timeout(Some(STARTUP_TIMEOUT)).is_err()
                                    || stream.set_write_timeout(Some(STARTUP_TIMEOUT)).is_err()
                                {
                                    return;
                                }
                                let Ok(connection) = ServerConnection::new(config) else {
                                    return;
                                };
                                let shared =
                                    SharedStream::tls(StreamOwned::new(connection, stream));
                                if shared.complete_handshake().is_err() {
                                    return;
                                }
                                shared
                            }
                            None => SharedStream::plain(stream),
                        };
                        if let Err(error) = handle_connection(stream, state) {
                            eprintln!("managed connection error: {error}");
                        }
                    });
                if let Err(error) = result {
                    eprintln!("could not start managed connection worker: {error}");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(CONTROL_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn start() -> ManagedControl {
        ManagedControl::Start(ManagedStartup {
            control_version: MANAGED_CONTROL_VERSION,
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: RpcDispatcher::version().to_string(),
            bearer_token: "a".repeat(64),
        })
    }

    #[test]
    fn valid_start_is_followed_by_control_pipe_eof() {
        let mut bytes = Vec::new();
        write_managed_frame(&mut bytes, &start()).unwrap();
        let (sender, receiver) = mpsc::sync_channel(2);
        read_controls(&mut Cursor::new(bytes), sender);
        receive_start(&receiver).unwrap();
        assert!(should_stop(&receiver, MANAGED_CONTROL_VERSION).unwrap());
    }

    #[test]
    fn duplicate_start_and_version_mismatch_shutdown_fail_closed() {
        let (sender, receiver) = mpsc::sync_channel(2);
        sender.send(ControlEvent::Frame(start())).unwrap();
        assert!(should_stop(&receiver, MANAGED_CONTROL_VERSION).is_err());
        sender
            .send(ControlEvent::Frame(ManagedControl::Shutdown {
                control_version: MANAGED_CONTROL_VERSION + 1,
            }))
            .unwrap();
        assert!(should_stop(&receiver, MANAGED_CONTROL_VERSION).is_err());
    }

    #[test]
    fn malformed_control_does_not_include_frame_payload_in_error() {
        let secret = "private-token-do-not-log";
        let mut bytes = Vec::new();
        write_managed_frame(&mut bytes, &serde_json::json!({"type": secret})).unwrap();
        let (sender, receiver) = mpsc::sync_channel(1);
        read_controls(&mut Cursor::new(bytes), sender);
        let error = receive_start(&receiver).unwrap_err();
        assert!(!error.to_string().contains(secret));
    }
}

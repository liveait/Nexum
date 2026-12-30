fn claim_for_test(
    state: ServerState,
) -> (ServerState, Result<Option<HttpTransfer>, RpcErrorObject>) {
    let shared = Arc::new(Mutex::new(state));
    let result = claim_next_http_transfer(&shared);
    let state = Arc::try_unwrap(shared).ok().unwrap().into_inner().unwrap();
    (state, result)
}
use super::*;
use nexum_core::nexum_domain::{Destination, DownloadSource};
use nexum_core::nexum_engine::HttpEngine;
use nexum_core::nexum_storage::TaskRepository;
use nexum_core::nexum_task::DownloadTask;
use serde_json::{Value, json};
use std::io::BufRead;
use std::sync::atomic::AtomicU64;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

// pub(super) so the main tests module can reuse the fixture and the
// ServerState builder for the shutdown-hook test.
pub(super) struct RecoveryFixture {
    pub(super) root: PathBuf,
    pub(super) data: PathBuf,
    pub(super) destination: PathBuf,
    pub(super) source: String,
    pub(super) context: CompletionContext,
}

impl RecoveryFixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "nexum-recovery-ready-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        let mut directory = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let data = root.join("data");
        std::fs::create_dir(&data).unwrap();
        let destination = root.join("download");
        let partial = resumable_partial_path(&destination);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/complete", listener.local_addr().unwrap());
        let origin = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            loop {
                request.clear();
                reader.read_line(&mut request).unwrap();
                if request == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\ncomplete bytes")
                .unwrap();
        });
        let context = CompletionContext::new("recover", &data);
        let progress = HttpEngine::new()
            .download_to_resumable_with_completion(
                &source,
                destination.to_str().unwrap(),
                &partial,
                &context,
                &HttpTransferControl::new(),
                |_| Ok(()),
            )
            .unwrap();
        origin.join().unwrap();
        let mut task = DownloadTask::new(
            "recover",
            DownloadSource::new(&source),
            Destination::new(destination.to_string_lossy()),
        );
        task.state = TaskState::Downloading;
        task.progress = progress;
        SqliteRepository::open(data.join(DATABASE_FILE))
            .unwrap()
            .insert(task.into())
            .unwrap();
        Self {
            root,
            data,
            destination,
            source,
            context,
        }
    }
}

impl Drop for RecoveryFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn startup_defers_completion_digest_validation() {
    let fixture = RecoveryFixture::new();
    let receipt_path = completion_receipt_path(&fixture.context);
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    // This remains a bounded, correctly bound v1 receipt. Only a full digest
    // check can reject it; startup must leave that check for a controlled worker.
    receipt["file"]["sha256"] = json!("0".repeat(64));
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let core = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
    assert_eq!(
        core.core.tasks.get(&TaskId::from("recover")).unwrap().state,
        TaskState::Queued,
        "startup hashed the downloaded file instead of deferring validation"
    );
    assert!(receipt_path.exists());
    assert_eq!(
        std::fs::read(&fixture.destination).unwrap(),
        b"complete bytes"
    );
}

const CHILD_DIRECTORY: &str = "NEXUM_UNIT_RECOVERY_DIRECTORY";
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn gated_reconcile(
    transfer: &HttpTransfer,
) -> Result<nexum_core::nexum_domain::Progress, EngineError> {
    let root = PathBuf::from(std::env::var_os(CHILD_DIRECTORY).unwrap());
    std::fs::write(root.join("worker-started"), b"started").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("release-worker").exists()
        && !transfer.control.is_pause_requested()
        && !transfer.control.is_cancelled()
    {
        assert!(
            Instant::now() < deadline,
            "test did not release recovery verifier"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Enter the real verifier. A pause request now stops at its first digest
    // checkpoint; cancellation uses the real terminal/control path as well.
    reconcile_http_transfer(transfer)
}

// A subprocess entry in the unit-test executable, absent from production builds.
// It exercises the same managed bootstrap/RPC/worker loop with a controllable
// verifier dependency. Readiness has a dedicated pipe file because the Rust
// test runner also writes its own progress text to stdout.
#[test]
fn managed_recovery_child() {
    let Some(root) = std::env::var_os(CHILD_DIRECTORY).map(PathBuf::from) else {
        return;
    };
    let args = vec![
        "--managed".into(),
        "--data-dir".into(),
        root.join("data").to_str().unwrap().into(),
    ];
    let mut output = File::create(root.join("ready-frame")).unwrap();
    let result = managed::run_with(&args, gated_reconcile, &mut output);
    if let Err(error) = &result {
        eprintln!("test managed child: {error}");
    }
    // Production main also exits without joining stalled recovery workers on
    // EOF. Explicit exit prevents the test runner from retaining that worker.
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}

struct RecoveryChild {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    endpoint: String,
    root: PathBuf,
}

impl RecoveryChild {
    fn start(fixture: &RecoveryFixture) -> Self {
        use std::process::{Command, Stdio};
        for name in ["ready-frame", "worker-started"] {
            let _ = std::fs::remove_file(fixture.root.join(name));
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery_readiness_tests::managed_recovery_child",
                "--nocapture",
            ])
            .env(CHILD_DIRECTORY, &fixture.root)
            .env("NEXUM_ALLOWED_SAVE_DIRS", &fixture.root)
            .stdin(Stdio::piped())
            .stdout(File::create(fixture.root.join("child-stdout")).unwrap())
            .stderr(File::create(fixture.root.join("child-stderr")).unwrap())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        nexum_protocol::managed::write_managed_frame(
            &mut stdin,
            &json!({
                "type": "start", "control_version": 1,
                "server_version": env!("CARGO_PKG_VERSION"), "protocol_version": "1",
                "bearer_token": TOKEN
            }),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        let endpoint = loop {
            let bytes = std::fs::read(fixture.root.join("ready-frame")).unwrap_or_default();
            if bytes.len() >= 4 {
                let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
                if bytes.len() == 4 + length {
                    let ready: Value = serde_json::from_slice(&bytes[4..]).unwrap();
                    assert_eq!(ready["process_id"], child.id());
                    break ready["endpoint"].as_str().unwrap().to_owned();
                }
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before Ready"
            );
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("blocked recovery delayed Ready beyond six seconds");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        Self {
            child,
            stdin: Some(stdin),
            endpoint,
            root: fixture.root.clone(),
        }
    }

    fn wait_started(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.root.join("worker-started").exists() {
            assert!(Instant::now() < deadline, "recovery worker did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn call(&self, method: &str, params: Option<Value>) -> Value {
        let mut stream = TcpStream::connect(&self.endpoint).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
                "credential": {"Bearer": {"token": TOKEN}}
            })
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    fn wait_state(&self, id: &str, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let task = self.call("task.get", Some(json!({"id": id})));
            if task["state"] == expected {
                return;
            }
            assert!(Instant::now() < deadline, "expected {expected}, got {task}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn eof(&mut self) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "managed shutdown waited for recovery hashing"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for RecoveryChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn managed_ready_and_rpc_remain_available_during_controlled_recovery() {
    let fixture = RecoveryFixture::new();
    let mut server = RecoveryChild::start(&fixture);
    server.wait_started();
    // Verification is deliberately blocked until after Ready and these RPCs.
    assert_eq!(server.call("server.version", None), json!("1"));
    assert!(completion_receipt_path(&fixture.context).exists());
    server.call(
        "task.create",
        Some(json!({
            "id": "overlap", "source": fixture.source,
            "destination": fixture.destination.to_string_lossy()
        })),
    );
    server.call("task.queue", Some(json!({"id": "overlap"})));
    assert_eq!(
        server.call("task.get", Some(json!({"id": "overlap"})))["state"],
        "Queued"
    );
    assert_eq!(
        server.call("task.pause", Some(json!({"id": "recover"}))),
        true
    );
    let paused = server.call("task.get", Some(json!({"id": "recover"})));
    assert_eq!(paused["state"], "Paused");
    assert_eq!(
        server.call("task.get", Some(json!({"id": "overlap"})))["state"],
        "Queued"
    );
    assert_eq!(
        std::fs::read(&fixture.destination).unwrap(),
        b"complete bytes"
    );
    assert!(completion_receipt_path(&fixture.context).exists());
    // A paused recovery still reserves its target while releasing its scheduler
    // slot. Resuming performs the actual digest and exact completion commit.
    assert_eq!(
        server.call("task.resume", Some(json!({"id": "recover"}))),
        true
    );
    server.wait_state("recover", "Completed");
    let complete = server.call("task.get", Some(json!({"id": "recover"})));
    assert_eq!(complete["downloaded_bytes"], 14);
    assert_eq!(complete["total_bytes"], 14);
    assert_eq!(complete["error"], Value::Null);
    server.eof();
    let stored = SqliteRepository::open(fixture.data.join(DATABASE_FILE))
        .unwrap()
        .get(&TaskId::from("recover"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress.downloaded_bytes, 14);
}

#[test]
fn managed_cancellation_stops_recovery_before_staging_publication() {
    let fixture = RecoveryFixture::new();
    let partial = resumable_partial_path(&fixture.destination);
    std::fs::rename(&fixture.destination, &partial).unwrap();
    let mut server = RecoveryChild::start(&fixture);
    server.wait_started();
    assert_eq!(
        server.call("task.remove", Some(json!({"id": "recover"}))),
        true
    );
    assert_eq!(server.call("task.list", None), json!([]));
    assert!(!fixture.destination.exists());
    assert!(!partial.exists());
    assert!(!completion_receipt_path(&fixture.context).exists());
    server.eof();
    assert!(
        SqliteRepository::open(fixture.data.join(DATABASE_FILE))
            .unwrap()
            .get(&TaskId::from("recover"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn managed_eof_preserves_blocked_recovery_for_the_next_process() {
    let fixture = RecoveryFixture::new();
    let partial = resumable_partial_path(&fixture.destination);
    std::fs::rename(&fixture.destination, &partial).unwrap();
    let mut server = RecoveryChild::start(&fixture);
    server.wait_started();
    server.eof();
    assert!(partial.exists());
    assert!(!fixture.destination.exists());
    assert!(completion_receipt_path(&fixture.context).exists());
    std::fs::write(fixture.root.join("release-worker"), b"resume").unwrap();
    let mut restarted = RecoveryChild::start(&fixture);
    restarted.wait_state("recover", "Completed");
    assert_eq!(
        std::fs::read(&fixture.destination).unwrap(),
        b"complete bytes"
    );
    restarted.eof();
}

#[test]
fn a_receipt_removed_while_queued_never_turns_recovery_into_a_download() {
    let fixture = RecoveryFixture::new();
    let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
    std::fs::remove_file(completion_receipt_path(&fixture.context)).unwrap();
    std::fs::remove_file(&fixture.destination).unwrap();
    let state = state_for(&fixture, opened);
    let (state, result) = claim_for_test(state);
    let transfer = result.unwrap().unwrap();
    assert!(transfer.recovery_only);
    let control = transfer.control.clone();
    let state = Arc::new(Mutex::new(state));
    run_http_transfer(Arc::clone(&state), transfer);
    let state = state.lock().unwrap();
    let task = state.core.tasks.get(&TaskId::from("recover")).unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert!(
        task.last_error
            .as_deref()
            .unwrap()
            .contains("pending completion receipt disappeared")
    );
    assert!(state.core.scheduler.next_queued_task().is_none());
    assert!(state.namespace.http_idle() && state.worker_leases.is_empty());
    assert!(state.active_http.is_empty());
    assert!(control.is_finished());
    assert!(!fixture.destination.exists());
}

pub(super) fn state_for(fixture: &RecoveryFixture, opened: OpenedCore) -> ServerState {
    ServerState {
        origins: origin_credentials::Coordinator::production(&opened.core.repository).unwrap(),
        core: opened.core,
        pending_completions: opened.pending_completions,
        namespace: opened.namespace,
        worker_leases: HashMap::new(),
        queued_namespace_errors: HashMap::new(),
        ftp: opened.ftp,
        completed_cleanup: opened.completed_cleanup,
        _data_dir_lock: lock_data_dir(&fixture.data).unwrap(),
        data_dir: fixture.data.clone(),
        confinement: DownloadConfinement::for_test(Some(vec![fixture.root.clone()]), None),
        active_http: HashMap::new(),
        stopped_http: HashMap::new(),
        reconcile_completion: reconcile_http_transfer,
        events: EventHub::default(),
        authentication: AuthenticationConfig {
            required: false,
            credential: None,
        },
        rate_limiter: None,
        inspections: Arc::new(torrent_inspection::Inspector::new().unwrap()),
    }
}

#[test]
fn deferred_digest_failure_keeps_evidence_and_does_not_requeue() {
    let fixture = RecoveryFixture::new();
    let receipt_path = completion_receipt_path(&fixture.context);
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    receipt["file"]["sha256"] = json!("0".repeat(64));
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
    let state = state_for(&fixture, opened);
    let (state, result) = claim_for_test(state);
    let transfer = result.unwrap().unwrap();
    let control = transfer.control.clone();
    let state = Arc::new(Mutex::new(state));
    run_http_transfer(Arc::clone(&state), transfer);
    let mut state = state.lock().unwrap();
    let task = state.core.tasks.get(&TaskId::from("recover")).unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert!(
        task.last_error
            .as_deref()
            .unwrap()
            .contains("does not match the completed response")
    );
    assert!(state.core.scheduler.next_queued_task().is_none());
    assert!(control.is_finished());
    assert!(receipt_path.exists());
    assert_eq!(
        std::fs::read(&fixture.destination).unwrap(),
        b"complete bytes"
    );
    let stored = SqliteRepository::open(fixture.data.join(DATABASE_FILE))
        .unwrap()
        .get(&TaskId::from("recover"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Failed);
    assert_eq!(stored.last_error, task.last_error);
    let events = state.core.drain_task_events();
    assert!(events.iter().any(|event| matches!(
        event,
        nexum_core::nexum_task::TaskEvent::StateChanged {
            to: TaskState::Failed,
            ..
        }
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, nexum_core::nexum_task::TaskEvent::Removed { .. })),
        "a failed recovery must remain visible to event consumers"
    );
}

#[cfg(unix)]
#[test]
fn queued_recovery_with_a_missing_receipt_and_symlink_fails_visibly() {
    let fixture = RecoveryFixture::new();
    let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
    let state = state_for(&fixture, opened);
    // Make the receipt lookup return ENOTDIR after startup witnessed the
    // bound evidence. A transient error must preserve its sticky disposition.
    let receipt = completion_receipt_path(&fixture.context);
    let journals = receipt.parent().unwrap();
    let moved = fixture.root.join("saved-receipts");
    std::fs::rename(journals, &moved).unwrap();
    std::fs::write(journals, b"temporary obstruction").unwrap();
    let (state, refused) = claim_for_test(state);
    assert!(refused.err().unwrap().message.contains("receipt lookup"));
    assert!(state.pending_completions.contains(&TaskId::from("recover")));
    assert_eq!(
        state.core.tasks.get(&"recover".into()).unwrap().state,
        TaskState::Queued
    );
    std::fs::remove_file(journals).unwrap();
    std::fs::rename(moved, journals).unwrap();
    std::fs::remove_file(receipt).unwrap();
    let original = fixture.root.join("original");
    std::fs::rename(&fixture.destination, &original).unwrap();
    std::os::unix::fs::symlink(&original, &fixture.destination).unwrap();
    let (state, result) = claim_for_test(state);
    let transfer = result
        .unwrap()
        .expect("known recovery must reach its verifier despite a replaced destination");
    assert!(transfer.recovery_only);
    let state = Arc::new(Mutex::new(state));
    run_http_transfer(Arc::clone(&state), transfer);
    let state = state.lock().unwrap();
    assert_eq!(
        state
            .core
            .tasks
            .get(&TaskId::from("recover"))
            .unwrap()
            .state,
        TaskState::Failed
    );
    assert!(
        std::fs::symlink_metadata(&fixture.destination)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(original).unwrap(), b"complete bytes");
}

fn assert_fresh_completed_response_is_not_retried(reject_failure_save: bool) {
    use nexum_core::nexum_domain::Progress;
    use nexum_core::nexum_task::TaskEvent;

    let fixture = RecoveryFixture::new();
    let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
    let state = state_for(&fixture, opened);
    let (mut state, result) = claim_for_test(state);
    let transfer = result.unwrap().unwrap();
    let id = TaskId::from("recover");
    // A fresh transfer has not yet registered pending recovery when its
    // Engine returns the first completed response and receipt.
    state.pending_completions.remove(&id);
    let previous_progress = Progress::new(5, Some(14));
    state
        .core
        .update_progress(&id, previous_progress.clone())
        .unwrap();
    state.core.drain_task_events();
    state.core.drain_scheduler_events();
    let database = rusqlite::Connection::open(fixture.data.join(DATABASE_FILE)).unwrap();
    let rejected_states = if reject_failure_save {
        "('completed', 'failed')"
    } else {
        "('completed')"
    };
    database
        .execute_batch(&format!(
            "CREATE TRIGGER reject_fresh_completion BEFORE UPDATE ON tasks
         WHEN NEW.state IN {rejected_states}
         BEGIN SELECT RAISE(FAIL, 'fresh completion save refused'); END;"
        ))
        .unwrap();
    let state = Arc::new(Mutex::new(state));
    // The real Engine already supplied complete bytes and a durable receipt.
    // Exercise the fresh-download branch synchronously, stopping precisely
    // after finalization and before run_http_transfer could dispatch anything.
    let (outcome, dispatch_next) =
        complete_http_transfer(&state, &transfer, false, Ok(Progress::new(14, Some(14))));
    assert_eq!(outcome, HttpWorkerOutcome::Failed);
    assert!(dispatch_next);
    let mut state = state.lock().unwrap();
    let task = state.core.tasks.get(&id).unwrap().clone();
    let stored = state.core.repository.get(&id).unwrap().unwrap();
    assert_eq!(task.progress, previous_progress);
    assert_eq!(stored.progress, previous_progress);
    assert!(
        state.core.scheduler.next_queued_task().is_none(),
        "completed response bytes must never enter the network retry queue"
    );
    let events = state.core.drain_task_events();
    if reject_failure_save {
        assert_eq!(task.state, TaskState::Downloading);
        assert_eq!(stored.state, TaskState::Downloading);
        assert_eq!(task.last_error, None);
        assert_eq!(stored.last_error, None);
        assert_eq!(state.core.scheduler.active_len(), 1);
        assert!(
            events.is_empty(),
            "a rejected terminal write must not expose transient states"
        );
    } else {
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(stored.state, TaskState::Failed);
        assert!(
            task.last_error
                .as_deref()
                .unwrap()
                .contains("could not finalize HTTP transfer")
        );
        assert_eq!(stored.last_error, task.last_error);
        assert_eq!(state.core.scheduler.active_len(), 0);
        assert_eq!(
            events,
            vec![TaskEvent::StateChanged {
                task_id: id,
                from: TaskState::Downloading,
                to: TaskState::Failed,
            }]
        );
    }
    assert!(state.core.drain_scheduler_events().is_empty());
    assert!(state.pending_completions.contains(&TaskId::from("recover")));
    assert!(completion_receipt_path(&fixture.context).exists());
    assert_eq!(
        std::fs::read(&fixture.destination).unwrap(),
        b"complete bytes"
    );
}

#[test]
fn fresh_completed_bytes_do_not_retry_when_completion_persistence_fails() {
    assert_fresh_completed_response_is_not_retried(false);
}

#[test]
fn fresh_completed_bytes_keep_claim_snapshot_when_all_terminal_writes_fail() {
    assert_fresh_completed_response_is_not_retried(true);
}

mod session_routing {
    use super::*;
    use nexum_core::nexum_domain::Progress;
    use nexum_core::nexum_engine::{
        EngineAdapter, EngineCapabilities, EngineRegistry, EngineTask, TransferSession,
    };
    use nexum_core::nexum_scheduler::{Priority, RetryPolicy};

    struct FactoryAdapter(Arc<dyn TransferSessionFactory>);

    impl EngineAdapter for FactoryAdapter {
        fn name(&self) -> &str {
            "test-session-factory"
        }

        fn capabilities(&self) -> EngineCapabilities {
            EngineCapabilities {
                supported_protocols: &["http", "https"],
                ..EngineCapabilities::BASIC
            }
        }

        fn session_factory(&self) -> Option<Arc<dyn TransferSessionFactory>> {
            Some(Arc::clone(&self.0))
        }

        fn start(
            &mut self,
            _id: &TaskId,
            _source: &str,
            _destination: &str,
        ) -> Result<EngineTask, EngineError> {
            panic!("Server must use the registered session factory")
        }

        fn pause(&mut self, _task: &EngineTask) -> Result<(), EngineError> {
            Err(EngineError::UnsupportedOperation("synchronous pause"))
        }

        fn resume(&mut self, _task: &EngineTask) -> Result<(), EngineError> {
            Err(EngineError::UnsupportedOperation("synchronous resume"))
        }

        fn remove(&mut self, _task: &EngineTask) -> Result<(), EngineError> {
            Err(EngineError::UnsupportedOperation("synchronous remove"))
        }

        fn progress(
            &self,
            task: &EngineTask,
        ) -> Result<nexum_core::nexum_domain::Progress, EngineError> {
            Err(EngineError::TaskNotFound(task.task_id.clone()))
        }

        fn state(&self, task: &EngineTask) -> Result<EngineTaskState, EngineError> {
            Err(EngineError::TaskNotFound(task.task_id.clone()))
        }
    }

    struct GatedFactory {
        delegate: Option<Arc<dyn TransferSessionFactory>>,
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
        calls: AtomicUsize,
    }

    impl TransferSessionFactory for GatedFactory {
        fn start(
            &self,
            request: TransferSessionRequest,
        ) -> Result<Box<dyn TransferSession>, EngineError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(|error| EngineError::Failed(error.to_string()))?;
            match &self.delegate {
                Some(factory) => factory.start(request),
                None => Err(EngineError::Failed("factory startup rejected".into())),
            }
        }
    }

    fn gated_factory(
        delegate: Option<Arc<dyn TransferSessionFactory>>,
    ) -> (Arc<GatedFactory>, Receiver<()>, SyncSender<()>) {
        let (entered_tx, entered) = mpsc::sync_channel(1);
        let (release, release_rx) = mpsc::sync_channel(1);
        let factory = Arc::new(GatedFactory {
            delegate,
            entered: entered_tx,
            release: Mutex::new(release_rx),
            calls: AtomicUsize::new(0),
        });
        (factory, entered, release)
    }

    fn routing_state(fixture: &RecoveryFixture, source: &str, retries: u32) -> ServerState {
        let mut core = Core::with_repository(
            SchedulerConfig {
                retry_policy: RetryPolicy {
                    max_retries: retries,
                },
                ..SchedulerConfig::default()
            },
            SqliteRepository::open(fixture.data.join("routing.sqlite")).unwrap(),
        )
        .unwrap();
        core.create_task(
            "routed",
            DownloadSource::new(source),
            Destination::new(fixture.root.join("routed").to_string_lossy()),
        )
        .unwrap();
        core.queue_task(&TaskId::from("routed"), Priority::NORMAL)
            .unwrap();
        state_for(
            fixture,
            OpenedCore {
                namespace: DownloadNamespace::new(Default::default(), Default::default()),
                ftp: Default::default(),
                completed_cleanup: HashSet::new(),
                core,
                pending_completions: HashSet::new(),
            },
        )
    }

    fn wait_control(control: &HttpTransferControl, predicate: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate() {
            assert!(
                Instant::now() < deadline,
                "control boundary was not reached"
            );
            assert!(!control.is_finished());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    struct PollGatedFactory {
        delegate: Arc<dyn TransferSessionFactory>,
        entered: SyncSender<()>,
        release: Mutex<Option<Receiver<()>>>,
    }

    impl TransferSessionFactory for PollGatedFactory {
        fn start(
            &self,
            request: TransferSessionRequest,
        ) -> Result<Box<dyn TransferSession>, EngineError> {
            Ok(Box::new(PollGatedSession {
                delegate: self.delegate.start(request)?,
                entered: self.entered.clone(),
                release: Mutex::new(self.release.lock().unwrap().take()),
            }))
        }
    }

    struct PollGatedSession {
        delegate: Box<dyn TransferSession>,
        entered: SyncSender<()>,
        release: Mutex<Option<Receiver<()>>>,
    }

    impl TransferSession for PollGatedSession {
        fn progress(&self) -> Progress {
            self.delegate.progress()
        }

        fn state(&self) -> EngineTaskState {
            if let Some(release) = self.release.lock().unwrap().take() {
                self.entered.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(10)).unwrap();
            } else {
                let _ = self.entered.try_send(());
            }
            self.delegate.state()
        }

        fn error(&self) -> Option<String> {
            self.delegate.error()
        }

        fn pause(&self) -> Result<(), EngineError> {
            self.delegate.pause()
        }

        fn resume(&self) -> Result<(), EngineError> {
            self.delegate.resume()
        }

        fn cancel(&self) {
            self.delegate.cancel();
        }

        fn wait(self: Box<Self>) -> (EngineTaskState, Progress) {
            self.delegate.wait()
        }
    }

    fn check_pause_with_blocked_progress_poll(reject_pause: bool) {
        let fixture = RecoveryFixture::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/routed", listener.local_addr().unwrap());
        let first = vec![b'a'; 32 * 1024];
        let second = vec![b'b'; 32 * 1024];
        let total = first.len() + second.len();
        let bytes_before_pause = first.len() as u64;
        let (send_first, allow_first) = mpsc::sync_channel(1);
        let (send_second, allow_second) = mpsc::sync_channel(1);
        let origin = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            assert!(line.starts_with("GET /routed "));
            while line != "\r\n" {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            allow_first.recv_timeout(Duration::from_secs(5)).unwrap();
            stream.write_all(&first).unwrap();
            allow_second.recv_timeout(Duration::from_secs(10)).unwrap();
            stream.write_all(&second).unwrap();
        });

        let mut state = routing_state(&fixture, &source, 0);
        let delegate = state
            .core
            .engines
            .session_factory_for_protocol("http")
            .unwrap();
        let (poll_entered, wait_for_poll) = mpsc::sync_channel(1);
        let (release_poll, poll_release) = mpsc::sync_channel(1);
        let factory = PollGatedFactory {
            delegate,
            entered: poll_entered,
            release: Mutex::new(Some(poll_release)),
        };
        state.core.engines = EngineRegistry::new();
        state
            .core
            .engines
            .register(Box::new(FactoryAdapter(Arc::new(factory))));
        let id = TaskId::from("routed");
        let (mut state, result) = claim_for_test(state);
        let transfer = result.unwrap().unwrap();
        let control = transfer.control.clone();
        let partial = transfer.partial_path.clone();
        let initial = state.core.repository.get(&id).unwrap().unwrap();
        state.core.drain_task_events();
        state.core.drain_scheduler_events();
        let database_path = fixture.data.join("routing.sqlite");
        if reject_pause {
            let db = rusqlite::Connection::open(&database_path).unwrap();
            db.execute_batch(
                "CREATE TRIGGER reject_pause BEFORE UPDATE ON tasks
                WHEN NEW.state = 'paused' BEGIN SELECT RAISE(FAIL, 'pause save refused'); END;",
            )
            .unwrap();
        }
        let state = Arc::new(Mutex::new(state));
        let worker_state = Arc::clone(&state);
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        wait_for_poll.recv_timeout(Duration::from_secs(5)).unwrap();
        send_first.send(()).unwrap();
        wait_control(&control, || {
            std::fs::metadata(&partial).is_ok_and(|metadata| metadata.len() == bytes_before_pause)
        });

        let rpc_state = Arc::clone(&state);
        let (pause_response, wait_for_pause) = mpsc::sync_channel(1);
        let pause = std::thread::spawn(move || {
            let request = RpcRequest::new(1, "task.pause", Some(json!({"id":"routed"})));
            pause_response
                .send(dispatch_server_request(&rpc_state, &request).unwrap())
                .unwrap();
        });
        let response = wait_for_pause.recv_timeout(Duration::from_secs(5)).unwrap();
        pause.join().unwrap();
        let paused_control = control.is_paused();
        let view = dispatch_server_request(
            &state,
            &RpcRequest::new(2, "task.get", Some(json!({"id":"routed"}))),
        )
        .unwrap()
        .result
        .unwrap();
        let stored = SqliteRepository::open(&database_path)
            .unwrap()
            .get(&id)
            .unwrap()
            .unwrap();
        let (active_slots, task_events, scheduler_events) = {
            let mut locked = state.lock().unwrap();
            (
                locked.core.scheduler.active_len(),
                locked.core.drain_task_events(),
                locked.core.drain_scheduler_events(),
            )
        };
        assert_eq!(
            std::fs::metadata(&partial).unwrap().len(),
            bytes_before_pause
        );
        // Unblock both sides before asserting on the captured snapshot so a
        // regression leaves no paused worker or fixture thread behind.
        release_poll.send(()).unwrap();
        wait_for_poll.recv_timeout(Duration::from_secs(5)).unwrap();
        let stored_after_poll = SqliteRepository::open(&database_path)
            .unwrap()
            .get(&id)
            .unwrap()
            .unwrap();
        if paused_control {
            if reject_pause {
                control.resume().unwrap();
            } else {
                let request = RpcRequest::new(3, "task.resume", Some(json!({"id":"routed"})));
                assert_eq!(
                    dispatch_server_request(&state, &request).unwrap().result,
                    Some(json!(true))
                );
            }
        }
        send_second.send(()).unwrap();
        origin.join().unwrap();
        worker.join().unwrap();
        assert_eq!(
            state.lock().unwrap().core.tasks.get(&id).unwrap().state,
            TaskState::Completed
        );
        let contents = std::fs::read(fixture.root.join("routed")).unwrap();
        assert_eq!(
            contents[..bytes_before_pause as usize],
            vec![b'a'; bytes_before_pause as usize]
        );
        assert_eq!(
            contents[bytes_before_pause as usize..],
            vec![b'b'; bytes_before_pause as usize]
        );
        if reject_pause {
            assert!(response.error.is_some());
            assert!(!paused_control);
            assert_eq!(view["state"], "Downloading");
            assert_eq!(view["downloaded_bytes"], initial.progress.downloaded_bytes);
            assert_eq!(stored, initial);
            assert_eq!(active_slots, 1);
            assert!(task_events.is_empty());
            assert!(scheduler_events.is_empty());
        } else {
            assert_eq!(response.result, Some(json!(true)));
            assert!(paused_control);
            assert_eq!(view["state"], "Paused");
            assert_eq!(view["downloaded_bytes"], bytes_before_pause);
            assert_eq!(stored.state, TaskState::Paused);
            assert_eq!(
                stored.progress,
                Progress::new(bytes_before_pause, Some(total as u64))
            );
            assert_eq!(stored_after_poll, stored);
            assert_eq!(active_slots, 0);
        }
    }

    #[test]
    fn pause_persists_worker_progress_while_poller_is_blocked() {
        check_pause_with_blocked_progress_poll(false);
    }

    #[test]
    fn rejected_pause_leaves_progress_and_slot_unchanged() {
        check_pause_with_blocked_progress_poll(true);
    }

    #[test]
    fn registered_factory_starts_outside_core_lock_and_downloads_real_http() {
        let fixture = RecoveryFixture::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = format!("http://{}/routed", listener.local_addr().unwrap());
        let origin = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /routed "));
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nrouted bytes").unwrap();
        });
        let mut state = routing_state(&fixture, &source, 0);
        let delegate = state
            .core
            .engines
            .session_factory_for_protocol("http")
            .unwrap();
        let (factory, entered, release) = gated_factory(Some(delegate));
        state.core.engines = EngineRegistry::new();
        state
            .core
            .engines
            .register(Box::new(FactoryAdapter(factory.clone())));
        let (state, result) = claim_for_test(state);
        let transfer = result.unwrap().unwrap();
        let state = Arc::new(Mutex::new(state));
        let worker_state = Arc::clone(&state);
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        // The actual RPC dispatcher must remain available while start is gated.
        let rpc_state = Arc::clone(&state);
        let (response_tx, response_rx) = mpsc::sync_channel(1);
        let rpc = std::thread::spawn(move || {
            response_tx
                .send(dispatch_server_request(
                    &rpc_state,
                    &RpcRequest::new(1, "task.list", None),
                ))
                .unwrap();
        });
        let response = response_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("factory startup held the Core lock")
            .unwrap();
        rpc.join().unwrap();
        assert!(response.error.is_none());
        assert_eq!(response.result.unwrap().as_array().unwrap().len(), 1);
        release.send(()).unwrap();
        worker.join().unwrap();
        origin.join().unwrap();
        let state = state.lock().unwrap();
        let task = state.core.tasks.get(&TaskId::from("routed")).unwrap();
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(task.progress.downloaded_bytes, 12);
        assert_eq!(task.progress.total_bytes, Some(12));
        assert_eq!(
            std::fs::read(fixture.root.join("routed")).unwrap(),
            b"routed bytes"
        );
        assert_eq!(factory.calls.load(Ordering::SeqCst), 1);
        assert!(state.active_http.is_empty());
        assert!(state.namespace.http_idle() && state.worker_leases.is_empty());
        assert_eq!(state.core.scheduler.active_len(), 0);
        assert!(
            !completion_receipt_path(&CompletionContext::new("routed", &fixture.data)).exists()
        );
    }

    #[test]
    fn factory_start_failure_wakes_pending_pause_and_releases_claim() {
        let fixture = RecoveryFixture::new();
        let mut state = routing_state(&fixture, "http://127.0.0.1:1/unused", 0);
        let (factory, entered, release) = gated_factory(None);
        state.core.engines = EngineRegistry::new();
        state
            .core
            .engines
            .register(Box::new(FactoryAdapter(factory.clone())));
        let (state, result) = claim_for_test(state);
        let transfer = result.unwrap().unwrap();
        let control = transfer.control.clone();
        let state = Arc::new(Mutex::new(state));
        let worker_state = Arc::clone(&state);
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let pause_state = Arc::clone(&state);
        let (paused_tx, paused) = mpsc::sync_channel(1);
        let pause = std::thread::spawn(move || {
            let request = RpcRequest::new(2, "task.pause", Some(json!({"id":"routed"})));
            paused_tx
                .send(dispatch_server_request(&pause_state, &request))
                .unwrap();
        });
        wait_control(&control, || control.is_pause_requested());
        release.send(()).unwrap();
        assert!(
            paused
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .error
                .is_some()
        );
        pause.join().unwrap();
        worker.join().unwrap();
        let state = state.lock().unwrap();
        let task = state.core.tasks.get(&TaskId::from("routed")).unwrap();
        assert_eq!(task.state, TaskState::Failed);
        assert!(
            task.last_error
                .as_deref()
                .unwrap()
                .contains("factory startup rejected")
        );
        assert!(control.is_finished());
        assert!(state.active_http.is_empty());
        assert!(state.namespace.http_idle() && state.worker_leases.is_empty());
        assert_eq!(state.core.scheduler.active_len(), 0);
        assert!(!fixture.root.join("routed").exists());
        assert_eq!(factory.calls.load(Ordering::SeqCst), 1);
    }

    // A real HTTP session holds an incomplete response. Tests choose the
    // point at which the server-side progress loop may observe cancellation.
    struct OpenResponse {
        url: String,
        receiving: Receiver<()>,
        release: SyncSender<()>,
        origin: std::thread::JoinHandle<()>,
    }
    impl OpenResponse {
        fn new() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/body", listener.local_addr().unwrap());
            let (connected, receiving) = mpsc::sync_channel(1);
            let (release, go) = mpsc::sync_channel(1);
            let origin = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"v1\"\r\nConnection: close\r\n\r\npart").unwrap();
                connected.send(()).unwrap();
                go.recv_timeout(Duration::from_secs(8)).unwrap();
                let _ = stream.write_all(b"done");
            });
            Self {
                url,
                receiving,
                release,
                origin,
            }
        }
        fn finish(self) {
            self.release.send(()).unwrap();
            self.origin.join().unwrap();
        }
    }

    #[test]
    fn fresh_parent_initialization_fences_controls_and_unwinds_a_failed_creation() {
        let fixture = RecoveryFixture::new();
        let body = OpenResponse::new();
        let mut state = routing_state(&fixture, &body.url, 0);
        let id = TaskId::from("routed");
        state.core.remove_task(&id).unwrap();
        let parent = fixture.root.join("missing/nested");
        let output = parent.join("file");
        state
            .core
            .create_task(
                "routed",
                DownloadSource::new(&body.url),
                Destination::new(output.to_str().unwrap()),
            )
            .unwrap();
        state.core.queue_task(&id, Priority::NORMAL).unwrap();
        let shared = Arc::new(Mutex::new(state));
        let (entered, inside) = mpsc::sync_channel(1);
        let (release, go) = mpsc::sync_channel(1);
        let claimant = shared.clone();
        let expected = parent.clone();
        let blocked = std::thread::spawn(move || {
            claim_http_with_parent_creation(&claimant, |path| {
                assert_eq!(path, expected);
                entered.send(()).unwrap();
                go.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "test directory creation denied",
                ))
            })
        });
        inside.recv_timeout(Duration::from_secs(5)).unwrap();
        let request = |method| RpcRequest::new(1, method, Some(json!({"id":"routed"})));
        assert_eq!(
            dispatch_server_request(&shared, &request("task.get"))
                .unwrap()
                .result
                .unwrap()["state"],
            "Queued"
        );
        for method in ["task.pause", "task.remove", "task.queue"] {
            assert!(
                dispatch_server_request(&shared, &request(method))
                    .unwrap()
                    .error
                    .unwrap()
                    .message
                    .contains("busy")
            );
        }
        {
            let state = shared.lock().unwrap();
            assert!(state.active_http.is_empty() && state.worker_leases.is_empty());
            assert_eq!(state.core.scheduler.active_len(), 0);
            assert!(state.namespace.mutation_busy(&id) && !state.namespace.http_idle());
        }
        release.send(()).unwrap();
        let Err(error) = blocked.join().unwrap() else {
            panic!("initialization should fail")
        };
        assert!(error.message.contains("test directory creation denied"));
        {
            let state = shared.lock().unwrap();
            assert!(state.namespace.http_idle() && !state.namespace.mutation_busy(&id));
            let row = state.core.repository.get(&id).unwrap().unwrap();
            assert_eq!(row.state, TaskState::Queued);
            assert!(
                row.last_error
                    .unwrap()
                    .contains("test directory creation denied")
            );
            assert_eq!(state.core.scheduler.active_len(), 0);
        }
        assert!(!parent.exists());
        assert!(matches!(
            body.receiving.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let transfer = claim_next_http_transfer(&shared).unwrap().unwrap();
        let worker_state = shared.clone();
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        body.receiving.recv_timeout(Duration::from_secs(5)).unwrap();
        body.finish();
        worker.join().unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"partdone");
        let state = shared.lock().unwrap();
        assert_eq!(
            state.core.repository.get(&id).unwrap().unwrap().state,
            TaskState::Completed
        );
        assert!(state.namespace.http_idle());
        assert_eq!(state.core.scheduler.active_len(), 0);
    }

    #[cfg(unix)]
    #[derive(Clone, Copy, PartialEq)]
    enum RemovalCase {
        RedirectedParent,
        ConcurrentPeer,
        RejectedDelete,
        #[cfg(target_os = "macos")]
        ReplacedCreatedParent,
    }
    #[cfg(unix)]
    fn active_remove_case(case: RemovalCase) {
        let peer_during_cancel = case != RemovalCase::RedirectedParent;
        use std::fs;
        let fixture = RecoveryFixture::new();
        #[cfg(target_os = "macos")]
        let created = case == RemovalCase::ReplacedCreatedParent;
        #[cfg(not(target_os = "macos"))]
        let created = false;
        let owner_dir = fixture
            .root
            .join(if created { "missing/nested" } else { "owner" });
        let neighbor_dir = fixture.root.join("neighbor");
        let alias = fixture.root.join("selected");
        if !created {
            fs::create_dir(&owner_dir).unwrap();
        }
        fs::create_dir(&neighbor_dir).unwrap();
        let input = if created {
            owner_dir.join("output")
        } else {
            std::os::unix::fs::symlink(&owner_dir, &alias).unwrap();
            alias.join("output")
        };
        let destination = owner_dir.join("output");
        let partial = resumable_partial_path(&destination);
        let metadata = nexum_core::nexum_engine::resumable_metadata_path(&partial);
        let other_partial = neighbor_dir.join(partial.file_name().unwrap());
        let other_metadata = neighbor_dir.join(metadata.file_name().unwrap());
        let sentinel = neighbor_dir.join("output");
        for (path, bytes) in [
            (&other_partial, "neighbor partial"),
            (&other_metadata, "neighbor metadata"),
            (&sentinel, "neighbor final"),
        ] {
            fs::write(path, bytes).unwrap();
        }
        let body = OpenResponse::new();
        let mut state = routing_state(&fixture, &body.url, 0);
        let id = TaskId::from("routed");
        state.core.remove_task(&id).unwrap();
        state
            .core
            .create_task(
                "routed",
                DownloadSource::new(&body.url),
                Destination::new(input.to_str().unwrap()),
            )
            .unwrap();
        state.core.queue_task(&id, Priority::NORMAL).unwrap();
        let delegate = state
            .core
            .engines
            .session_factory_for_protocol("http")
            .unwrap();
        let (entered, poll) = mpsc::sync_channel(1);
        let (release, go) = mpsc::sync_channel(1);
        state.core.engines = EngineRegistry::new();
        state
            .core
            .engines
            .register(Box::new(FactoryAdapter(Arc::new(PollGatedFactory {
                delegate,
                entered,
                release: Mutex::new(Some(go)),
            }))));
        let state = Arc::new(Mutex::new(state));
        let transfer = claim_next_http_transfer(&state).unwrap().unwrap();
        assert_eq!(transfer.destination_path, destination);
        let control = transfer.control.clone();
        let worker_state = state.clone();
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        body.receiving.recv_timeout(Duration::from_secs(5)).unwrap();
        poll.recv_timeout(Duration::from_secs(5)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::metadata(&partial).is_err() || !metadata.is_file() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        #[cfg(target_os = "macos")]
        if created {
            let deadline = Instant::now() + Duration::from_secs(5);
            while control
                .session_progress()
                .is_none_or(|p| p.downloaded_bytes != 4)
            {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            let original_metadata = fs::read(&metadata).unwrap();
            let saved = fixture.root.join("saved-owner");
            fs::rename(&owner_dir, &saved).unwrap();
            fs::rename(&neighbor_dir, &owner_dir).unwrap();
            // Check the read-only boundary first. A broken binding fails this
            // assertion before any removal can touch a replacement entry.
            {
                let locked = state.lock().unwrap();
                let snapshot = locked.namespace.protection_snapshot();
                let lease = locked.worker_leases.get(&id).unwrap();
                assert!(
                    snapshot.verify_http_parents(lease).is_err(),
                    "a live writer must already hold its actual newly-created parent"
                );
            }
            let remove_state = state.clone();
            let remove = std::thread::spawn(move || {
                dispatch_server_request(
                    &remove_state,
                    &RpcRequest::new(1, "task.remove", Some(json!({"id":"routed"}))),
                )
                .unwrap()
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !control.is_cancelled() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            body.finish();
            release.send(()).unwrap();
            let response = remove.join().unwrap();
            worker.join().unwrap();
            assert!(
                response
                    .error
                    .unwrap()
                    .message
                    .contains("parent identity changed")
            );
            assert_eq!(
                fs::read(saved.join(partial.file_name().unwrap())).unwrap(),
                b"part"
            );
            assert_eq!(
                fs::read(saved.join(metadata.file_name().unwrap())).unwrap(),
                original_metadata
            );
            assert_eq!(fs::read(&partial).unwrap(), b"neighbor partial");
            assert_eq!(fs::read(&metadata).unwrap(), b"neighbor metadata");
            assert_eq!(fs::read(&destination).unwrap(), b"neighbor final");
            {
                let locked = state.lock().unwrap();
                let row = locked.core.repository.get(&id).unwrap().unwrap();
                assert_eq!(row.state, TaskState::Failed);
                assert!(row.last_error.unwrap().contains("parent identity changed"));
                assert!(locked.active_http.is_empty());
                assert_eq!(locked.core.scheduler.active_len(), 0);
                assert!(
                    locked.stopped_http.contains_key(&id) && locked.worker_leases.contains_key(&id)
                );
            }
            let request = RpcRequest::new(2, "task.remove", Some(json!({"id":"routed"})));
            assert!(
                dispatch_server_request(&state, &request)
                    .unwrap()
                    .error
                    .unwrap()
                    .message
                    .contains("parent identity changed")
            );
            fs::rename(&owner_dir, &neighbor_dir).unwrap();
            fs::rename(&saved, &owner_dir).unwrap();
            assert_eq!(
                dispatch_server_request(&state, &request).unwrap().result,
                Some(json!(true))
            );
            assert!(!partial.exists() && !metadata.exists());
            assert_eq!(fs::read(other_partial).unwrap(), b"neighbor partial");
            assert_eq!(fs::read(other_metadata).unwrap(), b"neighbor metadata");
            assert_eq!(fs::read(sentinel).unwrap(), b"neighbor final");
            let locked = state.lock().unwrap();
            assert!(locked.core.repository.get(&id).unwrap().is_none());
            assert!(locked.namespace.http_idle() && locked.stopped_http.is_empty());
            return;
        }
        if !peer_during_cancel {
            // The UI input no longer resolves to the claimed owner. Check
            // the output of the removal admission before invoking any unlink.
            fs::remove_file(&alias).unwrap();
            std::os::unix::fs::symlink(&neighbor_dir, &alias).unwrap();
        }
        let remove_state = state.clone();
        let expected = destination.clone();
        let remove_id = id.clone();
        let remove = std::thread::spawn(move || {
            let request = RpcRequest::new(1, "task.remove", Some(json!({"id":"routed"})));
            if peer_during_cancel {
                return dispatch_server_request(&remove_state, &request).unwrap();
            }
            let token =
                begin_legacy_http_mutation(&mut remove_state.lock().unwrap(), &remove_id).unwrap();
            remove_legacy_http_with_cleanup(
                &remove_state,
                &request,
                token,
                |task, context, path| {
                    assert_eq!(
                        path.map(|(destination, _)| destination),
                        Some(expected.as_path()),
                        "cleanup must use the worker binding"
                    );
                    assert_eq!(path.unwrap().1, resumable_partial_path(&expected));
                    cleanup_removed_http(task, context, path)
                },
            )
            .unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !control.is_cancelled() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let peer = peer_during_cancel.then(|| {
            let peer = OpenResponse::new();
            let mut locked = state.lock().unwrap();
            locked
                .core
                .create_task(
                    "peer",
                    DownloadSource::new(&peer.url),
                    Destination::new(fixture.root.join("peer-output").to_str().unwrap()),
                )
                .unwrap();
            locked
                .core
                .queue_task(&TaskId::from("peer"), Priority::NORMAL)
                .unwrap();
            drop(locked);
            dispatch_available_http_tasks(&state);
            peer.receiving.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(state.lock().unwrap().core.scheduler.active_len(), 2);
            peer
        });
        let db = rusqlite::Connection::open(fixture.data.join("routing.sqlite")).unwrap();
        if case == RemovalCase::RejectedDelete {
            db.execute_batch("CREATE TRIGGER reject_http_remove BEFORE DELETE ON tasks WHEN OLD.id='routed' BEGIN SELECT RAISE(ABORT,'test rejection'); END;").unwrap();
        }
        body.finish();
        release.send(()).unwrap();
        let response = remove.join().unwrap();
        worker.join().unwrap();
        if case == RemovalCase::RejectedDelete {
            let error = response.error.unwrap();
            assert_eq!(error.code, -32603);
            assert!(
                error.message.contains("origin database operation failed"),
                "{error:?}"
            );
            {
                let locked = state.lock().unwrap();
                let row = locked.core.repository.get(&id).unwrap().unwrap();
                assert_eq!(row.state, TaskState::Failed);
                assert!(row.last_error.unwrap().contains("retry task.remove"));
                assert_eq!(locked.core.scheduler.active_len(), 1);
                assert_eq!(locked.active_http.len(), 1);
                assert!(
                    locked.stopped_http.contains_key(&id) && locked.worker_leases.contains_key(&id)
                );
            }
            db.execute_batch("DROP TRIGGER reject_http_remove").unwrap();
            let retry = dispatch_server_request(
                &state,
                &RpcRequest::new(3, "task.remove", Some(json!({"id":"routed"}))),
            )
            .unwrap();
            assert_eq!(retry.result, Some(json!(true)), "{retry:?}");
        } else {
            assert_eq!(response.result, Some(json!(true)), "{response:?}");
        }
        assert!(!partial.exists() && !metadata.exists());
        assert_eq!(fs::read(&other_partial).unwrap(), b"neighbor partial");
        assert_eq!(fs::read(&other_metadata).unwrap(), b"neighbor metadata");
        assert_eq!(fs::read(&sentinel).unwrap(), b"neighbor final");
        {
            let locked = state.lock().unwrap();
            assert!(locked.core.repository.get(&id).unwrap().is_none());
            assert_eq!(
                locked.core.scheduler.active_len(),
                usize::from(peer_during_cancel)
            );
            assert_eq!(locked.active_http.len(), usize::from(peer_during_cancel));
            if peer_during_cancel {
                assert_eq!(
                    locked.core.tasks.get(&TaskId::from("peer")).unwrap().state,
                    TaskState::Downloading
                );
            }
        }
        if let Some(peer) = peer {
            peer.finish();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state.lock().unwrap().active_http.is_empty() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(
                fs::read(fixture.root.join("peer-output")).unwrap(),
                b"partdone"
            );
            assert_eq!(state.lock().unwrap().core.scheduler.active_len(), 0);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn active_remove_refuses_replacement_of_worker_created_parent() {
        active_remove_case(RemovalCase::ReplacedCreatedParent);
    }
    #[cfg(unix)]
    #[test]
    fn active_remove_uses_claimed_paths_after_parent_alias_changes() {
        active_remove_case(RemovalCase::RedirectedParent);
    }
    #[cfg(unix)]
    #[test]
    fn active_remove_keeps_lease_when_disjoint_peer_starts_during_cancel() {
        active_remove_case(RemovalCase::ConcurrentPeer);
    }

    #[cfg(unix)]
    #[test]
    fn active_remove_rejected_delete_settles_slot_and_retains_binding_for_retry() {
        active_remove_case(RemovalCase::RejectedDelete);
    }
    #[test]
    fn cancelled_factory_start_failure_does_not_retry() {
        let fixture = RecoveryFixture::new();
        let mut state = routing_state(&fixture, "http://127.0.0.1:1/unused", 3);
        let (factory, entered, release) = gated_factory(None);
        state.core.engines = EngineRegistry::new();
        state
            .core
            .engines
            .register(Box::new(FactoryAdapter(factory.clone())));
        let (state, result) = claim_for_test(state);
        let transfer = result.unwrap().unwrap();
        let control = transfer.control.clone();
        let state = Arc::new(Mutex::new(state));
        let worker_state = Arc::clone(&state);
        let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let remove_state = Arc::clone(&state);
        let remove = std::thread::spawn(move || {
            let request = RpcRequest::new(3, "task.remove", Some(json!({"id":"routed"})));
            dispatch_server_request(&remove_state, &request).unwrap()
        });
        wait_control(&control, || control.is_cancelled());
        release.send(()).unwrap();
        assert_eq!(remove.join().unwrap().result, Some(json!(true)));
        worker.join().unwrap();
        let state = state.lock().unwrap();
        assert!(state.core.tasks.get(&TaskId::from("routed")).is_none());
        assert!(state.core.scheduler.next_queued_task().is_none());
        assert_eq!(state.core.scheduler.active_len(), 0);
        assert!(state.active_http.is_empty());
        assert!(state.namespace.http_idle() && state.worker_leases.is_empty());
        assert_eq!(factory.calls.load(Ordering::SeqCst), 1);
        assert!(control.is_finished());
        assert!(!fixture.root.join("routed").exists());
    }

    #[test]
    fn factory_selection_errors_leave_task_unclaimed() {
        for ambiguous in [false, true] {
            let fixture = RecoveryFixture::new();
            let mut state = routing_state(&fixture, "http://127.0.0.1:1/unused", 0);
            state.core.engines = EngineRegistry::new();
            if ambiguous {
                state.core.engines.register(Box::new(HttpEngine::new()));
                state.core.engines.register(Box::new(HttpEngine::new()));
            }
            let (state, result) = claim_for_test(state);
            assert!(result.is_err());
            assert_eq!(
                state.core.tasks.get(&TaskId::from("routed")).unwrap().state,
                TaskState::Queued
            );
            assert_eq!(
                state.core.scheduler.next_queued_task(),
                Some(&TaskId::from("routed"))
            );
            assert_eq!(state.core.scheduler.active_len(), 0);
            assert!(state.active_http.is_empty());
            assert!(state.namespace.http_idle() && state.worker_leases.is_empty());
            assert!(!fixture.root.join("routed").exists());
        }
    }

    #[test]
    fn offline_completion_bypasses_missing_and_ambiguous_factories() {
        for ambiguous in [false, true] {
            let fixture = RecoveryFixture::new();
            let opened = open_core(&fixture.data, BandwidthPolicyKind::Unlimited).unwrap();
            let mut state = state_for(&fixture, opened);
            state.core.engines = EngineRegistry::new();
            if ambiguous {
                state.core.engines.register(Box::new(HttpEngine::new()));
                state.core.engines.register(Box::new(HttpEngine::new()));
            }
            let (state, result) = claim_for_test(state);
            let transfer = result.unwrap().unwrap();
            assert!(transfer.recovery_only);
            assert!(transfer.session_factory.is_none());
            let state = Arc::new(Mutex::new(state));
            run_http_transfer(Arc::clone(&state), transfer);
            let state = state.lock().unwrap();
            assert_eq!(
                state
                    .core
                    .tasks
                    .get(&TaskId::from("recover"))
                    .unwrap()
                    .state,
                TaskState::Completed
            );
            assert_eq!(
                std::fs::read(&fixture.destination).unwrap(),
                b"complete bytes"
            );
            assert!(state.active_http.is_empty());
            assert_eq!(state.core.scheduler.active_len(), 0);
        }
    }
}

#[test]
fn durable_http_completion_is_visible_after_worker_cleanup() {
    for damage_receipt in [false, true] {
        check_http_completion_visibility(damage_receipt);
    }
}

fn check_http_completion_visibility(damage_receipt: bool) {
    let f = RecoveryFixture::new();
    let id = TaskId::from("recover");
    let db = f.data.join(DATABASE_FILE);
    let mut repository = SqliteRepository::open(&db).unwrap();
    let mut row = repository.get(&id).unwrap().unwrap();
    row.progress = Default::default();
    repository.update(row).unwrap();
    let opened = open_core(&f.data, BandwidthPolicyKind::Unlimited).unwrap();
    let state = Arc::new(Mutex::new(state_for(&f, opened)));
    let transfer = claim_next_http_transfer(&state).unwrap().unwrap();
    let rpc = |method, params| {
        dispatch_server_request(&state, &RpcRequest::new(1, method, params))
            .unwrap()
            .result
            .unwrap()
    };
    let events = {
        let mut s = state.lock_state();
        collect_core_events(&mut s);
        s.events.subscribe().1
    };
    let (entered, after_commit) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    *transfer.completion.before_cleanup.lock().unwrap() = Some(Box::new(move || {
        entered.send(()).unwrap();
        let _ = gate.recv_timeout(Duration::from_secs(5));
    }));
    let worker_state = state.clone();
    let worker = std::thread::spawn(move || run_http_transfer(worker_state, transfer));
    after_commit.recv_timeout(Duration::from_secs(5)).unwrap();
    let stored = repository.get(&id).unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(stored.progress.downloaded_bytes, 14);
    let receipt = completion_receipt_path(&f.context);
    assert!(receipt.exists());
    let view = rpc("task.get", Some(json!({"id":"recover"})));
    let list = rpc("task.list", None);
    rpc(
        "task.create",
        Some(
            json!({"id":"other", "source":"http://localhost/other","destination":f.root.join("other")}),
        ),
    );
    assert_eq!(
        rpc("task.get", Some(json!({"id":"other"})))["state"],
        "Created"
    );
    let (slots, leased) = {
        let mut s = state.lock_state();
        collect_core_events(&mut s);
        (
            s.core.scheduler.active_len(),
            s.worker_leases.contains_key(&id),
        )
    };
    let early: Vec<_> = events
        .try_iter()
        .filter(|e| e.params.data["task_id"] == "recover")
        .collect();
    if damage_receipt {
        std::fs::write(&receipt, b"changed after durable completion").unwrap();
    }
    release.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(view["state"], "Downloading");
    assert_eq!(view["downloaded_bytes"], 0);
    assert_eq!(list[0], view);
    assert_eq!(slots, 1);
    assert!(leased && early.is_empty(), "{early:?}");
    assert_eq!(
        state.lock_state().pending_completions.contains(&id),
        damage_receipt
    );
    if damage_receipt {
        assert_eq!(
            std::fs::read(&receipt).unwrap(),
            b"changed after durable completion"
        );
    } else {
        assert!(!receipt.exists());
    }
    assert_eq!(std::fs::read(&f.destination).unwrap(), b"complete bytes");
    assert_eq!(
        rpc("task.get", Some(json!({"id":"recover"})))["state"],
        "Completed"
    );
    assert_eq!(
        rpc("task.get", Some(json!({"id":"other"})))["state"],
        "Created"
    );
    collect_core_events(&mut state.lock_state());
    let delivered: Vec<_> = events
        .try_iter()
        .map(|e| (e.params.event, e.params.data))
        .collect();
    assert!(
        delivered
            .iter()
            .any(|(e, d)| e == "task.progress" && d["downloaded_bytes"] == 14)
    );
    assert!(
        delivered
            .iter()
            .any(|(e, d)| e == "task.state_changed" && d["to"] == "Completed")
    );
    assert!(delivered.iter().any(|(e, _)| e == "scheduler.completed"));
}

#[test]
fn bound_http_receipt_keeps_queued_disposition_while_namespace_is_busy() {
    let f = RecoveryFixture::new();
    let opened = open_core(&f.data, BandwidthPolicyKind::Unlimited).unwrap();
    let state = Arc::new(Mutex::new(state_for(&f, opened)));
    let snapshot = state.lock_state().namespace.protection_snapshot();
    let probe = probe_http_paths(Some(&f.destination), &f.context, &snapshot).unwrap();
    let competing = state.lock_state().namespace.reserve_http(&probe).unwrap();
    let refused = claim_next_http_transfer(&state).err().unwrap();
    assert!(refused.message.contains("busy"), "{refused:?}");
    let row = SqliteRepository::open(f.data.join(DATABASE_FILE))
        .unwrap()
        .get(&"recover".into())
        .unwrap()
        .unwrap();
    assert_eq!(row.state, TaskState::Queued);
    let mut s = state.lock_state();
    assert_eq!(s.core.scheduler.queued_len(), 1);
    assert_eq!(s.core.scheduler.active_len(), 0);
    s.namespace.release_http(competing);
    drop(s);
    let transfer = claim_next_http_transfer(&state).unwrap().unwrap();
    assert!(transfer.recovery_only);
    run_http_transfer(state.clone(), transfer);
    assert_eq!(
        state
            .lock_state()
            .core
            .tasks
            .get(&"recover".into())
            .unwrap()
            .state,
        TaskState::Completed
    );
}

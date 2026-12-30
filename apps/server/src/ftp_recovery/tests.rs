mod decisions;
mod network;
mod removal_cleanup;
use crate::*;
use decisions::{concurrent_removals_recheck_after_recreation, decision_panic};
use serde_json::json;
use std::io::BufRead;
use std::{fs, os::unix::fs::DirBuilderExt};

use crate::download_namespace::fixture;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> (Self, Arc<Mutex<ServerState>>) {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(nexum_core::nexum_storage::origin::random_id().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let parent = root.join("downloads");
        fs::create_dir(&parent).unwrap();
        fixture::prepare(&data.join(DATABASE_FILE), &parent.join("final"), "source");
        let state = Self::open(&data);
        (Self(root), state)
    }

    fn open(data: &Path) -> Arc<Mutex<ServerState>> {
        let opened = open_core(
            data,
            BandwidthPolicyKind::Shared {
                total_bytes_per_second: 1024,
            },
        )
        .unwrap();
        let state = ServerState {
            origins: origin_credentials::Coordinator::production(&opened.core.repository).unwrap(),
            core: opened.core,
            namespace: opened.namespace,
            ftp: opened.ftp,
            completed_cleanup: opened.completed_cleanup,
            pending_completions: opened.pending_completions,
            active_http: HashMap::new(),
            stopped_http: HashMap::new(),
            worker_leases: HashMap::new(),
            queued_namespace_errors: HashMap::new(),
            reconcile_completion: reconcile_http_transfer,
            _data_dir_lock: lock_data_dir(data).unwrap(),
            data_dir: data.to_owned(),
            confinement: DownloadConfinement::for_test(
                Some(vec![data.parent().unwrap().to_owned()]),
                None,
            ),
            events: EventHub::default(),
            authentication: AuthenticationConfig {
                required: false,
                credential: None,
            },
            rate_limiter: None,
            inspections: Arc::new(torrent_inspection::Inspector::new().unwrap()),
        };
        Arc::new(Mutex::new(state))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[test]
fn typed_routing_never_falls_through_between_claim_and_join() {
    let (_root, state) = Fixture::new();
    let mut request = RpcRequest::new(1, "task.pause", Some(json!({"id":"ftp"})));
    request.id = None;
    assert!(dispatch_server_request(&state, &request).is_none());
    assert_eq!(
        state
            .lock()
            .unwrap()
            .core
            .tasks
            .get(&"ftp".into())
            .unwrap()
            .state,
        TaskState::Queued
    );
    // Simulate a live storage claim before worker handoff. Generic pause would
    // consume the slot without ever parking its owner.
    {
        let mut locked = state.lock().unwrap();
        let candidate = locked.ftp.pending.remove(&"ftp".into()).unwrap().candidate;
        locked
            .core
            .claim_observed_ftp_publication(&candidate)
            .unwrap()
            .unwrap();
    }
    assert!(dispatch_server_request(&state, &request).is_none());
    assert_eq!(
        state
            .lock()
            .unwrap()
            .core
            .tasks
            .get(&"ftp".into())
            .unwrap()
            .state,
        TaskState::Downloading
    );
    let (f, stale) = Fixture::new();
    sql(&f, "DELETE FROM ftp_attempts; DELETE FROM task_origins");
    dispatch_available_http_tasks(&stale);
    let route = super::route_control(&stale.lock_state(), &request, &"ftp".into());
    assert!(matches!(route, super::FtpControlRoute::Handled(None)));
    sql(
        &f,
        "ALTER TABLE task_origins RENAME TO missing_origin_table",
    );
    assert_notification_inert(&stale, "task.pause");
    let error = rpc(&stale, "task.pause").error.unwrap();
    assert!(
        error.message.contains("provenance unavailable"),
        "{}",
        error.message
    );

    let (f, original) = Fixture::new();
    drop(original);
    sql(
        &f,
        "UPDATE task_origins SET record='invalid encoded origin'; UPDATE tasks SET source='http://127.0.0.1:1/private-test' WHERE id='ftp'",
    );
    let malformed = Fixture::open(&f.0.join("data"));
    assert!(
        malformed
            .lock_state()
            .core
            .repository
            .active_origin(&"ftp".into())
            .is_err()
    );
    assert_eq!(
        malformed
            .lock_state()
            .core
            .tasks
            .get(&"ftp".into())
            .unwrap()
            .source
            .as_str(),
        "http://127.0.0.1:1/private-test"
    );
    assert_notification_inert(&malformed, "task.queue");
}

use super::{Worker, begin_remove, claim};
use nexum_core::{
    nexum_domain::{Destination, DownloadSource},
    nexum_scheduler::Priority,
};
use std::{
    sync::mpsc::{channel, sync_channel},
    thread,
};

type State = Arc<Mutex<ServerState>>;
const WAIT: Duration = Duration::from_secs(4);

fn wait(mut check: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < until, "worker did not reach boundary");
        thread::yield_now()
    }
}
fn rpc(state: &State, method: &str) -> RpcResponse {
    dispatch_server_request(
        state,
        &RpcRequest::new(1, method, Some(json!({"id":"ftp"}))),
    )
    .unwrap()
}
fn view(state: &State) -> TaskState {
    state
        .lock_state()
        .core
        .tasks
        .get(&"ftp".into())
        .unwrap()
        .state
}
fn sql(f: &Fixture, query: &str) {
    rusqlite::Connection::open(f.0.join("data").join(DATABASE_FILE))
        .unwrap()
        .execute_batch(query)
        .unwrap();
}
// A silent generic notification can still mutate the task. Check the typed
// disposition and then exercise the real dispatcher and HTTP admission.
fn assert_notification_inert(state: &State, method: &str) {
    use nexum_core::nexum_storage::TaskRepository;
    let id = TaskId::from("ftp");
    let snapshot = || {
        let s = state.lock_state();
        (
            s.core.repository.get(&id).unwrap().unwrap(),
            s.core.scheduler.active_len(),
            s.core.scheduler.queued_len(),
        )
    };
    let before = snapshot();
    {
        let mut s = state.lock_state();
        s.core.drain_task_events();
        s.core.drain_scheduler_events();
    }
    let request = RpcRequest::notification(method, Some(json!({"id":"ftp"})));
    let route = super::route_control(&state.lock_state(), &request, &id);
    assert!(matches!(route, super::FtpControlRoute::Handled(None)));
    assert!(dispatch_server_request(state, &request).is_none());
    assert!(!matches!(claim_next_http_transfer(state), Ok(Some(_))));
    assert_eq!(snapshot(), before);
    let mut s = state.lock_state();
    assert!(!s.active_http.contains_key(&id));
    assert!(s.core.drain_task_events().is_empty() && s.core.drain_scheduler_events().is_empty());
}

fn seed_prefix(
    database: &Path,
    destination: &Path,
    leaf: &str,
    id: &TaskId,
    held: bool,
) -> nexum_core::ftp_resume::FtpResumeAttempt {
    use nexum_core::nexum_engine::ftp::{
        self, FtpCheckpointRequest, FtpPathMode, FtpResumeBinding, FtpStagingReservation,
        FtpTransferControl,
    };

    let endpoint = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut owner = Core::with_repository(
        SchedulerConfig::default(),
        SqliteRepository::open(database).unwrap(),
    )
    .unwrap();
    let origin = crate::ftp_producer::create(id, &mut owner, destination, endpoint);
    owner.recover().unwrap();
    owner.queue_task(id, Priority::NORMAL).unwrap();
    assert!(owner.claim_queued(id).unwrap());
    let binding = FtpResumeBinding {
        server_instance_id: owner.repository.instance_id().unwrap(),
        task_id: id.as_str().into(),
        operation_id: origin.operation_id.clone(),
        source_origin: origin.origin.clone(),
        command_path: origin.command_path.clone(),
        path_mode: FtpPathMode::LoginRelative,
        destination: origin.destination.clone(),
        credential: None,
    };
    let parent_path = destination.parent().unwrap();
    let parent = File::open(parent_path).unwrap();
    let reservation = FtpStagingReservation::new(&binding, &parent, leaf).unwrap();
    let attempt = owner
        .claim_ftp_attempt_with_staging_reservation(id, None, reservation.encode().unwrap())
        .unwrap();
    if held {
        let staging_path = destination.with_file_name(leaf);
        let mut staging = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(staging_path)
            .unwrap();
        let proof = ftp::checkpoint(
            FtpCheckpointRequest {
                binding: attempt.binding(),
                attempt_generation: attempt.generation(),
                trusted_bytes: 0,
                total_bytes: Some(8),
            },
            &mut staging,
            &parent,
            &FtpTransferControl::default(),
        )
        .unwrap();
        owner.save_ftp_checkpoint(&attempt, &proof).unwrap()
    } else {
        attempt
    }
}

#[test]
fn live_staging_reservation_invalidates_http_admission_and_holds_original_identity() {
    use nexum_core::ftp_resume::FtpStagingView;
    let (root, _) = Fixture::new();
    let parent = root.0.join("live");
    fs::create_dir(&parent).unwrap();
    let destination = parent.join("target");
    let attempt = seed_prefix(
        &root.0.join("live.db"),
        &destination,
        "partial",
        &"live".into(),
        true,
    );
    let Some(FtpStagingView::Held { reservation, .. }) = attempt.staging() else {
        panic!("missing held locator")
    };
    let binding = attempt.binding();
    let mut namespace = DownloadNamespace::new(Default::default(), Default::default());
    let stale = HttpNamespaceProbe::probe(
        std::slice::from_ref(&destination),
        None,
        &namespace.protection_snapshot(),
    )
    .unwrap();
    let lease = namespace.reserve_http(&stale).unwrap();
    assert!(namespace.reserve_staging(binding, reservation).is_err());
    namespace.release_http(lease);
    namespace.reserve_staging(binding, reservation).unwrap();
    assert!(matches!(
        namespace.reserve_http(&stale),
        Err(NamespaceConflict::ProtectionChanged)
    ));
    namespace.activate_staging(&binding.operation_id).unwrap();
    namespace.update_staging(&attempt).unwrap();
    namespace.deactivate_staging(&binding.operation_id);
    let parked = namespace.protection_snapshot();
    assert!(matches!(
        HttpNamespaceProbe::probe(std::slice::from_ref(&destination), None, &parked),
        Err(NamespaceConflict::ProtectedEntry)
    ));
    let peer = HttpNamespaceProbe::probe(&[parent.join("neighbor")], None, &parked).unwrap();
    let peer = namespace.reserve_http(&peer).unwrap();
    assert!(matches!(
        namespace.activate_staging(&binding.operation_id),
        Err(NamespaceConflict::Busy)
    ));
    namespace.release_http(peer);
    namespace.activate_staging(&binding.operation_id).unwrap();
    let alias = root.0.join("moved-partial");
    fs::rename(parent.join("partial"), &alias).unwrap();
    assert!(matches!(
        HttpNamespaceProbe::probe(
            std::slice::from_ref(&alias),
            None,
            &namespace.protection_snapshot()
        ),
        Err(NamespaceConflict::ProtectedFile)
    ));
    namespace.remove_staging_protections(&binding.operation_id);
    assert!(HttpNamespaceProbe::probe(&[alias], None, &namespace.protection_snapshot()).is_ok());
}

#[test]
fn startup_staging_protection_blocks_reserved_and_held_http_targets() {
    use std::os::unix::fs::DirBuilderExt;

    for (leaf, held) in [("reserved.part", false), ("held.part", true)] {
        let root = Fixture(
            std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(nexum_core::nexum_storage::origin::random_id().unwrap()),
        );
        fs::DirBuilder::new().mode(0o700).create(&root.0).unwrap();
        let data = root.0.join("data");
        fs::create_dir(&data).unwrap();
        let parent = root.0.join("downloads");
        fs::create_dir(&parent).unwrap();
        let id = TaskId::from("prefix");
        let destination = parent.join("final");
        let staging = parent.join(leaf);
        seed_prefix(&data.join(DATABASE_FILE), &destination, leaf, &id, held);
        let alias = root.0.join("original");
        if held {
            fs::hard_link(&staging, &alias).unwrap();
            fs::remove_file(&staging).unwrap();
        }
        fs::write(&staging, b"unowned collision").unwrap();
        let replacement = root.0.join("replacement");
        fs::hard_link(&staging, &replacement).unwrap();

        let state = Fixture::open(&data);
        let snapshot = state.lock_state().namespace.protection_snapshot();
        assert!(state.lock_state().ftp.observed(&id));
        assert!(matches!(
            HttpNamespaceProbe::probe(std::slice::from_ref(&staging), None, &snapshot),
            Err(NamespaceConflict::ProtectedEntry)
        ));
        assert!(matches!(
            HttpNamespaceProbe::probe(std::slice::from_ref(&replacement), None, &snapshot),
            Err(NamespaceConflict::ProtectedEntry)
        ));
        if held {
            assert!(matches!(
                HttpNamespaceProbe::probe(std::slice::from_ref(&alias), None, &snapshot),
                Err(NamespaceConflict::ProtectedFile)
            ));
        }
        assert!(matches!(
            HttpNamespaceProbe::probe(std::slice::from_ref(&destination), None, &snapshot),
            Err(NamespaceConflict::ProtectedEntry)
        ));
        let same_parent = || {
            let snapshot = state.lock_state().namespace.protection_snapshot();
            let probe = HttpNamespaceProbe::probe(&[parent.join("neighbor")], None, &snapshot)?;
            state.lock_state().namespace.reserve_http(&probe)
        };
        assert!(matches!(same_parent(), Err(NamespaceConflict::Busy)));
        let disjoint =
            HttpNamespaceProbe::probe(&[root.0.join("outside")], None, &snapshot).unwrap();
        let mut locked = state.lock_state();
        let lease = locked.namespace.reserve_http(&disjoint).unwrap();
        locked.namespace.release_http(lease);
        drop(locked);

        // A changed parent invalidates every lookup through the old textual path.
        let old_parent = root.0.join("moved");
        fs::rename(&parent, &old_parent).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(matches!(
            same_parent(),
            Err(NamespaceConflict::Unavailable(_))
        ));
        fs::remove_dir(&parent).unwrap();
        fs::rename(&old_parent, &parent).unwrap();

        // Refusal to commit typed removal retains every exclusion.
        let removal = RpcRequest::new(1, "task.remove", Some(json!({"id":id.as_str()})));
        let db = rusqlite::Connection::open(data.join(DATABASE_FILE)).unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse BEFORE DELETE ON tasks BEGIN SELECT RAISE(ABORT,'refused'); END",
        )
        .unwrap();
        assert!(
            dispatch_server_request(&state, &removal)
                .unwrap()
                .error
                .is_some()
        );
        assert!(matches!(same_parent(), Err(NamespaceConflict::Busy)));
        db.execute_batch("DROP TRIGGER refuse").unwrap();
        assert!(
            dispatch_server_request(&state, &removal)
                .unwrap()
                .is_success()
        );
        let lease = same_parent().expect("exact typed removal releases its exclusion");
        state.lock_state().namespace.release_http(lease);
        assert_eq!(fs::read(staging).unwrap(), b"unowned collision");
        if held {
            assert_eq!(fs::metadata(alias).unwrap().len(), 0);
        }
        assert!(!destination.exists());
    }
}

fn observe_hook(state: &State, point: &'static str) -> Receiver<()> {
    let (seen, arrived) = channel();
    let mut s = state.lock_state();
    let previous = s.ftp.hook.take();
    s.ftp.hook = Some(Arc::new(move |here| {
        if here == point {
            let _ = seen.send(());
        }
        if let Some(previous) = &previous {
            previous(here);
        }
    }));
    arrived
}
fn block(state: &State, point: &'static str) -> (Receiver<()>, SyncSender<()>) {
    let (entered, arrival) = channel();
    let (release, released) = sync_channel(1);
    let released = Mutex::new(released);
    state.lock_state().ftp.hook = Some(Arc::new(move |here| {
        if here == point {
            entered.send(()).unwrap();
            released.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
    }));
    (arrival, release)
}
fn launch(state: &State) -> Arc<Worker> {
    let launch = claim(&mut state.lock_state(), &"ftp".into())
        .unwrap()
        .unwrap();
    let worker = launch.worker.clone();
    launch.start(state);
    worker
}
fn joined(worker: &Worker) {
    let (done, _) = worker
        .joined
        .1
        .wait_timeout_while(worker.joined.0.lock().unwrap(), WAIT, |d| !*d)
        .unwrap();
    assert!(*done, "owner did not acknowledge join");
}
fn pause_at_verifier(
    state: &State,
    worker: &Worker,
    release: SyncSender<()>,
    notification: bool,
) -> Option<RpcResponse> {
    thread::scope(|scope| {
        let pause = scope.spawn(|| {
            let mut req = RpcRequest::new(1, "task.pause", Some(json!({"id":"ftp"})));
            if notification {
                req.id = None
            }
            dispatch_server_request(state, &req)
        });
        wait(|| worker.control.is_pause_requested());
        assert_eq!(view(state), TaskState::Downloading);
        release.send(()).unwrap();
        pause.join().unwrap()
    })
}

#[test]
fn pause_resume_failures_and_notifications_keep_exact_worker() {
    for reject_pause in [true, false] {
        let (f, state) = Fixture::new();
        let (entered, release) = block(&state, "before-reconcile");
        let worker = launch(&state);
        entered.recv_timeout(WAIT).unwrap();
        let downloading = state
            .lock_state()
            .core
            .tasks
            .get(&"ftp".into())
            .unwrap()
            .clone();
        if reject_pause {
            sql(
                &f,
                "CREATE TRIGGER refuse BEFORE UPDATE OF state ON tasks WHEN NEW.state='paused' BEGIN SELECT RAISE(ABORT,'paused'); END",
            )
        }
        assert!(pause_at_verifier(&state, &worker, release, true).is_none());
        if !reject_pause {
            assert_eq!(view(&state), TaskState::Paused);
            assert!(!f.0.join("downloads/final").exists());
            sql(
                &f,
                "CREATE TRIGGER refuse BEFORE UPDATE OF state ON tasks WHEN NEW.state='downloading' BEGIN SELECT RAISE(ABORT,'resume'); END",
            );
            assert!(!rpc(&state, "task.resume").is_success());
            assert_eq!(view(&state), TaskState::Paused);
            assert!(worker.control.is_pause_requested());
            sql(&f, "DROP TRIGGER refuse");
            // Exhaust the actual shared scheduler capacity while the worker is parked.
            {
                let mut s = state.lock_state();
                for name in ["one", "two", "three"] {
                    let id = TaskId::from(name);
                    s.core
                        .create_task(
                            id.clone(),
                            DownloadSource::new("http://example.test/file"),
                            Destination::new(name),
                        )
                        .unwrap();
                    s.core.queue_task(&id, Priority::NORMAL).unwrap();
                    assert!(s.core.claim_queued(&id).unwrap());
                }
            }
            assert_eq!(rpc(&state, "task.resume").result, Some(json!(false)));
            assert!(worker.control.is_pause_requested());
            state.lock_state().core.remove_task(&"one".into()).unwrap();
            let (before_complete, commit) = block(&state, "before-complete");
            assert_eq!(rpc(&state, "task.resume").result, Some(json!(true)));
            before_complete.recv_timeout(WAIT).unwrap();
            let s = state.lock_state();
            assert!(Arc::ptr_eq(&s.ftp.active[&"ftp".into()].worker, &worker));
            assert_eq!(s.core.tasks.get(&"ftp".into()), Some(&downloading));
            drop(s);
            commit.send(()).unwrap();
        }
        joined(&worker);
        assert_eq!(view(&state), TaskState::Completed);
    }

    {
        let (_f, state) = Fixture::new();
        state.lock_state().ftp.reject_spawn = true;
        let selected = claim(&mut state.lock_state(), &"ftp".into())
            .unwrap()
            .unwrap();
        let control = selected.worker.control.clone();
        thread::scope(|scope| {
            let pause = scope.spawn(|| rpc(&state, "task.pause"));
            wait(|| control.is_pause_requested());
            selected.start(&state);
            assert!(!pause.join().unwrap().is_success());
        });
        wait(|| view(&state) == TaskState::Failed);
        assert!(control.is_finished());
    }
    // Every exit before Engine's first checkpoint wakes a waiting pause.
    for point in ["before-open", "before-rearm", "panic"] {
        let (f, state) = Fixture::new();
        let (entered, release) = block(
            &state,
            if point == "panic" {
                "before-open"
            } else {
                point
            },
        );
        if point == "panic" {
            let old = state.lock_state().ftp.hook.clone().unwrap();
            state.lock_state().ftp.hook = Some(Arc::new(move |p| {
                old(p);
                if p == "before-open" {
                    panic!("private worker panic")
                }
            }));
        }
        let worker = launch(&state);
        entered.recv_timeout(WAIT).unwrap();
        if point == "before-open" {
            fs::remove_file(f.0.join("downloads/source")).unwrap();
        }
        if point == "before-rearm" {
            sql(
                &f,
                "CREATE TRIGGER refuse BEFORE UPDATE ON ftp_publications BEGIN SELECT RAISE(ABORT,'no rearm'); END",
            );
        }
        assert!(
            !pause_at_verifier(&state, &worker, release, false)
                .unwrap()
                .is_success()
        );
        joined(&worker);
        assert!(worker.control.is_finished());
        assert_eq!(view(&state), TaskState::Failed);
    }
}

#[test]
fn terminal_write_rejection_retains_exact_disposition() {
    decision_panic(false);
    let mut diagnostics = Vec::new();
    for reject_completed in [true, false] {
        let (f, state) = Fixture::new();
        let (entered, release) = block(
            &state,
            if reject_completed {
                "before-complete"
            } else {
                "before-reconcile"
            },
        );
        let worker = launch(&state);
        entered.recv_timeout(WAIT).unwrap();
        if reject_completed {
            assert!(worker.control.is_finished() && worker.control.is_committed());
        } else {
            fs::rename(f.0.join("downloads/source"), f.0.join("downloads/retained")).unwrap();
        }
        sql(
        &f,
        "CREATE TRIGGER refuse_completed BEFORE UPDATE ON tasks WHEN NEW.state='completed' BEGIN SELECT RAISE(ABORT,'private-completed-sentinel'); END;
        CREATE TRIGGER refuse_failed BEFORE UPDATE ON tasks WHEN NEW.state='failed' BEGIN SELECT RAISE(ABORT,'private-failed-sentinel'); END",
    );
        let fence = {
            let mut s = state.lock_state();
            s.core.drain_task_events();
            s.core.drain_scheduler_events();
            s.ftp.active[&"ftp".into()].downloading.clone()
        };
        release.send(()).unwrap();
        joined(&worker);
        let mut s = state.lock_state();
        let reg = &s.ftp.active[&"ftp".into()];
        assert!(reg.joined && reg.lease.is_none() && reg.downloading == fence);
        assert_eq!(s.core.scheduler.active_len(), 1);
        assert!(
            s.core.drain_task_events().is_empty() && s.core.drain_scheduler_events().is_empty()
        );
        let snapshot = s.namespace.protection_snapshot();
        drop(s);
        let probe =
            HttpNamespaceProbe::probe(&[f.0.join("downloads/another")], None, &snapshot).unwrap();
        assert!(matches!(
            state.lock_state().namespace.reserve_http(&probe),
            Err(NamespaceConflict::PreparedParent)
        ));
        if reject_completed {
            assert_eq!(fs::read(f.0.join("downloads/final")).unwrap(), b"firstend");
            assert_eq!(fs::read(f.0.join("downloads/source")).unwrap(), b"firstend");
        } else {
            assert!(!f.0.join("downloads/final").exists());
            assert_eq!(
                fs::read(f.0.join("downloads/retained")).unwrap(),
                b"firstend"
            );
        }
        assert_notification_inert(&state, "task.pause");
        let diagnostic = rpc(&state, "task.resume").error.unwrap().message;
        let primary = if reject_completed {
            "saving Completed (storage rejected the operation)".to_owned()
        } else {
            format!(
                "verifying publication ({})",
                nexum_core::nexum_engine::ftp::FtpPublicationError::Namespace(
                    io::ErrorKind::NotFound
                )
            )
        };
        assert!(
            diagnostic.contains(&primary)
                && diagnostic.contains("saving Failed (storage rejected the operation)"),
            "{diagnostic}"
        );
        assert!(
            !diagnostic.contains("sentinel")
                && !diagnostic.contains(f.0.to_str().unwrap())
                && diagnostic.len() <= 256
        );
        diagnostics.push(diagnostic);
        assert!(!rpc(&state, "task.pause").is_success());
        assert_eq!(view(&state), TaskState::Downloading);
        sql(
            &f,
            "DROP TRIGGER refuse_completed; DROP TRIGGER refuse_failed",
        );
        assert!(rpc(&state, "task.remove").is_success());
    }
    assert_ne!(diagnostics[0], diagnostics[1]);
}

#[test]
fn cancel_remove_waits_for_join_and_fences_id_reuse() {
    decision_panic(true);
    concurrent_removals_recheck_after_recreation();
    for point in ["before-reconcile", "before-exit"] {
        let (f, state) = Fixture::new();
        let (entered, release) = block(&state, point);
        let worker = launch(&state);
        entered.recv_timeout(WAIT).unwrap();
        if point == "before-exit" {
            assert!(worker.control.is_finished());
            assert_eq!(state.lock_state().core.scheduler.active_len(), 0);
        }
        let accepted = observe_hook(&state, "cancel-delivered");
        let fence = begin_remove(&mut state.lock_state(), &worker.origin).unwrap();
        let fence2 = begin_remove(&mut state.lock_state(), &worker.origin).unwrap();
        assert!(
            fence
                .cancel_and_wait(Instant::now() + Duration::from_millis(25))
                .is_err()
        );
        assert!(state.lock_state().ftp.active[&"ftp".into()].lease.is_some());
        assert!(!rpc(&state, "task.resume").is_success());
        assert_notification_inert(&state, "task.resume");
        accepted
            .recv_timeout(WAIT)
            .expect("owner must deliver cancellation before the verifier is released");
        release.send(()).unwrap();
        fence2.cancel_and_wait(Instant::now() + WAIT).unwrap();
        assert_eq!(f.0.join("downloads/final").exists(), point == "before-exit");
        assert!(rpc(&state, "task.remove").is_success());
        let create = RpcRequest::new(
            1,
            "task.create",
            Some(
                json!({"id":"ftp","source":"http://example.test/file","destination":f.0.join("next")}),
            ),
        );
        assert!(
            dispatch_server_request(&state, &create)
                .unwrap()
                .is_success()
        );
        let s = &mut *state.lock_state();
        assert!(s.core.remove_ftp_operation(fence.origin()).is_err());
        assert_eq!(
            s.core.tasks.get(&"ftp".into()).unwrap().state,
            TaskState::Created
        );
    }
}

mod readiness;
pub(crate) use readiness::configure_bootstrap;

#[test]
fn ready_and_authenticated_controls_stay_live_while_verifier_blocks() {
    readiness::check_readiness();
}

#[test]
fn ftp_slot_changes_refresh_existing_http_caps() {
    for disposition in ["complete", "fail", "remove"] {
        let (f, state) = Fixture::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let source = format!("http://{}/body", listener.local_addr().unwrap());
        {
            let mut s = state.lock_state();
            s.core
                .create_task(
                    "http",
                    DownloadSource::new(source),
                    Destination::new(f.0.join("http").to_str().unwrap()),
                )
                .unwrap();
            s.core.queue_task(&"http".into(), Priority::NORMAL).unwrap();
        }
        let http = claim_next_http_transfer(&state).unwrap().unwrap();
        let cap = http.control.clone();
        assert!(spawn_http_transfer(&state, http).is_ok());
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        {
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            loop {
                let mut row = String::new();
                assert!(reader.read_line(&mut row).unwrap() > 0);
                if row == "\r\n" {
                    break;
                }
                headers.push_str(&row);
            }
            assert!(headers.starts_with("GET /body HTTP/"), "{headers}");
        }
        // Keep an actual HTTP consumer on its first request until every FTP mutation finishes.
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n")
            .unwrap();
        assert_eq!(cap.bytes_per_second(), Some(1024));
        let (entered, release) = block(&state, "before-reconcile");
        let worker = launch(&state);
        entered.recv_timeout(WAIT).unwrap();
        assert_eq!(cap.bytes_per_second(), Some(512));
        if disposition == "remove" {
            let accepted = observe_hook(&state, "cancel-delivered");
            let fence = begin_remove(&mut state.lock_state(), &worker.origin).unwrap();
            assert!(
                fence
                    .cancel_and_wait(Instant::now() + Duration::from_millis(25))
                    .is_err()
            );
            accepted
                .recv_timeout(WAIT)
                .expect("owner did not deliver cancel");
            release.send(()).unwrap();
            joined(&worker);
            assert_eq!(cap.bytes_per_second(), Some(512));
            assert!(rpc(&state, "task.remove").is_success());
        } else {
            if disposition == "fail" {
                sql(
                    &f,
                    "CREATE TRIGGER refuse BEFORE UPDATE OF phase ON ftp_publications WHEN NEW.phase='completed' BEGIN SELECT RAISE(ABORT,'fail'); END",
                );
            }
            assert!(
                pause_at_verifier(&state, &worker, release, false)
                    .unwrap()
                    .is_success()
            );
            assert_eq!(cap.bytes_per_second(), Some(1024));
            sql(
                &f,
                "CREATE TRIGGER reject_resume BEFORE UPDATE OF state ON tasks WHEN NEW.state='downloading' BEGIN SELECT RAISE(ABORT,'park'); END",
            );
            assert!(!rpc(&state, "task.resume").is_success());
            assert_eq!(cap.bytes_per_second(), Some(1024));
            sql(&f, "DROP TRIGGER reject_resume");
            let (arrived, finish) = block(&state, "before-complete");
            assert!(rpc(&state, "task.resume").is_success());
            arrived.recv_timeout(WAIT).unwrap();
            assert_eq!(cap.bytes_per_second(), Some(512));
            finish.send(()).unwrap();
            joined(&worker);
            assert_eq!(
                view(&state),
                if disposition == "fail" {
                    TaskState::Failed
                } else {
                    TaskState::Completed
                }
            );
        }
        assert_eq!(cap.bytes_per_second(), Some(1024));
        socket.write_all(b"A").unwrap();
        drop(socket);
        wait(|| {
            state
                .lock_state()
                .core
                .tasks
                .get(&"http".into())
                .unwrap()
                .state
                == TaskState::Completed
        });
        assert_eq!(fs::read(f.0.join("http")).unwrap(), b"A");
    }
}

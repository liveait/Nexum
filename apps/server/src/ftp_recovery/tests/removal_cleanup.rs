use super::*;
use nexum_core::nexum_scheduler::{Scheduler, SchedulerConfig};
use nexum_core::nexum_storage::origin::{CredentialRef, random_id};
use nexum_protocol::transfer::OriginSecret;
use origin_credentials::{Coordinator, CredentialProvider, ProviderError};

struct BlockDelete {
    entered: SyncSender<String>,
    release: Mutex<Receiver<()>>,
}
impl CredentialProvider for BlockDelete {
    fn durable(&self) -> bool {
        true
    }
    fn put(&self, _: &CredentialRef, _: &str, _: &OriginSecret) -> Result<(), ProviderError> {
        unreachable!()
    }
    fn get(&self, _: &CredentialRef, _: &str) -> Result<OriginSecret, ProviderError> {
        unreachable!()
    }
    fn remove(&self, _: &CredentialRef, operation: &str) -> Result<(), ProviderError> {
        self.entered.send(operation.to_owned()).unwrap();
        self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        Ok(())
    }
}

#[test]
fn typed_remove_dispatches_after_durable_release_while_tombstone_provider_is_blocked() {
    let (f, state) = Fixture::new();
    let (entered, provider) = sync_channel(1);
    let (release, resume) = sync_channel(1);
    let unrelated = random_id().unwrap();
    {
        let s = &mut *state.lock_state();
        s.core.scheduler = Scheduler::new(SchedulerConfig {
            max_concurrent_tasks: 1,
            ..Default::default()
        })
        .unwrap();
        s.core
            .scheduler
            .restore_queued(&"ftp".into(), Priority::NORMAL);
        let repo = &mut s.core.repository;
        let mut record = repo.active_origin(&"ftp".into()).unwrap().unwrap();
        record.task_id = "unrelated".into();
        record.operation_id = unrelated.clone();
        record.authenticated = true;
        record.credential = Some(CredentialRef {
            instance_id: repo.instance_id().unwrap(),
            origin: record.origin.clone(),
            credential_id: random_id().unwrap(),
            revision: 1,
        });
        repo.reserve_origin(&record).unwrap();
        repo.abandon_origin(&record).unwrap();
        s.origins = Coordinator::with_provider(
            repo,
            Arc::new(BlockDelete {
                entered,
                release: Mutex::new(resume),
            }),
        )
        .unwrap();
    }
    let (listener, path) = (
        TcpListener::bind(("127.0.0.1", 0)).unwrap(),
        f.0.join("downloads/next"),
    );
    let (at_complete, allow) = block(&state, "before-complete");
    let old_kick_done = observe_hook(&state, "after-background-dispatch");
    let worker = launch(&state);
    at_complete.recv_timeout(WAIT).unwrap();
    sql(
        &f,
        "CREATE TRIGGER deny_terminal BEFORE UPDATE ON tasks WHEN NEW.id='ftp' AND NEW.state IN ('completed','failed') BEGIN SELECT RAISE(ABORT,'terminal rejected'); END",
    );
    let mut s = state.lock_state();
    s.core
        .create_task(
            "http",
            DownloadSource::new(format!("http://{}/next", listener.local_addr().unwrap())),
            Destination::new(path.to_str().unwrap()),
        )
        .unwrap();
    s.core.queue_task(&"http".into(), Priority::NORMAL).unwrap();
    drop(s);
    allow.send(()).unwrap();
    joined(&worker);
    old_kick_done
        .recv_timeout(WAIT)
        .expect("join dispatch must already have exhausted the occupied scheduler");
    assert_eq!(view(&state), TaskState::Downloading);
    assert_eq!(state.lock_state().core.scheduler.active_len(), 1);
    listener.set_nonblocking(true).unwrap();
    assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    thread::scope(|scope| {
        let removal = scope.spawn(|| rpc(&state, "task.remove"));
        assert_eq!(provider.recv_timeout(WAIT).unwrap(), unrelated);
        let until = Instant::now() + Duration::from_secs(2);
        let peer = loop {
            match listener.accept() {
                Ok((peer, _)) => break Some(peer),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break None,
                Err(e) => panic!("{e}"),
            }
        };
        let Some(mut peer) = peer else {
            release.send(()).unwrap();
            panic!("same-parent HTTP request must connect before credential cleanup is released");
        };
        // macOS inherits the listener's nonblocking mode.
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&peer);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /next HTTP/"));
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        assert!(!removal.is_finished());
        release.send(()).unwrap();
        assert!(removal.join().unwrap().is_success());
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\nA")
            .unwrap();
    });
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
    assert_eq!(fs::read(path).unwrap(), b"A");
    assert!(
        state
            .lock_state()
            .core
            .repository
            .cleanup_records()
            .unwrap()
            .is_empty()
    );
}

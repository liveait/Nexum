use super::*;

fn serve(listener: &TcpListener, gate: Option<mpsc::Sender<()>>) {
    if let Some(gate) = gate {
        ftp_stream::stalled_retr(listener, b"first", gate);
    } else {
        ftp_stream::completed_retr(listener);
    }
}

#[test]
fn ftp_worker_pauses_joined_retr_and_resumes_only_the_durable_prefix() {
    let _guard = server_test_guard();
    for rollback in [false, true] {
        let dir = TestDir::new();
        let downloads = dir.root.join("downloads").canonicalize().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (ready, first) = mpsc::channel();
        let producer = thread::spawn(move || {
            serve(&listener, Some(ready));
            serve(&listener, None)
        });
        let mut server =
            ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
        let dest = downloads.join("final");
        let input = json!({"version":1,"id":"p","destination":dest,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
        server.call("task.create_transfer", Some(input));
        let id = Some(json!({"id":"p"}));
        server.call("task.queue", id.clone());
        first.recv_timeout(Duration::from_secs(5)).unwrap();
        let staging = ftp_stream::staging_with_len(&downloads, 5);
        let database = dir.path().join("nexum.sqlite");
        let db = rusqlite::Connection::open(&database).unwrap();
        if rollback {
            db.execute_batch("CREATE TRIGGER reject_new_pause BEFORE UPDATE OF state ON tasks WHEN NEW.state='paused' AND NEW.downloaded_bytes=5 BEGIN SELECT RAISE(ABORT,'test rejection'); END;").unwrap();
        }
        assert_eq!(server.call("task.pause", id.clone()), true);
        let retained = if rollback { 0 } else { 5 };
        let repo = SqliteRepository::open(&database).unwrap();
        let typed = repo.active_origin(&TaskId::from("p")).unwrap().unwrap();
        let attempt = repo.ftp_attempt(&typed).unwrap().unwrap();
        let checkpoint = attempt.checkpoint.as_ref().unwrap();
        assert_eq!(checkpoint.trusted_bytes, retained);
        let proof =
            nexum_core::nexum_engine::ftp::FtpPrefixProof::decode(&checkpoint.proof).unwrap();
        assert_eq!(
            attempt
                .locator
                .as_ref()
                .unwrap()
                .proof_generation
                .as_deref(),
            Some(proof.attempt_generation())
        );
        let paused = repo.get(&TaskId::from("p")).unwrap().unwrap();
        assert_eq!(paused.state, TaskState::Paused);
        assert_eq!(paused.progress.downloaded_bytes, retained);
        assert_eq!(paused.last_error.is_some(), rollback);
        assert_eq!(fs::metadata(&staging).unwrap().len(), retained);
        assert!(!dest.exists());
        assert_eq!(server.call("task.resume", id.clone()), true);
        server.wait_for_state("p", "Completed");
        let observations = repo.observe_ftp_publications().unwrap();
        let complete = observations[0].active_attempt().unwrap().unwrap();
        assert_ne!(complete.generation, attempt.generation);
        assert_eq!(complete.completion.as_ref().unwrap().trusted_bytes, 8);
        assert_eq!(fs::read(&dest).unwrap(), b"firstend");
        producer.join().unwrap();
        server.stop();
    }
}

#[test]
fn ftp_removal_cancels_the_receive_and_releases_the_same_target_after_join() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let downloads = dir.root.join("downloads").canonicalize().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (ready, started) = mpsc::channel();
    let address = listener.local_addr().unwrap();
    let producer = thread::spawn(move || {
        serve(&listener, Some(ready));
        serve(&listener, None)
    });
    let mut server = ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
    let dest = downloads.join("result");
    let input = json!({"version":1,"id":"reuse","destination":dest,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
    let id = Some(json!({"id":"reuse"}));
    server.call("task.create_transfer", Some(input.clone()));
    server.call("task.queue", id.clone());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let db = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
    let first = db.active_origin(&TaskId::from("reuse")).unwrap().unwrap();
    assert_eq!(
        server.call_with_timeout("task.remove", id.clone(), Duration::from_secs(12)),
        true
    );
    assert!(db.get(&TaskId::from("reuse")).unwrap().is_none());
    assert!(!dest.exists());
    server.call("task.create_transfer", Some(input));
    server.call("task.queue", id.clone());
    server.wait_for_state("reuse", "Completed");
    let second = db.active_origin(&TaskId::from("reuse")).unwrap().unwrap();
    assert_ne!(first.operation_id, second.operation_id);
    assert_eq!(fs::read(&dest).unwrap(), b"firstend");
    producer.join().unwrap();
    server.stop();
}

#[test]
fn ftp_transient_origin_failure_stops_after_one_retry_per_owner() {
    let _guard = server_test_guard();
    let dir = TestDir::new();
    let dest = dir
        .root
        .join("downloads")
        .canonicalize()
        .unwrap()
        .join("final");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let counter = Arc::new(AtomicU64::new(0));
    let seen = counter.clone();
    let (done, stop) = mpsc::channel();
    let producer = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    seen.fetch_add(1, Ordering::Relaxed);
                    socket.write_all(b"421 Service unavailable\r\n").unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            if stop.recv_timeout(Duration::from_millis(5)).is_ok() {
                break;
            }
        }
    });
    let mut server = ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
    let input = json!({"version":1,"id":"retry","destination":dest,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
    server.call("task.create_transfer", Some(input));
    server.call("task.queue", Some(json!({"id":"retry"})));
    server.wait_for_state("retry", "Failed");
    done.send(()).unwrap();
    producer.join().unwrap();
    assert_eq!(counter.load(Ordering::Relaxed), 2);
    assert!(!dest.exists());
    server.stop();
}

#[test]
fn ftp_preview_cli_recovers_a_killed_retr_from_the_verified_checkpoint() {
    use std::os::unix::{fs::MetadataExt, process::ExitStatusExt};

    let _guard = server_test_guard();
    let cli = preview_cli_binary();
    for changed_prefix in [false, true] {
        let dir = TestDir::new();
        let downloads = dir.root.join("downloads").canonicalize().unwrap();
        let dest = downloads.join("final");
        let config = dir.root.join("config");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, receiving) = mpsc::channel();
        let first_connections = listener.try_clone().unwrap();
        let before_crash = thread::spawn(move || {
            ftp_stream::stalled_retr(&first_connections, b"first", sent.clone());
            ftp_stream::stalled_retr(&first_connections, b"firstXX", sent);
        });
        let mut server =
            ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
        let input = json!({"version":1,"id":"restart","destination":dest,"source":{
            "kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}
        }});
        run_ftp_cli(
            &cli,
            &server,
            &config,
            &["task", "create-transfer"],
            Some(&input),
        );
        run_ftp_cli(&cli, &server, &config, &["task", "queue", "restart"], None);
        receiving.recv_timeout(Duration::from_secs(5)).unwrap();
        let staging = ftp_stream::staging_with_len(&downloads, 5);
        let inode = fs::metadata(&staging).unwrap().ino();
        run_ftp_cli(&cli, &server, &config, &["task", "pause", "restart"], None);
        let database = SqliteRepository::open(dir.path().join("nexum.sqlite")).unwrap();
        let id = TaskId::from("restart");
        let origin = database.active_origin(&id).unwrap().unwrap();
        let paused = database.ftp_attempt(&origin).unwrap().unwrap();
        assert_eq!(paused.checkpoint.as_ref().unwrap().trusted_bytes, 5);
        run_ftp_cli(&cli, &server, &config, &["task", "resume", "restart"], None);
        receiving.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ftp_stream::staging_with_len(&downloads, 7), staging);
        assert_eq!(fs::read(&staging).unwrap(), b"firstXX");
        server.child.kill().unwrap();
        assert_eq!(server.child.wait().unwrap().signal(), Some(9));
        before_crash.join().unwrap();
        assert_eq!(
            database.get(&id).unwrap().unwrap().state,
            TaskState::Downloading
        );
        let interrupted = database.ftp_attempt(&origin).unwrap().unwrap();
        assert_eq!(interrupted.checkpoint, paused.checkpoint);
        assert!(!dest.exists());

        let response: &[u8] = if changed_prefix {
            b"wrongend"
        } else {
            b"firstend"
        };
        let original_staging = staging.clone();
        let after_crash = thread::spawn(move || {
            ftp_stream::retr(&listener, |data| {
                assert_eq!(fs::metadata(&original_staging).unwrap().ino(), inode);
                assert_eq!(
                    fs::read(original_staging).unwrap(),
                    b"first",
                    "the uncommitted tail must be removed before RETR"
                );
                data.write_all(response).unwrap();
                if changed_prefix {
                    ftp_stream::RetrEnd::Disconnected
                } else {
                    ftp_stream::RetrEnd::Completed
                }
            });
        });
        let mut restarted =
            ServerProcess::start_with_extra_args(dir.path(), &["--ftp-transfer-preview"]);
        if changed_prefix {
            restarted.wait_for_state("restart", "Failed");
            assert!(!dest.exists());
            let failed = database.get(&id).unwrap().unwrap();
            assert_eq!(failed.state, TaskState::Failed);
            assert!(
                failed
                    .last_error
                    .as_deref()
                    .unwrap()
                    .contains("origin prefix does not match")
            );
            assert_eq!(fs::read(&staging).unwrap(), b"first");
        } else {
            restarted.wait_for_state("restart", "Completed");
            ftp_recovery::check_digest(&dest, |cmd| cmd.spawn().unwrap());
            assert_eq!(fs::metadata(&dest).unwrap().ino(), inode);
            let done = database.get(&id).unwrap().unwrap();
            assert_eq!(done.state, TaskState::Completed);
            assert_eq!(done.progress, Progress::new(8, Some(8)));
            assert_eq!(done.last_error, None);
        }
        after_crash.join().unwrap();
        restarted.stop();
    }
}

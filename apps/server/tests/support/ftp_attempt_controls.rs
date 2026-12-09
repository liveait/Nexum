use super::*;

fn serve(listener: &TcpListener, gate: Option<mpsc::Sender<()>>) {
    let until = Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_millis(5))
            }
            other => panic!("origin accept: {other:?}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut input = BufReader::new(stream);
    fn exchange(input: &mut BufReader<TcpStream>, expected: &str, response: &str) {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), expected);
        input.get_mut().write_all(response.as_bytes()).unwrap();
    }
    input.get_mut().write_all(b"220 Ready\r\n").unwrap();
    exchange(&mut input, "USER anonymous", "230 OK\r\n");
    exchange(&mut input, "TYPE I", "200 OK\r\n");
    exchange(&mut input, "SIZE pub/a.bin", "213 8\r\n");
    let data = TcpListener::bind("127.0.0.1:0").unwrap();
    exchange(
        &mut input,
        "EPSV",
        &format!(
            "229 Passive (|||{}|)\r\n",
            data.local_addr().unwrap().port()
        ),
    );
    exchange(&mut input, "RETR pub/a.bin", "150 OK\r\n");
    let mut socket = data.accept().unwrap().0;
    if let Some(gate) = gate {
        socket.write_all(b"first").unwrap();
        gate.send(()).unwrap();
        assert_eq!(
            input.read(&mut [0]).unwrap(),
            0,
            "pause must close the original control connection"
        );
    } else {
        socket.write_all(b"firstend").unwrap();
        drop(socket);
        input.get_mut().write_all(b"226 Complete\r\n").unwrap();
        exchange(&mut input, "SIZE pub/a.bin", "213 8\r\n");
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
        let until = Instant::now() + Duration::from_secs(5);
        let staging = loop {
            if let Some(entry) = fs::read_dir(&downloads)
                .unwrap()
                .map(Result::unwrap)
                .find(|entry| entry.metadata().unwrap().len() == 5)
            {
                break entry.path();
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        };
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

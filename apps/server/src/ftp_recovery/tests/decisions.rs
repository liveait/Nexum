use super::*;
pub(super) fn decision_panic(releasing_with_remove: bool) {
    use nexum_core::nexum_engine::ftp::{
        self, FtpCompletionRequest, FtpPublicationPlan, FtpPublicationRequest,
    };
    let (f, state) = Fixture::new();
    let weak = Arc::downgrade(&state);
    let (entered, held) = channel();
    let (release, released) = sync_channel(1);
    let released = Mutex::new(released);
    let (reacquired, observed) = channel();
    state.lock_state().ftp.check_decision = Some(Arc::new(move |control, worker, objects| {
        let state = weak.upgrade().unwrap();
        let (task, attempt, parsed) = {
            let s = state.lock_state();
            let origin = s
                .core
                .repository
                .active_origin(&"ftp".into())
                .unwrap()
                .unwrap();
            (
                s.core.tasks.get(&"ftp".into()).unwrap().clone().into(),
                s.core.repository.ftp_attempt(&origin).unwrap().unwrap(),
                s.core.load_ftp_attempt(&"ftp".into()).unwrap().unwrap(),
            )
        };
        let intent = attempt.publication.as_ref().unwrap();
        let plan = FtpPublicationPlan::decode(&intent.plan).unwrap();
        let request = FtpPublicationRequest {
            completion: FtpCompletionRequest {
                binding: parsed.binding(),
                attempt_generation: parsed.completion_generation().unwrap(),
            },
            proof: parsed.completion().unwrap(),
            owner_generation: &intent.owner_generation,
            authorization: &intent.authorization,
        };
        // Deliberately unwind after acquisition inside the real Engine
        // decision lock. This hook can only inject a failure into Core's path.
        let failure = ftp::reconcile_publication_with_guard::<()>(
            objects.directory(),
            &plan,
            request,
            control,
            || {
                let _reservation = worker.guard_ftp_publication(&task, &attempt).unwrap();
                entered.send(()).unwrap();
                released.lock().unwrap().recv_timeout(WAIT).unwrap();
                panic!("private publication decision panic");
            },
        )
        .unwrap_err();
        assert!(matches!(
            failure,
            ftp::FtpPublicationError::DecisionPanicked
        ));
        worker
            .guard_ftp_publication(&task, &attempt)
            .unwrap()
            .release()
            .unwrap();
        reacquired.send(()).unwrap();
        Err(EngineError::Failed(failure.to_string()).into())
    }));
    let worker = launch(&state);
    held.recv_timeout(WAIT).unwrap();
    let fence = if releasing_with_remove {
        let fence = begin_remove(&mut state.lock_state(), &worker.origin).unwrap();
        // The owner cannot deliver cancel until our decision barrier releases.
        let start = Instant::now();
        assert!(
            fence
                .cancel_and_wait(start + Duration::from_millis(35))
                .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        Some(fence)
    } else {
        None
    };
    {
        let mut s = state.lock_state();
        s.core.drain_task_events();
        s.core.drain_scheduler_events();
    }
    release.send(()).unwrap();
    observed.recv_timeout(WAIT).unwrap();
    joined(&worker);
    assert!(!f.0.join("downloads/final").exists());
    assert_eq!(fs::read(f.0.join("downloads/source")).unwrap(), b"firstend");
    assert!(!worker.control.is_committed());
    let mut s = state.lock_state();
    assert!(!s.core.drain_task_events().iter().any(|e| matches!(
        e,
        nexum_core::nexum_task::TaskEvent::StateChanged {
            to: TaskState::Completed,
            ..
        }
    )));
    drop(s);
    if let Some(fence) = fence {
        fence.cancel_and_wait(Instant::now() + WAIT).unwrap();
        assert!(rpc(&state, "task.remove").is_success());
    } else {
        assert_eq!(view(&state), TaskState::Failed);
    }
}

pub(super) fn concurrent_removals_recheck_after_recreation() {
    let (f, state) = Fixture::new();
    let (held, arrived) = channel();
    let (release, released) = sync_channel(1);
    let released = Mutex::new(released);
    let first = AtomicBool::new(true);
    state.lock_state().ftp.hook = Some(Arc::new(move |point| {
        if point == "after-remove-join" && first.swap(false, Ordering::AcqRel) {
            held.send(()).unwrap();
            released.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
    }));
    thread::scope(|scope| {
        let stale = scope.spawn(|| rpc(&state, "task.remove"));
        arrived.recv_timeout(WAIT).unwrap();
        assert!(rpc(&state, "task.remove").is_success());
        let create = RpcRequest::new(
            1,
            "task.create_transfer",
            Some(
                json!({"version":1,"id":"ftp","destination":f.0.join("reused"),"source":{"kind":"ftp","source_url":"ftp://example.test/reused","security":"plain","authentication":{"kind":"anonymous"}}}),
            ),
        );
        assert!(
            dispatch_server_request(&state, &create)
                .unwrap()
                .is_success()
        );
        release.send(()).unwrap();
        assert!(!stale.join().unwrap().is_success());
        assert_eq!(view(&state), TaskState::Created);
        assert_eq!(
            rpc(&state, "task.get").result.unwrap()["source"],
            "ftp://example.test/reused"
        );
    });
}

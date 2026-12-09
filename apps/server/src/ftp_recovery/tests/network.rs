use super::*;

fn network_fixture() -> (Fixture, State) {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(nexum_core::nexum_storage::origin::random_id().unwrap());
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let data = root.join("data");
    fs::create_dir(&data).unwrap();
    fs::create_dir(root.join("downloads")).unwrap();
    let state = Fixture::open(&data);
    state
        .lock_state()
        .core
        .engines
        .register(Box::new(crate::ftp_attempt::Adapter));
    (Fixture(root), state)
}

fn request(state: &State, method: &str, params: serde_json::Value) -> RpcResponse {
    dispatch_server_request(state, &RpcRequest::new(1, method, Some(params))).unwrap()
}

#[test]
fn ftp_failed_publication_keeps_orphan_alias_protected_after_typed_remove() {
    let (root, state) = network_fixture();
    let downloads = root.0.join("downloads");
    let destination = downloads.join("final");
    let (address, producer) = ftp_producer::ftp_server::origin(false);
    let input = json!({"version":1,"id":"ftp","destination":destination,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
    let (intent, proceed) = block(&state, "after-network-publication-intent");
    assert!(request(&state, "task.create_transfer", input).is_success());
    assert!(rpc(&state, "task.queue").is_success());
    intent.recv_timeout(WAIT).unwrap();
    fs::write(&destination, b"foreign bytes").unwrap();
    proceed.send(()).unwrap();
    wait(|| view(&state) == TaskState::Failed);
    producer.join().unwrap();
    let staging = fs::read_dir(&downloads)
        .unwrap()
        .map(Result::unwrap)
        .find(|e| e.path() != destination)
        .unwrap()
        .path();
    assert!(rpc(&state, "task.remove").is_success());
    let alias = downloads.join("other.part");
    fs::hard_link(&staging, &alias).unwrap();
    let created = request(
        &state,
        "task.create",
        json!({"id":"http","source":"http://127.0.0.1:1/unused","destination":alias}),
    );
    if created.is_success() {
        assert!(
            request(&state, "task.queue", json!({"id":"http"}))
                .error
                .is_some()
        );
    }
    assert_eq!(fs::read(&alias).unwrap(), b"firstend");
    assert_eq!(fs::read(destination).unwrap(), b"foreign bytes");
}

#[test]
fn completed_ftp_holds_the_shared_directory_until_its_network_owner_exits() {
    let (root, state) = network_fixture();
    let (first, original) = ftp_producer::ftp_server::origin(false);
    let (next, successor) = ftp_producer::ftp_server::origin(false);
    for (id, address) in [("ftp", first), ("next", next)] {
        let dest = root.0.join("downloads").join(id);
        let input = json!({"version":1,"id":id,"destination":dest,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{address}/pub/a.bin"),"authentication":{"kind":"anonymous"}}});
        assert!(request(&state, "task.create_transfer", input).is_success());
    }
    let (committed, finish) = block(&state, "before-network-owner-exit");
    assert!(rpc(&state, "task.queue").is_success());
    committed.recv_timeout(WAIT).unwrap();
    assert_eq!(view(&state), TaskState::Completed);
    let admission = request(&state, "task.queue", json!({"id":"next"}));
    state.lock_state().ftp.hook = None;
    finish.send(()).unwrap();
    assert!(admission.error.is_some());
    wait(|| request(&state, "task.queue", json!({"id":"next"})).is_success());
    wait(|| {
        request(&state, "task.get", json!({"id":"next"}))
            .result
            .unwrap()["state"]
            == "Completed"
    });
    original.join().unwrap();
    successor.join().unwrap();
    assert_eq!(
        fs::read(root.0.join("downloads/next")).unwrap(),
        b"firstend"
    );
}

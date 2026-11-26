use super::*;
use serde_json::Value;
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
const CHILD_ROOT: &str = "NEXUM_FTP_UNIT_BOOTSTRAP_ROOT";
const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Spy(PathBuf);
impl origin_credentials::CredentialProvider for Spy {
    fn durable(&self) -> bool {
        true
    }
    fn put(
        &self,
        _: &nexum_core::nexum_storage::origin::CredentialRef,
        _: &str,
        _: &nexum_protocol::transfer::OriginSecret,
    ) -> Result<(), origin_credentials::ProviderError> {
        unreachable!()
    }
    fn get(
        &self,
        _: &nexum_core::nexum_storage::origin::CredentialRef,
        _: &str,
    ) -> Result<nexum_protocol::transfer::OriginSecret, origin_credentials::ProviderError> {
        fs::write(self.0.join("provider-get"), b"get").unwrap();
        Err(origin_credentials::ProviderError::Unavailable)
    }
    fn remove(
        &self,
        _: &nexum_core::nexum_storage::origin::CredentialRef,
        _: &str,
    ) -> Result<(), origin_credentials::ProviderError> {
        unreachable!()
    }
}
// Installed only in the unit-test executable. Both real accept loops exercise
// the same admission and RPC code while the actual verifier is held at entry.
pub(crate) fn configure_bootstrap(state: &State) {
    let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let weak = Arc::downgrade(state);
    let mut s = state.lock_state();
    s.origins = origin_credentials::Coordinator::with_provider(
        &s.core.repository,
        Arc::new(Spy(root.clone())),
    )
    .unwrap();
    s.ftp.hook = Some(Arc::new(move |p| {
        if p == "before-reconcile" {
            let state = weak.upgrade().unwrap();
            let control = state.lock_state().ftp.active[&"ftp".into()]
                .worker
                .control
                .clone();
            fs::write(root.join("verifying"), b"verifying").unwrap();
            wait(|| control.is_pause_requested());
        }
    }));
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wire(port: u16, method: &str, params: Value, auth: bool) -> BufReader<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut req = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    if auth {
        req["credential"] = json!({"Bearer":{"token":TEST_TOKEN}});
    }
    writeln!(stream, "{req}").unwrap();
    BufReader::new(stream)
}
fn line(reader: &mut impl BufRead) -> Value {
    let mut output = String::new();
    reader.read_line(&mut output).unwrap();
    serde_json::from_str(&output).unwrap()
}

pub(super) fn check_readiness() {
    if let Some(data) = std::env::var_os("NEXUM_FTP_TEST_CORE_PANIC") {
        let s = Fixture::open(Path::new(&data));
        thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _authoritative = s.lock_state();
                panic!("private authoritative Core panic");
            }));
        })
        .join()
        .unwrap();
        panic!("poisoned Core did not stop the child");
    }

    if let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) {
        if let Ok(port) = std::env::var("NEXUM_FTP_UNIT_PORT") {
            run_standalone(ServerConfig {
                port: port.parse().unwrap(),
                data_dir: root.join("data"),
                require_auth: true,
                auth_scheme: Some("Bearer".into()),
                auth_token: Some(TEST_TOKEN.into()),
                ..ServerConfig::default()
            })
            .unwrap();
        } else {
            let mut out = File::create(root.join("ready")).unwrap();
            managed::run_with(
                &[
                    "--managed".into(),
                    "--data-dir".into(),
                    root.join("data").to_string_lossy().into(),
                ],
                reconcile_http_transfer,
                &mut out,
            )
            .unwrap();
        }
        return;
    }
    {
        use std::os::unix::process::ExitStatusExt;
        let (f, state) = Fixture::new();
        drop(state);
        let status=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","ftp_recovery::tests::ready_and_authenticated_controls_stay_live_while_verifier_blocks"])
            .env("NEXUM_FTP_TEST_CORE_PANIC",f.0.join("data")).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert_eq!(
            status.signal(),
            Some(6),
            "a caught RPC/worker unwind must still fail-stop the entire process"
        );
    }
    for managed in [false, true] {
        let (f, state) = Fixture::new();
        drop(state); // release exclusive ownership before starting the real Server
        let port = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "ftp_recovery::tests::ready_and_authenticated_controls_stay_live_while_verifier_blocks",
            "--nocapture",
        ])
        .env(CHILD_ROOT, &f.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
        if !managed {
            cmd.env("NEXUM_FTP_UNIT_PORT", port.to_string());
        }
        let started = Instant::now();
        let mut child = ChildGuard(cmd.spawn().unwrap());
        let port = if managed {
            nexum_protocol::managed::write_managed_frame(child.0.stdin.as_mut().unwrap(),&json!({"type":"start","control_version":1,"server_version":env!("CARGO_PKG_VERSION"),"protocol_version":"1","bearer_token":TEST_TOKEN})).unwrap();
            loop {
                if let Ok(frame) = fs::read(f.0.join("ready"))
                    && frame.len() > 4
                    && frame.len()
                        == 4 + u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize
                {
                    let value: Value = serde_json::from_slice(&frame[4..]).unwrap();
                    assert_eq!(value["process_id"], child.0.id());
                    break value["endpoint"]
                        .as_str()
                        .unwrap()
                        .parse::<std::net::SocketAddr>()
                        .unwrap()
                        .port();
                }
                assert!(started.elapsed() < Duration::from_secs(6));
                thread::yield_now();
            }
        } else {
            port
        };
        wait(|| f.0.join("verifying").exists());
        let call = |method, params, auth| line(&mut wire(port, method, params, auth));
        assert_eq!(
            call("task.list", Value::Null, false)["error"]["code"],
            -32001
        );
        assert_eq!(
            call("task.get", json!({"id":"ftp"}), true)["result"]["state"],
            "Downloading"
        );
        assert_eq!(
            call("task.list", Value::Null, true)["result"][0]["id"],
            "ftp"
        );
        assert!(started.elapsed() < Duration::from_secs(6));
        let mut events = wire(port, "events.subscribe", Value::Null, true);
        assert_eq!(line(&mut events)["result"]["subscribed"], true);
        assert_eq!(
            call("task.pause", json!({"id":"ftp"}), true)["result"],
            true
        );
        assert_eq!(
            call("task.get", json!({"id":"ftp"}), true)["result"]["state"],
            "Paused"
        );
        assert!(!f.0.join("downloads/final").exists());
        assert_eq!(
            call("task.resume", json!({"id":"ftp"}), true)["result"],
            true
        );
        wait(|| call("task.get", json!({"id":"ftp"}), true)["result"]["state"] == "Completed");
        let until = Instant::now() + WAIT;
        loop {
            let event = line(&mut events);
            if event["params"]["event"] == "task.state_changed"
                && event["params"]["data"]
                    == json!({"task_id":"ftp","from":"Downloading","to":"Completed"})
            {
                break;
            }
            assert!(Instant::now() < until, "{event}");
        }
        assert!(!f.0.join("provider-get").exists());
        if managed {
            drop(child.0.stdin.take());
            wait(|| child.0.try_wait().unwrap().is_some());
        }
    }
}

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use nexum_protocol::managed::{
    ManagedControl, ManagedStartup, ManagedTlsReady, ManagedTlsStartup, read_managed_frame,
    write_managed_frame,
};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    process::{Child, Command, Stdio},
};

#[path = "../tests/support/cli_binary.rs"]
mod cli_binary;

const CHILD_ROOT: &str = "NEXUM_FTP_TRANSPORT_TEST_ROOT";
const CHILD_NAME: &str = "origin_credentials::tests::transport::ftp_password_cli_crosses_verified_tls_with_isolated_provider";
const WAIT: Duration = Duration::from_secs(8);

fn child_main(root: &Path) {
    let provider = Arc::new(MemoryProvider::default());
    let origins =
        |repository: &SqliteRepository| Coordinator::with_provider(repository, provider.clone());
    let data = root.join("data");
    if let Ok(port) = std::env::var("NEXUM_FTP_TRANSPORT_TEST_PORT") {
        run_standalone_with_origins(
            ServerConfig {
                port: port.parse().unwrap(),
                data_dir: data,
                require_auth: true,
                auth_scheme: Some("Bearer".into()),
                auth_token: Some(fs::read_to_string(root.join("bearer")).unwrap()),
                tls_cert_path: Some(root.join("certificate.pem")),
                tls_key_path: Some(root.join("key.pem")),
                ftp_transfer_preview: true,
                ..ServerConfig::default()
            },
            origins,
        )
        .unwrap();
    } else {
        managed::run_with_origins(
            &[
                "--managed".into(),
                "--ftp-transfer-preview".into(),
                "--data-dir".into(),
                data.to_str().unwrap().into(),
            ],
            reconcile_http_transfer,
            &mut File::create(root.join("ready")).unwrap(),
            origins,
        )
        .unwrap();
        assert!(provider.items.lock().unwrap().is_empty());
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + WAIT;
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(Instant::now() < until, "private TLS server timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn no_secrets(input: &[u8], secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !input.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "credential appeared outside the private input"
        );
    }
}

#[test]
fn ftp_password_cli_crosses_verified_tls_with_isolated_provider() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        child_main(Path::new(&root));
        return;
    }
    let cli = cli_binary::build();
    for managed in [true, false] {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(random_id().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let config = root.join("config/nexum");
        fs::create_dir_all(&config).unwrap();
        let bearer = format!("{}{}", random_id().unwrap(), random_id().unwrap());
        let log = root.join("child.log");
        let mut start = Command::new(std::env::current_exe().unwrap());
        start
            .args(["--exact", CHILD_NAME, "--nocapture"])
            .env(CHILD_ROOT, &root)
            .env("NEXUM_ALLOWED_SAVE_DIRS", &root)
            .env_remove("NEXUM_FTP_TRANSPORT_TEST_PORT")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(File::create(&log).unwrap());
        let mut address = None;
        if !managed {
            let port = TcpListener::bind(("127.0.0.1", 0))
                .unwrap()
                .local_addr()
                .unwrap();
            let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            fs::write(root.join("certificate.pem"), cert.cert.pem()).unwrap();
            fs::write(root.join("key.pem"), cert.key_pair.serialize_pem()).unwrap();
            fs::write(root.join("bearer"), &bearer).unwrap();
            start.env("NEXUM_FTP_TRANSPORT_TEST_PORT", port.port().to_string());
            address = Some(port);
        }
        let mut child = ChildGuard(start.spawn().unwrap());
        let address = if let Some(address) = address {
            wait_until(|| TcpStream::connect(address).ok());
            address
        } else {
            let generation = format!("{}{}", random_id().unwrap(), random_id().unwrap());
            let start = ManagedControl::StartTls(ManagedTlsStartup {
                startup: ManagedStartup {
                    control_version: 2,
                    server_version: env!("CARGO_PKG_VERSION").into(),
                    protocol_version: "1".into(),
                    bearer_token: bearer.clone(),
                },
                generation: generation.clone(),
            });
            write_managed_frame(child.0.stdin.as_mut().unwrap(), &start).unwrap();
            let ready: ManagedTlsReady = wait_until(|| {
                read_managed_frame(&mut File::open(root.join("ready")).ok()?)
                    .ok()
                    .flatten()
            });
            assert_eq!(ready.generation, generation);
            assert_eq!(ready.process_id, child.0.id());
            fs::write(
                root.join("certificate.pem"),
                format!(
                    "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                    STANDARD.encode(&ready.certificate_der)
                ),
            )
            .unwrap();
            ready.endpoint
        };
        fs::write(config.join("config.txt"),format!("default_server = tls://{address}\ndefault_auth_scheme = Bearer\ndefault_auth_token = {bearer}\n")).unwrap();
        let user = random_id().unwrap();
        let password = random_id().unwrap();
        let secrets = [user.as_str(), password.as_str(), bearer.as_str()];
        let (endpoint, origin) = crate::ftp_producer::ftp_server::origin_with_login(
            false,
            Some((user.clone(), password.clone())),
        );
        let destination = root.join("final");
        let input = json!({"version":1,"id":"password","destination":destination,"source":{"kind":"ftp","security":"plain","source_url":format!("ftp://{endpoint}/pub/a.bin"),"authentication":{"kind":"password","username":user,"password":password}}});
        let invoke = |args: &[&str], input: Option<&Value>| {
            let mut cli = Command::new(&cli)
                .args(args)
                .env("XDG_CONFIG_HOME", root.join("config"))
                .env("SSL_CERT_FILE", root.join("certificate.pem"))
                .env_remove("SSL_CERT_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            if let Some(input) = input {
                writeln!(cli.stdin.take().unwrap(), "{input}").unwrap();
            }
            let result = cli.wait_with_output().unwrap();
            no_secrets(&result.stdout, &secrets);
            no_secrets(&result.stderr, &secrets);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            serde_json::from_slice::<Value>(&result.stdout).unwrap()
        };
        assert_eq!(
            invoke(&["task", "create-transfer"], Some(&input))["state"],
            "Created"
        );
        assert_eq!(invoke(&["task", "queue", "password"], None), true);
        let view = wait_until(|| {
            let v = invoke(&["task", "get", "password"], None);
            assert_ne!(v["state"], "Failed", "{v}");
            (v["state"] == "Completed").then_some(v)
        });
        assert_eq!(view["downloaded_bytes"], 8);
        origin.join().unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"firstend");
        let repository = SqliteRepository::open(root.join("data").join(DATABASE_FILE)).unwrap();
        let saved = repository.get(&"password".into()).unwrap().unwrap();
        assert_eq!(saved.state, TaskState::Completed);
        assert_eq!(saved.progress.downloaded_bytes, 8);
        assert_eq!(invoke(&["task", "remove", "password"], None), true);
        assert!(repository.get(&"password".into()).unwrap().is_none());
        drop(repository);
        if managed {
            write_managed_frame(
                child.0.stdin.as_mut().unwrap(),
                &ManagedControl::Shutdown { control_version: 2 },
            )
            .unwrap();
            assert!(wait_until(|| child.0.try_wait().unwrap()).success());
        } else {
            child.0.kill().unwrap();
            child.0.wait().unwrap();
        }
        no_secrets(&fs::read(log).unwrap(), &secrets);
        for entry in fs::read_dir(root.join("data")).unwrap().map(Result::unwrap) {
            if entry.file_type().unwrap().is_file() {
                no_secrets(&fs::read(entry.path()).unwrap(), &secrets);
            }
        }
    }
}

//! Reap the real producer at a protocol boundary before starting Server.
use crate::ftp_producer as producer;

use nexum_core::nexum_engine::ftp::FtpTransferControl;
use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const ROOT: &str = "NEXUM_TEST_FTP_PRODUCER_ROOT";

fn park() -> ! {
    println!("NEXUM-FTP-PARKED");
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read_exact(&mut [0]);
    panic!("producer released without kill");
}

pub fn child_mode() -> bool {
    let Some(root) = std::env::var_os(ROOT) else {
        return false;
    };
    let root = Path::new(&root);
    let id = std::env::var("NEXUM_TEST_FTP_ID").unwrap();
    let endpoint = std::env::var("NEXUM_TEST_FTP_ENDPOINT")
        .unwrap()
        .parse()
        .unwrap();
    let point = std::env::var("NEXUM_TEST_FTP_POINT").unwrap();
    if point == "proof" {
        let mut owner = producer::Owner::with_repository(
            nexum_core::nexum_scheduler::SchedulerConfig::default(),
            nexum_core::nexum_storage::SqliteRepository::open(root.join("data/nexum.sqlite"))
                .unwrap(),
        )
        .unwrap();
        let parent = root.join(&id).canonicalize().unwrap();
        producer::receive_fixture(
            &id.into(),
            &mut owner,
            &parent.join("final"),
            "source",
            endpoint,
            true,
        );
        park();
    }
    let linked = point != "source";
    producer::with_prepared(
        &root.join("data/nexum.sqlite"),
        &root.join(&id).join("final"),
        "source",
        &id.clone().into(),
        endpoint,
        |owner, prepared, dir| {
            if linked {
                let control = FtpTransferControl::default();
                owner
                    .publish_ftp_completion(prepared, dir, &control)
                    .unwrap();
                assert!(control.is_committed());
            }
            park()
        },
    );
    true
}

pub fn prepare(
    root: &Path,
    exact_test: &str,
    point: &str,
    id: &str,
    spawn: impl FnOnce(&mut Command) -> Child,
) -> u64 {
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(root.join("data")).unwrap();
    let parent = root.join(id);
    fs::create_dir(&parent).unwrap();
    let (endpoint, server) = producer::ftp_server::origin(false);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", exact_test, "--nocapture"])
        .env(ROOT, root)
        .env("NEXUM_TEST_FTP_ID", id)
        .env("NEXUM_TEST_FTP_ENDPOINT", endpoint.to_string())
        .env("NEXUM_TEST_FTP_POINT", point)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = spawn(&mut command);
    let gate = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if line.contains("NEXUM-FTP-PARKED") {
                let _ = tx.send(());
                return;
            }
        }
    });
    let ready = rx.recv_timeout(Duration::from_secs(20));
    let killed = child.kill();
    let status = child.wait().unwrap();
    drop(gate);
    reader.join().unwrap();
    ready.expect("producer never reached the selected durable boundary");
    killed.unwrap();
    assert_eq!(status.signal(), Some(9));
    server.join().unwrap();
    assert!(TcpStream::connect(endpoint).is_err());
    let inode = fs::metadata(parent.join("source")).unwrap().ino();
    assert_eq!(
        parent.join("final").exists(),
        !matches!(point, "source" | "proof")
    );
    if point == "final" {
        fs::remove_file(parent.join("source")).unwrap();
    }
    inode
}

pub fn check_completed(
    root: &Path,
    id: &str,
    inode: u64,
    source_present: bool,
    mut get: impl FnMut() -> Value,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let task = get();
        if task["state"] == "Completed" {
            assert_eq!(task["downloaded_bytes"], 8);
            assert_eq!(task["total_bytes"], 8);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{id} recovery did not complete: {task}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let final_path = root.join(id).join("final");
    assert_eq!(fs::metadata(&final_path).unwrap().ino(), inode);
    assert_eq!(fs::read(final_path).unwrap(), b"firstend");
    let staging = root.join(id).join("source");
    assert_eq!(staging.exists(), source_present);
    if source_present {
        assert_eq!(fs::metadata(staging).unwrap().ino(), inode);
    }
    let db = Connection::open(root.join("data/nexum.sqlite")).unwrap();
    let phase: String = db
        .query_row(
            "SELECT phase FROM ftp_publications WHERE task_id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(phase, "completed");
}

pub fn check_occupied_without_intent(
    root: &Path,
    inode: u64,
    dangling: bool,
    mut get: impl FnMut() -> Value,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let task = get();
        if task["state"] == "Failed" {
            assert!(!task["error"].as_str().unwrap().is_empty());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "occupied destination did not fail: {task}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let parent = root.join("ftp");
    assert_eq!(fs::metadata(parent.join("source")).unwrap().ino(), inode);
    assert_eq!(fs::read(parent.join("source")).unwrap(), b"firstend");
    let target = parent.join("final");
    if dangling {
        assert_eq!(fs::read_link(target).unwrap(), Path::new("missing"));
    } else {
        assert_eq!(fs::metadata(target).unwrap().ino(), inode);
    }
    let db = Connection::open(root.join("data/nexum.sqlite")).unwrap();
    let counted: u64 = db
        .query_row("SELECT count(*) FROM ftp_publications", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counted, 0, "a conflict cannot become a recoverable intent");
}

pub fn check_digest(path: &Path, spawn: impl FnOnce(&mut Command) -> Child) {
    let mut command = Command::new("/usr/bin/shasum");
    command
        .arg("-a")
        .arg("256")
        .arg(path)
        .stdout(Stdio::piped());
    let output = spawn(&mut command).wait_with_output().unwrap();
    assert!(output.status.success());
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(
        text.split_whitespace().next(),
        Some("51981fe39b8d2abefd9767a4f59bbb171afa26a031a60eb71ae2bc3917598a55")
    );
}

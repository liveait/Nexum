use super::*;
use std::cell::Cell;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

const WAIT: Duration = Duration::from_secs(5);

thread_local! {
    static PANIC_IN_DECISION: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn check_decision_hook() {
    PANIC_IN_DECISION.with(|panic| assert!(!panic.get(), "namespace decision panicked"));
}

struct Fixture {
    root: PathBuf,
    dir: File,
    proof: FtpCompletionProof,
    binding: FtpResumeBinding,
}
impl Fixture {
    fn new() -> Self {
        Self::in_root(Self::temp_path())
    }

    fn temp_path() -> PathBuf {
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "nexum-pub-unit-{}-{}",
            std::process::id(),
            crate::NEXT_TEMP_DOWNLOAD.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn in_root(root: PathBuf) -> Self {
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let dir = File::open(&root).unwrap();
        let binding = FtpResumeBinding {
            server_instance_id: "instance".into(),
            task_id: "task".into(),
            operation_id: "operation".into(),
            source_origin: "ftp://localhost".into(),
            command_path: "file".into(),
            path_mode: FtpPathMode::LoginRelative,
            destination: root.join("final").to_str().unwrap().into(),
            credential: None,
        };
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.join("part"))
            .unwrap();
        file.write_all(b"payload").unwrap();
        let proof = prepare(
            &file,
            &dir,
            FtpCompletionRequest {
                binding: &binding,
                attempt_generation: "producer",
            },
        )
        .unwrap();
        let control = FtpTransferControl::default();
        let _finish = begin(&control).unwrap();
        let proof = seal(
            &mut file,
            &dir,
            proof,
            Progress::new(7, Some(7)),
            &control,
            digest,
            File::sync_all,
        )
        .unwrap();
        Self {
            root,
            dir,
            binding,
            proof,
        }
    }

    fn request(&self) -> FtpPublicationRequest<'_> {
        FtpPublicationRequest {
            completion: FtpCompletionRequest {
                binding: &self.binding,
                attempt_generation: "producer",
            },
            proof: &self.proof,
            owner_generation: "owner",
            authorization: "token",
        }
    }
    fn plan(&self) -> FtpPublicationPlan {
        FtpPublicationPlan::prepare(
            &File::open(self.root.join("part")).unwrap(),
            &self.dir,
            "part",
            self.request(),
        )
        .unwrap()
    }
    fn operation<'a>(
        &'a self,
        plan: &'a FtpPublicationPlan,
        control: &'a FtpTransferControl,
        reconcile: bool,
    ) -> Publication<'a> {
        Publication {
            directory: &self.dir,
            plan,
            request: self.request(),
            control,
            reconcile,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn cancel_winning_before_syscall_prevents_publication() {
    let f = Fixture::new();
    let plan = f.plan();
    for reconcile in [false, true] {
        let control = FtpTransferControl::default();
        let result = f.operation(&plan, &control, reconcile).run(
            || -> std::result::Result<(), _> { panic!("guard after cancellation") },
            |file, len, control| {
                let hash = digest(file, len, control)?;
                control.cancel();
                Ok(hash)
            },
            File::sync_all,
        );
        assert_eq!(
            result.unwrap_err(),
            FtpPublicationError::Transfer(FtpReceiveError::Cancelled)
        );
        assert!(control.is_finished() && !control.is_committed());
        assert!(!f.root.join("final").exists());
    }
}

#[test]
fn publication_winning_before_cancel_remains_committed() {
    let f = Fixture::new();
    let plan = f.plan();
    let control = FtpTransferControl::default();
    let result = f.operation(&plan, &control, false).run(
        || Ok(()),
        digest,
        |dir| {
            assert!(control.is_committed() && !control.is_finished());
            control.cancel();
            dir.sync_all()
        },
    );
    assert!(result.is_ok());
    assert!(control.is_finished() && control.is_committed());
    assert_eq!(fs::read(f.root.join("final")).unwrap(), b"payload");
}

#[test]
fn pause_and_cancel_during_hash_preserve_every_entry() {
    // Gate the first read of the actual chunked digest. The real control
    // acknowledges pause at the checkpoint after this read.
    struct GatedRead<'a> {
        file: &'a mut File,
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }
    impl Read for GatedRead<'_> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.file.read(b)?;
            self.entered.send(()).unwrap();
            self.release.recv_timeout(WAIT).unwrap();
            Ok(n)
        }
    }
    impl Seek for GatedRead<'_> {
        fn seek(&mut self, p: io::SeekFrom) -> io::Result<u64> {
            self.file.seek(p)
        }
    }
    let f = Fixture::new();
    let plan = f.plan();
    for reconcile in [false, true] {
        let control = FtpTransferControl::default();
        let op = f.operation(&plan, &control, reconcile);
        let (entered, ready) = mpsc::channel();
        let (release, go) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(move || {
                op.run(
                    || Ok(()),
                    |file, len, c| {
                        digest(
                            &mut GatedRead {
                                file,
                                entered,
                                release: go,
                            },
                            len,
                            c,
                        )
                    },
                    File::sync_all,
                )
            });
            ready.recv_timeout(WAIT).unwrap();
            let waiter = scope.spawn(|| control.request_pause());
            let (lock, wake) = &*control.0.worker.inner;
            let (state, _) = wake
                .wait_timeout_while(lock.lock().unwrap(), WAIT, |s| !s.pause_requested)
                .unwrap();
            let requested = state.pause_requested;
            drop(state);
            assert!(control.is_pause_requested());
            release.send(()).unwrap();
            assert!(requested);
            assert_eq!(waiter.join().unwrap(), Ok(true));
            assert!(!f.root.join("final").exists() && !control.is_finished());
            control.cancel();
            assert_eq!(
                worker.join().unwrap().unwrap_err(),
                FtpPublicationError::Transfer(FtpReceiveError::Cancelled)
            );
        });
        assert!(control.is_finished() && !control.is_committed());
        assert_eq!(fs::read(f.root.join("part")).unwrap(), b"payload");
        assert!(!f.root.join("final").exists());
    }
}

struct Releaser<F>(F);
impl<F: FnOnce() -> std::result::Result<(), FtpReceiveError>> FtpCompletionGuard for Releaser<F> {
    fn release(self) -> std::result::Result<(), FtpReceiveError> {
        self.0()
    }
}

#[test]
fn decision_panic_releases_guard_and_keeps_worker_joinable() {
    const CHILD_ROOT: &str = "NEXUM_TEST_FTP_PUBLICATION_PANIC_ROOT";
    const CHILD_PHASE: &str = "NEXUM_TEST_FTP_PUBLICATION_PANIC_PHASE";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let phase = std::env::var(CHILD_PHASE).unwrap();
        let f = Fixture::in_root(PathBuf::from(root).join(&phase));
        check_decision_panic(&f, &phase);
        return;
    }

    // The baseline poisons the control mutex and then panics again in
    // FinishOnDrop. Own the child's directory and PID in the parent harness.
    let sandbox = Fixture::new();
    let mut failures = Vec::new();
    for phase in ["acquire", "decide", "release"] {
        let log_path = sandbox.root.join(format!("{phase}.log"));
        let log = File::create(&log_path).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(format!(
                "{}::decision_panic_releases_guard_and_keeps_worker_joinable",
                module_path!().split_once("::").unwrap().1
            ))
            .arg("--nocapture")
            .env(CHILD_ROOT, &sandbox.root)
            .env(CHILD_PHASE, phase)
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                break None;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let log = fs::read_to_string(log_path).unwrap();
        if !status.is_some_and(|status| status.success()) || !log.contains("1 passed") {
            failures.push(format!("{phase}: {status:?}\n{log}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn check_decision_panic(f: &Fixture, phase: &str) {
    let plan = f.plan();
    let control = FtpTransferControl::default();
    let op = f.operation(&plan, &control, false);
    let reservation_path = f.root.join("reservation");
    File::create(&reservation_path).unwrap();
    let should_commit = phase == "release";
    let (entered, ready) = mpsc::channel();
    let (waiting, waiter_started) = mpsc::channel();
    thread::scope(|scope| {
        let before_sync = &control;
        let reservation = &reservation_path;
        let worker = scope.spawn(move || {
            PANIC_IN_DECISION.with(|panic| panic.set(phase == "decide"));
            let mut synced = false;
            let result = op.run(
                || {
                    let held = File::open(reservation).unwrap();
                    held.try_lock().unwrap();
                    entered.send(()).unwrap();
                    waiter_started.recv_timeout(WAIT).unwrap();
                    assert_ne!(phase, "acquire", "reservation acquisition panicked");
                    Ok(Releaser(move || {
                        assert_ne!(phase, "release", "reservation release panicked");
                        held.unlock().map_err(local_io)
                    }))
                },
                digest,
                |dir| {
                    synced = true;
                    assert!(before_sync.is_committed() && !before_sync.is_finished());
                    let reservation = File::open(reservation).unwrap();
                    reservation.try_lock().unwrap();
                    let (lock, wake) = &*before_sync.0.worker.inner;
                    let (state, _) = wake
                        .wait_timeout_while(lock.lock().unwrap(), WAIT, |s| !s.pause_requested)
                        .unwrap();
                    assert!(state.pause_requested);
                    drop(state);
                    dir.sync_all()
                },
            );
            (result, synced)
        });
        ready.recv_timeout(WAIT).unwrap();
        let waiter = scope.spawn(|| {
            waiting.send(()).unwrap();
            control.request_pause()
        });
        let (result, synced) = worker.join().unwrap();
        assert_eq!(waiter.join().unwrap(), Ok(false));
        assert_eq!(result.unwrap_err(), FtpPublicationError::DecisionPanicked);
        assert_eq!(synced, should_commit);
    });
    assert!(control.is_finished());
    assert_eq!(control.is_committed(), should_commit);
    assert_eq!(control.progress(), None);
    control.cancel();
    let reservation = File::open(&reservation_path).unwrap();
    reservation.try_lock().unwrap();
    let final_entry = f.root.join("final");
    let source = f.root.join("part");
    assert_eq!(fs::read(&source).unwrap(), b"payload");
    if should_commit {
        assert_eq!(
            fs::metadata(final_entry).unwrap().ino(),
            fs::metadata(source).unwrap().ino()
        );
    } else {
        assert!(!final_entry.exists());
    }
}

#[test]
fn namespace_identity_rejects_paths_without_a_terminal_entry_name() {
    let f = Fixture::new();
    let target = f.root.join("directory");
    fs::create_dir(&target).unwrap();
    let entry = f.root.join("entry");
    symlink("directory", &entry).unwrap();

    let metadata = fs::symlink_metadata(&entry).unwrap();
    let link_identity =
        FtpNamespaceIdentity(crate::file_identity::identity(&f.dir, &metadata).unwrap());
    assert_eq!(
        FtpNamespaceIdentity::of_entry(&entry).unwrap(),
        Some(link_identity)
    );
    let directory = File::open(&target).unwrap();
    let target_identity = FtpNamespaceIdentity::of_directory(&directory).unwrap();
    assert_eq!(
        FtpNamespaceIdentity::of_entry(&target).unwrap(),
        Some(target_identity)
    );

    let malformed = [
        f.root.join("entry/"),
        f.root.join("entry/."),
        f.root.join("entry/.."),
        f.root.join("missing/"),
        PathBuf::from(""),
        PathBuf::from("/"),
        PathBuf::from("."),
        PathBuf::from(".."),
    ];
    let accepted: Vec<_> = malformed
        .iter()
        .filter_map(|path| match FtpNamespaceIdentity::of_entry(path) {
            Err(EngineError::Failed(_)) => None,
            result => Some((path, result)),
        })
        .collect();
    assert!(
        accepted.is_empty(),
        "accepted non-entry paths: {accepted:?}"
    );
}

#[test]
fn namespace_stat_identity_matches_metadata_for_regular_directory_symlink_and_fifo() {
    let f = Fixture::new();
    fs::create_dir(f.root.join("directory")).unwrap();
    symlink("part", f.root.join("symlink")).unwrap();
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let fifo = f.root.join("fifo");
    let fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: fifo owns a live NUL-terminated path in a private directory.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

    for name in ["part", "directory", "symlink", "fifo"] {
        let path = f.root.join(name);
        let metadata = fs::symlink_metadata(&path).unwrap();
        // Unix identity reads only the supplied metadata and uses no handle.
        let expected = crate::file_identity::identity(&f.dir, &metadata).unwrap();
        assert_eq!(
            platform::entry_identity(Some(&f.dir), Path::new(name)).unwrap(),
            Some(FtpNamespaceIdentity(expected.clone())),
            "{name}"
        );
        assert_eq!(
            FtpNamespaceIdentity::of_entry(&path).unwrap(),
            Some(FtpNamespaceIdentity(expected)),
            "{name}"
        );
    }
    // ENOTDIR must surface as an error. A missing leaf alone is absence.
    assert!(FtpNamespaceIdentity::of_entry(&f.root.join("part/subentry")).is_err());
    assert_eq!(
        FtpNamespaceIdentity::of_entry(&f.root.join("absent")).unwrap(),
        None
    );
}

#[test]
fn release_validation_and_sync_failures_preserve_committed_intent() {
    for failure in ["release", "validation", "sync"] {
        for existing in [false, true] {
            let f = Fixture::new();
            let plan = f.plan();
            let final_entry = f.root.join("final");
            if existing {
                fs::hard_link(f.root.join("part"), &final_entry).unwrap();
            }
            let control = FtpTransferControl::default();
            let mut synced = false;
            let result = f.operation(&plan, &control, existing).run(
                || {
                    Ok(Releaser(|| {
                        if failure == "release" {
                            return Err(FtpReceiveError::LocalIo(io::ErrorKind::Other));
                        }
                        if failure == "validation" {
                            fs::rename(&final_entry, f.root.join("old")).unwrap();
                            fs::write(&final_entry, b"replace").unwrap();
                        }
                        Ok(())
                    }))
                },
                digest,
                |dir| {
                    synced = true;
                    assert!(control.is_committed() && !control.is_finished());
                    if failure == "sync" {
                        Err(io::Error::other("sync"))
                    } else {
                        dir.sync_all()
                    }
                },
            );
            assert!(synced && control.is_committed() && control.is_finished());
            assert!(result.is_err());
            assert_eq!(fs::read(f.root.join("part")).unwrap(), b"payload");
            assert_eq!(
                fs::read(final_entry).unwrap(),
                if failure == "validation" {
                    b"replace"
                } else {
                    b"payload"
                }
            );
        }
    }
}

#[test]
fn rechecks_after_guard_acquisition_and_releases_on_identity_failure() {
    let f = Fixture::new();
    let plan = f.plan();
    let control = FtpTransferControl::default();
    let mut released = false;
    let result = f.operation(&plan, &control, false).run(
        || {
            fs::rename(f.root.join("part"), f.root.join("original")).unwrap();
            fs::write(f.root.join("part"), b"payload").unwrap();
            Ok(Releaser(|| {
                released = true;
                Ok(())
            }))
        },
        digest,
        File::sync_all,
    );
    assert!(result.is_err() && released);
    assert!(control.is_finished() && !control.is_committed());
    assert!(!f.root.join("final").exists());
}

#[test]
fn rejects_aliased_and_non_normalized_destinations() {
    let f = Fixture::new();
    let file = File::open(f.root.join("part")).unwrap();
    let plan = f.plan();
    for bad in [
        format!("{}/./final", f.root.display()),
        format!("{}//final", f.root.display()),
        format!("{}/final/", f.root.display()),
        "relative".into(),
    ] {
        let mut data = plan.0.clone();
        data.completion.binding.destination = bad;
        assert!(FtpPublicationPlan::decode(&serde_json::to_vec(&data).unwrap()).is_err());
    }
    if f.root.join("PART").exists() {
        assert!(FtpPublicationPlan::prepare(&file, &f.dir, "PART", f.request()).is_err());
    }
}

#[test]
fn denied_guard_prevents_link_and_adoption() {
    let f = Fixture::new();
    let plan = f.plan();
    for existing in [false, true] {
        if existing {
            fs::hard_link(f.root.join("part"), f.root.join("final")).unwrap();
        }
        let control = FtpTransferControl::default();
        let error = f
            .operation(&plan, &control, existing)
            .run(
                || Err::<(), _>(FtpReceiveError::ResumeBindingMismatch),
                digest,
                |_| panic!("directory sync after denied guard"),
            )
            .unwrap_err();
        assert_eq!(
            error,
            FtpPublicationError::Transfer(FtpReceiveError::ResumeBindingMismatch)
        );
        assert_eq!(f.root.join("final").exists(), existing);
        assert!(control.is_finished() && !control.is_committed());
    }
}

#[test]
fn directory_sync_failure_finishes_and_wakes_pending_pause() {
    let f = Fixture::new();
    let plan = f.plan();
    let control = FtpTransferControl::default();
    let op = f.operation(&plan, &control, false);
    let (started, ready) = mpsc::channel();
    let (release, go) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            op.run(
                || Ok(()),
                digest,
                |_| {
                    started.send(()).unwrap();
                    go.recv_timeout(WAIT).unwrap();
                    Err(io::Error::other("directory sync"))
                },
            )
        });
        ready.recv_timeout(WAIT).unwrap();
        assert!(control.is_committed() && !control.is_finished());
        let waiter = scope.spawn(|| control.request_pause());
        let (lock, wake) = &*control.0.worker.inner;
        let (state, _) = wake
            .wait_timeout_while(lock.lock().unwrap(), WAIT, |s| !s.pause_requested)
            .unwrap();
        let requested = state.pause_requested;
        drop(state);
        release.send(()).unwrap();
        assert!(requested);
        assert_eq!(
            worker.join().unwrap().unwrap_err(),
            FtpPublicationError::Namespace(io::ErrorKind::Other)
        );
        assert_eq!(waiter.join().unwrap(), Ok(false));
    });
    assert!(control.is_committed() && control.is_finished());
    assert_eq!(fs::read(f.root.join("final")).unwrap(), b"payload");
}

#[test]
fn opening_another_hardlink_between_open_and_name_check_preserves_both_entries() {
    let f = Fixture::new();
    fs::hard_link(f.root.join("part"), f.root.join("final")).unwrap();
    for (wanted, other) in [("final", "part"), ("part", "final")] {
        let opened = File::open(f.root.join(wanted)).unwrap();
        // Both entries and their inode stay unchanged across this independent
        // read-only open, exactly between opening and checking its name.
        let _reader = File::open(f.root.join(other)).unwrap();
        platform::check_opened_name(&f.dir, wanted, &opened).unwrap();
    }
}

#[test]
fn source_spelling_change_during_guard_acquisition_prevents_link() {
    let f = Fixture::new();
    let plan = f.plan();
    let control = FtpTransferControl::default();
    let result = f.operation(&plan, &control, false).run(
        || {
            fs::rename(f.root.join("part"), f.root.join("PART")).unwrap();
            Ok(())
        },
        digest,
        File::sync_all,
    );
    assert!(result.is_err());
    assert!(!control.is_committed() && control.is_finished());
    assert_eq!(fs::read(f.root.join("PART")).unwrap(), b"payload");
    assert!(!f.root.join("final").exists());
}

#[test]
fn staging_worker_opens_only_reserved_or_proven_objects_outside_private_data() {
    let f = Fixture::new();
    let data = f.root.join("private-data");
    fs::create_dir(&data).unwrap();
    let directory = open_download_parent(&f.binding, &data).unwrap();
    let token = FtpStagingReservation::new(&f.binding, &directory, "staging").unwrap();

    let mut first = create_reserved_staging(&directory, &f.binding, &token).unwrap();
    assert!(create_reserved_staging(&directory, &f.binding, &token).is_err());
    let proof = checkpoint(
        FtpCheckpointRequest {
            binding: &f.binding,
            attempt_generation: "first",
            trusted_bytes: 0,
            total_bytes: None,
        },
        &mut first,
        &directory,
        &FtpTransferControl::default(),
    )
    .unwrap();
    open_held_staging(
        &directory,
        &token,
        FtpResumeRequest {
            binding: &f.binding,
            attempt_generation: "second",
            proof: &proof,
        },
    )
    .unwrap();
    fs::rename(f.root.join("staging"), f.root.join("saved")).unwrap();
    symlink(f.root.join("saved"), f.root.join("staging")).unwrap();
    assert!(
        open_held_staging(
            &directory,
            &token,
            FtpResumeRequest {
                binding: &f.binding,
                attempt_generation: "second",
                proof: &proof
            }
        )
        .is_err()
    );
    fs::remove_file(f.root.join("staging")).unwrap();
    fs::write(f.root.join("staging"), b"replacement").unwrap();
    assert!(
        open_held_staging(
            &directory,
            &token,
            FtpResumeRequest {
                binding: &f.binding,
                attempt_generation: "second",
                proof: &proof
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(f.root.join("staging")).unwrap(), b"replacement");
    let mut private = f.binding.clone();
    private.destination = data.join("file").to_str().unwrap().into();
    assert!(open_download_parent(&private, &data).is_err());
    let alias = f.root.join("alias");
    symlink(&f.root, &alias).unwrap();
    private.destination = alias.join("file").to_str().unwrap().into();
    assert!(open_download_parent(&private, &data).is_err());
}

#[test]
fn first_intent_rejects_any_occupied_final_including_same_inode_and_dangling_link() {
    for case in ["original", "unrelated", "dangling"] {
        let f = Fixture::new();
        let part = f.root.join("part");
        let target = f.root.join("final");
        match case {
            "original" => fs::hard_link(&part, &target).unwrap(),
            "unrelated" => fs::write(&target, b"keep").unwrap(),
            _ => std::os::unix::fs::symlink("absent", &target).unwrap(),
        }
        let result =
            FtpPublicationPlan::prepare(&File::open(part).unwrap(), &f.dir, "part", f.request());
        assert!(
            matches!(
                result,
                Err(FtpPublicationError::Namespace(io::ErrorKind::AlreadyExists))
            ),
            "{case}"
        );
        assert!(target.symlink_metadata().is_ok());
    }
}

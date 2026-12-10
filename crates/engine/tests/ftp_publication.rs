//! Public Engine consumer using an actual completed FTP transfer.
#![cfg(target_os = "macos")]

use nexum_engine::ftp::*;
use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

const DATA: &[u8] = b"complete FTP payload";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct PrivateDir(PathBuf);

impl PrivateDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Fixture {
    root: PrivateDir,
    file: File,
    parent: File,
    binding: FtpResumeBinding,
    proof: FtpCompletionProof,
    receive_control: FtpTransferControl,
}

impl Fixture {
    fn new() -> Self {
        Self::with_names("partial", "final")
    }

    fn with_names(source_leaf: &str, final_leaf: &str) -> Self {
        Self::with_prefix("nexum-publication", source_leaf, final_leaf)
    }

    fn with_prefix(prefix: &str, source_leaf: &str, final_leaf: &str) -> Self {
        Self::in_dir(PrivateDir::new(prefix), source_leaf, final_leaf)
    }

    fn in_dir(root: PrivateDir, source_leaf: &str, final_leaf: &str) -> Self {
        let parent = File::open(&root.0).unwrap();
        let mut file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(root.join(source_leaf))
            .unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = server.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut ftp = BufReader::new(socket);
            let data = TcpListener::bind("127.0.0.1:0").unwrap();
            let pasv = format!("229 (|||{}|)", data.local_addr().unwrap().port());
            let size = format!("213 {}", DATA.len());
            writeln!(ftp.get_mut(), "220 ready\r").unwrap();
            for (command, reply) in [
                ("USER anonymous", "230 ok"),
                ("TYPE I", "200 ok"),
                ("SIZE file", &size),
                ("EPSV", &pasv),
                ("RETR file", "150 data"),
                ("SIZE file", &size),
            ] {
                let mut line = String::new();
                ftp.read_line(&mut line).unwrap();
                assert_eq!(line, format!("{command}\r\n"));
                writeln!(ftp.get_mut(), "{reply}\r").unwrap();
                if command == "RETR file" {
                    data.accept().unwrap().0.write_all(DATA).unwrap();
                    writeln!(ftp.get_mut(), "226 complete\r").unwrap();
                }
            }
        });
        let binding = FtpResumeBinding {
            server_instance_id: "instance".into(),
            task_id: "task".into(),
            operation_id: "operation".into(),
            source_origin: format!("ftp://{endpoint}"),
            command_path: "file".into(),
            path_mode: FtpPathMode::LoginRelative,
            destination: root.join(final_leaf).to_str().unwrap().into(),
            credential: None,
        };
        let receive_control = FtpTransferControl::default();
        let proof = receive_complete(
            endpoint,
            FtpCredentials::Anonymous,
            &mut file,
            &parent,
            FtpCompletionRequest {
                binding: &binding,
                attempt_generation: "producer",
            },
            &receive_control,
        )
        .unwrap();
        worker.join().unwrap();
        Self {
            root,
            file,
            parent,
            binding,
            proof,
            receive_control,
        }
    }
    fn request(&self) -> FtpPublicationRequest<'_> {
        FtpPublicationRequest {
            completion: FtpCompletionRequest {
                binding: &self.binding,
                attempt_generation: "producer",
            },
            proof: &self.proof,
            owner_generation: "current-owner",
            authorization: "current-authorization",
        }
    }
    fn plan(&self) -> FtpPublicationPlan {
        FtpPublicationPlan::prepare(&self.file, &self.parent, "partial", self.request()).unwrap()
    }
    fn plan_for_equivalent_spellings(&self, source: &str, target: &str) -> FtpPublicationPlan {
        let request = self.request();
        let fresh = FtpPublicationPlan::prepare(&self.file, &self.parent, source, self.request());
        if !self.root.join(target).exists() {
            return fresh.unwrap();
        }
        assert_eq!(
            fresh.unwrap_err(),
            FtpPublicationError::Namespace(std::io::ErrorKind::AlreadyExists)
        );
        // Earlier v1 writers could record this intent when both names resolved
        // to one entry. Reopen that wire format with the actual transfer proof.
        let completion: serde_json::Value =
            serde_json::from_slice(&self.proof.encode().unwrap()).unwrap();
        let retained = serde_json::json!({
            "format": "ftp-publication/v1",
            "completion": completion,
            "source_leaf": source,
            "final_leaf": target,
            "owner_generation": request.owner_generation,
            "authorization": request.authorization,
        });
        FtpPublicationPlan::decode(&serde_json::to_vec(&retained).unwrap()).unwrap()
    }
    fn publish(
        &self,
        plan: &FtpPublicationPlan,
        control: &FtpTransferControl,
    ) -> Result<FtpPublishedCompletion, FtpPublicationError> {
        publish_completion_with_guard(&self.parent, plan, self.request(), control, || Ok(()))
    }
    fn reconcile(
        &self,
        plan: &FtpPublicationPlan,
        control: &FtpTransferControl,
    ) -> Result<FtpPublishedCompletion, FtpPublicationError> {
        reconcile_publication_with_guard(&self.parent, plan, self.request(), control, || Ok(()))
    }
}
impl std::ops::Deref for PrivateDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for PrivateDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

#[test]
fn recovery_locator_opens_original_final_or_exact_source() {
    let private = PrivateDir::new("nexum-private-data");
    let source_leaf = "custom FTP staging.東京";
    let f = Fixture::with_names(source_leaf, "final");
    let plan = FtpPublicationPlan::prepare(&f.file, &f.parent, source_leaf, f.request()).unwrap();
    let plan = FtpPublicationPlan::decode(&plan.encode().unwrap()).unwrap();
    let source = f.root.join(source_leaf);
    let target = f.root.join("final");
    let original = f.file.metadata().unwrap();
    let protections = plan.protection();
    let parent_id = FtpNamespaceIdentity::of_directory(&f.parent).unwrap();
    assert_eq!(protections.parent_identity(), &parent_id);

    for (has_source, has_target) in [(true, false), (true, true), (false, true)] {
        assert_eq!(source.exists(), has_source);
        assert_eq!(target.exists(), has_target);
        let held = plan.open_recovery_objects(&f.request(), &private).unwrap();
        assert_eq!(
            FtpNamespaceIdentity::of_directory(held.directory()).unwrap(),
            parent_id
        );
        let meta = held.file().metadata().unwrap();
        assert_eq!((meta.dev(), meta.ino()), (original.dev(), original.ino()));
        let expected = vec![
            protections.file_identity().clone();
            usize::from(has_source) + usize::from(has_target)
        ];
        assert_eq!(
            protections.probe_named_entries(held.directory()).unwrap(),
            expected
        );
        let control = FtpTransferControl::default();
        let completion = reconcile_publication_with_guard(
            held.directory(),
            &plan,
            f.request(),
            &control,
            || Ok(()),
        )
        .unwrap();
        assert_eq!(completion.progress().downloaded_bytes, DATA.len() as u64);
        assert!(control.is_committed() && control.is_finished());
        assert_eq!(fs::metadata(&target).unwrap().ino(), original.ino());
        assert_eq!(fs::read(&target).unwrap(), DATA);
        if has_source && has_target {
            fs::remove_file(&source).unwrap();
        }
    }
    let other = Fixture::new();
    let request = f.request();
    for request in [
        FtpPublicationRequest {
            owner_generation: "other",
            ..f.request()
        },
        FtpPublicationRequest {
            authorization: "other",
            ..f.request()
        },
        FtpPublicationRequest {
            proof: &other.proof,
            ..f.request()
        },
        FtpPublicationRequest {
            completion: FtpCompletionRequest {
                attempt_generation: "other",
                ..request.completion
            },
            ..f.request()
        },
        FtpPublicationRequest {
            completion: other.request().completion,
            ..f.request()
        },
    ] {
        assert!(matches!(
            plan.open_recovery_objects(&request, &private),
            Err(FtpPublicationError::AuthorizationMismatch)
        ));
    }

    let proof_protection = f.proof.protection_for(&f.request().completion).unwrap();
    let other_producer = FtpCompletionRequest {
        attempt_generation: "other",
        ..f.request().completion
    };
    assert!(matches!(
        f.proof.protection_for(&other_producer),
        Err(FtpReceiveError::ResumeBindingMismatch)
    ));
    assert!(f.proof.protection_for(&other.request().completion).is_err());
    assert_eq!(
        proof_protection.parent_identity(),
        protections.parent_identity()
    );
    assert_eq!(
        proof_protection.file_identity(),
        protections.file_identity()
    );
    assert!(
        proof_protection
            .probe_named_entries(&f.parent)
            .unwrap()
            .is_empty()
    );
    assert!(proof_protection.probe_named_entries(&other.parent).is_err());
    assert!(protections.probe_named_entries(&other.parent).is_err());
    assert!(FtpNamespaceIdentity::of_directory(&f.file).is_err());

    let another_dir = PrivateDir::new("nexum-other-downloads");
    let link = another_dir.join("cross-directory");
    fs::hard_link(&target, &link).unwrap();
    f.file.set_len(2).unwrap();
    fs::write(f.root.join("unrelated"), b"new directory entry").unwrap();
    assert_eq!(
        FtpNamespaceIdentity::of_directory(&f.parent).unwrap(),
        parent_id
    );
    assert_eq!(
        FtpNamespaceIdentity::of_entry(&link).unwrap().as_ref(),
        Some(proof_protection.file_identity())
    );
    assert_eq!(
        protections.probe_named_entries(&f.parent).unwrap(),
        [proof_protection.file_identity().clone()]
    );
    assert!(plan.open_recovery_objects(&f.request(), &private).is_err());

    for (source, target) in [("source", "SOURCE"), ("cafe\u{301}", "caf\u{e9}")] {
        let f = Fixture::with_names(source, target);
        let plan = f.plan_for_equivalent_spellings(source, target);
        let held = plan.open_recovery_objects(&f.request(), &private).unwrap();
        let control = FtpTransferControl::default();
        let aliased = f.root.join(target).exists();
        let result = reconcile_publication_with_guard(
            held.directory(),
            &plan,
            f.request(),
            &control,
            || Ok(()),
        );
        assert_eq!(result.is_ok(), !aliased);
        assert_eq!(control.is_committed(), !aliased);
        assert_eq!(
            fs::read_dir(&f.root).unwrap().count(),
            if aliased { 1 } else { 2 }
        );
        if aliased {
            let protection = plan.protection();
            assert_eq!(
                protection.probe_named_entries(&f.parent).unwrap(),
                [
                    protection.file_identity().clone(),
                    protection.file_identity().clone()
                ]
            );
        }
        assert_eq!(fs::read(f.root.join(source)).unwrap(), DATA);
    }
}

#[test]
fn recovery_locator_preserves_conflicts_and_rejects_data_directory_aliases() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let private = PrivateDir::new("nexum-private-data-caf\u{e9}");
    let parent_path = private.join("downloads");
    DirBuilder::new().mode(0o700).create(&parent_path).unwrap();
    let f = Fixture::in_dir(PrivateDir(parent_path), "partial", "final");
    let plan = f.plan();
    let outside = PrivateDir::new("nexum-other-data");
    let private_link = outside.join("data-alias");
    symlink(&private.0, &private_link).unwrap();
    let mut private_spellings = vec![private.0.clone(), private_link];
    let private_name = private.file_name().unwrap().to_str().unwrap();
    for alias in [
        private.with_file_name(private_name.to_uppercase()),
        private.with_file_name(private_name.replace("caf\u{e9}", "cafe\u{301}")),
    ] {
        if alias.is_dir() {
            private_spellings.push(alias);
        }
    }
    for private in private_spellings
        .iter()
        .map(PathBuf::as_path)
        .chain([&*f.root])
    {
        assert!(
            plan.open_recovery_objects(&f.request(), private).is_err(),
            "{private:?}"
        );
    }
    assert!(plan.open_recovery_objects(&f.request(), &outside).is_ok());

    // Replacing either the recorded parent or an ancestor with a symlink must
    // fail even if following it would open the very same physical parent.
    for path in [&*f.root, &*private] {
        let moved = path.with_extension("moved");
        fs::rename(path, &moved).unwrap();
        symlink(&moved, path).unwrap();
        let recovered = plan.open_recovery_objects(&f.request(), &outside);
        fs::remove_file(path).unwrap();
        fs::rename(&moved, path).unwrap();
        assert!(recovered.is_err());
    }

    let source = f.root.join("partial");
    let final_name = f.root.join("final");
    let original_id = plan.protection().file_identity().clone();
    for named in [&final_name, &source] {
        let saved = f.root.join("saved");
        if named == &source {
            fs::rename(&source, &saved).unwrap();
        }
        for conflict in ["regular", "directory", "symlink", "fifo"] {
            match conflict {
                "regular" => fs::write(named, DATA).unwrap(),
                "directory" => fs::create_dir(named).unwrap(),
                "symlink" => {
                    symlink(if named == &source { &saved } else { &source }, named).unwrap()
                }
                "fifo" => {
                    let c_name = CString::new(named.as_os_str().as_bytes()).unwrap();
                    // SAFETY: c_name owns a live NUL-terminated path in a private directory.
                    assert_eq!(unsafe { libc::mkfifo(c_name.as_ptr(), 0o600) }, 0);
                }
                _ => unreachable!(),
            }
            let replacement = FtpNamespaceIdentity::of_entry(named).unwrap().unwrap();
            assert_ne!(replacement, original_id, "{conflict}");
            assert!(
                plan.open_recovery_objects(&f.request(), &outside).is_err(),
                "{conflict}"
            );
            let protection = plan.protection();
            let found = protection.probe_named_entries(&f.parent).unwrap();
            assert!(found.contains(&replacement), "{conflict}");
            if named == &final_name {
                assert_eq!(found.len(), 2);
                assert!(found.contains(&original_id));
                assert_eq!(fs::read(&source).unwrap(), DATA);
                assert_eq!(
                    fs::metadata(&source).unwrap().ino(),
                    f.file.metadata().unwrap().ino()
                );
            } else {
                assert_eq!(found.as_slice(), std::slice::from_ref(&replacement));
                assert_eq!(fs::read(&saved).unwrap(), DATA);
                assert!(!final_name.exists());
            }
            assert_eq!(
                FtpNamespaceIdentity::of_entry(named).unwrap(),
                Some(replacement)
            );
            if conflict == "directory" {
                assert_eq!(
                    FtpNamespaceIdentity::of_entry(named).unwrap(),
                    Some(FtpNamespaceIdentity::of_directory(&File::open(named).unwrap()).unwrap())
                );
                fs::remove_dir(named).unwrap();
            } else {
                fs::remove_file(named).unwrap();
            }
            assert_eq!(FtpNamespaceIdentity::of_entry(named).unwrap(), None);
        }
    }
    assert!(plan.open_recovery_objects(&f.request(), &outside).is_err());
    assert_eq!(
        plan.protection().probe_named_entries(&f.parent).unwrap(),
        []
    );
}

#[test]
fn same_inode_no_clobber_hardlink_retains_staging() {
    let f = Fixture::new();
    let plan = FtpPublicationPlan::decode(&f.plan().encode().unwrap()).unwrap();
    let control = FtpTransferControl::default();
    let evidence = f.publish(&plan, &control).unwrap();
    assert_eq!(evidence.progress(), f.proof.progress());
    assert_eq!(evidence.plan().producer_generation(), "producer");
    assert_eq!(evidence.plan().owner_generation(), "current-owner");
    assert_eq!(evidence.plan().authorization(), "current-authorization");
    assert!(control.is_committed() && control.is_finished());
    let final_file = f.root.join("final");
    assert_eq!(
        fs::metadata(&final_file).unwrap().ino(),
        f.file.metadata().unwrap().ino()
    );
    assert_eq!(
        fs::metadata(f.root.join("partial")).unwrap().ino(),
        fs::metadata(&final_file).unwrap().ino()
    );
    assert_eq!(fs::read(&final_file).unwrap(), DATA);
    assert!(f.publish(&plan, &FtpTransferControl::default()).is_err());
    let recovery = FtpTransferControl::default();
    assert_eq!(
        f.reconcile(&plan, &recovery).unwrap().progress(),
        f.proof.progress()
    );
    assert!(recovery.is_committed() && recovery.is_finished());
    for debug in [
        format!("{plan:?}"),
        format!("{evidence:?}"),
        format!("{:?}", f.proof),
    ] {
        assert!(
            !debug.contains(f.root.to_str().unwrap())
                && !debug.contains("current-authorization")
                && !debug.contains("sha256")
        );
    }
}

#[test]
fn existing_regular_symlink_hardlink_and_directory_are_preserved() {
    for kind in ["regular", "symlink", "hardlink", "directory"] {
        let f = Fixture::new();
        let plan = f.plan();
        let final_file = f.root.join("final");
        let sentinel = f.root.join("sentinel");
        fs::write(&sentinel, "keep").unwrap();
        match kind {
            "regular" => fs::write(&final_file, DATA).unwrap(),
            "symlink" => symlink("dangling", &final_file).unwrap(),
            "hardlink" => fs::hard_link(&sentinel, &final_file).unwrap(),
            _ => fs::create_dir(&final_file).unwrap(),
        }
        let before = fs::symlink_metadata(&final_file).unwrap();
        let control = FtpTransferControl::default();
        assert!(f.publish(&plan, &control).is_err(), "{kind}");
        assert!(!control.is_committed());
        assert!(
            f.reconcile(&plan, &FtpTransferControl::default()).is_err(),
            "{kind}"
        );
        let after = fs::symlink_metadata(&final_file).unwrap();
        assert_eq!(before.ino(), after.ino());
        assert_eq!(before.file_type(), after.file_type());
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        assert_eq!(fs::read(f.root.join("partial")).unwrap(), DATA);
    }
}

#[test]
fn partial_or_parent_identity_mismatch_is_rejected() {
    let f = Fixture::new();
    let plan = f.plan();
    fs::create_dir(f.root.join("other")).unwrap();
    let wrong_parent = File::open(f.root.join("other")).unwrap();
    assert!(
        publish_completion_with_guard(
            &wrong_parent,
            &plan,
            f.request(),
            &FtpTransferControl::default(),
            || Ok(())
        )
        .is_err()
    );
    let partial = f.root.join("partial");
    fs::rename(&partial, f.root.join("original")).unwrap();
    symlink("original", &partial).unwrap();
    assert!(f.publish(&plan, &FtpTransferControl::default()).is_err());
    assert_eq!(
        fs::read_link(&partial).unwrap(),
        std::path::Path::new("original")
    );
    assert!(!f.root.join("final").exists());
}

#[test]
fn equal_bytes_replacement_and_corruption_are_retained() {
    let f = Fixture::new();
    let plan = f.plan();
    let source = f.root.join("partial");
    fs::rename(&source, f.root.join("original")).unwrap();
    fs::write(&source, DATA).unwrap();
    assert!(f.publish(&plan, &FtpTransferControl::default()).is_err());
    assert_eq!(fs::read(&source).unwrap(), DATA);
    assert!(!f.root.join("final").exists());
    fs::rename(f.root.join("original"), &source).unwrap();
    f.publish(&plan, &FtpTransferControl::default()).unwrap();
    fs::write(&source, vec![0; DATA.len()]).unwrap();
    assert!(f.reconcile(&plan, &FtpTransferControl::default()).is_err());
    assert_eq!(fs::read(f.root.join("final")).unwrap(), vec![0; DATA.len()]);
}

#[test]
fn unknown_or_malformed_publication_plan_is_rejected() {
    let f = Fixture::new();
    let bytes = f.plan().encode().unwrap();
    let original: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (field, value) in [
        ("format", "ftp-publication/v2"),
        ("extra", "x"),
        ("source_leaf", "../partial"),
        ("final_leaf", "other"),
        ("authorization", ""),
    ] {
        let mut modified = original.clone();
        modified[field] = value.into();
        assert!(
            FtpPublicationPlan::decode(&serde_json::to_vec(&modified).unwrap()).is_err(),
            "{field}"
        );
    }
    for field in ["source_leaf", "authorization", "completion"] {
        let mut modified = original.clone();
        modified.as_object_mut().unwrap().remove(field);
        assert!(FtpPublicationPlan::decode(&serde_json::to_vec(&modified).unwrap()).is_err());
    }
    let mut missing = original.clone();
    missing["completion"]["binding"]
        .as_object_mut()
        .unwrap()
        .remove("credential");
    assert!(FtpPublicationPlan::decode(&serde_json::to_vec(&missing).unwrap()).is_err());
    assert!(FtpPublicationPlan::decode(&vec![b' '; 65537]).is_err());
    assert!(FtpPublicationPlan::decode(&f.proof.encode().unwrap()).is_err());
}

#[test]
fn source_and_final_leaf_names_are_strictly_bound() {
    let f = Fixture::new();
    for invalid in [
        "",
        ".",
        "..",
        "./partial",
        "partial/",
        "part/ial",
        "/partial",
        "part\\ial",
        "part\0ial",
        "final",
    ] {
        assert!(
            FtpPublicationPlan::prepare(&f.file, &f.parent, invalid, f.request()).is_err(),
            "{invalid:?}"
        );
    }
    let plan = f.plan();
    for field in ["binding", "producer", "owner", "authorization", "proof"] {
        let other = Fixture::new();
        let mut request = f.request();
        match field {
            "binding" => request.completion.binding = &other.binding,
            "producer" => request.completion.attempt_generation = "other",
            "owner" => request.owner_generation = "other",
            "authorization" => request.authorization = "other",
            _ => request.proof = &other.proof,
        }
        assert!(
            publish_completion_with_guard(
                &f.parent,
                &plan,
                request,
                &FtpTransferControl::default(),
                || Ok(())
            )
            .is_err(),
            "{field}"
        );
        assert!(!f.root.join("final").exists());
    }
}

#[test]
fn finished_controls_are_not_reused() {
    let f = Fixture::new();
    let plan = f.plan();
    assert!(f.publish(&plan, &f.receive_control).is_err());
    assert!(!f.root.join("final").exists());
    let control = FtpTransferControl::default();
    f.publish(&plan, &control).unwrap();
    assert!(f.reconcile(&plan, &control).is_err());
}

#[test]
fn reconcile_missing_final_publishes_with_supplied_control() {
    let f = Fixture::new();
    let plan = f.plan();
    let control = FtpTransferControl::default();
    f.reconcile(&plan, &control).unwrap();
    assert!(control.is_committed() && control.is_finished());
    assert_eq!(
        fs::metadata(f.root.join("final")).unwrap().ino(),
        f.file.metadata().unwrap().ino()
    );
}

#[test]
fn existing_final_survives_missing_or_conflicting_staging() {
    let f = Fixture::new();
    let plan = f.plan();
    f.publish(&plan, &FtpTransferControl::default()).unwrap();
    let partial = f.root.join("partial");
    fs::remove_file(&partial).unwrap();

    let control = FtpTransferControl::default();
    f.reconcile(&plan, &control).unwrap();
    assert!(control.is_committed() && control.is_finished());
    assert!(!partial.exists());
    let only_final = File::open(f.root.join("final")).unwrap();
    let mut next = f.request();
    next.owner_generation = "next-owner";
    next.authorization = "new-authorization";
    let rearmed = plan.rearm(&only_final, &f.parent, next).unwrap();
    assert_eq!(rearmed.producer_generation(), "producer");
    assert_eq!(rearmed.owner_generation(), "next-owner");
    assert_eq!(rearmed.authorization(), "new-authorization");
    let mut request = f.request();
    request.owner_generation = "next-owner";
    request.authorization = "new-authorization";
    assert!(
        reconcile_publication_with_guard(
            &f.parent,
            &rearmed,
            request,
            &FtpTransferControl::default(),
            || Ok(())
        )
        .is_ok()
    );
    assert!(
        f.reconcile(&rearmed, &FtpTransferControl::default())
            .is_err()
    );

    fs::write(&partial, DATA).unwrap();
    let replacement = fs::metadata(&partial).unwrap().ino();
    let control = FtpTransferControl::default();
    assert!(f.reconcile(&plan, &control).is_err());
    assert!(control.is_committed() && control.is_finished());
    assert_eq!(fs::metadata(&partial).unwrap().ino(), replacement);
    assert_eq!(
        fs::metadata(f.root.join("final")).unwrap().ino(),
        f.file.metadata().unwrap().ino()
    );
}

#[test]
fn equivalent_leaf_spellings_cannot_adopt_one_entry_as_two() {
    for (source, target) in [("partial", "PARTIAL"), ("cafe\u{301}", "caf\u{e9}")] {
        let f = Fixture::with_names(source, target);
        let plan = f.plan_for_equivalent_spellings(source, target);
        let control = FtpTransferControl::default();
        if f.root.join(target).exists() {
            // This volume resolves both spellings to the one staged entry.
            assert!(f.publish(&plan, &FtpTransferControl::default()).is_err());
            assert!(f.reconcile(&plan, &control).is_err());
            assert!(!control.is_committed());
            assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
        } else {
            f.reconcile(&plan, &control).unwrap();
            assert!(control.is_committed());
            assert_eq!(fs::read_dir(&f.root).unwrap().count(), 2);
        }
        assert_eq!(fs::read(f.root.join(source)).unwrap(), DATA);
    }
}

#[test]
fn replaced_parent_and_parent_symlink_are_rejected() {
    let f = Fixture::new();
    let plan = f.plan();
    let moved = f.root.with_extension("moved");
    fs::rename(&f.root, &moved).unwrap();
    fs::create_dir(&f.root).unwrap();
    let replacement = f.publish(&plan, &FtpTransferControl::default());
    fs::remove_dir(&f.root).unwrap();
    symlink(&moved, &f.root).unwrap();
    let alias = f.publish(&plan, &FtpTransferControl::default());
    fs::remove_file(&f.root).unwrap();
    fs::rename(&moved, &f.root).unwrap();
    assert!(replacement.is_err() && alias.is_err());
    assert_eq!(fs::read(f.root.join("partial")).unwrap(), DATA);
    assert!(!f.root.join("final").exists());
}

#[test]
fn multibyte_leaves_and_ancestors_publish_and_reconcile() {
    let long = "文".repeat(86);
    for (parent, source, target) in [
        ("nexum-publication", "partial", "文".repeat(255)),
        ("nexum-publication", long.as_str(), "final".into()),
        (long.as_str(), "partial", "final".into()),
    ] {
        let f = Fixture::with_prefix(parent, source, &target);
        let plan = FtpPublicationPlan::prepare(&f.file, &f.parent, source, f.request()).unwrap();
        f.publish(&plan, &FtpTransferControl::default()).unwrap();
        f.reconcile(&plan, &FtpTransferControl::default()).unwrap();
        assert_eq!(fs::read(f.root.join(&target)).unwrap(), DATA);
        assert_eq!(
            fs::metadata(f.root.join(source)).unwrap().ino(),
            fs::metadata(f.root.join(target)).unwrap().ino()
        );
    }
}

//! Offline publication within the accepted macOS ordinary-desktop scope.
use super::*;
use crate::EngineError;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

const PLAN_FORMAT: &str = "ftp-publication/v1";

/// Independently supplied origin, producing proof, and current intent owner.
pub struct FtpPublicationRequest<'a> {
    pub completion: FtpCompletionRequest<'a>,
    pub proof: &'a FtpCompletionProof,
    pub owner_generation: &'a str,
    pub authorization: &'a str,
}

/// Bounded intent. An encoded plan alone never authorizes a namespace operation.
#[derive(Clone)]
pub struct FtpPublicationPlan(PlanData);

/// Bounded startup evidence for a completed receive whose first publication intent
/// has not yet been written. The recorded staging name is the only lookup source.
#[derive(Clone)]
pub struct FtpStagedCompletion {
    proof: FtpCompletionProof,
    staging: String,
    destination: String,
}

impl FtpStagedCompletion {
    pub fn from_proofs(
        request: &FtpCompletionRequest<'_>,
        proof: &FtpCompletionProof,
        reservation: &FtpStagingReservation,
        prefix: &FtpPrefixProof,
    ) -> Result<Self> {
        proof.check_request(request)?;
        let reserved = reservation.reserved_protection(request.binding)?;
        let identity = proof.protection_for(request)?;
        let destination = destination_leaf(&request.binding.destination)?;
        if prefix.binding() != request.binding
            || !prefix.identifies_objects(&proof.inner.parent_identity, &proof.inner.file_identity)
            || reserved.parent_identity() != identity.parent_identity()
            || reserved.staging_leaf() == destination
        {
            return Err(FtpPublicationError::AuthorizationMismatch);
        }
        Ok(Self {
            proof: proof.clone(),
            staging: reserved.staging_leaf().to_owned(),
            destination: destination.to_owned(),
        })
    }

    pub fn protection(&self) -> FtpPublicationProtection {
        FtpPublicationProtection {
            leaves: Some([self.staging.clone(), self.destination.clone()]),
            ..FtpPublicationProtection::from_proof(&self.proof.inner)
        }
    }

    pub fn open_recovery_objects(&self, private_data_dir: &Path) -> Result<FtpRecoveryObjects> {
        let directory = platform::open_recovery_parent(&self.proof.inner, private_data_dir)?;
        let file = check_leaf(&directory, &self.staging, &self.proof)?;
        Ok(FtpRecoveryObjects {
            directory,
            file,
            prior_intent: false,
        })
    }

    pub fn prepare(
        &self,
        objects: &FtpRecoveryObjects,
        request: FtpPublicationRequest<'_>,
    ) -> Result<FtpPublicationPlan> {
        if request.proof.inner != self.proof.inner {
            return Err(FtpPublicationError::AuthorizationMismatch);
        }
        FtpPublicationPlan::prepare(objects.file(), objects.directory(), &self.staging, request)
    }
}

/// Held objects selected for offline recovery. Publication still revalidates
/// them under a fresh guard with an independently authorized request.
pub struct FtpRecoveryObjects {
    prior_intent: bool,
    directory: File,
    file: File,
}

impl FtpRecoveryObjects {
    /// Only an intent that existed before this claim may adopt an already-linked final.
    pub fn publish_with_guard<G: FtpCompletionGuard>(
        &self,
        plan: &FtpPublicationPlan,
        request: FtpPublicationRequest<'_>,
        control: &FtpTransferControl,
        guard: impl FnOnce() -> std::result::Result<G, FtpReceiveError>,
    ) -> Result<FtpPublishedCompletion> {
        Publication {
            directory: &self.directory,
            plan,
            request,
            control,
            reconcile: self.prior_intent,
        }
        .run(guard, digest, File::sync_all)
    }

    pub fn directory(&self) -> &File {
        &self.directory
    }

    pub fn file(&self) -> &File {
        &self.file
    }
}

/// Read-only namespace information from a plan or an independent proof.
pub struct FtpPublicationProtection {
    parent: FtpNamespaceIdentity,
    file: FtpNamespaceIdentity,
    leaves: Option<[String; 2]>,
}

impl FtpPublicationProtection {
    pub(super) fn from_proof(proof: &CompletionData) -> Self {
        Self {
            parent: FtpNamespaceIdentity(proof.parent_identity.clone()),
            file: FtpNamespaceIdentity(proof.file_identity.clone()),
            leaves: None,
        }
    }

    pub fn parent_identity(&self) -> &FtpNamespaceIdentity {
        &self.parent
    }

    pub fn file_identity(&self) -> &FtpNamespaceIdentity {
        &self.file
    }

    pub fn protected_leaves(&self) -> impl Iterator<Item = &str> {
        self.leaves.iter().flatten().map(String::as_str)
    }

    /// Probe the current objects at any recorded names, including replacements
    /// and symlinks themselves. Uses the filesystem's lookup equivalence.
    pub fn probe_named_entries(
        &self,
        directory: &File,
    ) -> std::result::Result<Vec<FtpNamespaceIdentity>, EngineError> {
        if FtpNamespaceIdentity::of_directory(directory)? != self.parent {
            return Err(EngineError::Failed(
                "FTP publication protection parent identity mismatch".into(),
            ));
        }
        let mut entries = Vec::new();
        if let Some(leaves) = &self.leaves {
            for leaf in leaves {
                if let Some(identity) = platform::entry_identity(Some(directory), Path::new(leaf))?
                {
                    entries.push(identity);
                }
            }
        }
        Ok(entries)
    }
}

/// Stable object identity; file contents and mutable metadata are checked by
/// the operation that relies on them.
#[derive(Clone, Eq, PartialEq)]
pub struct FtpNamespaceIdentity(FileIdentity);

impl FtpNamespaceIdentity {
    pub(in crate::ftp) fn from_file_identity(identity: &FileIdentity) -> Self {
        Self(identity.clone())
    }

    pub fn of_directory(directory: &File) -> std::result::Result<Self, EngineError> {
        platform::directory_identity(directory)
    }

    /// Look up one validated leaf relative to the held physical directory.
    pub fn of_leaf(directory: &File, leaf: &str) -> std::result::Result<Option<Self>, EngineError> {
        if !valid_leaf(leaf) {
            return Err(EngineError::Failed("invalid FTP staging leaf".into()));
        }
        platform::entry_identity(Some(directory), Path::new(leaf))
    }

    /// Look up an existing object's identity without following the last entry.
    /// The path must end with an entry name. Empty paths, roots, trailing
    /// separators, and terminal `.` or `..` return an error.
    pub fn of_entry(path: &Path) -> std::result::Result<Option<Self>, EngineError> {
        // Path components normalize away some of the spellings that cause
        // fstatat to follow a directory symlink before its terminal lookup.
        #[cfg(target_os = "macos")]
        if matches!(
            path.as_os_str()
                .as_encoded_bytes()
                .rsplit(|&byte| byte == b'/')
                .next(),
            Some(b"" | b"." | b"..")
        ) {
            return Err(EngineError::Failed(
                "FTP publication namespace path must end with an entry name".into(),
            ));
        }
        platform::entry_identity(None, path)
    }
}

impl fmt::Debug for FtpRecoveryObjects {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpRecoveryObjects")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FtpPublicationProtection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpPublicationProtection")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FtpNamespaceIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpNamespaceIdentity")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanData {
    format: String,
    completion: CompletionData,
    source_leaf: String,
    final_leaf: String,
    owner_generation: String,
    authorization: String,
}

/// Point-in-time evidence for a separate, freshly fenced durable completion.
pub struct FtpPublishedCompletion(FtpPublicationPlan);

impl FtpPublishedCompletion {
    pub fn plan(&self) -> &FtpPublicationPlan {
        &self.0
    }

    pub fn progress(&self) -> Progress {
        self.0.progress()
    }
}

impl fmt::Debug for FtpPublicationPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpPublicationPlan")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FtpPublishedCompletion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FtpPublishedCompletion")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FtpPublicationError {
    InvalidPlan,
    AuthorizationMismatch,
    UnsupportedPlatform,
    DecisionPanicked,
    Transfer(FtpReceiveError),
    Namespace(io::ErrorKind),
}

impl From<FtpReceiveError> for FtpPublicationError {
    fn from(error: FtpReceiveError) -> Self {
        Self::Transfer(error)
    }
}
impl fmt::Display for FtpPublicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPlan => f.write_str("invalid FTP publication plan"),
            Self::AuthorizationMismatch => f.write_str("FTP publication authorization mismatch"),
            Self::UnsupportedPlatform => {
                f.write_str("FTP publication is unsupported on this platform")
            }
            Self::DecisionPanicked => f.write_str("FTP publication decision panicked"),
            Self::Transfer(error) => error.fmt(f),
            Self::Namespace(kind) => {
                write!(f, "FTP publication filesystem operation failed ({kind})")
            }
        }
    }
}
impl std::error::Error for FtpPublicationError {}

type Result<T> = std::result::Result<T, FtpPublicationError>;

/// Opens an existing, symlink-free destination parent outside Server's private tree.
pub fn open_download_parent(binding: &FtpResumeBinding, private_data_dir: &Path) -> Result<File> {
    validate_binding(binding)?;
    destination_leaf(&binding.destination)?;
    platform::download_parent(&binding.destination, private_data_dir)
}

/// The caller must durably claim the reservation and hold exclusive namespace ownership.
pub fn create_reserved_staging(
    directory: &File,
    binding: &FtpResumeBinding,
    reservation: &FtpStagingReservation,
) -> Result<File> {
    let protection = reservation.reserved_protection(binding)?;
    if protection.parent_identity().0 != held_identity(directory, true)? {
        return Err(FtpReceiveError::FileIdentityMismatch.into());
    }
    platform::writable_staging(directory, protection.staging_leaf(), None)
}

/// Open only the original file under the claimed parent and current binding.
pub fn open_held_staging(
    directory: &File,
    reservation: &FtpStagingReservation,
    request: FtpResumeRequest<'_>,
) -> Result<File> {
    let protection = request.proof.staging_protection(
        reservation,
        request.binding,
        request.attempt_generation,
    )?;
    if protection.parent_identity().0 != held_identity(directory, true)? {
        return Err(FtpReceiveError::FileIdentityMismatch.into());
    }
    platform::writable_staging(
        directory,
        protection.staging_leaf(),
        Some(protection.file_identity()),
    )
}

impl FtpPublicationPlan {
    /// Open the proof-bound recovery object under the recorded physical parent.
    /// Selection prefers the final name, falling back only when it is absent.
    pub fn open_recovery_objects(
        &self,
        request: &FtpPublicationRequest<'_>,
        private_data_dir: &Path,
    ) -> Result<FtpRecoveryObjects> {
        self.check_request(request)?;
        let directory = platform::open_recovery_parent(&self.0.completion, private_data_dir)?;
        let (file, _) = self.locate_file(&directory, request.proof, true)?;
        Ok(FtpRecoveryObjects {
            directory,
            file,
            prior_intent: true,
        })
    }

    pub fn protection(&self) -> FtpPublicationProtection {
        FtpPublicationProtection {
            leaves: Some([self.0.source_leaf.clone(), self.0.final_leaf.clone()]),
            ..FtpPublicationProtection::from_proof(&self.0.completion)
        }
    }

    pub fn prepare(
        file: &File,
        directory: &File,
        source_leaf: &str,
        request: FtpPublicationRequest<'_>,
    ) -> Result<Self> {
        if !valid_leaf(source_leaf) || !valid_authority(&request) {
            return Err(FtpPublicationError::InvalidPlan);
        }
        let final_leaf = destination_leaf(&request.proof.binding().destination)?;
        let plan = Self(PlanData {
            format: PLAN_FORMAT.into(),
            completion: request.proof.inner.clone(),
            source_leaf: source_leaf.into(),
            final_leaf: final_leaf.into(),
            owner_generation: request.owner_generation.into(),
            authorization: request.authorization.into(),
        });
        plan.encode()?;
        plan.check_request(&request)?;
        request.proof.matches(file, directory)?;
        platform::check_parent(directory, &plan)?;
        let source = check_leaf(directory, source_leaf, request.proof)?;
        platform::check_opened_name(directory, source_leaf, &source)?;
        Ok(plan)
    }

    /// Prepare a new authorization for the same durable intent. Retain the
    /// original proof and both names, including after the staging alias was
    /// lost. Entry verification belongs to the fresh namespace guard.
    pub fn rearm(
        &self,
        file: &File,
        directory: &File,
        request: FtpPublicationRequest<'_>,
    ) -> Result<Self> {
        if !valid_authority(&request) || request.authorization == self.authorization() {
            return Err(FtpPublicationError::AuthorizationMismatch);
        }
        let mut plan = self.clone();
        plan.0.owner_generation = request.owner_generation.into();
        plan.0.authorization = request.authorization.into();
        plan.check_request(&request)?;
        plan.encode()?;
        request.proof.matches(file, directory)?;
        platform::check_parent(directory, &plan)?;
        Ok(plan)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(&self.0).map_err(|_| FtpPublicationError::InvalidPlan)?;
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpPublicationError::InvalidPlan);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpPublicationError::InvalidPlan);
        }
        let invalid = |_| FtpPublicationError::InvalidPlan;
        // Typed decoding rejects duplicate and unexpected fields. Compare the
        // shape too: serde otherwise accepts a missing Option field as null.
        let plan = Self(serde_json::from_slice(bytes).map_err(invalid)?);
        let supplied: serde_json::Value = serde_json::from_slice(bytes).map_err(invalid)?;
        if serde_json::to_value(&plan.0).map_err(invalid)? != supplied {
            return Err(FtpPublicationError::InvalidPlan);
        }
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<()> {
        let data = &self.0;
        if data.format != PLAN_FORMAT
            || data.completion.format != FORMAT
            || !valid_arg(self.producer_generation(), 256, false)
            || !valid_arg(self.owner_generation(), 256, false)
            || !valid_arg(self.authorization(), 256, false)
            || !valid_leaf(&data.source_leaf)
            || destination_leaf(&self.binding().destination)? != data.final_leaf
            || data.source_leaf == data.final_leaf
        {
            return Err(FtpPublicationError::InvalidPlan);
        }
        validate_binding(self.binding())?;
        Ok(())
    }

    /// Compare the entire original proof with independent origin/producer and
    /// current owner/authorization supplied by the persistence consumer.
    pub fn check_request(&self, request: &FtpPublicationRequest<'_>) -> Result<()> {
        if self.binding() != request.completion.binding
            || self.producer_generation() != request.completion.attempt_generation
            || self.0.completion != request.proof.inner
            || self.owner_generation() != request.owner_generation
            || self.authorization() != request.authorization
        {
            return Err(FtpPublicationError::AuthorizationMismatch);
        }
        Ok(())
    }

    pub fn binding(&self) -> &FtpResumeBinding {
        &self.0.completion.binding
    }
    pub fn producer_generation(&self) -> &str {
        &self.0.completion.attempt_generation
    }
    pub fn owner_generation(&self) -> &str {
        &self.0.owner_generation
    }
    pub fn authorization(&self) -> &str {
        &self.0.authorization
    }
    pub fn progress(&self) -> Progress {
        Progress::new(self.0.completion.length, Some(self.0.completion.length))
    }

    fn locate_file(
        &self,
        directory: &File,
        proof: &FtpCompletionProof,
        prefer_final: bool,
    ) -> Result<(File, bool)> {
        if prefer_final
            && let Some(file) = platform::optional_leaf(directory, &self.0.final_leaf, proof)?
        {
            return Ok((file, true));
        }
        Ok((check_leaf(directory, &self.0.source_leaf, proof)?, false))
    }
}

fn valid_authority(request: &FtpPublicationRequest<'_>) -> bool {
    valid_arg(request.owner_generation, 256, false) && valid_arg(request.authorization, 256, false)
}

fn valid_leaf(value: &str) -> bool {
    valid_arg(value, MAX_PROOF_BYTES, false)
        && !matches!(value, "." | "..")
        && !value.contains(['/', '\\'])
}

fn destination_leaf(destination: &str) -> Result<&str> {
    let absolute = destination
        .strip_prefix('/')
        .ok_or(FtpPublicationError::InvalidPlan)?;
    if !absolute.split('/').all(valid_leaf) {
        return Err(FtpPublicationError::InvalidPlan);
    }
    absolute
        .rsplit('/')
        .next()
        .ok_or(FtpPublicationError::InvalidPlan)
}

fn check_leaf(directory: &File, leaf: &str, proof: &FtpCompletionProof) -> Result<File> {
    platform::optional_leaf(directory, leaf, proof)?
        .ok_or(FtpPublicationError::Namespace(io::ErrorKind::NotFound))
}

/// Publish the proof-bound source with one no-clobber linkat. Use a fresh
/// single-use control and hold exclusive writer access through completion.
/// The guard is acquired after hashing, under the cancellation decision lock.
pub fn publish_completion_with_guard<G: FtpCompletionGuard>(
    directory: &File,
    plan: &FtpPublicationPlan,
    request: FtpPublicationRequest<'_>,
    control: &FtpTransferControl,
    guard: impl FnOnce() -> std::result::Result<G, FtpReceiveError>,
) -> Result<FtpPublishedCompletion> {
    Publication {
        directory,
        plan,
        request,
        control,
        reconcile: false,
    }
    .run(guard, digest, File::sync_all)
}

/// Adopt an existing matching final entry, or publish from the matching
/// staging entry if the final name is absent. All work uses the same control.
/// An existing verified final permits a missing redundant source. A present
/// conflicting source is retained and diagnosed after adopting the final.
pub fn reconcile_publication_with_guard<G: FtpCompletionGuard>(
    directory: &File,
    plan: &FtpPublicationPlan,
    request: FtpPublicationRequest<'_>,
    control: &FtpTransferControl,
    guard: impl FnOnce() -> std::result::Result<G, FtpReceiveError>,
) -> Result<FtpPublishedCompletion> {
    Publication {
        directory,
        plan,
        request,
        control,
        reconcile: true,
    }
    .run(guard, digest, File::sync_all)
}

struct Publication<'a> {
    directory: &'a File,
    plan: &'a FtpPublicationPlan,
    request: FtpPublicationRequest<'a>,
    control: &'a FtpTransferControl,
    reconcile: bool,
}

impl Publication<'_> {
    fn run<G: FtpCompletionGuard>(
        &self,
        guard: impl FnOnce() -> std::result::Result<G, FtpReceiveError>,
        hash: impl FnOnce(
            &mut File,
            u64,
            &FtpTransferControl,
        ) -> std::result::Result<[u8; 32], FtpReceiveError>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<FtpPublishedCompletion> {
        let _finish = begin(self.control)?;
        self.control.checkpoint()?;
        self.plan.check_request(&self.request)?;
        let proof = self.request.proof;
        platform::check_parent(self.directory, self.plan)?;
        let (mut held, observed_final) =
            self.plan
                .locate_file(self.directory, proof, self.reconcile)?;
        if hash(&mut held, proof.inner.length, self.control)? != proof.inner.sha256 {
            return Err(FtpReceiveError::LocalPrefixMismatch.into());
        }

        // Enumerate exact entry spellings outside the control/SQLite locks.
        // Detect changes during enumeration and while acquiring the guard.
        let names = platform::entry_names(self.directory, self.plan, || self.control.checkpoint())?;
        let (lock, _) = &*self.control.0.worker.inner;
        let decision = loop {
            self.control.checkpoint()?;
            let mut state = lock.lock().expect("FTP publication control mutex poisoned");
            if state.cancelled {
                return Err(FtpReceiveError::Cancelled.into());
            }
            if state.pause_requested {
                continue;
            }
            // The reservation is released (or unwinds) inside the live control
            // guard. That outer guard must exit normally to keep waiters usable.
            break catch_unwind(AssertUnwindSafe(
                || -> std::result::Result<_, FtpReceiveError> {
                    let reservation = guard()?;
                    let validation = self.decide(observed_final, &names, &mut state.committed);
                    // Release explicitly on every acquired path, including pre-link errors.
                    Ok((validation, reservation.release()))
                },
            ));
        };
        // A successful syscall cannot be rolled back. Attempt the directory sync
        // even after a release or post-link validation error. FinishOnDrop keeps
        // waiters running until all I/O has returned.
        let synchronized = if self.control.is_committed() {
            sync(self.directory).map_err(|e| FtpPublicationError::Namespace(e.kind()))
        } else {
            Ok(())
        };
        let (validation, release) =
            decision.map_err(|_| FtpPublicationError::DecisionPanicked)??;
        release?;
        let adopted_existing = validation?;
        synchronized?;
        let names = platform::entry_names(self.directory, self.plan, || Ok(()))?;
        self.check_entries(adopted_existing, &names)?;
        names.check_current(self.directory)?;
        Ok(FtpPublishedCompletion(self.plan.clone()))
    }

    fn check_entries(&self, adopted_existing: bool, names: &EntryNames) -> Result<()> {
        platform::check_parent(self.directory, self.plan)?;
        let target = check_leaf(self.directory, &self.plan.0.final_leaf, self.request.proof)?;
        names.check_final(&target)?;
        if adopted_existing {
            if let Some(source) = platform::optional_leaf(
                self.directory,
                &self.plan.0.source_leaf,
                self.request.proof,
            )? {
                names.check_source(&source)?;
            }
        } else {
            let source = check_leaf(self.directory, &self.plan.0.source_leaf, self.request.proof)?;
            names.check_source(&source)?;
        }
        Ok(())
    }

    fn decide(
        &self,
        observed_final: bool,
        names: &EntryNames,
        committed: &mut bool,
    ) -> Result<bool> {
        #[cfg(all(test, target_os = "macos"))]
        tests::check_decision_hook();
        platform::check_parent(self.directory, self.plan)?;
        names.check_current(self.directory)?;
        if self.reconcile {
            if let Some(target) = platform::optional_leaf(
                self.directory,
                &self.plan.0.final_leaf,
                self.request.proof,
            )? {
                names.check_final(&target)?;
                // Record the independently verified final before diagnosing any
                // conflict involving its redundant staging alias.
                *committed = true;
                self.check_entries(true, names)?;
                return Ok(true);
            }
            if observed_final {
                return Err(FtpPublicationError::Namespace(io::ErrorKind::NotFound));
            }
        }
        let source = check_leaf(self.directory, &self.plan.0.source_leaf, self.request.proof)?;
        names.check_source(&source)?;
        platform::link(
            self.directory,
            &self.plan.0.source_leaf,
            &self.plan.0.final_leaf,
        )?;
        *committed = true;
        // linkat installed this exact new name. Recheck both identities now.
        // After guard release, enumerate the resulting actual entries too.
        let linked = EntryNames {
            target: names.source,
            ..*names
        };
        self.check_entries(false, &linked)?;
        Ok(false)
    }
}

// macOS excludes atime: unrelated readers can legitimately change it.
// Namespace changes conservatively invalidate a captured directory view.
#[derive(Clone, Copy)]
struct EntryNames {
    stamp: (i64, i64, i64, i64),
    source: Option<u64>,
    target: Option<u64>,
}
impl EntryNames {
    fn check_current(&self, directory: &File) -> Result<()> {
        if platform::directory_stamp(directory)? != self.stamp {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        Ok(())
    }
    fn check_source(&self, file: &File) -> Result<()> {
        platform::check_entry(self.source, file)
    }
    fn check_final(&self, file: &File) -> Result<()> {
        platform::check_entry(self.target, file)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::file_identity::{identity, identity_from_stat};
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    fn fs_error(error: io::Error) -> FtpPublicationError {
        FtpPublicationError::Namespace(error.kind())
    }

    fn named_parent(destination: &str) -> Result<File> {
        let parent = Path::new(destination)
            .parent()
            .ok_or(FtpPublicationError::InvalidPlan)?;
        File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
            .open(parent)
            .map_err(fs_error)
    }

    fn open_parent(plan: &FtpPublicationPlan) -> Result<File> {
        let named = named_parent(&plan.binding().destination)?;
        if held_identity(&named, true)? != plan.0.completion.parent_identity {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        Ok(named)
    }

    pub(super) fn check_parent(held: &File, plan: &FtpPublicationPlan) -> Result<()> {
        let _named = open_parent(plan)?;
        if held_identity(held, true)? != plan.0.completion.parent_identity {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        Ok(())
    }

    pub(super) fn open_recovery_parent(
        completion: &CompletionData,
        private_data_dir: &Path,
    ) -> Result<File> {
        let directory = download_parent(&completion.binding.destination, private_data_dir)?;
        if held_identity(&directory, true)? != completion.parent_identity {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        Ok(directory)
    }

    pub(super) fn download_parent(destination: &str, private_data_dir: &Path) -> Result<File> {
        let directory = named_parent(destination)?;
        // The configured data path can itself use another spelling or a
        // symlink. Compare its physical directory to each held ancestor.
        let private = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(private_data_dir)
            .map_err(fs_error)?;
        let private_id = held_identity(&private, true)?;
        let mut ancestor = directory.try_clone().map_err(fs_error)?;
        let mut ancestor_id = held_identity(&directory, true)?;
        loop {
            if ancestor_id == private_id {
                return Err(FtpPublicationError::Namespace(
                    io::ErrorKind::PermissionDenied,
                ));
            }
            // SAFETY: openat borrows a live directory descriptor and literal C string.
            let fd = unsafe {
                libc::openat(
                    ancestor.as_raw_fd(),
                    c"..".as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY,
                )
            };
            if fd < 0 {
                return Err(fs_error(io::Error::last_os_error()));
            }
            // SAFETY: successful openat returned a fresh owned descriptor.
            let next = unsafe { File::from_raw_fd(fd) };
            let next_id = held_identity(&next, true)?;
            if next_id == ancestor_id {
                return Ok(directory);
            }
            ancestor = next;
            ancestor_id = next_id;
        }
    }

    pub(super) fn directory_identity(
        directory: &File,
    ) -> std::result::Result<FtpNamespaceIdentity, EngineError> {
        let metadata = directory.metadata().map_err(probe_error)?;
        if !metadata.is_dir() {
            return Err(EngineError::Failed(
                "FTP publication protection requires a directory handle".into(),
            ));
        }
        Ok(FtpNamespaceIdentity(identity(directory, &metadata)?))
    }

    fn probe_error(error: io::Error) -> EngineError {
        EngineError::Failed(format!("FTP publication namespace probe failed: {error}"))
    }

    pub(super) fn entry_identity(
        directory: Option<&File>,
        path: &Path,
    ) -> std::result::Result<Option<FtpNamespaceIdentity>, EngineError> {
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            EngineError::Failed("FTP publication namespace path contains NUL".into())
        })?;
        let fd = directory.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
        Ok(entry_stat(fd, &name)
            .map_err(probe_error)?
            .map(|stat| FtpNamespaceIdentity(identity_from_stat(&stat))))
    }

    fn entry_stat(fd: libc::c_int, name: &CStr) -> io::Result<Option<libc::stat>> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: caller supplies a live directory fd (or AT_FDCWD), name is a
        // live NUL-terminated string, and stat is writable.
        if unsafe {
            libc::fstatat(
                fd,
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                return Ok(None);
            }
            return Err(error);
        }
        // SAFETY: successful fstatat initialized stat.
        Ok(Some(unsafe { stat.assume_init() }))
    }

    pub(super) fn writable_staging(
        directory: &File,
        leaf: &str,
        expected: Option<&FtpNamespaceIdentity>,
    ) -> Result<File> {
        let name = CString::new(leaf).map_err(|_| FtpPublicationError::InvalidPlan)?;
        let dir_fd = directory.as_raw_fd();
        let mut flags = libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW;
        if let Some(expected) = expected {
            let stat = entry_stat(dir_fd, &name)
                .map_err(fs_error)?
                .ok_or(FtpReceiveError::FileIdentityMismatch)?;
            if stat.st_mode & libc::S_IFMT != libc::S_IFREG
                || identity_from_stat(&stat) != expected.0
            {
                return Err(FtpReceiveError::FileIdentityMismatch.into());
            }
        } else {
            flags |= libc::O_CREAT | libc::O_EXCL;
        }
        // SAFETY: the directory and name live through openat. The promoted mode is
        // required by the variadic C signature whenever O_CREAT is present.
        let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags, 0o600 as libc::c_int) };
        if fd < 0 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        // SAFETY: successful openat created one owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        let identity = held_identity(&file, false)?;
        if expected.is_some_and(|expected| expected.0 != identity) {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        check_opened_name(directory, leaf, &file)?;
        if expected.is_none() {
            directory.sync_all().map_err(fs_error)?;
        }
        Ok(file)
    }

    pub(super) fn optional_leaf(
        directory: &File,
        name: &str,
        proof: &FtpCompletionProof,
    ) -> Result<Option<File>> {
        let name = CString::new(name).map_err(|_| FtpPublicationError::InvalidPlan)?;
        let dir_fd = directory.as_raw_fd();
        let Some(stat) = entry_stat(dir_fd, &name).map_err(fs_error)? else {
            return Ok(None);
        };
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        // SAFETY: openat borrows a live directory descriptor and C string.
        let fd = unsafe {
            libc::openat(
                dir_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                return Ok(None);
            }
            return Err(fs_error(error));
        }
        // SAFETY: successful openat returned a fresh owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        proof.matches(&file, directory)?;
        Ok(Some(file))
    }

    pub(super) fn directory_stamp(dir: &File) -> Result<(i64, i64, i64, i64)> {
        let meta = dir.metadata().map_err(fs_error)?;
        Ok((
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        ))
    }

    pub(super) fn check_entry(entry: Option<u64>, file: &File) -> Result<()> {
        if Some(file.metadata().map_err(fs_error)?.ino()) != entry {
            return Err(FtpReceiveError::FileIdentityMismatch.into());
        }
        Ok(())
    }

    pub(super) fn check_opened_name(directory: &File, name: &str, file: &File) -> Result<()> {
        let names = scan_names(directory, name, name, || Ok(()))?;
        names.check_source(file)
    }

    pub(super) fn entry_names(
        dir: &File,
        plan: &FtpPublicationPlan,
        checkpoint: impl FnMut() -> std::result::Result<(), FtpReceiveError>,
    ) -> Result<EntryNames> {
        scan_names(dir, &plan.0.source_leaf, &plan.0.final_leaf, checkpoint)
    }

    struct DirStream(*mut libc::DIR);
    impl Drop for DirStream {
        fn drop(&mut self) {
            // SAFETY: fdopendir gave us exclusive ownership of the stream.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    fn scan_names(
        dir: &File,
        source: &str,
        target: &str,
        mut checkpoint: impl FnMut() -> std::result::Result<(), FtpReceiveError>,
    ) -> Result<EntryNames> {
        let mut names = EntryNames {
            stamp: directory_stamp(dir)?,
            source: None,
            target: None,
        };
        // A new open description has its own cursor; dup shares the caller's.
        // SAFETY: dir is live and "." is a constant NUL-terminated component.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        // SAFETY: openat returned a new descriptor. Ownership transfers only
        // on successful fdopendir; otherwise OwnedFd closes it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if stream.is_null() {
            return Err(fs_error(io::Error::last_os_error()));
        }
        let _ = fd.into_raw_fd();
        let stream = DirStream(stream);
        loop {
            checkpoint()?;
            // SAFETY: the stream has a single reader, who consumes d_name
            // before the next readdir. POSIX distinguishes EOF via errno.
            unsafe { *libc::__error() = 0 };
            let item = unsafe { libc::readdir(stream.0) };
            if item.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(0) {
                    return Err(fs_error(error));
                }
                break;
            }
            // SAFETY: Darwin dirent records are variable-length. Read the
            // initialized fixed fields and exactly the returned name bytes.
            let (inode, spelling) = unsafe {
                let name = (&raw const (*item).d_name).cast::<u8>();
                (
                    (*item).d_ino,
                    std::slice::from_raw_parts(name, usize::from((*item).d_namlen)),
                )
            };
            if spelling == source.as_bytes() {
                names.source = Some(inode);
            }
            if spelling == target.as_bytes() {
                names.target = Some(inode);
            }
            if names.source.is_some() && names.target.is_some() {
                break;
            }
        }
        names.check_current(dir)?;
        Ok(names)
    }

    pub(super) fn link(directory: &File, source: &str, target: &str) -> Result<()> {
        let source = CString::new(source).map_err(|_| FtpPublicationError::InvalidPlan)?;
        let target = CString::new(target).map_err(|_| FtpPublicationError::InvalidPlan)?;
        let fd = directory.as_raw_fd();
        // SAFETY: both names are live NUL-terminated strict leaves. Zero flags
        // do not follow a substituted source symlink. linkat never overwrites.
        if unsafe { libc::linkat(fd, source.as_ptr(), fd, target.as_ptr(), 0) } != 0 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    pub(super) fn download_parent(_: &str, _: &Path) -> Result<File> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn writable_staging(
        _: &File,
        _: &str,
        _: Option<&FtpNamespaceIdentity>,
    ) -> Result<File> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn open_recovery_parent(_: &CompletionData, _: &Path) -> Result<File> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn directory_identity(
        _: &File,
    ) -> std::result::Result<FtpNamespaceIdentity, EngineError> {
        Err(EngineError::UnsupportedOperation(
            "FTP namespace protection",
        ))
    }
    pub(super) fn entry_identity(
        _: Option<&File>,
        _: &Path,
    ) -> std::result::Result<Option<FtpNamespaceIdentity>, EngineError> {
        Err(EngineError::UnsupportedOperation(
            "FTP namespace protection",
        ))
    }
    pub(super) fn check_opened_name(_: &File, _: &str, _: &File) -> Result<()> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn directory_stamp(_: &File) -> Result<(i64, i64, i64, i64)> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn check_entry(_: Option<u64>, _: &File) -> Result<()> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn entry_names(
        _: &File,
        _: &FtpPublicationPlan,
        _: impl FnMut() -> std::result::Result<(), FtpReceiveError>,
    ) -> Result<EntryNames> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn check_parent(_: &File, _: &FtpPublicationPlan) -> Result<()> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn optional_leaf(_: &File, _: &str, _: &FtpCompletionProof) -> Result<Option<File>> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
    pub(super) fn link(_: &File, _: &str, _: &str) -> Result<()> {
        Err(FtpPublicationError::UnsupportedPlatform)
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "publication_tests.rs"]
mod tests;

#[cfg(all(test, unix, not(target_os = "macos")))]
mod unsupported_tests {
    use super::*;

    #[test]
    fn offline_recovery_and_live_namespace_protection_are_unsupported() {
        let executable = std::env::current_exe().unwrap();
        let path = executable.parent().unwrap();
        let directory = File::open(path).unwrap();
        let file = File::open(&executable).unwrap();
        let binding = FtpResumeBinding {
            server_instance_id: "instance".into(),
            task_id: "task".into(),
            operation_id: "operation".into(),
            source_origin: "ftp://localhost".into(),
            command_path: "file".into(),
            path_mode: FtpPathMode::LoginRelative,
            destination: path.join("final").to_str().unwrap().into(),
            credential: None,
        };
        let completion = FtpCompletionRequest {
            binding: &binding,
            attempt_generation: "producer",
        };
        let proof = prepare(&file, &directory, completion).unwrap();
        let plan = FtpPublicationPlan(PlanData {
            format: PLAN_FORMAT.into(),
            completion: proof.inner.clone(),
            source_leaf: "staging".into(),
            final_leaf: "final".into(),
            owner_generation: "owner".into(),
            authorization: "authorization".into(),
        });
        let request = FtpPublicationRequest {
            completion: FtpCompletionRequest {
                binding: &binding,
                attempt_generation: "producer",
            },
            proof: &proof,
            owner_generation: "owner",
            authorization: "authorization",
        };
        assert_eq!(
            plan.open_recovery_objects(&request, path).unwrap_err(),
            FtpPublicationError::UnsupportedPlatform
        );
        let expected = EngineError::UnsupportedOperation("FTP namespace protection");
        assert_eq!(
            FtpNamespaceIdentity::of_directory(&directory).unwrap_err(),
            expected
        );
        assert_eq!(
            FtpNamespaceIdentity::of_entry(&executable).unwrap_err(),
            expected
        );
        let protection = proof.protection_for(&request.completion).unwrap();
        assert_eq!(
            protection.parent_identity(),
            plan.protection().parent_identity()
        );
        assert_eq!(
            protection.probe_named_entries(&directory).unwrap_err(),
            expected
        );
    }
}

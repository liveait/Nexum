//! Versioned prefix proofs for a caller-owned, exclusively accessed FTP file.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;

use nexum_domain::Progress;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    FtpCredentials, FtpNamespaceIdentity, FtpReceiveError, FtpTransferControl, begin, local_io,
    transfer, valid_arg,
};
use crate::file_identity::{FileIdentity, identity};

const MAX_PROOF_BYTES: usize = 64 * 1024;
const FORMAT: &str = "ftp-held-prefix/v1";
const RESERVATION_FORMAT: &str = "ftp-staging-reservation/v1";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FtpPathMode {
    LoginRelative,
    Absolute,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FtpCredentialBinding {
    pub credential_id: String,
    pub revision: u64,
}

/// Secret-free origin and task incarnation selected by the persistence owner.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FtpResumeBinding {
    pub server_instance_id: String,
    pub task_id: String,
    pub operation_id: String,
    pub source_origin: String,
    pub command_path: String,
    pub path_mode: FtpPathMode,
    pub destination: String,
    pub credential: Option<FtpCredentialBinding>,
}

pub struct FtpCheckpointRequest<'a> {
    pub binding: &'a FtpResumeBinding,
    pub attempt_generation: &'a str,
    pub trusted_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// The caller atomically claims a fresh generation and supplies the current
/// binding independently of the stored proof. Serialize attempts for the file.
pub struct FtpResumeRequest<'a> {
    pub binding: &'a FtpResumeBinding,
    pub attempt_generation: &'a str,
    pub proof: &'a FtpPrefixProof,
}

/// Bounded binding between a staging name and its held parent identity.
/// It does not establish that the name is absent or create an entry.
///
/// Callers must use [`FtpStagingReservation::decode`] so the byte limit is
/// checked before deserialization.
///
/// ```compile_fail
/// use nexum_engine::ftp::FtpStagingReservation;
/// use serde::de::DeserializeOwned;
///
/// fn main() {
///     fn requires_bounded_decode<T: DeserializeOwned>() {}
///     requires_bounded_decode::<FtpStagingReservation>();
/// }
/// ```
#[derive(Clone, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FtpStagingReservation {
    format: String,
    binding: FtpResumeBinding,
    parent_identity: FileIdentity,
    staging_leaf: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FtpStagingReservationWire {
    format: String,
    binding: FtpResumeBinding,
    parent_identity: FileIdentity,
    staging_leaf: String,
}

impl FtpStagingReservation {
    pub fn new(
        binding: &FtpResumeBinding,
        parent: &File,
        staging_leaf: &str,
    ) -> Result<Self, FtpReceiveError> {
        validate_binding(binding)?;
        if !valid_staging_leaf(staging_leaf) {
            return Err(FtpReceiveError::InvalidRequest);
        }
        let reservation = Self {
            format: RESERVATION_FORMAT.into(),
            binding: binding.clone(),
            parent_identity: held_identity(parent, true)?,
            staging_leaf: staging_leaf.into(),
        };
        reservation.validate()?;
        Ok(reservation)
    }

    pub fn encode(&self) -> Result<Vec<u8>, FtpReceiveError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| FtpReceiveError::InvalidProof)?;
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpReceiveError::InvalidProof);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FtpReceiveError> {
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpReceiveError::InvalidProof);
        }
        let wire: FtpStagingReservationWire =
            serde_json::from_slice(bytes).map_err(|_| FtpReceiveError::InvalidProof)?;
        let reservation = Self {
            format: wire.format,
            binding: wire.binding,
            parent_identity: wire.parent_identity,
            staging_leaf: wire.staging_leaf,
        };
        reservation.validate()?;
        Ok(reservation)
    }

    pub fn reserved_protection(
        &self,
        binding: &FtpResumeBinding,
    ) -> Result<FtpReservedProtection, FtpReceiveError> {
        self.validate()?;
        validate_binding(binding)?;
        if &self.binding != binding {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        Ok(FtpReservedProtection {
            parent: FtpNamespaceIdentity::from_file_identity(&self.parent_identity),
            staging_leaf: self.staging_leaf.clone(),
        })
    }

    fn validate(&self) -> Result<(), FtpReceiveError> {
        validate_binding(&self.binding)?;
        if self.format != RESERVATION_FORMAT || !valid_staging_leaf(&self.staging_leaf) {
            return Err(FtpReceiveError::InvalidProof);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FtpPrefixProof {
    format: String,
    binding: FtpResumeBinding,
    attempt_generation: String,
    parent_identity: FileIdentity,
    partial_identity: FileIdentity,
    trusted_bytes: u64,
    prefix_sha256: [u8; 32],
    total_bytes: Option<u64>,
}

impl FtpPrefixProof {
    pub fn binding(&self) -> &FtpResumeBinding {
        &self.binding
    }

    pub fn attempt_generation(&self) -> &str {
        &self.attempt_generation
    }

    pub fn progress(&self) -> Progress {
        Progress::new(self.trusted_bytes, self.total_bytes)
    }

    pub(super) fn identifies_objects(&self, parent: &FileIdentity, file: &FileIdentity) -> bool {
        &self.parent_identity == parent && &self.partial_identity == file
    }

    /// Checks the reserved binding and parent before accepting a held proof.
    pub fn matches_staging_reservation(&self, reservation: &FtpStagingReservation) -> bool {
        self.binding == reservation.binding && self.parent_identity == reservation.parent_identity
    }

    /// Whether both checkpoints were produced with the same held file and directory.
    pub fn same_staging_objects(&self, other: &Self) -> bool {
        self.partial_identity == other.partial_identity
            && self.parent_identity == other.parent_identity
    }

    /// Extend this confirmed prefix on the joined writer's original handles.
    /// Compare its saved digest before accepting any new bytes, including an
    /// acknowledgement that arrived before a resumed session validated locally.
    pub fn checkpoint_joined_tail(
        &self,
        request: FtpCheckpointRequest<'_>,
        file: &mut File,
        directory: &File,
        control: &FtpTransferControl,
    ) -> Result<FtpPrefixProof, FtpReceiveError> {
        checkpoint_file(request, file, directory, control, Some(self))
    }

    /// Restore a previous durable checkpoint after a joined writer's synced
    /// checkpoint (self) was rejected. The caller has fenced the previous
    /// proof in storage and retains exclusive ownership of the original handles.
    pub fn repair_joined_tail(
        &self,
        file: &mut File,
        parent: &File,
        previous: FtpResumeRequest<'_>,
        control: &FtpTransferControl,
    ) -> Result<Progress, FtpReceiveError> {
        let _finish = begin(control)?;
        control.checkpoint()?;
        self.validate()?;
        previous.proof.validate()?;
        if &self.binding != previous.binding
            || self.binding != previous.proof.binding
            || self.attempt_generation != previous.attempt_generation
            || !self.same_staging_objects(previous.proof)
            || self.trusted_bytes < previous.proof.trusted_bytes
            || (previous.proof.total_bytes.is_some()
                && self.total_bytes != previous.proof.total_bytes)
        {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        repair_verified_tail(file, parent, previous.proof, control, || {}, File::sync_all)
    }

    /// Projects only namespace protection for a staging entry. The caller must
    /// first CAS the current owner generation during recovery. That generation
    /// must differ from the generation that produced this proof.
    pub fn staging_protection(
        &self,
        reservation: &FtpStagingReservation,
        binding: &FtpResumeBinding,
        owner_generation: &str,
    ) -> Result<FtpStagingProtection, FtpReceiveError> {
        if !valid_arg(owner_generation, 256, false) || owner_generation == self.attempt_generation {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        self.bound_staging_protection(reservation, binding)
    }

    /// Projects the identity produced by an active writer into its already
    /// registered reservation. This grants neither open nor resume authority.
    pub fn writer_staging_protection(
        &self,
        reservation: &FtpStagingReservation,
        binding: &FtpResumeBinding,
        writer_generation: &str,
    ) -> Result<FtpStagingProtection, FtpReceiveError> {
        if writer_generation != self.attempt_generation {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        self.bound_staging_protection(reservation, binding)
    }

    fn bound_staging_protection(
        &self,
        reservation: &FtpStagingReservation,
        binding: &FtpResumeBinding,
    ) -> Result<FtpStagingProtection, FtpReceiveError> {
        self.validate()?;
        reservation.validate()?;
        validate_binding(binding)?;
        if &self.binding != binding || !self.matches_staging_reservation(reservation) {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        Ok(FtpStagingProtection {
            parent: FtpNamespaceIdentity::from_file_identity(&self.parent_identity),
            file: FtpNamespaceIdentity::from_file_identity(&self.partial_identity),
            staging_leaf: reservation.staging_leaf.clone(),
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, FtpReceiveError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| FtpReceiveError::InvalidProof)?;
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpReceiveError::InvalidProof);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FtpReceiveError> {
        if bytes.len() > MAX_PROOF_BYTES {
            return Err(FtpReceiveError::InvalidProof);
        }
        let proof: Self =
            serde_json::from_slice(bytes).map_err(|_| FtpReceiveError::InvalidProof)?;
        proof.validate()?;
        Ok(proof)
    }

    fn validate(&self) -> Result<(), FtpReceiveError> {
        validate_binding(&self.binding)?;
        if self.format != FORMAT
            || !valid_arg(&self.attempt_generation, 256, false)
            || self
                .total_bytes
                .is_some_and(|total| total < self.trusted_bytes)
        {
            return Err(FtpReceiveError::InvalidProof);
        }
        Ok(())
    }
}

/// Read-only name and parent protection for a reserved staging entry.
#[derive(Debug, Eq, PartialEq)]
pub struct FtpReservedProtection {
    parent: FtpNamespaceIdentity,
    staging_leaf: String,
}

impl FtpReservedProtection {
    pub fn parent_identity(&self) -> &FtpNamespaceIdentity {
        &self.parent
    }

    pub fn staging_leaf(&self) -> &str {
        &self.staging_leaf
    }
}

/// Read-only protection for one proof-bound staging namespace entry.
#[derive(Debug, Eq, PartialEq)]
pub struct FtpStagingProtection {
    parent: FtpNamespaceIdentity,
    file: FtpNamespaceIdentity,
    staging_leaf: String,
}

impl FtpStagingProtection {
    pub fn parent_identity(&self) -> &FtpNamespaceIdentity {
        &self.parent
    }

    pub fn file_identity(&self) -> &FtpNamespaceIdentity {
        &self.file
    }

    pub fn staging_leaf(&self) -> &str {
        &self.staging_leaf
    }
}

fn valid_staging_leaf(value: &str) -> bool {
    valid_arg(value, 255, false) && !matches!(value, "." | "..") && !value.contains(['/', '\\'])
}

pub(super) fn validate_binding(binding: &FtpResumeBinding) -> Result<(), FtpReceiveError> {
    let valid = valid_arg(&binding.server_instance_id, 256, false)
        && valid_arg(&binding.task_id, 256, false)
        && valid_arg(&binding.operation_id, 256, false)
        && valid_arg(&binding.command_path, 32768, false)
        && valid_arg(&binding.destination, 32768, false)
        && valid_arg(&binding.source_origin, 4096, false)
        && binding.credential.as_ref().is_none_or(|credential| {
            valid_arg(&credential.credential_id, 256, false) && credential.revision > 0
        })
        && match binding.path_mode {
            FtpPathMode::LoginRelative => !binding.command_path.starts_with('/'),
            FtpPathMode::Absolute => binding.command_path.starts_with('/'),
        };
    let origin =
        reqwest::Url::parse(&binding.source_origin).map_err(|_| FtpReceiveError::InvalidProof)?;
    if !valid
        || origin.scheme() != "ftp"
        || origin.host_str().is_none()
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !matches!(origin.path(), "" | "/")
        || origin.port() == Some(0)
        || binding.source_origin.contains(['@', '%', '\\'])
    {
        return Err(FtpReceiveError::InvalidProof);
    }
    Ok(())
}

pub(super) fn held_identity(file: &File, directory: bool) -> Result<FileIdentity, FtpReceiveError> {
    let metadata = file.metadata().map_err(local_io)?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(FtpReceiveError::InvalidTarget);
    }
    identity(file, &metadata).map_err(|_| FtpReceiveError::FileIdentityMismatch)
}

fn exact_length(file: &File, trusted: u64) -> Result<(), FtpReceiveError> {
    let length = minimum_length(file, trusted)?;
    if length > trusted {
        return Err(FtpReceiveError::UncommittedTail);
    }
    Ok(())
}

fn minimum_length(file: &File, trusted: u64) -> Result<u64, FtpReceiveError> {
    let length = file.metadata().map_err(local_io)?.len();
    if length < trusted {
        return Err(FtpReceiveError::LocalPrefixMismatch);
    }
    Ok(length)
}

#[cfg(test)]
mod staging_protection_tests {
    use super::*;
    use crate::ftp::FtpNamespaceIdentity;
    use std::io::Write;
    use std::sync::atomic::Ordering;

    struct Fixture {
        root: std::path::PathBuf,
        file_path: std::path::PathBuf,
        directory: File,
        file: File,
        binding: FtpResumeBinding,
        proof: FtpPrefixProof,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "nexum-ftp-prefix-protection-{}-{}",
                std::process::id(),
                crate::NEXT_TEMP_DOWNLOAD.fetch_add(1, Ordering::Relaxed)
            ));
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&root)
                    .unwrap();
            }
            #[cfg(not(unix))]
            std::fs::create_dir(&root).unwrap();
            let directory = File::open(&root).unwrap();
            let file_path = root.join("staging");
            let mut file = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&file_path)
                .unwrap();
            file.write_all(b"prefix").unwrap();
            let binding = FtpResumeBinding {
                server_instance_id: "server".into(),
                task_id: "task".into(),
                operation_id: "operation".into(),
                source_origin: "ftp://localhost:21".into(),
                command_path: "file.bin".into(),
                path_mode: FtpPathMode::LoginRelative,
                destination: root.join("destination").to_string_lossy().into_owned(),
                credential: None,
            };
            let proof = checkpoint(
                FtpCheckpointRequest {
                    binding: &binding,
                    attempt_generation: "producer-generation",
                    trusted_bytes: 6,
                    total_bytes: Some(10),
                },
                &mut file,
                &directory,
                &FtpTransferControl::default(),
            )
            .unwrap();
            Self {
                root,
                file_path,
                directory,
                file,
                binding,
                proof,
            }
        }

        fn reservation(&self, leaf: &str) -> Result<FtpStagingReservation, FtpReceiveError> {
            FtpStagingReservation::new(&self.binding, &self.directory, leaf)
        }

        fn protection(
            &self,
            reservation: &FtpStagingReservation,
            binding: &FtpResumeBinding,
            owner: &str,
        ) -> Result<FtpStagingProtection, FtpReceiveError> {
            self.proof.staging_protection(reservation, binding, owner)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn reserved_token_roundtrips_and_projects_only_parent_and_name_protection() {
        let fixture = Fixture::new();
        let token = fixture.reservation("uncreated-staging").unwrap();
        let encoded = token.encode().unwrap();
        let decoded = FtpStagingReservation::decode(&encoded).unwrap();
        let protection = decoded.reserved_protection(&fixture.binding).unwrap();

        assert!(!fixture.root.join("uncreated-staging").exists());
        assert_eq!(protection.staging_leaf(), "uncreated-staging");
        let directory = File::open(&fixture.root).unwrap();
        let parent_identity =
            FtpNamespaceIdentity::from_file_identity(&held_identity(&directory, true).unwrap());
        assert_eq!(protection.parent_identity(), &parent_identity);
        #[cfg(target_os = "macos")]
        assert_eq!(
            protection.parent_identity(),
            &FtpNamespaceIdentity::of_directory(&fixture.directory).unwrap()
        );
        let _: &FtpNamespaceIdentity = protection.parent_identity();
        let _: &str = protection.staging_leaf();
        assert_eq!(token.encode().unwrap(), decoded.encode().unwrap());
    }

    #[test]
    fn reserved_projection_rejects_a_binding_mismatch() {
        let fixture = Fixture::new();
        let token = fixture.reservation("uncreated-staging").unwrap();
        let mut binding = fixture.binding.clone();
        binding.operation_id.push_str("-other");

        assert_eq!(
            token.reserved_protection(&binding).err(),
            Some(FtpReceiveError::ResumeBindingMismatch)
        );
    }

    #[test]
    fn held_projection_requires_the_matching_reservation_and_projects_file_identity() {
        let fixture = Fixture::new();
        let token = fixture.reservation("staging").unwrap();
        let protection = fixture
            .protection(&token, &fixture.binding, "current-owner-generation")
            .unwrap();

        assert_eq!(protection.staging_leaf(), "staging");
        let directory = File::open(&fixture.root).unwrap();
        let parent_identity =
            FtpNamespaceIdentity::from_file_identity(&held_identity(&directory, true).unwrap());
        assert_eq!(protection.parent_identity(), &parent_identity);
        #[cfg(target_os = "macos")]
        assert_eq!(
            protection.parent_identity(),
            &FtpNamespaceIdentity::of_directory(&fixture.directory).unwrap()
        );
        let file = File::open(&fixture.file_path).unwrap();
        let file_identity =
            FtpNamespaceIdentity::from_file_identity(&held_identity(&file, false).unwrap());
        assert_eq!(protection.file_identity(), &file_identity);
        #[cfg(target_os = "macos")]
        assert_eq!(
            protection.file_identity(),
            FtpNamespaceIdentity::of_entry(&fixture.file_path)
                .unwrap()
                .as_ref()
                .unwrap()
        );
        let _: &FtpNamespaceIdentity = protection.parent_identity();
        let _: &FtpNamespaceIdentity = protection.file_identity();
        let _: &str = protection.staging_leaf();
        assert_eq!(fixture.file.metadata().unwrap().len(), 6);
    }

    #[test]
    fn staging_protection_rejects_a_binding_mismatch() {
        let fixture = Fixture::new();
        let token = fixture.reservation("staging").unwrap();
        let mut binding = fixture.binding.clone();
        binding.operation_id.push_str("-other");

        assert_eq!(
            fixture.protection(&token, &binding, "current-owner-generation"),
            Err(FtpReceiveError::ResumeBindingMismatch)
        );
    }

    #[test]
    fn held_projection_rejects_a_reservation_from_another_parent() {
        let fixture = Fixture::new();
        let other_parent = fixture.root.join("other-parent");
        std::fs::create_dir(&other_parent).unwrap();
        let other_directory = File::open(other_parent).unwrap();
        let token =
            FtpStagingReservation::new(&fixture.binding, &other_directory, "staging").unwrap();

        assert_eq!(
            fixture.protection(&token, &fixture.binding, "current-owner-generation"),
            Err(FtpReceiveError::ResumeBindingMismatch)
        );
        drop(other_directory);
    }

    #[test]
    fn staging_protection_rejects_owner_equal_to_proof_producer_generation() {
        let fixture = Fixture::new();
        let token = fixture.reservation("staging").unwrap();

        assert_eq!(
            fixture.protection(&token, &fixture.binding, "producer-generation"),
            Err(FtpReceiveError::ResumeBindingMismatch)
        );
    }

    #[test]
    fn staging_protection_rejects_invalid_leaf_names() {
        let fixture = Fixture::new();

        for leaf in ["", ".", "..", "a/b", "a\\b"] {
            assert!(
                matches!(
                    fixture.reservation(leaf),
                    Err(FtpReceiveError::InvalidRequest)
                ),
                "accepted invalid staging reservation leaf {leaf:?}"
            );
        }
        assert!(matches!(
            fixture.reservation(&"x".repeat(256)),
            Err(FtpReceiveError::InvalidRequest)
        ));
    }

    #[test]
    fn staging_reservation_decode_rejects_invalid_leaf_names() {
        let fixture = Fixture::new();
        let token = fixture.reservation("staging").unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&token.encode().unwrap()).unwrap();

        for leaf in ["", ".", "..", "a/b", "a\\b"] {
            value["staging_leaf"] = leaf.into();
            assert!(
                matches!(
                    FtpStagingReservation::decode(&serde_json::to_vec(&value).unwrap()),
                    Err(FtpReceiveError::InvalidProof)
                ),
                "decoded invalid staging reservation leaf {leaf:?}"
            );
        }
    }
}

fn verify_request(request: &FtpResumeRequest<'_>) -> Result<(), FtpReceiveError> {
    request.proof.validate()?;
    validate_binding(request.binding)?;
    if &request.proof.binding != request.binding
        || !valid_arg(request.attempt_generation, 256, false)
        || request.attempt_generation == request.proof.attempt_generation
    {
        return Err(FtpReceiveError::ResumeBindingMismatch);
    }
    Ok(())
}

fn verify_objects(
    file: &File,
    directory: &File,
    proof: &FtpPrefixProof,
) -> Result<(), FtpReceiveError> {
    if held_identity(file, false)? != proof.partial_identity
        || held_identity(directory, true)? != proof.parent_identity
    {
        return Err(FtpReceiveError::FileIdentityMismatch);
    }
    Ok(())
}

pub(super) fn digest(
    file: &mut (impl Read + Seek),
    bytes: u64,
    control: &FtpTransferControl,
) -> Result<[u8; 32], FtpReceiveError> {
    checkpoint_digest(file, bytes, None, control)
}

fn checkpoint_digest(
    file: &mut (impl Read + Seek),
    bytes: u64,
    previous: Option<&FtpPrefixProof>,
    control: &FtpTransferControl,
) -> Result<[u8; 32], FtpReceiveError> {
    file.seek(SeekFrom::Start(0)).map_err(local_io)?;
    let mut sha = Sha256::new();
    let previous_length = if let Some(proof) = previous {
        if proof.trusted_bytes > bytes {
            return Err(FtpReceiveError::LocalPrefixMismatch);
        }
        hash_bytes(file, proof.trusted_bytes, &mut sha, control)?;
        if <[u8; 32]>::from(sha.clone().finalize()) != proof.prefix_sha256 {
            return Err(FtpReceiveError::LocalPrefixMismatch);
        }
        proof.trusted_bytes
    } else {
        0
    };
    hash_bytes(file, bytes - previous_length, &mut sha, control)?;
    control.checkpoint()?;
    file.seek(SeekFrom::Start(0)).map_err(local_io)?;
    Ok(sha.finalize().into())
}

fn hash_bytes(
    file: &mut impl Read,
    mut remaining: u64,
    sha: &mut Sha256,
    control: &FtpTransferControl,
) -> Result<(), FtpReceiveError> {
    let mut buffer = [0u8; 32 * 1024];
    while remaining != 0 {
        control.checkpoint()?;
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count]).map_err(local_io)?;
        control.checkpoint()?;
        sha.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(())
}

/// Creates a proof after the caller has joined the transfer worker. The caller
/// supplies the verified logical length, atomically persists encode() output
/// after this succeeds and owns the journal's directory-entry safety.
pub fn checkpoint(
    request: FtpCheckpointRequest<'_>,
    file: &mut File,
    directory: &File,
    control: &FtpTransferControl,
) -> Result<FtpPrefixProof, FtpReceiveError> {
    checkpoint_file(request, file, directory, control, None)
}

fn checkpoint_file(
    request: FtpCheckpointRequest<'_>,
    file: &mut File,
    directory: &File,
    control: &FtpTransferControl,
    previous: Option<&FtpPrefixProof>,
) -> Result<FtpPrefixProof, FtpReceiveError> {
    let _finish = begin(control)?;
    control.checkpoint()?;
    validate_binding(request.binding)?;
    if !valid_arg(request.attempt_generation, 256, false) {
        return Err(FtpReceiveError::InvalidProof);
    }
    let partial_identity = held_identity(file, false)?;
    let parent_identity = held_identity(directory, true)?;
    exact_length(file, request.trusted_bytes)?;
    if let Some(proof) = previous {
        proof.validate()?;
        if request.binding != proof.binding()
            || (proof.total_bytes.is_some() && proof.total_bytes != request.total_bytes)
        {
            return Err(FtpReceiveError::ResumeBindingMismatch);
        }
        if proof.partial_identity != partial_identity || proof.parent_identity != parent_identity {
            return Err(FtpReceiveError::FileIdentityMismatch);
        }
    }
    let prefix_sha256 = checkpoint_digest(file, request.trusted_bytes, previous, control)?;
    file.sync_all().map_err(local_io)?;
    exact_length(file, request.trusted_bytes)?;
    if held_identity(file, false)? != partial_identity {
        return Err(FtpReceiveError::FileIdentityMismatch);
    }
    let proof = FtpPrefixProof {
        format: FORMAT.into(),
        binding: request.binding.clone(),
        attempt_generation: request.attempt_generation.into(),
        parent_identity,
        partial_identity,
        trusted_bytes: request.trusted_bytes,
        prefix_sha256,
        total_bytes: request.total_bytes,
    };
    proof.encode()?;
    control.finish_success()?;
    Ok(proof)
}

/// Explicitly discards only the uncommitted tail of a proof-bound held file.
///
/// The caller joins the old worker, owns file writes and supplies the current
/// binding and fresh generation. Proof and SQLite data are unchanged. Other
/// aliases of this same object see its new length. A sync error may occur after
/// truncation, so retain proof and retry with a fresh control. Local file I/O
/// holds the repair decision lock and cannot be forcibly interrupted.
pub fn repair_uncommitted_tail(
    file: &mut File,
    directory: &File,
    request: FtpResumeRequest<'_>,
    control: &FtpTransferControl,
) -> Result<Progress, FtpReceiveError> {
    repair_tail(file, directory, request, control, || {}, File::sync_all)
}

fn repair_tail(
    file: &mut File,
    directory: &File,
    request: FtpResumeRequest<'_>,
    control: &FtpTransferControl,
    before_decision: impl FnOnce(),
    synchronize: impl FnOnce(&File) -> std::io::Result<()>,
) -> Result<Progress, FtpReceiveError> {
    let _finish = begin(control)?;
    control.checkpoint()?;
    verify_request(&request)?;
    repair_verified_tail(
        file,
        directory,
        request.proof,
        control,
        before_decision,
        synchronize,
    )
}

fn repair_verified_tail(
    file: &mut File,
    directory: &File,
    proof: &FtpPrefixProof,
    control: &FtpTransferControl,
    before_decision: impl FnOnce(),
    synchronize: impl FnOnce(&File) -> std::io::Result<()>,
) -> Result<Progress, FtpReceiveError> {
    verify_objects(file, directory, proof)?;
    minimum_length(file, proof.trusted_bytes)?;
    if digest(file, proof.trusted_bytes, control)? != proof.prefix_sha256 {
        return Err(FtpReceiveError::LocalPrefixMismatch);
    }
    verify_objects(file, directory, proof)?;
    before_decision();
    let (lock, wake) = &*control.0.worker.inner;
    loop {
        control.checkpoint()?;
        let mut state = lock.lock().expect("FTP repair control mutex poisoned");
        if state.cancelled {
            return Err(FtpReceiveError::Cancelled);
        }
        if state.pause_requested {
            continue;
        }
        let length = minimum_length(file, proof.trusted_bytes)?;
        if length > proof.trusted_bytes {
            file.set_len(proof.trusted_bytes).map_err(local_io)?;
        }
        synchronize(file).map_err(local_io)?;
        let progress = proof.progress();
        control.0.worker.record_session_progress(progress.clone());
        state.finished = true;
        wake.notify_all();
        return Ok(progress);
    }
}

/// Verifies local proof, then compares the prefix of one zero-offset RETR
/// before appending. No path is opened, truncated, removed or published.
pub fn resume(
    endpoint: SocketAddr,
    credentials: FtpCredentials<'_>,
    file: &mut File,
    directory: &File,
    request: FtpResumeRequest<'_>,
    control: &FtpTransferControl,
) -> Result<Progress, FtpReceiveError> {
    let _finish = begin(control)?;
    control.checkpoint()?;
    prepare_resume(file, directory, &request, &credentials, control)?;
    transfer(
        endpoint,
        &request.binding.command_path,
        credentials,
        file,
        control,
        request.proof.trusted_bytes,
        request.proof.total_bytes,
    )
}

pub(super) fn prepare_resume(
    file: &mut File,
    directory: &File,
    request: &FtpResumeRequest<'_>,
    credentials: &FtpCredentials<'_>,
    control: &FtpTransferControl,
) -> Result<(), FtpReceiveError> {
    let proof = request.proof;
    verify_request(request)?;
    if request.binding.credential.is_some()
        != matches!(credentials, FtpCredentials::Password { .. })
    {
        return Err(FtpReceiveError::ResumeBindingMismatch);
    }
    verify_objects(file, directory, proof)?;
    exact_length(file, proof.trusted_bytes)?;
    if digest(file, proof.trusted_bytes, control)? != proof.prefix_sha256 {
        return Err(FtpReceiveError::LocalPrefixMismatch);
    }
    exact_length(file, proof.trusted_bytes)?;
    control
        .0
        .worker
        .record_session_progress(Progress::new(proof.trusted_bytes, proof.total_bytes));
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "tail_tests.rs"]
mod tail_tests;

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

    struct GatedReader {
        bytes: Cursor<Vec<u8>>,
        read_started: Option<mpsc::Sender<()>>,
        release: mpsc::Receiver<()>,
    }

    impl Read for GatedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.bytes.read(buffer)?;
            if let Some(started) = self.read_started.take() {
                started.send(()).unwrap();
                self.release.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            Ok(count)
        }
    }

    impl Seek for GatedReader {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    #[test]
    fn local_hash_checks_controls_after_each_read_before_trusting_progress() {
        for cancelled in [false, true] {
            let control = FtpTransferControl::default();
            let worker_control = control.clone();
            let (started, read_started) = mpsc::channel();
            let (release, continue_read) = mpsc::channel();
            let (done, result) = mpsc::channel();
            let worker = thread::spawn(move || {
                let _finish = begin(&worker_control).unwrap();
                let mut reader = GatedReader {
                    bytes: Cursor::new(vec![7; 65536]),
                    read_started: Some(started),
                    release: continue_read,
                };
                done.send(digest(&mut reader, 65536, &worker_control))
                    .unwrap();
            });
            read_started.recv_timeout(Duration::from_secs(3)).unwrap();
            let pause_control = control.clone();
            let (acknowledged, ack) = mpsc::channel();
            let waiter = thread::spawn(move || {
                acknowledged.send(pause_control.request_pause()).unwrap();
            });
            let (lock, wake) = &*control.0.worker.inner;
            let state = lock.lock().unwrap();
            let (state, _) = wake
                .wait_timeout_while(state, Duration::from_secs(3), |state| {
                    !state.pause_requested
                })
                .unwrap();
            let requested = state.pause_requested;
            drop(state);
            release.send(()).unwrap();
            let paused = ack.recv_timeout(Duration::from_secs(3));
            if paused.is_err() || !requested {
                control.cancel();
            }
            waiter.join().unwrap();
            assert!(requested);
            assert_eq!(paused.unwrap(), Ok(true));
            assert!(control.progress().is_none());
            assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
            if cancelled {
                control.cancel();
            } else {
                control.resume().unwrap();
            }
            let outcome = result.recv_timeout(Duration::from_secs(3)).unwrap();
            worker.join().unwrap();
            if cancelled {
                assert_eq!(outcome, Err(FtpReceiveError::Cancelled));
            } else {
                assert_eq!(
                    outcome.unwrap(),
                    <[u8; 32]>::from(Sha256::digest(vec![7; 65536]))
                );
            }
        }
    }
}

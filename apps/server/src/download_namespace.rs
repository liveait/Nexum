//! Shared ownership of HTTP write targets and the retained FTP evidence.
use nexum_core::{
    ftp_publication::{FtpProtectionCatalog, FtpStagingProtectionCatalog, PublishedFtpCompletion},
    ftp_resume::FtpResumeAttempt,
    nexum_domain::TaskId,
    nexum_engine::ftp::{FtpNamespaceIdentity, FtpResumeBinding, FtpStagingReservation},
};
use std::{
    collections::HashMap,
    fmt,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug)]
pub(super) enum NamespaceConflict {
    Busy,
    ProtectedEntry,
    ProtectedFile,
    PreparedParent,
    QuarantinedParent,
    ProtectionChanged,
    Unavailable(String),
}
impl fmt::Display for NamespaceConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "HTTP download namespace is busy",
            Self::ProtectedEntry => "HTTP write conflicts with a retained FTP directory entry",
            Self::ProtectedFile => "HTTP write conflicts with a protected FTP file identity",
            Self::PreparedParent => {
                "HTTP write is waiting for a prepared FTP publication in this directory"
            }
            Self::QuarantinedParent => "FTP publication evidence quarantines this directory",
            Self::ProtectionChanged => "FTP namespace protection changed during admission",
            Self::Unavailable(message) => {
                return write!(f, "download namespace unavailable: {message}");
            }
        })
    }
}
fn unavailable(error: impl fmt::Display) -> NamespaceConflict {
    NamespaceConflict::Unavailable(error.to_string())
}

pub(super) struct FtpProtectionSnapshot {
    last_owner: u64,
    releases: u64,
    occupied: Vec<(u64, Arc<[Entry]>)>,
    catalog: Arc<FtpProtectionCatalog>,
    staging: Arc<FtpStagingProtectionCatalog>,
    version: u64,
}

impl FtpProtectionSnapshot {
    pub(super) fn verify_http_parents(
        &self,
        lease: &HttpNamespaceLease,
    ) -> Result<(), NamespaceConflict> {
        let (_, entries) = self
            .occupied
            .iter()
            .find(|(owner, _)| *owner == lease.0)
            .ok_or(NamespaceConflict::Busy)?;
        for parent in entries.iter().filter_map(|entry| entry.parent.as_ref()) {
            if FtpNamespaceIdentity::of_directory(&open_parent(&parent.path)?)
                .map_err(unavailable)?
                != parent.identity
            {
                return Err(unavailable("owned HTTP parent identity changed"));
            }
        }
        Ok(())
    }
    pub(super) fn is_empty(&self) -> bool {
        self.catalog.is_empty() && self.staging.is_empty()
    }
}

fn open_parent(path: &Path) -> Result<File, NamespaceConflict> {
    if !std::fs::metadata(path).map_err(unavailable)?.is_dir() {
        return Err(unavailable("recorded FTP parent is not a directory"));
    }
    File::open(path).map_err(unavailable)
}

#[derive(Clone)]
struct Parent {
    path: PathBuf,
    _handle: Arc<File>,
    identity: FtpNamespaceIdentity,
}
#[derive(Clone)]
struct Entry {
    path: PathBuf,
    physical: Option<FtpNamespaceIdentity>,
    parent: Option<Parent>,
    // Relative to the nearest existing directory. More than one component
    // means the session will first have to create intermediate directories.
    relative: PathBuf,
    shared_directory: bool,
}

impl Entry {
    fn observe(path: &Path, physical: bool) -> Result<Vec<Self>, NamespaceConflict> {
        let mut paths = vec![path];
        let mut existing = path
            .parent()
            .ok_or_else(|| unavailable("target has no parent"))?;
        loop {
            match std::fs::metadata(existing) {
                Ok(m) if m.is_dir() => break,
                Ok(_) => return Err(unavailable("write parent is not a directory")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    paths.push(existing);
                    existing = existing
                        .parent()
                        .ok_or_else(|| unavailable("target has no existing parent"))?;
                }
                Err(e) => return Err(unavailable(e)),
            }
        }
        let parent = if physical {
            let handle = Arc::new(open_parent(existing)?);
            let identity = FtpNamespaceIdentity::of_directory(&handle).map_err(unavailable)?;
            Some(Parent {
                _handle: handle,
                path: existing.to_owned(),
                identity,
            })
        } else {
            None
        };
        paths
            .into_iter()
            .map(|entry| {
                let relative = entry
                    .strip_prefix(existing)
                    .expect("existing ancestor")
                    .to_owned();
                let physical = if physical && entry.parent() == Some(existing) {
                    FtpNamespaceIdentity::of_entry(entry).map_err(unavailable)?
                } else {
                    None
                };
                Ok(Entry {
                    path: entry.to_owned(),
                    relative,
                    parent: parent.clone(),
                    physical,
                    shared_directory: entry != path,
                })
            })
            .collect()
    }
    fn parent_id(&self) -> Option<&FtpNamespaceIdentity> {
        self.parent.as_ref().map(|p| &p.identity)
    }
    fn collides(&self, other: &Self) -> bool {
        if self.shared_directory && other.shared_directory {
            return false;
        }
        if self.path == other.path || (self.physical.is_some() && self.physical == other.physical) {
            return true;
        }
        self.parent_id().is_some()
            && self.parent_id() == other.parent_id()
            && (self.physical.is_none() || other.physical.is_none())
            && equivalent_missing_path(&self.relative, &other.relative)
    }
}

#[cfg(target_os = "macos")]
fn equivalent_missing_path(left: &Path, right: &Path) -> bool {
    use core_foundation::{
        base::{CFComparisonResult, TCFType},
        string::{CFString, CFStringCompare, kCFCompareCaseInsensitive, kCFCompareNonliteral},
    };
    let mut right = right.components();
    for left in left.components() {
        let Some(other) = right.next() else {
            return false;
        };
        let (Some(a), Some(b)) = (left.as_os_str().to_str(), other.as_os_str().to_str()) else {
            return true;
        };
        if a == b {
            continue;
        }
        let (a, b) = (CFString::new(a), CFString::new(b));
        // This is conservative exclusion for *absent HTTP names*. The actual
        // filesystem lookup above remains authoritative for existing objects.
        // SAFETY: both owned CFStrings live through this nonretaining call.
        let comparison = unsafe {
            CFStringCompare(
                a.as_concrete_TypeRef(),
                b.as_concrete_TypeRef(),
                kCFCompareCaseInsensitive | kCFCompareNonliteral,
            )
        };
        if comparison != CFComparisonResult::EqualTo {
            return false;
        }
    }
    right.next().is_none()
}
#[cfg(not(target_os = "macos"))]
fn equivalent_missing_path(left: &Path, right: &Path) -> bool {
    left == right
}

pub(super) struct HttpNamespaceProbe {
    catalog: Arc<FtpProtectionCatalog>,
    last_owner: u64,
    colliding_owners: Vec<u64>,
    entries: Vec<Entry>,
    version: u64,
}
impl HttpNamespaceProbe {
    /// The nearest existing creation point is sufficient to authorize mkdir.
    /// A fresh worker needs the immediate directory before it may open staging.
    pub(super) fn require_actual_parent(&self, target: &Path) -> Result<(), NamespaceConflict> {
        if self
            .entries
            .iter()
            .any(|entry| entry.path == target && entry.relative.components().count() == 1)
        {
            Ok(())
        } else {
            Err(unavailable(
                "HTTP output parent disappeared during initialization",
            ))
        }
    }

    pub(super) fn probe(
        download_entries: &[PathBuf],
        private_receipt: Option<&Path>,
        protections: &FtpProtectionSnapshot,
    ) -> Result<Self, NamespaceConflict> {
        let catalog = &protections.catalog;
        if let Some(error) = catalog
            .instance_error()
            .or_else(|| protections.staging.instance_error())
        {
            return Err(unavailable(error));
        }
        // Reopen each witnessed parent before accepting its current leaf identities.
        // Never follow a replaced directory and silently drop its protections.
        for (path, expected) in catalog.bound_parents() {
            let actual =
                FtpNamespaceIdentity::of_directory(&open_parent(path)?).map_err(unavailable)?;
            if &actual != expected {
                return Err(unavailable("recorded FTP parent identity changed"));
            }
        }
        let mut named = Vec::new();
        for (path, protection) in catalog.named_protections() {
            named.extend(
                protection
                    .probe_named_entries(&open_parent(path)?)
                    .map_err(unavailable)?,
            );
        }
        for record in protections.staging.registered() {
            let parent = open_parent(record.parent())?;
            if &FtpNamespaceIdentity::of_directory(&parent).map_err(unavailable)?
                != record.parent_identity()
            {
                return Err(unavailable("recorded FTP staging parent identity changed"));
            }
            for leaf in record.leaves() {
                named.extend(FtpNamespaceIdentity::of_leaf(&parent, leaf).map_err(unavailable)?);
            }
        }
        let mut entries = Vec::new();
        for path in download_entries
            .iter()
            .map(PathBuf::as_path)
            .chain(private_receipt)
        {
            for entry in Entry::observe(path, cfg!(target_os = "macos") || !protections.is_empty())?
            {
                if protections.staging.registered().any(|record| {
                    entry.parent_id() == Some(record.parent_identity())
                        && record
                            .leaves()
                            .iter()
                            .any(|leaf| equivalent_missing_path(&entry.relative, Path::new(leaf)))
                }) {
                    return Err(NamespaceConflict::ProtectedEntry);
                }
                for object in entry.physical.iter().chain(entry.parent_id()) {
                    if catalog.protects_file(object) || protections.staging.protects_file(object) {
                        return Err(NamespaceConflict::ProtectedFile);
                    }
                    if named.contains(object) {
                        return Err(NamespaceConflict::ProtectedEntry);
                    }
                }
                entries.push(entry);
            }
        }
        // A session can create its partial or receipt after its initial lease.
        // Re-observe occupied entries off-lock so later hard links to that object
        // collide too. Admission validates the specific owner is still live.
        let mut colliding_owners = Vec::new();
        if cfg!(target_os = "macos") {
            for (owner, occupied) in &protections.occupied {
                for existing in occupied.iter().filter(|entry| !entry.shared_directory) {
                    let refreshed = Entry::observe(&existing.path, true)?;
                    if refreshed
                        .iter()
                        .any(|current| entries.iter().any(|e| e.collides(current)))
                    {
                        colliding_owners.push(*owner);
                        break;
                    }
                }
            }
        }
        Ok(Self {
            catalog: protections.catalog.clone(),
            last_owner: protections.last_owner,
            entries,
            colliding_owners,
            version: protections.version,
        })
    }
}

pub(super) struct HttpNamespaceLease(u64);
pub(super) struct FtpParentLease {
    owner: u64,
    parent: FtpNamespaceIdentity,
}
pub(super) struct LegacyHttpMutation {
    pub(super) id: TaskId,
    owner: u64,
}

pub(super) struct DownloadNamespace {
    releases: u64,
    catalog: Arc<FtpProtectionCatalog>,
    staging: Arc<FtpStagingProtectionCatalog>,
    version: u64,
    next: u64,
    http: HashMap<u64, Arc<[Entry]>>,
    ftp: HashMap<u64, (FtpNamespaceIdentity, String, bool)>,
    mutations: HashMap<TaskId, u64>,
}
impl DownloadNamespace {
    pub(super) fn new(catalog: FtpProtectionCatalog, staging: FtpStagingProtectionCatalog) -> Self {
        Self {
            releases: 0,
            catalog: Arc::new(catalog),
            staging: Arc::new(staging),
            version: 0,
            next: 0,
            http: HashMap::new(),
            ftp: HashMap::new(),
            mutations: HashMap::new(),
        }
    }
    #[cfg(test)]
    pub(super) fn http_idle(&self) -> bool {
        self.http.is_empty()
    }
    fn owner(&mut self) -> u64 {
        self.next = self.next.checked_add(1).expect("namespace owner exhausted");
        self.next
    }
    pub(super) fn protection_snapshot(&self) -> FtpProtectionSnapshot {
        FtpProtectionSnapshot {
            last_owner: self.next,
            releases: self.releases,
            occupied: self
                .http
                .iter()
                .map(|(id, entries)| (*id, entries.clone()))
                .collect(),
            catalog: self.catalog.clone(),
            staging: self.staging.clone(),
            version: self.version,
        }
    }
    pub(super) fn end_prepared_parent_exclusion(&mut self, operation_id: &str) {
        Arc::make_mut(&mut self.catalog).end_prepared_parent_exclusion(operation_id);
        self.version = self
            .version
            .checked_add(1)
            .expect("namespace version exhausted");
    }
    /// Called with an independently bound token before creating or claiming an attempt.
    pub(super) fn reserve_staging(
        &mut self,
        binding: &FtpResumeBinding,
        token: &FtpStagingReservation,
    ) -> Result<(), NamespaceConflict> {
        let protection = token.reserved_protection(binding).map_err(unavailable)?;
        let parent = protection.parent_identity();
        if let Some(error) = self
            .catalog
            .instance_error()
            .or_else(|| self.staging.instance_error())
        {
            return Err(unavailable(error));
        }
        if self.catalog.quarantines_parent(parent) {
            return Err(NamespaceConflict::QuarantinedParent);
        }
        if self.catalog.blocks_prepared_parent(parent) {
            return Err(NamespaceConflict::PreparedParent);
        }
        let destination = Path::new(&binding.destination)
            .file_name()
            .ok_or_else(|| unavailable("missing FTP destination leaf"))?;
        let destination = Path::new(destination);
        let staging = Path::new(protection.staging_leaf());
        let reserved_name = |leaf: &str| {
            equivalent_missing_path(destination, Path::new(leaf))
                || equivalent_missing_path(staging, Path::new(leaf))
        };
        if equivalent_missing_path(destination, staging)
            || self
                .staging
                .registered()
                .filter(|entry| entry.parent_identity() == parent)
                .any(|entry| entry.leaves().into_iter().any(reserved_name))
            || self
                .catalog
                .named_entries_in(parent)
                .flat_map(|entry| entry.protected_leaves())
                .any(reserved_name)
        {
            return Err(NamespaceConflict::ProtectedEntry);
        }
        if self.ftp.values().any(|(existing, _, _)| existing == parent)
            || self
                .staging
                .registered()
                .any(|entry| entry.excludes_parent() && entry.parent_identity() == parent)
            || self
                .http
                .values()
                .flat_map(|entries| entries.iter())
                .any(|entry| {
                    entry.parent_id() == Some(parent) || entry.physical.as_ref() == Some(parent)
                })
        {
            return Err(NamespaceConflict::Busy);
        }
        Arc::make_mut(&mut self.staging)
            .insert_reservation(binding, token)
            .map_err(|_| unavailable("invalid FTP staging reservation"))?;
        self.bump_version();
        Ok(())
    }

    pub(super) fn activate_staging(&mut self, operation_id: &str) -> Result<(), NamespaceConflict> {
        let parent = self
            .staging
            .parent_for_operation(operation_id)
            .cloned()
            .ok_or(NamespaceConflict::Busy)?;
        if let Some(error) = self
            .catalog
            .instance_error()
            .or_else(|| self.staging.instance_error())
        {
            return Err(unavailable(error));
        }
        if self.catalog.blocks_prepared_parent(&parent) {
            return Err(NamespaceConflict::Busy);
        }
        let record = self
            .staging
            .registered()
            .find(|entry| entry.operation() == operation_id)
            .ok_or(NamespaceConflict::Busy)?;
        let collides = |leaf: &str| {
            record
                .leaves()
                .into_iter()
                .any(|own| equivalent_missing_path(Path::new(own), Path::new(leaf)))
        };
        if self.staging.registered().any(|other| {
            other.operation() != operation_id
                && ((other.parent_identity() == &parent
                    && other.leaves().into_iter().any(collides))
                    || (record.file_identity().is_some()
                        && record.file_identity() == other.file_identity()))
        }) || self
            .catalog
            .named_entries_in(&parent)
            .any(|plan| plan.protected_leaves().any(collides))
            || record
                .file_identity()
                .is_some_and(|file| self.catalog.protects_file(file))
        {
            return Err(NamespaceConflict::ProtectedEntry);
        }
        if self
            .ftp
            .values()
            .any(|(p, op, active)| p == &parent && op == operation_id && *active)
        {
            return Ok(());
        }
        let lease = self.reserve_ftp_parent(&parent, operation_id)?;
        if let Err(error) = self.activate_ftp_parent(&lease) {
            self.release_ftp_parent(lease);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn update_staging(
        &mut self,
        attempt: &FtpResumeAttempt,
    ) -> Result<(), NamespaceConflict> {
        if !self
            .ftp
            .values()
            .any(|(_, op, active)| op == &attempt.binding().operation_id && *active)
        {
            return Err(NamespaceConflict::Busy);
        }
        Arc::make_mut(&mut self.staging)
            .update_held(attempt)
            .map_err(|_| unavailable("FTP staging identity differs from the reservation"))?;
        self.bump_version();
        Ok(())
    }

    pub(super) fn protect_prepared(
        &mut self,
        prepared: &nexum_core::ftp_publication::PreparedFtpPublication,
    ) -> Result<(), NamespaceConflict> {
        Arc::make_mut(&mut self.catalog)
            .install_prepared(prepared)
            .map_err(|_| unavailable("invalid FTP publication protections"))?;
        self.bump_version();
        Ok(())
    }

    pub(super) fn complete_staging(
        &mut self,
        published: &PublishedFtpCompletion<'_>,
    ) -> Result<(), NamespaceConflict> {
        let operation_id = &published.binding().operation_id;
        Arc::make_mut(&mut self.catalog)
            .install_published(published)
            .map_err(|_| unavailable("invalid FTP publication protections"))?;
        self.remove_staging_protections(operation_id);
        self.bump_version();
        Ok(())
    }

    fn bump_version(&mut self) {
        self.version = self
            .version
            .checked_add(1)
            .expect("namespace version exhausted");
    }

    /// A joined worker may relinquish the mutable parent. Its two names and
    /// original held inode remain registered until publication or typed removal.
    pub(super) fn deactivate_staging(&mut self, operation_id: &str) {
        if self.staging.parent_for_operation(operation_id).is_some() {
            self.ftp.retain(|_, (_, op, _)| op != operation_id);
            Arc::make_mut(&mut self.staging).release_parent(operation_id);
            self.bump_version();
        }
    }

    pub(super) fn remove_staging_protections(&mut self, operation_id: &str) {
        if self.staging.parent_for_operation(operation_id).is_some() {
            self.ftp.retain(|_, (_, op, _)| op != operation_id);
            Arc::make_mut(&mut self.staging).remove_operation(operation_id);
            self.bump_version();
        }
    }

    pub(super) fn retry_after(
        &self,
        snapshot: &FtpProtectionSnapshot,
        error: &NamespaceConflict,
    ) -> bool {
        matches!(error, NamespaceConflict::ProtectionChanged)
            || (matches!(
                error,
                NamespaceConflict::Busy | NamespaceConflict::PreparedParent
            ) && (snapshot.releases != self.releases || snapshot.version != self.version))
    }
    pub(super) fn reserve_http(
        &mut self,
        probe: &HttpNamespaceProbe,
    ) -> Result<HttpNamespaceLease, NamespaceConflict> {
        self.check_http(probe, None)?;
        let owner = self.owner();
        self.http.insert(owner, Arc::from(probe.entries.clone()));
        Ok(HttpNamespaceLease(owner))
    }
    fn check_http(
        &self,
        probe: &HttpNamespaceProbe,
        owned: Option<u64>,
    ) -> Result<(), NamespaceConflict> {
        if probe.version != self.version || !Arc::ptr_eq(&self.catalog, &probe.catalog) {
            return Err(NamespaceConflict::ProtectionChanged);
        }
        if probe
            .colliding_owners
            .iter()
            .any(|owner| Some(*owner) != owned && self.http.contains_key(owner))
        {
            return Err(NamespaceConflict::Busy);
        }
        for entry in &probe.entries {
            if let Some(parent) = entry.parent_id() {
                if self.catalog.quarantines_parent(parent) {
                    return Err(NamespaceConflict::QuarantinedParent);
                }
                if self
                    .staging
                    .registered()
                    .any(|record| record.excludes_parent() && record.parent_identity() == parent)
                {
                    return Err(NamespaceConflict::Busy);
                }
                if self.catalog.blocks_prepared_parent(parent) {
                    return Err(NamespaceConflict::PreparedParent);
                }
                if self
                    .ftp
                    .values()
                    .any(|(p, _, active)| *active && p == parent)
                {
                    return Err(NamespaceConflict::Busy);
                }
            }
            if self
                .http
                .iter()
                .filter(|(owner, _)| Some(**owner) != owned)
                .flat_map(|(_, entries)| entries.iter())
                .any(|occupied| entry.collides(occupied))
            {
                return Err(NamespaceConflict::Busy);
            }
        }
        // A newly admitted worker can create an object after our snapshot.
        // Its live path must be re-observed before admitting another writer.
        if self.http.keys().any(|owner| *owner > probe.last_owner) {
            return Err(NamespaceConflict::ProtectionChanged);
        }
        Ok(())
    }

    pub(super) fn revalidate_http(
        &mut self,
        lease: &HttpNamespaceLease,
        probe: &HttpNamespaceProbe,
    ) -> Result<(), NamespaceConflict> {
        let original = self.http.get(&lease.0).ok_or(NamespaceConflict::Busy)?;
        let writes = |entry: &&Entry| !entry.shared_directory;
        let mut observed = probe.entries.iter().filter(writes);
        for prior in original.iter().filter(writes) {
            let Some(current) = observed.next().filter(|current| current.path == prior.path) else {
                return Err(unavailable(
                    "HTTP cleanup targets differ from the original lease",
                ));
            };
            // A creation-point reservation may narrow to a newly created child.
            // Once the immediate parent is bound, its physical identity is immutable.
            if prior.relative.components().count() == 1 && prior.parent_id() != current.parent_id()
            {
                return Err(unavailable("owned HTTP parent identity changed"));
            }
        }
        if observed.next().is_some() {
            return Err(unavailable(
                "HTTP cleanup targets differ from the original lease",
            ));
        }
        self.check_http(probe, Some(lease.0))?;
        self.http.insert(lease.0, Arc::from(probe.entries.clone()));
        Ok(())
    }
    pub(super) fn release_http(&mut self, lease: HttpNamespaceLease) {
        if self.http.remove(&lease.0).is_some() {
            self.releases = self
                .releases
                .checked_add(1)
                .expect("namespace releases exhausted");
        }
    }
    pub(super) fn mutation_busy(&self, id: &TaskId) -> bool {
        self.mutations.contains_key(id)
    }
    pub(super) fn begin_mutation(
        &mut self,
        id: &TaskId,
    ) -> Result<LegacyHttpMutation, NamespaceConflict> {
        if self.mutation_busy(id) {
            return Err(NamespaceConflict::Busy);
        }
        let owner = self.owner();
        self.mutations.insert(id.clone(), owner);
        Ok(LegacyHttpMutation {
            id: id.clone(),
            owner,
        })
    }
    pub(super) fn owns_mutation(&self, mutation: &LegacyHttpMutation) -> bool {
        self.mutations.get(&mutation.id) == Some(&mutation.owner)
    }
    pub(super) fn finish_mutation(&mut self, mutation: LegacyHttpMutation) {
        if self.owns_mutation(&mutation) {
            self.mutations.remove(&mutation.id);
        }
    }

    pub(super) fn reserve_ftp_parent(
        &mut self,
        parent: &FtpNamespaceIdentity,
        operation_id: &str,
    ) -> Result<FtpParentLease, NamespaceConflict> {
        // A full candidate independently binds this FTP writer. Unlocated
        // orphan evidence bars HTTP writes; localized parent quarantine also
        // applies to FTP writers.
        if self.catalog.quarantines_parent(parent) {
            return Err(NamespaceConflict::QuarantinedParent);
        }
        if self
            .ftp
            .values()
            .any(|(_, operation, _)| operation == operation_id)
        {
            return Err(NamespaceConflict::Busy);
        }
        let owner = self.owner();
        self.ftp
            .insert(owner, (parent.clone(), operation_id.to_owned(), false));
        Ok(FtpParentLease {
            owner,
            parent: parent.clone(),
        })
    }
    pub(super) fn activate_ftp_parent(
        &mut self,
        lease: &FtpParentLease,
    ) -> Result<(), NamespaceConflict> {
        let Some((_, operation, _)) = self.ftp.get(&lease.owner) else {
            return Err(NamespaceConflict::Busy);
        };
        if let Some(plan) = self.catalog.prepared_operation(operation)
            && self.staging.registered().any(|record| {
                record.file_identity() == Some(plan.file_identity())
                    || (record.parent_identity() == &lease.parent
                        && record.leaves().into_iter().any(|leaf| {
                            plan.protected_leaves().any(|owned| {
                                equivalent_missing_path(Path::new(owned), Path::new(leaf))
                            })
                        }))
            })
        {
            return Err(NamespaceConflict::ProtectedEntry);
        }
        if self.ftp.iter().any(|(owner, (parent, _, active))| {
            *owner != lease.owner && *active && parent == &lease.parent
        }) || self
            .http
            .values()
            .flat_map(|entries| entries.iter())
            .any(|entry| {
                entry.parent_id() == Some(&lease.parent)
                    || entry.physical.as_ref() == Some(&lease.parent)
            })
        {
            return Err(NamespaceConflict::Busy);
        }
        let Some((parent, _, active)) = self.ftp.get_mut(&lease.owner) else {
            return Err(NamespaceConflict::Busy);
        };
        if *parent != lease.parent {
            return Err(NamespaceConflict::Busy);
        }
        *active = true;
        Ok(())
    }
    pub(super) fn release_ftp_parent(&mut self, lease: FtpParentLease) {
        if self.ftp.remove(&lease.owner).is_some() {
            self.releases = self
                .releases
                .checked_add(1)
                .expect("namespace releases exhausted");
        }
    }
}
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/support/ftp_protection.rs"]
pub(super) mod fixture;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;

    struct Root(PathBuf);
    impl Root {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(nexum_core::nexum_storage::origin::random_id().unwrap());
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn physical_aliases_and_owner_tokens_protect_http_writes() {
        let root = Root::new();
        let parent = root.0.join("downloads");
        fs::create_dir(&parent).unwrap();
        let (catalog, operation) =
            fixture::prepare(&root.0.join("state.db"), &parent.join("final"), "Söurce");
        let mut namespace = DownloadNamespace::new(catalog, Default::default());
        namespace.end_prepared_parent_exclusion(&operation);
        let snapshot = namespace.protection_snapshot();
        let original = root.0.join("original");
        fs::rename(parent.join("Söurce"), &original).unwrap();
        fs::write(parent.join("Söurce"), b"replacement").unwrap();
        let alias = root.0.join("alias");
        fs::hard_link(parent.join("Söurce"), &alias).unwrap();
        for entry in [original, alias, parent.join("Söurce")] {
            assert!(HttpNamespaceProbe::probe(&[entry], None, &snapshot).is_err());
        }
        for alternate in ["söurce", "So\u{308}urce"] {
            let path = parent.join(alternate);
            if fs::read(&path).is_ok_and(|data| data == b"replacement") {
                assert!(matches!(
                    HttpNamespaceProbe::probe(&[path], None, &snapshot),
                    Err(NamespaceConflict::ProtectedEntry)
                ));
            }
        }
        let first = HttpNamespaceProbe::probe(&[parent.join("first")], None, &snapshot).unwrap();
        let second = HttpNamespaceProbe::probe(&[parent.join("second")], None, &snapshot).unwrap();
        let owner = namespace.reserve_http(&first).unwrap();
        assert!(matches!(
            namespace.reserve_http(&second),
            Err(NamespaceConflict::ProtectionChanged)
        ));
        let second = HttpNamespaceProbe::probe(
            &[parent.join("second")],
            None,
            &namespace.protection_snapshot(),
        )
        .unwrap();
        let other = namespace.reserve_http(&second).unwrap();
        assert!(matches!(
            namespace.reserve_http(&first),
            Err(NamespaceConflict::Busy)
        ));
        namespace.release_http(other);
        assert!(matches!(
            namespace.reserve_http(&first),
            Err(NamespaceConflict::Busy)
        ));
        namespace.release_http(owner);
        assert!(namespace.reserve_http(&first).is_ok());
    }

    #[test]
    fn absent_http_names_reserve_filesystem_aliases_and_allow_disjoint_writers() {
        let root = Root::new();
        let mut misses = Vec::new();
        for (first, second) in [
            ("Ascii", "ascii"),
            ("Café", "Cafe\u{301}"),
            ("École", "école"),
        ] {
            for nested in [false, true] {
                let left = root.0.join(first);
                let right = root.0.join(second);
                let (a, b) = if nested {
                    fs::create_dir_all(left.join("sub")).unwrap();
                    (left.join("sub/output"), right.join("SUB/OUTPUT"))
                } else {
                    (left.clone(), right)
                };
                fs::write(&a, b"equivalence probe").unwrap();
                let equivalent = fs::read(&b).is_ok_and(|data| data == b"equivalence probe");
                if nested {
                    fs::remove_dir_all(&left).unwrap();
                } else {
                    fs::remove_file(&a).unwrap();
                }
                if !equivalent {
                    continue;
                }
                let mut namespace = DownloadNamespace::new(Default::default(), Default::default());
                let initial =
                    HttpNamespaceProbe::probe(&[a], None, &namespace.protection_snapshot())
                        .unwrap();
                let lease = namespace.reserve_http(&initial).unwrap();
                let current = namespace.protection_snapshot();
                let alias = HttpNamespaceProbe::probe(&[b], None, &current).unwrap();
                match namespace.reserve_http(&alias) {
                    Err(NamespaceConflict::Busy) => {}
                    Err(error) => misses.push((first, second, nested, error.to_string())),
                    Ok(missed) => {
                        misses.push((first, second, nested, "admitted".into()));
                        namespace.release_http(missed);
                    }
                }
                let distinct = HttpNamespaceProbe::probe(
                    &[root.0.join("other")],
                    None,
                    &namespace.protection_snapshot(),
                )
                .unwrap();
                let peer = namespace.reserve_http(&distinct).unwrap();
                namespace.release_http(peer);
                namespace.release_http(lease);
            }
        }
        assert!(
            misses.is_empty(),
            "filesystem-equivalent names must return Busy: {misses:?}"
        );
    }

    #[test]
    fn prepared_parent_and_retained_entries_have_distinct_lifetimes() {
        let root = Root::new();
        let parent = root.0.join("downloads");
        fs::create_dir(&parent).unwrap();
        let (catalog, operation) =
            fixture::prepare(&root.0.join("state.db"), &parent.join("final"), "source");
        fs::rename(parent.join("source"), parent.join("final")).unwrap();
        let parent_id = FtpNamespaceIdentity::of_directory(&File::open(&parent).unwrap()).unwrap();
        let mut namespace = DownloadNamespace::new(catalog, Default::default());
        let snapshot = namespace.protection_snapshot();
        let probe = HttpNamespaceProbe::probe(&[parent.join("other")], None, &snapshot).unwrap();
        let ftp = namespace
            .reserve_ftp_parent(&parent_id, &operation)
            .unwrap();
        let later = namespace
            .reserve_ftp_parent(&parent_id, "another publication")
            .expect("two pending operations can share one physical parent");
        namespace.activate_ftp_parent(&ftp).unwrap();
        assert!(matches!(
            namespace.activate_ftp_parent(&later),
            Err(NamespaceConflict::Busy)
        ));
        namespace.release_ftp_parent(ftp);
        namespace.activate_ftp_parent(&later).unwrap();
        namespace.release_ftp_parent(later);
        assert!(matches!(
            namespace.reserve_http(&probe),
            Err(NamespaceConflict::PreparedParent)
        ));
        namespace.end_prepared_parent_exclusion(&operation);
        assert!(matches!(
            namespace.reserve_http(&probe),
            Err(NamespaceConflict::ProtectionChanged)
        ));
        let writer = namespace
            .reserve_ftp_parent(&parent_id, "active writer")
            .unwrap();
        namespace.activate_ftp_parent(&writer).unwrap();
        let snapshot = namespace.protection_snapshot();
        let probe = HttpNamespaceProbe::probe(&[parent.join("other")], None, &snapshot).unwrap();
        assert!(matches!(
            namespace.reserve_http(&probe),
            Err(NamespaceConflict::Busy)
        ));
        namespace.release_ftp_parent(writer);
        assert!(namespace.reserve_http(&probe).is_ok());
        assert!(HttpNamespaceProbe::probe(&[parent.join("final")], None, &snapshot).is_err());
    }
    #[test]
    fn legacy_remove_cannot_retarget_identical_same_id_recreation() {
        use crate::*;
        use nexum_core::nexum_storage::TaskRepository;
        use serde_json::json;
        let root = Root::new();
        let data = root.0.join("data");
        fs::create_dir(&data).unwrap();
        let opened = open_core(&data, BandwidthPolicyKind::Unlimited).unwrap();
        let state = Arc::new(Mutex::new(ServerState {
            origins: origin_credentials::Coordinator::production(&opened.core.repository).unwrap(),
            core: opened.core,
            namespace: opened.namespace,
            ftp: opened.ftp,
            completed_cleanup: opened.completed_cleanup,
            pending_completions: opened.pending_completions,
            active_http: HashMap::new(),
            stopped_http: HashMap::new(),
            worker_leases: HashMap::new(),
            queued_namespace_errors: HashMap::new(),
            reconcile_completion: reconcile_http_transfer,
            _data_dir_lock: lock_data_dir(&data).unwrap(),
            data_dir: data,
            events: EventHub::default(),
            authentication: AuthenticationConfig {
                required: false,
                credential: None,
            },
            rate_limiter: None,
            inspections: Arc::new(torrent_inspection::Inspector::new().unwrap()),
        }));
        let destination = root.0.join("destination");
        let id = TaskId::from("reused");
        let create = RpcRequest::new(
            1,
            "task.create",
            Some(
                json!({"id":"reused","source":"http://127.0.0.1:1/unused","destination":destination}),
            ),
        );
        let remove = RpcRequest::new(2, "task.remove", Some(json!({"id":"reused"})));
        let typed = RpcRequest::new(
            3,
            "task.create_transfer",
            Some(
                json!({"version":1,"id":"reused","destination":destination,"source":{"kind":"ftp","source_url":"ftp://example.org/file","security":"plain","authentication":{"kind":"anonymous"}}}),
            ),
        );
        assert!(
            dispatch_server_request(&state, &create)
                .unwrap()
                .is_success()
        );
        let original = state
            .lock()
            .unwrap()
            .core
            .repository
            .get(&id)
            .unwrap()
            .unwrap();
        let mutation = begin_legacy_http_mutation(&mut state.lock().unwrap(), &id).unwrap();
        let partial = resumable_partial_path(&destination);
        fs::write(&partial, b"old staging").unwrap();
        // The overlapping remove loses admission while the first owns this incarnation.
        assert!(
            dispatch_server_request(&state, &remove)
                .unwrap()
                .error
                .unwrap()
                .message
                .contains("busy")
        );
        let (deleted, observed_delete) = mpsc::sync_channel(0);
        let (release, await_release) = mpsc::sync_channel(0);
        let worker_state = state.clone();
        let removal = std::thread::spawn(move || {
            remove_legacy_http_with_cleanup(
                &worker_state,
                &remove,
                mutation,
                |task, context, path| {
                    deleted.send(()).unwrap();
                    await_release.recv_timeout(Duration::from_secs(5)).unwrap();
                    cleanup_removed_http(task, context, path)
                },
            )
            .unwrap()
        });
        observed_delete
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(
            state
                .lock()
                .unwrap()
                .core
                .repository
                .get(&id)
                .unwrap()
                .is_none()
        );
        for request in [&create, &typed] {
            let error = dispatch_server_request(&state, request)
                .unwrap()
                .error
                .unwrap();
            assert!(error.message.contains("busy"), "{error:?}");
        }
        assert_eq!(fs::read(&partial).unwrap(), b"old staging");
        release.send(()).unwrap();
        assert!(removal.join().unwrap().is_success());
        assert!(!partial.exists());
        assert!(
            dispatch_server_request(&state, &create)
                .unwrap()
                .is_success()
        );
        fs::write(&partial, b"new staging").unwrap();
        assert_eq!(
            state.lock().unwrap().core.repository.get(&id).unwrap(),
            Some(original)
        );
        assert_eq!(fs::read(&partial).unwrap(), b"new staging");
    }
}

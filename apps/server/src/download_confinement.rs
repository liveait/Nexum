//! Server-side download directory confinement (ADR 0009).
//!
//! The allowed-directory set and the managed default download directory are
//! Server configuration; clients cannot declare them. Unconfigured (neither
//! the config key nor the environment variable) confines downloads outside
//! the data directory to the managed default directory; an explicitly empty
//! list closes them entirely.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};

use crate::ServerConfig;

/// Platform path-list separator for `NEXUM_ALLOWED_SAVE_DIRS` entries.
#[cfg(not(windows))]
pub const PATH_LIST_SEPARATOR: char = ':';
#[cfg(windows)]
pub const PATH_LIST_SEPARATOR: char = ';';

pub const ALLOWED_SAVE_DIRS_ENV: &str = "NEXUM_ALLOWED_SAVE_DIRS";
pub const DOWNLOAD_DIR_ENV: &str = "NEXUM_DOWNLOAD_DIR";

/// Filesystem name-length cap for bare-filename destinations, matching the
/// Desktop allocation validator.
pub const BARE_FILE_NAME_MAX_BYTES: usize = 255;

/// Name-allocation ceiling, matching the Desktop allocator.
const MAX_NAME_ATTEMPTS: usize = 10_000;

/// Splits a configured path list; empty segments carry no directory.
pub fn split_path_list(value: &str) -> Vec<PathBuf> {
    value
        .split(PATH_LIST_SEPARATOR)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Why a download destination was rejected. Displayed messages are static and
/// never reflect the submitted value; `ParentUnresolvable` keeps the
/// filesystem detail for internal diagnostics only.
#[derive(Debug)]
pub enum DestinationRejection {
    NotAFileName,
    NoParent,
    ParentUnresolvable(std::io::Error),
    InsideDataDir,
    OutsideAllowedDirs,
    NonUtf8,
}

impl fmt::Display for DestinationRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAFileName => formatter.write_str("download destination must name a file"),
            Self::NoParent => formatter.write_str("download destination has no parent"),
            Self::ParentUnresolvable(error) => write!(formatter, "{error}"),
            Self::InsideDataDir => formatter
                .write_str("download destination cannot be inside the server data directory"),
            Self::OutsideAllowedDirs => {
                formatter.write_str("download destination is outside the allowed save directories")
            }
            Self::NonUtf8 => formatter.write_str("download destination path must be valid UTF-8"),
        }
    }
}

impl std::error::Error for DestinationRejection {}

/// The effective directory policy resolved once at startup.
#[derive(Clone, Debug)]
pub struct DownloadConfinement {
    /// `None` = unconfigured (confined to `default_dir`); `Some` = allow
    /// list, where an empty list is the explicit "closed" state.
    allowed: Option<Vec<PathBuf>>,
    /// Canonicalized managed default download directory when it was usable
    /// at startup (`None` when missing or unwritable; startup warned).
    default_dir: Option<PathBuf>,
}

impl DownloadConfinement {
    /// Resolves the policy from configuration and the environment. An invalid
    /// allow-list entry fails startup (fail-fast); a missing or unwritable
    /// default directory only warns, because absolute destinations inside a
    /// configured allow list remain usable.
    pub fn resolve(config: &ServerConfig) -> Result<Self, String> {
        Self::resolve_from(
            config,
            std::env::var(ALLOWED_SAVE_DIRS_ENV).ok(),
            std::env::var_os(DOWNLOAD_DIR_ENV),
            std::env::var_os("HOME"),
        )
    }

    fn resolve_from(
        config: &ServerConfig,
        allowed_env: Option<String>,
        download_env: Option<OsString>,
        home: Option<OsString>,
    ) -> Result<Self, String> {
        // The config key wins when present; the environment distinguishes
        // unset (unconfigured) from empty (explicitly closed).
        let configured = match config.allowed_save_dirs.as_ref() {
            Some(list) => Some(list.clone()),
            None => allowed_env.map(|value| split_path_list(&value)),
        };
        let mut allowed = Vec::new();
        if let Some(entries) = &configured {
            for entry in entries {
                let metadata = std::fs::metadata(entry).map_err(|_| {
                    format!(
                        "allowed_save_dirs entry is not an existing directory: {}",
                        entry.display()
                    )
                })?;
                if !metadata.is_dir() {
                    return Err(format!(
                        "allowed_save_dirs entry is not a directory: {}",
                        entry.display()
                    ));
                }
                allowed.push(std::fs::canonicalize(entry).map_err(|_| {
                    format!(
                        "allowed_save_dirs entry cannot be resolved: {}",
                        entry.display()
                    )
                })?);
            }
        }
        let default_dir = resolve_default_download_dir(config, download_env, home);
        match &configured {
            None => eprintln!(
                "warning: no allowed save directories are configured; downloads outside the data directory are confined to the managed default download directory{}",
                default_dir
                    .as_ref()
                    .map(|dir| format!(" {}", dir.display()))
                    .unwrap_or_else(|| " (unavailable)".to_owned()),
            ),
            Some(entries) if entries.is_empty() => eprintln!(
                "note: allowed save directories are explicitly empty; downloads outside the data directory are disabled"
            ),
            Some(_) => {}
        }
        Ok(Self {
            allowed: configured.map(|_| allowed),
            default_dir,
        })
    }

    /// Whether a resolved download path is inside the effective policy.
    pub fn allows(&self, path: &Path) -> bool {
        match &self.allowed {
            Some(dirs) => dirs.iter().any(|dir| path.starts_with(dir)),
            None => self
                .default_dir
                .as_ref()
                .is_some_and(|dir| path.starts_with(dir)),
        }
    }

    pub fn default_dir(&self) -> Option<&Path> {
        self.default_dir.as_deref()
    }

    /// Roots covered by the startup orphan partial scan: the allow list when
    /// one is configured, otherwise the managed default directory. An
    /// explicitly empty allow list yields no roots — downloads outside the
    /// data directory are disabled, so there is nothing to scan.
    ///
    /// Exact duplicates are collapsed, and a root nested inside another is
    /// dropped: walking both would report every orphan below the nested one
    /// twice and consume the shared entry budget twice as fast. Roots are
    /// canonicalized existing directories, so component-wise `starts_with`
    /// decides containment correctly.
    pub fn scan_roots(&self) -> Vec<PathBuf> {
        let configured: Vec<PathBuf> = match &self.allowed {
            Some(dirs) => dirs.clone(),
            None => self.default_dir.iter().cloned().collect(),
        };
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in &configured {
            let covered_by_another = configured
                .iter()
                .any(|other| *root != *other && root.starts_with(other));
            if !covered_by_another && !roots.contains(root) {
                roots.push(root.clone());
            }
        }
        roots
    }
}

#[cfg(test)]
impl DownloadConfinement {
    /// Test constructor with an explicit allow list and default directory,
    /// canonicalized like the startup resolver; no environment input and no
    /// startup diagnostics.
    pub fn for_test(allowed: Option<Vec<PathBuf>>, default_dir: Option<PathBuf>) -> Self {
        fn canonical(path: PathBuf) -> PathBuf {
            std::fs::canonicalize(&path).unwrap_or(path)
        }
        Self {
            allowed: allowed.map(|dirs| dirs.into_iter().map(canonical).collect()),
            default_dir: default_dir.map(canonical),
        }
    }
}

fn resolve_default_download_dir(
    config: &ServerConfig,
    download_env: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let configured = config
        .download_dir
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
        .cloned()
        .or_else(|| {
            download_env
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| home.map(|home| PathBuf::from(home).join("Downloads")))?;
    let canonical = match std::fs::canonicalize(&configured) {
        Ok(canonical) => canonical,
        Err(error) => {
            eprintln!(
                "warning: managed default download directory is unavailable ({}): {error}",
                configured.display()
            );
            return None;
        }
    };
    if !canonical.is_dir() {
        eprintln!(
            "warning: managed default download directory is not a directory: {}",
            canonical.display()
        );
        return None;
    }
    if !directory_is_writable(&canonical) {
        eprintln!(
            "warning: managed default download directory is not writable: {}",
            canonical.display()
        );
        return None;
    }
    Some(canonical)
}

/// Probes the real write permission without keeping anything behind, matching
/// the Desktop folder check.
fn directory_is_writable(directory: &Path) -> bool {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let probe = directory.join(format!(".nexum-write-check-{}-{stamp}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Recognizes a bare file name: one normal component with no parent, no
/// separators anywhere, and not `.` or `..`. Anything else (absolute paths,
/// relative parents, trailing separators) is handled as a path destination.
pub fn parse_bare_file_name(destination: &str) -> Option<&str> {
    if destination.is_empty()
        || destination.contains(['/', '\\'])
        || matches!(destination, "." | "..")
    {
        return None;
    }
    let path = Path::new(destination);
    let mut components = path.components();
    // Two `next()` calls: the component must be the only one.
    match (components.next(), components.next(), path.parent()) {
        (Some(Component::Normal(name)), None, Some(parent))
            if parent.as_os_str().is_empty() && name.to_str() == Some(destination) =>
        {
            name.to_str()
        }
        _ => None,
    }
}

/// Collects every path an existing task destination (raw and canonicalized)
/// already occupies, including its resumable partial and sidecar, using the
/// same naming the engine and the Desktop allocator produce.
pub fn reserved_paths(destinations: &[String]) -> HashSet<PathBuf> {
    let mut reserved = HashSet::new();
    for destination in destinations {
        let path = PathBuf::from(destination);
        let canonical = canonical_sibling(&path).unwrap_or_else(|| path.clone());
        for candidate in [path, canonical] {
            insert_name_variants(&mut reserved, &candidate);
        }
    }
    reserved
}

fn canonical_sibling(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let canonical = parent.canonicalize().ok()?;
    Some(canonical.join(path.file_name()?))
}

fn insert_name_variants(reserved: &mut HashSet<PathBuf>, path: &Path) {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    reserved.insert(path.to_path_buf());
    reserved.insert(path.with_file_name(format!(".{file_name}.nexum.part")));
    reserved.insert(path.with_file_name(format!(".{file_name}.nexum.part.json")));
}

/// Allocates a collision-free name inside `directory` with Desktop-parity
/// ` (n)` suffixing, skipping names reserved by existing tasks and names
/// already present on disk (including partials and sidecars).
pub fn allocate_unique_name(
    directory: &Path,
    file_name: &str,
    reserved: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let name = Path::new(file_name);
    let stem = name
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file_name);
    let extension = name
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    for index in 0..MAX_NAME_ATTEMPTS {
        let candidate_name = if index == 0 {
            file_name.to_owned()
        } else {
            format!("{stem} ({index}){extension}")
        };
        if candidate_name.len() > BARE_FILE_NAME_MAX_BYTES {
            continue;
        }
        let candidate = directory.join(&candidate_name);
        if name_is_occupied(&candidate, reserved) {
            continue;
        }
        return Some(candidate);
    }
    None
}

fn name_is_occupied(candidate: &Path, reserved: &HashSet<PathBuf>) -> bool {
    let Some(file_name) = candidate.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let partial = candidate.with_file_name(format!(".{file_name}.nexum.part"));
    let metadata = candidate.with_file_name(format!(".{file_name}.nexum.part.json"));
    let paths: [&Path; 3] = [candidate, partial.as_path(), metadata.as_path()];
    paths
        .iter()
        .any(|path| reserved.contains(*path) || std::fs::symlink_metadata(path).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with(allowed: Option<Vec<PathBuf>>, download: Option<PathBuf>) -> ServerConfig {
        ServerConfig {
            allowed_save_dirs: allowed,
            download_dir: download,
            ..ServerConfig::default()
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "nexum-confinement-test-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn split_path_list_drops_empty_segments_and_trims() {
        assert_eq!(
            split_path_list(&format!(" /tmp/a {} /tmp/b ", PATH_LIST_SEPARATOR)),
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert!(split_path_list("").is_empty());
        assert!(
            split_path_list(&format!("{}{}", PATH_LIST_SEPARATOR, PATH_LIST_SEPARATOR)).is_empty()
        );
    }

    #[test]
    fn unconfigured_default_and_empty_env_distinguish_three_states() {
        let dir = temp_dir("states");
        let unconfigured =
            DownloadConfinement::resolve_from(&config_with(None, None), None, None, None).unwrap();
        assert!(unconfigured.allowed.is_none());
        let closed = DownloadConfinement::resolve_from(
            &config_with(None, None),
            Some(String::new()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(closed.allowed, Some(Vec::new()));
        let listed = DownloadConfinement::resolve_from(
            &config_with(None, None),
            Some(format!("{}{}", dir.display(), PATH_LIST_SEPARATOR)),
            None,
            None,
        )
        .unwrap();
        assert_eq!(listed.allowed, Some(vec![dir.canonicalize().unwrap()]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_key_wins_over_environment() {
        let dir = temp_dir("config-wins");
        let canonical = dir.canonicalize().unwrap();
        let confinement = DownloadConfinement::resolve_from(
            &config_with(Some(vec![dir.clone()]), None),
            Some("/nonexistent-env-dir".to_owned()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(confinement.allowed, Some(vec![canonical]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_allow_list_entries_fail_startup() {
        let dir = temp_dir("invalid");
        let file = dir.join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let missing = dir.join("missing");
        let error = DownloadConfinement::resolve_from(
            &config_with(Some(vec![missing.clone()]), None),
            None,
            None,
            None,
        )
        .err()
        .unwrap();
        assert!(error.contains("allowed_save_dirs entry"), "{error}");
        let error = DownloadConfinement::resolve_from(
            &config_with(Some(vec![file.clone()]), None),
            None,
            None,
            None,
        )
        .err()
        .unwrap();
        assert!(error.contains("allowed_save_dirs entry"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_default_directory_warns_and_becomes_unavailable() {
        let dir = temp_dir("missing-default");
        let confinement = DownloadConfinement::resolve_from(
            &config_with(None, None),
            None,
            None,
            Some(dir.join("home").into_os_string()),
        )
        .unwrap();
        assert!(confinement.default_dir().is_none());
        // Unconfigured with an unavailable default closes everything outside data.
        assert!(!confinement.allows(Path::new("/tmp/anything")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writable_default_directory_is_usable() {
        let dir = temp_dir("writable-default");
        let home = dir.join("home");
        std::fs::create_dir(&home).unwrap();
        let downloads = home.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        let confinement = DownloadConfinement::resolve_from(
            &config_with(None, None),
            None,
            None,
            Some(home.into_os_string()),
        )
        .unwrap();
        assert_eq!(
            confinement.default_dir(),
            Some(downloads.canonicalize().unwrap().as_path())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn allows_follows_the_effective_mode() {
        let dir = temp_dir("allows");
        let canonical = dir.canonicalize().unwrap();
        let listed = DownloadConfinement::resolve_from(
            &config_with(Some(vec![dir.clone()]), None),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(listed.allows(&canonical.join("x.bin")));
        assert!(!listed.allows(&canonical.parent().unwrap().join("sibling.bin")));
        let closed =
            DownloadConfinement::resolve_from(&config_with(Some(vec![]), None), None, None, None)
                .unwrap();
        assert!(!closed.allows(&canonical.join("x.bin")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bare_file_name_recognition_matrix() {
        assert_eq!(parse_bare_file_name("report.zip"), Some("report.zip"));
        assert_eq!(parse_bare_file_name(".hidden"), Some(".hidden"));
        assert_eq!(parse_bare_file_name("报告.zip"), Some("报告.zip"));
        assert_eq!(parse_bare_file_name(""), None);
        assert_eq!(parse_bare_file_name("."), None);
        assert_eq!(parse_bare_file_name(".."), None);
        assert_eq!(parse_bare_file_name("/tmp/report.zip"), None);
        assert_eq!(parse_bare_file_name("dir/report.zip"), None);
        assert_eq!(parse_bare_file_name("./report.zip"), None);
        assert_eq!(parse_bare_file_name("report.zip/"), None);
        assert_eq!(parse_bare_file_name("dir\\report.zip"), None);
        assert_eq!(parse_bare_file_name("report.zip "), Some("report.zip "));
    }

    #[test]
    fn allocate_unique_name_skips_disk_and_reserved_names() {
        let dir = temp_dir("allocate");
        let reserved = HashSet::new();
        assert_eq!(
            allocate_unique_name(&dir, "report.zip", &reserved),
            Some(dir.join("report.zip"))
        );
        std::fs::write(dir.join("report.zip"), b"x").unwrap();
        assert_eq!(
            allocate_unique_name(&dir, "report.zip", &reserved),
            Some(dir.join("report (1).zip"))
        );
        // A resumable partial blocks its candidate name as well.
        std::fs::write(dir.join(".report (1).zip.nexum.part"), b"x").unwrap();
        assert_eq!(
            allocate_unique_name(&dir, "report.zip", &reserved),
            Some(dir.join("report (2).zip"))
        );
        // Existing tasks reserve their names even when nothing is on disk.
        let mut reserved = HashSet::new();
        for name in ["report.zip", "report (1).zip", "report (2).zip"] {
            let path = dir.join(name);
            reserved.insert(path.clone());
            reserved.insert(path.with_file_name(format!(".{name}.nexum.part")));
            reserved.insert(path.with_file_name(format!(".{name}.nexum.part.json")));
        }
        assert_eq!(
            allocate_unique_name(&dir, "report.zip", &reserved),
            Some(dir.join("report (3).zip"))
        );
        // Stems and extensions split like the Desktop allocator.
        let reserved = HashSet::new();
        assert_eq!(
            allocate_unique_name(&dir, "archive.tar.gz", &reserved),
            Some(dir.join("archive.tar.gz"))
        );
        let mut reserved = HashSet::new();
        reserved.insert(dir.join("archive.tar.gz"));
        assert_eq!(
            allocate_unique_name(&dir, "archive.tar.gz", &reserved),
            Some(dir.join("archive.tar (1).gz"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reserved_paths_cover_raw_and_canonical_task_destinations() {
        let dir = temp_dir("reserved");
        std::fs::create_dir(dir.join("sub")).unwrap();
        let destination = dir.join("sub").join("task.bin");
        let reserved = reserved_paths(&[destination.to_string_lossy().into_owned()]);
        assert!(reserved.contains(&destination));
        assert!(reserved.contains(&destination.with_file_name(".task.bin.nexum.part")));
        assert!(reserved.contains(&destination.with_file_name(".task.bin.nexum.part.json")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejection_messages_are_static() {
        assert_eq!(
            DestinationRejection::OutsideAllowedDirs.to_string(),
            "download destination is outside the allowed save directories"
        );
        assert_eq!(
            DestinationRejection::InsideDataDir.to_string(),
            "download destination cannot be inside the server data directory"
        );
    }

    #[test]
    fn scan_roots_follow_the_policy_states() {
        let first = temp_dir("roots-one");
        let second = temp_dir("roots-two");
        let default = temp_dir("roots-default");
        // for_test canonicalizes like the startup resolver, so compare
        // against canonicalized expectations.
        let canonical = |path: &std::path::Path| {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        };

        let allowed =
            DownloadConfinement::for_test(Some(vec![first.clone(), second.clone()]), None);
        assert_eq!(
            allowed.scan_roots(),
            vec![canonical(&first), canonical(&second)]
        );

        let fallback = DownloadConfinement::for_test(None, Some(default.clone()));
        assert_eq!(fallback.scan_roots(), vec![canonical(&default)]);

        let closed = DownloadConfinement::for_test(Some(Vec::new()), Some(default.clone()));
        assert!(closed.scan_roots().is_empty());

        let unconfigured = DownloadConfinement::for_test(None, None);
        assert!(unconfigured.scan_roots().is_empty());

        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
        std::fs::remove_dir_all(&default).unwrap();
    }

    #[test]
    fn scan_roots_collapse_duplicates_and_nested_roots() {
        let base = temp_dir("roots-base");
        // The nested directory must exist: for_test canonicalizes, and the
        // containment check needs canonical forms on both sides.
        let nested = base.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let canonical_base = std::fs::canonicalize(&base).unwrap();

        // Child first, then parent, then an exact duplicate of the parent:
        // only the outermost root survives, regardless of list order.
        let confinement = DownloadConfinement::for_test(
            Some(vec![
                nested.clone(),
                canonical_base.clone(),
                canonical_base.clone(),
            ]),
            None,
        );
        assert_eq!(confinement.scan_roots(), vec![canonical_base.clone()]);

        // Independent roots are both kept.
        let other = temp_dir("roots-other");
        let canonical_other = std::fs::canonicalize(&other).unwrap();
        let independent = DownloadConfinement::for_test(
            Some(vec![canonical_base.clone(), canonical_other.clone()]),
            None,
        );
        assert_eq!(
            independent.scan_roots(),
            vec![canonical_base, canonical_other]
        );

        std::fs::remove_dir_all(&base).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }
}

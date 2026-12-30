//! Startup discovery of orphaned resumable partial files (D#14).
//!
//! Downloads write a `.{name}.nexum.part` file next to their destination,
//! with a `.json` sidecar beside it. Recovery is row-driven, so a partial
//! whose task row is gone — cleanup crashed midway, the row was removed by
//! other means, an older installation left it behind — is never visited
//! again. This module scans the allowed save directories once per startup
//! and only reports: deleting orphans is left to a later design with
//! identity verification, so nothing here removes, moves, or rewrites a
//! file. The scan is bounded (depth, entries, reported orphans), never
//! follows symlinked directories, runs on its own thread after the serving
//! point is available (the Motrix #2631 ordering), and its failure cannot
//! block startup.
//!
//! A sidecar without its partial is not reported: partials and sidecars are
//! removed together on completion, and a leftover sidecar alone carries no
//! recoverable data.
//!
//! Two known limits, both inherited by the future cleanup design:
//! - "Orphan" means no task row in *this* server's database. Two servers
//!   sharing a save directory would see each other's in-flight partials;
//!   only identity verification can tell those apart for real.
//! - The walk covers everything under the roots, the server data directory
//!   included (a partial cannot legitimately live there, since destinations
//!   inside it are rejected, but its entries consume the shared budget).

use nexum_core::nexum_engine::resumable_metadata_path;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const PART_PREFIX: char = '.';
const PART_SUFFIX: &str = ".nexum.part";

/// Caps that keep discovery bounded: a pathological tree cannot turn the
/// scan into a stall. `max_depth` is the number of directory levels whose
/// contents are visited, counting the root as the first level. Partials
/// below the depth limit are simply not reported; unlike the entry and
/// report caps, that miss does not set `truncated` — almost every real
/// tree has something one level deeper, so flagging it would make the
/// marker meaningless.
#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_reported: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_entries: 10_000,
            max_reported: 20,
        }
    }
}

/// What one scan found. `truncated` marks a report stopped early by a cap,
/// so its orphan list is partial by design.
#[derive(Debug, Default)]
pub struct OrphanScanReport {
    pub orphans: Vec<PathBuf>,
    pub orphan_sidecars: usize,
    pub entries_seen: usize,
    pub truncated: bool,
    pub errors: Vec<String>,
}

impl OrphanScanReport {
    /// True when the scan has nothing worth printing.
    pub fn is_quiet(&self) -> bool {
        self.orphans.is_empty() && self.errors.is_empty()
    }
}

/// Scans `roots` for `.{name}.nexum.part` files whose destination
/// `parent/name` is absent from `destinations` (the stored task destination
/// strings). Read-only by construction: the only filesystem calls are the
/// directory walk and a metadata probe for the sidecar count.
pub fn scan_orphan_partials(
    roots: &[PathBuf],
    destinations: &HashSet<String>,
    limits: &ScanLimits,
) -> OrphanScanReport {
    let mut report = OrphanScanReport::default();
    for root in roots {
        walk(root, 0, destinations, limits, &mut report);
    }
    report
}

fn walk(
    dir: &Path,
    depth: usize,
    destinations: &HashSet<String>,
    limits: &ScanLimits,
    report: &mut OrphanScanReport,
) {
    if report.truncated {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            report.errors.push(format!("{}: {error}", dir.display()));
            return;
        }
    };
    for entry in entries {
        if report.truncated {
            break;
        }
        report.entries_seen += 1;
        if report.entries_seen > limits.max_entries {
            report.truncated = true;
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.errors.push(format!("{}: {error}", dir.display()));
                continue;
            }
        };
        // file_type does not follow symlinks, so a symlinked directory is
        // neither recursed into nor looped through, and a symlinked file is
        // skipped: the walk only inspects real files.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            if depth + 1 >= limits.max_depth {
                continue;
            }
            walk(&path, depth + 1, destinations, limits, report);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Some(file_name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Some(part_name) = file_name
            .strip_prefix(PART_PREFIX)
            .and_then(|name| name.strip_suffix(PART_SUFFIX))
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let Some(parent) = path.parent() else {
            continue;
        };
        let destination = parent.join(part_name);
        if destinations.contains(destination.to_string_lossy().as_ref()) {
            continue;
        }
        if report.orphans.len() >= limits.max_reported {
            report.truncated = true;
            break;
        }
        if std::fs::metadata(resumable_metadata_path(&path)).is_ok() {
            report.orphan_sidecars += 1;
        }
        report.orphans.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TREE: AtomicU64 = AtomicU64::new(0);

    /// A canonicalized temp tree, removed on drop even when an assert fails.
    struct TempTree(PathBuf);

    impl TempTree {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "nexum-orphan-scan-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT_TREE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            // macOS temp paths go through a symlink; canonicalize so the
            // scanned paths match the stored-destination form exactly.
            let root = std::fs::canonicalize(root).unwrap();
            Self(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, contents).unwrap();
            path
        }

        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir(&path).unwrap();
            path
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn destinations(paths: &[&Path]) -> HashSet<String> {
        paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn an_orphan_partial_is_reported_and_left_on_disk() {
        let tree = TempTree::new();
        let orphan = tree.write(".gone.nexum.part", "partial bytes");
        tree.write(".gone.nexum.part.json", "{}");
        let owned = tree.write(".kept.nexum.part", "partial bytes");
        let owned_destination = tree.path().join("kept");
        let report = scan_orphan_partials(
            &[tree.path().to_owned()],
            &destinations(&[&owned_destination]),
            &ScanLimits::default(),
        );
        assert_eq!(report.orphans, vec![orphan.clone()]);
        assert_eq!(report.orphan_sidecars, 1);
        assert!(!report.truncated);
        assert!(report.errors.is_empty());
        // Report-only: nothing was deleted, moved, or rewritten.
        assert_eq!(std::fs::read(&orphan).unwrap(), b"partial bytes");
        assert!(tree.path().join(".gone.nexum.part.json").exists());
        assert!(owned.exists());
    }

    #[test]
    fn destinations_match_by_full_path_not_file_name() {
        let tree = TempTree::new();
        let sub = tree.dir("sub");
        let orphan = tree.write(".dup.nexum.part", "x");
        let protected = sub.join(".dup.nexum.part");
        std::fs::write(&protected, "x").unwrap();
        // A row for sub/dup must not shield root/.dup.nexum.part.
        let report = scan_orphan_partials(
            &[tree.path().to_owned()],
            &destinations(&[&sub.join("dup")]),
            &ScanLimits::default(),
        );
        assert_eq!(report.orphans, vec![orphan]);
    }

    #[test]
    fn the_walk_stops_at_the_depth_limit() {
        let tree = TempTree::new();
        tree.write(".one.nexum.part", "x");
        let level_one = tree.dir("one");
        std::fs::write(level_one.join(".two.nexum.part"), b"x").unwrap();
        let level_two = level_one.join("two");
        std::fs::create_dir(&level_two).unwrap();
        std::fs::write(level_two.join(".three.nexum.part"), b"x").unwrap();
        let level_three = level_two.join("three");
        std::fs::create_dir(&level_three).unwrap();
        std::fs::write(level_three.join(".four.nexum.part"), b"x").unwrap();

        let limits = ScanLimits {
            max_depth: 3,
            ..ScanLimits::default()
        };
        let mut report = scan_orphan_partials(&[tree.path().to_owned()], &HashSet::new(), &limits);
        report.orphans.sort();
        let names: Vec<_> = report
            .orphans
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // max_depth 3 visits the root and two directory levels below it;
        // ".four" sits one level deeper and must stay unvisited.
        assert_eq!(
            names,
            vec![
                ".one.nexum.part".to_owned(),
                ".two.nexum.part".to_owned(),
                ".three.nexum.part".to_owned(),
            ]
        );
    }

    #[test]
    fn the_entry_cap_truncates_the_walk() {
        let tree = TempTree::new();
        for index in 0..10 {
            tree.write(&format!("filler-{index}.txt"), "x");
        }
        let limits = ScanLimits {
            max_entries: 4,
            ..ScanLimits::default()
        };
        let report = scan_orphan_partials(&[tree.path().to_owned()], &HashSet::new(), &limits);
        assert!(report.truncated);
        assert_eq!(report.entries_seen, 5);
    }

    #[test]
    fn the_report_cap_truncates_the_orphan_list() {
        let tree = TempTree::new();
        for index in 0..5 {
            tree.write(&format!(".lost-{index}.nexum.part"), "x");
        }
        let limits = ScanLimits {
            max_reported: 2,
            ..ScanLimits::default()
        };
        let report = scan_orphan_partials(&[tree.path().to_owned()], &HashSet::new(), &limits);
        assert!(report.truncated);
        assert_eq!(report.orphans.len(), 2);
    }

    #[test]
    fn an_unreadable_root_is_recorded_not_fatal() {
        let report = scan_orphan_partials(
            &[PathBuf::from("/definitely-not-a-nexum-directory")],
            &HashSet::new(),
            &ScanLimits::default(),
        );
        assert!(report.orphans.is_empty());
        assert!(!report.is_quiet());
        assert_eq!(report.errors.len(), 1);
    }

    #[test]
    fn a_sidecar_without_its_partial_is_not_an_orphan() {
        let tree = TempTree::new();
        tree.write(".ghost.nexum.part.json", "{}");
        let report = scan_orphan_partials(
            &[tree.path().to_owned()],
            &HashSet::new(),
            &ScanLimits::default(),
        );
        assert!(report.is_quiet());
        assert!(tree.path().join(".ghost.nexum.part.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_directory_is_not_followed() {
        let tree = TempTree::new();
        tree.write(".real.nexum.part", "x");
        // A loop through the root must terminate: read_dir does not follow
        // symlinks, so the entry is skipped as neither file nor directory.
        std::os::unix::fs::symlink(tree.path(), tree.path().join("self-link")).unwrap();
        let report = scan_orphan_partials(
            &[tree.path().to_owned()],
            &HashSet::new(),
            &ScanLimits::default(),
        );
        assert_eq!(report.orphans.len(), 1);
        assert_eq!(report.orphans[0].file_name().unwrap(), ".real.nexum.part");
        assert!(!report.truncated);
    }
}

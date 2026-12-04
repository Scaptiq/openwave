//! Bounded filesystem discovery followed by isolated, per-module inspection.
use crate::{ProbeReport, Result, inspect};
use serde::Serialize;
use std::{
    collections::{BTreeSet, VecDeque},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 8;
const MAX_MODULES: usize = 1024;

#[derive(Debug, Serialize)]
pub struct ScanFailure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Inventory {
    pub modules: Vec<PathBuf>,
    pub failures: Vec<ScanFailure>,
}

#[derive(Debug, Default, Serialize)]
pub struct ScanReport {
    pub plugins: Vec<ProbeReport>,
    pub failures: Vec<ScanFailure>,
}

fn failure(failures: &mut Vec<ScanFailure>, path: &Path, error: impl ToString) {
    failures.push(ScanFailure {
        path: path.into(),
        error: error.to_string(),
    });
}

/// Find native VST3 bundle candidates beneath explicit search roots without
/// executing plugin code. Bundle contents are not traversed. Symlinks are
/// resolved and canonical paths deduplicated, including directory cycles.
/// Nonexistent optional search roots are empty, other I/O errors are reported.
pub fn inventory(roots: &[PathBuf]) -> Result<Inventory> {
    let mut result = Inventory::default();
    let mut pending = VecDeque::new();
    let mut visited = BTreeSet::new();
    let mut modules = BTreeSet::new();
    for root in roots {
        match root.canonicalize() {
            Ok(_) => pending.push_back((root.clone(), 0)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failure(&mut result.failures, root, error),
        }
    }
    let mut count = 0;
    while let Some((path, depth)) = pending.pop_front() {
        let bundle_alias = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vst3"));
        // Breadth-first traversal gives overlapping roots their shortest depth.
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                failure(&mut result.failures, &path, error);
                continue;
            }
        };
        if !visited.insert(path.clone()) && !bundle_alias {
            continue;
        }
        count += 1;
        if count > MAX_ENTRIES {
            return Err("plugin search exceeds 10000 entries".into());
        }
        let metadata = match path.symlink_metadata() {
            Ok(value) => value,
            Err(error) => {
                failure(&mut result.failures, &path, error);
                continue;
            }
        };
        if bundle_alias
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("vst3"))
        {
            if metadata.is_file() || metadata.is_dir() {
                modules.insert(path);
                if modules.len() > MAX_MODULES {
                    return Err("plugin search exceeds 1024 modules".into());
                }
            }
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        if depth >= MAX_DEPTH {
            failure(
                &mut result.failures,
                &path,
                "plugin search depth exceeds 8 directories",
            );
            continue;
        }
        match path.read_dir() {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => pending.push_back((entry.path(), depth + 1)),
                        Err(error) => failure(&mut result.failures, &path, error),
                    }
                    // Bound queued entries as well, even for one huge folder.
                    if pending.len() + count > MAX_ENTRIES {
                        return Err("plugin search exceeds 10000 entries".into());
                    }
                }
            }
            Err(error) => failure(&mut result.failures, &path, error),
        }
    }
    result.modules = modules.into_iter().collect();
    result.failures.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(result)
}

/// Inspect every discovered bundle in a fresh process. One failed/crashed/
/// timed-out module does not prevent later candidates from being inspected.
/// The timeout applies per module; run the whole operation off the UI thread.
pub fn scan(roots: &[PathBuf], probe: &Path, timeout: Duration) -> Result<ScanReport> {
    if timeout.is_zero() || timeout > Duration::from_secs(60) {
        return Err("plugin inspection timeout must be greater than zero and at most 60s".into());
    }
    let probe = probe.canonicalize()?;
    let inventory = inventory(roots)?;
    let mut report = ScanReport {
        plugins: Vec::new(),
        failures: inventory.failures,
    };
    for module in inventory.modules {
        match inspect(&module, &probe, timeout) {
            Ok(plugin) => report.plugins.push(plugin),
            Err(error) => failure(&mut report.failures, &module, error),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_deduplicates_roots_and_does_not_enter_bundles() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Vendor/Effect.vst3/Contents/Nested.vst3"))
            .unwrap();
        std::fs::write(root.path().join("Vendor/Z.vst3"), b"module").unwrap();
        std::fs::write(root.path().join("ignore.dll"), b"not a candidate").unwrap();
        let found = inventory(&[
            root.path().into(),
            root.path().join("Vendor"),
            root.path().join("missing"),
        ])
        .unwrap();
        assert_eq!(found.modules.len(), 2);
        assert!(found.modules[0].ends_with("Vendor/Effect.vst3"));
        assert!(found.modules[1].ends_with("Vendor/Z.vst3"));
        assert!(found.failures.is_empty());
    }

    #[test]
    fn reports_depth_limit_instead_of_silently_truncating_scan() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join("a/b/c/d/e/f/g/h/i/Hidden.vst3");
        std::fs::create_dir_all(deep).unwrap();
        let found = inventory(&[root.path().into()]).unwrap();
        assert!(found.modules.is_empty());
        assert_eq!(found.failures.len(), 1);
        assert!(found.failures[0].error.contains("depth"));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_linked_plugins_without_looping_through_directory_cycles() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("External.vst3")).unwrap();
        std::os::unix::fs::symlink(root.path(), root.path().join("cycle")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("external")).unwrap();
        std::fs::write(outside.path().join("native.so"), b"module").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("native.so"),
            root.path().join("Alias.vst3"),
        )
        .unwrap();
        let found = inventory(&[root.path().into()]).unwrap();
        assert_eq!(
            found.modules,
            vec![
                outside.path().join("External.vst3").canonicalize().unwrap(),
                outside.path().join("native.so").canonicalize().unwrap()
            ]
        );
    }
}

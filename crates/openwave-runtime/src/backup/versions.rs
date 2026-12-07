//! Pre-version-change snapshots. The caller must own the configuration lease
//! and call this before loading, seeding or migrating any configuration store.
use super::{capture_configuration, export_configuration};
use openwave_core::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const MARKER: &str = ".openwave-config-version.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    schema: u32,
    version: String,
}

/// A version change includes downgrade, and the first encounter with existing
/// stores. Never overwrite/delete earlier archives. Publish the new marker only
/// after the archive is durable; failures leave the transition retryable.
pub fn snapshot_before_version(root: &Path, version: &str, now: u64) -> Result<Option<PathBuf>> {
    use rustix::fs::{Mode, OFlags, open};
    if version.is_empty() || version.len() > 128 || version.contains('\0') {
        return Err(OperationError::invalid("Invalid configuration version"));
    }
    let path = root.join(MARKER);
    let previous = match open(
        &path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let file = File::from(fd);
            if !file.metadata()?.is_file() {
                return Err(OperationError::invalid(
                    "Configuration version marker is not a regular file",
                ));
            }
            let mut bytes = Vec::new();
            file.take(1025).read_to_end(&mut bytes)?;
            if bytes.len() > 1024 {
                return Err(OperationError::invalid(
                    "Configuration version marker is too large",
                ));
            }
            let marker: Marker = serde_json::from_slice(&bytes)?;
            if marker.schema != 1
                || marker.version.is_empty()
                || marker.version.len() > 128
                || marker.version.contains('\0')
            {
                return Err(OperationError::invalid(
                    "Unsupported configuration version marker",
                ));
            }
            Some(marker.version)
        }
        Err(rustix::io::Errno::NOENT) => None,
        Err(error) => return Err(super::io_error(error)),
    };
    if previous.as_deref() == Some(version) {
        return Ok(None);
    }
    let current = capture_configuration(root, now)?;
    let has_soundboard = current
        .soundboard
        .as_ref()
        .is_some_and(|soundboard| soundboard.library.is_some());
    let backup = if current.files.values().any(Option::is_some) || has_soundboard {
        let destination = root.join(format!(
            "openwave-before-version-{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        export_configuration(root, &destination, now)?;
        Some(destination)
    } else {
        None
    };
    let marker = Marker {
        schema: 1,
        version: version.into(),
    };
    crate::store::atomic_write(&path, &serde_json::to_vec(&marker)?)?;
    File::open(root)?.sync_all()?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn existing_configuration_is_saved_once_per_version_transition() {
        let root = tempfile::tempdir().unwrap();
        let bytes = br#"{"future":"preserve","outputs":{"personal":"headphones"}}"#;
        fs::write(root.path().join("mixes.json"), bytes).unwrap();
        let first = snapshot_before_version(root.path(), "1.0.0", 10)
            .unwrap()
            .unwrap();
        let archive = super::super::read_archive(&first).unwrap();
        assert_eq!(
            archive.files["mixes.json"],
            Some(serde_json::from_slice(bytes).unwrap())
        );
        assert_eq!(archive.created_unix_seconds, 10);
        assert_eq!(fs::read(root.path().join("mixes.json")).unwrap(), bytes);
        assert!(
            snapshot_before_version(root.path(), "1.0.0", 11)
                .unwrap()
                .is_none()
        );
        let upgrade = snapshot_before_version(root.path(), "2.0.0", 12)
            .unwrap()
            .unwrap();
        let downgrade = snapshot_before_version(root.path(), "1.0.0", 13)
            .unwrap()
            .unwrap();
        assert!(first.exists() && upgrade.exists() && downgrade.exists());
        assert_ne!(first, downgrade);
    }

    #[test]
    fn failed_capture_preserves_previous_version_and_never_rewrites_configuration() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            snapshot_before_version(root.path(), "1.0.0", 1)
                .unwrap()
                .is_none()
        );
        let marker = fs::read(root.path().join(MARKER)).unwrap();
        fs::write(root.path().join("sources.json"), b"{broken").unwrap();
        assert!(snapshot_before_version(root.path(), "2.0.0", 2).is_err());
        assert_eq!(fs::read(root.path().join(MARKER)).unwrap(), marker);
        assert_eq!(
            fs::read(root.path().join("sources.json")).unwrap(),
            b"{broken"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn unsafe_or_corrupt_version_marker_is_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"private contents").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join(MARKER)).unwrap();
        assert!(snapshot_before_version(root.path(), "1.0.0", 1).is_err());
        assert_eq!(fs::read(outside.path()).unwrap(), b"private contents");
        fs::remove_file(root.path().join(MARKER)).unwrap();
        fs::write(root.path().join(MARKER), b"{broken").unwrap();
        assert!(snapshot_before_version(root.path(), "1.0.0", 1).is_err());
        assert_eq!(fs::read(root.path().join(MARKER)).unwrap(), b"{broken");
    }

    #[test]
    fn soundboard_only_configuration_is_snapshotted_with_referenced_media() {
        let root = tempfile::tempdir().unwrap();
        let expected = super::super::soundboard::test_fixture(root.path(), "versioned");
        let saved = snapshot_before_version(root.path(), "2.0.0", 10)
            .unwrap()
            .unwrap();
        let archive = super::super::read_archive(&saved).unwrap();
        assert!(archive.files.values().all(Option::is_none));
        assert_eq!(archive.soundboard, Some(expected));
        assert!(
            snapshot_before_version(root.path(), "2.0.0", 11)
                .unwrap()
                .is_none()
        );
        assert!(saved.exists());
    }
}

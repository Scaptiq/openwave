//! Pre-update and pre-version-change snapshots. Startup holds the configuration
//! lease and backs up before loading, seeding or migrating any store.
use super::{
    capture_from_directory, prepare_archive_bytes, raw_restore::VERSION_MARKER as MARKER, restore,
};
use openwave_core::model::{ErrorCode, OperationError, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MARKER_LIMIT: usize = 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    schema: u32,
    version: String,
}

fn read_marker(directory: &File) -> Result<Option<Vec<u8>>> {
    use rustix::fs::{Mode, OFlags, openat};
    let file = match openat(
        directory,
        MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(super::io_error(error)),
    };
    if !file.metadata()?.is_file() {
        return Err(OperationError::invalid(
            "Configuration version marker is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MARKER_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn marker_version(bytes: &[u8]) -> Result<String> {
    if bytes.len() > MARKER_LIMIT {
        return Err(OperationError::invalid(
            "Configuration version marker is too large",
        ));
    }
    let marker: Marker = serde_json::from_slice(bytes)?;
    if marker.schema != 1 || !valid_version(&marker.version) {
        return Err(OperationError::invalid(
            "Unsupported configuration version marker",
        ));
    }
    Ok(marker.version)
}

fn valid_version(version: &str) -> bool {
    !version.is_empty() && version.len() <= 128 && !version.contains('\0')
}

pub(super) fn marker_bytes_are_invalid(bytes: &[u8]) -> bool {
    marker_version(bytes).is_err()
}

pub(super) fn marker_is_damaged(directory: &File) -> Result<bool> {
    Ok(read_marker(directory)?
        .as_deref()
        .is_some_and(marker_bytes_are_invalid))
}

/// Save the login user's existing configuration before an installation.
/// Startup still owns version detection and recovery of pending restores.
pub fn backup_before_update() -> Result<Option<PathBuf>> {
    crate::process::require_user()?;
    let root = crate::paths::config_dir()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| OperationError::invalid("System clock is before the Unix epoch"))?
        .as_secs();
    snapshot_before_update(&root, now)
}

fn snapshot_before_update(root: &Path, now: u64) -> Result<Option<PathBuf>> {
    let owner = restore::ConfigurationLease::acquire_existing(root).map_err(|error| {
        if error.code == ErrorCode::Busy {
            OperationError::new(ErrorCode::Busy, "Close OpenWave before updating")
        } else {
            error
        }
    })?;
    let Some((_lease, directory)) = owner else {
        return Ok(None);
    };
    restore::require_no_pending_restore(&directory)?;
    snapshot(root, &directory, "openwave-before-update-", now)
}

fn verify_directory(root: &Path, directory: &File) -> Result<()> {
    let current = restore::directory(root)?.metadata()?;
    let held = directory.metadata()?;
    if current.dev() != held.dev() || current.ino() != held.ino() {
        return Err(OperationError::unavailable(
            "Configuration directory changed during backup",
        ));
    }
    Ok(())
}

fn snapshot(root: &Path, directory: &File, prefix: &str, now: u64) -> Result<Option<PathBuf>> {
    let check = || Ok(());
    let current = capture_from_directory(directory, now, &check)?;
    let has_soundboard = current
        .soundboard
        .as_ref()
        .is_some_and(|soundboard| soundboard.library.is_some());
    if current.files.values().all(Option::is_none) && !has_soundboard {
        return Ok(None);
    }
    let bytes = current.encode()?;
    verify_directory(root, directory)?;
    let name = format!("{prefix}{}.json", uuid::Uuid::new_v4().simple());
    let prepared =
        prepare_archive_bytes(directory.try_clone()?, name.clone().into(), &bytes, &check)?;
    verify_directory(root, directory)?;
    prepared.publish()?;
    verify_directory(root, directory)?;
    Ok(Some(root.join(name)))
}

/// A version change includes downgrade, and the first encounter with existing
/// stores. Never overwrite/delete earlier archives. Publish the new marker only
/// after the archive is durable; failures leave the transition retryable.
pub fn snapshot_before_version(root: &Path, version: &str, now: u64) -> Result<Option<PathBuf>> {
    if !valid_version(version) {
        return Err(OperationError::invalid("Invalid configuration version"));
    }
    let path = root.join(MARKER);
    let directory = restore::directory(root)?;
    let previous = read_marker(&directory)?
        .as_deref()
        .map(marker_version)
        .transpose()?;
    if previous.as_deref() == Some(version) {
        return Ok(None);
    }
    let backup = snapshot(root, &directory, "openwave-before-version-", now)?;
    let marker = Marker {
        schema: 1,
        version: version.into(),
    };
    verify_directory(root, &directory)?;
    crate::store::atomic_write(&path, &serde_json::to_vec(&marker)?)?;
    directory.sync_all()?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn before_update_does_not_create_or_seed_an_unused_configuration() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("openwave");
        assert!(snapshot_before_update(&root, 10).unwrap().is_none());
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        fs::write(root.join("unrelated"), b"Keep me").unwrap();
        assert!(snapshot_before_update(&root, 11).unwrap().is_none());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn before_update_requires_the_application_to_release_its_lease() {
        let root = tempfile::tempdir().unwrap();
        let lease = restore::ConfigurationLease::acquire(root.path()).unwrap();
        let error = snapshot_before_update(root.path(), 10).unwrap_err();
        assert_eq!(error.code, ErrorCode::Busy);
        assert!(error.to_string().contains("Close OpenWave"));
        drop(lease);
        assert!(snapshot_before_update(root.path(), 11).unwrap().is_none());
    }

    #[test]
    fn before_update_writes_private_full_archive_and_leaves_startup_marker_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let marker = br#"{"schema":1,"version":"1.0.0"}"#;
        let settings = br#"{"future":"preserve","outputs":{"personal":"headphones"}}"#;
        fs::write(root.path().join(MARKER), marker).unwrap();
        fs::write(root.path().join("mixes.json"), settings).unwrap();
        let media = super::super::soundboard::test_fixture(root.path(), "before-update");
        let saved = snapshot_before_update(root.path(), 10).unwrap().unwrap();
        let archive = super::super::read_archive(&saved).unwrap();
        assert!(
            saved
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("openwave-before-update-")
        );
        assert_eq!(fs::metadata(saved).unwrap().mode() & 0o777, 0o600);
        assert_eq!(archive.schema, 2);
        assert_eq!(archive.created_unix_seconds, 10);
        assert_eq!(
            archive.files["mixes.json"],
            Some(serde_json::from_slice(settings).unwrap())
        );
        assert_eq!(archive.soundboard, Some(media));
        assert_eq!(fs::read(root.path().join(MARKER)).unwrap(), marker);
        assert_eq!(fs::read(root.path().join("mixes.json")).unwrap(), settings);
    }

    #[test]
    fn before_update_does_not_replay_a_valid_pending_restore() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ui-state.json");
        fs::write(&path, br#"{"width":1200}"#).unwrap();
        let pending = super::super::capture_configuration(root.path(), 8)
            .unwrap()
            .encode()
            .unwrap();
        let journal = root.path().join(".openwave-restore-pending.json");
        fs::write(&journal, &pending).unwrap();
        fs::write(&path, br#"{"width":1600}"#).unwrap();
        let error = snapshot_before_update(root.path(), 10).unwrap_err();
        assert!(error.to_string().contains("pending configuration restore"));
        assert_eq!(fs::read(&journal).unwrap(), pending);
        assert_eq!(fs::read(&path).unwrap(), br#"{"width":1600}"#);
        assert!(!root.path().join(MARKER).exists());
        assert!(!fs::read_dir(root.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("openwave-before-update-")
        }));
    }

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

//! Durable roll-forward restoration. Call only while holding exclusive ownership
//! of the configuration directory and before starting/reloading any consumers.
//! An error after journal publication requires recovery before normal edits resume.
use super::{
    RestoreCurrent, RestoreInspection, prepare_archive_bytes, raw_restore::VERSION_MARKER,
    read_bounded,
};
use openwave_core::{
    backup::{CONFIG_FILES, ConfigurationBackup, MAX_ARCHIVE_BYTES, SOUNDBOARD_FILE},
    model::{OperationError, Result},
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

const JOURNAL: &str = ".openwave-restore-pending.json";
const LOCK: &str = ".openwave-config.lock";
// Old journals are bare archives. The envelope is needed only when recovery
// must also discard a malformed version marker, after retaining its raw bytes.
const RECOVERY_JOURNAL: &[u8] =
    b"{\"openwave_recovery\":1,\"reset_version_marker\":true,\"archive\":";

/// Held for the entire controller lifetime, including startup recovery. Never
/// unlink the lock file: another owner could otherwise lock a different inode.
pub(crate) struct ConfigurationLease(File);

impl ConfigurationLease {
    pub(crate) fn acquire(root: &Path) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        Self::lock(&directory(root)?)
    }

    pub(super) fn acquire_existing(root: &Path) -> Result<Option<(Self, File)>> {
        let directory = match open_directory(root) {
            Ok(directory) => directory,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(super::io_error(error)),
        };
        // Avoid creating a lock in an unused directory. Check for the lock
        // last so a running controller with no persisted stores is detected.
        for name in CONFIG_FILES
            .iter()
            .copied()
            .chain([SOUNDBOARD_FILE, JOURNAL, LOCK])
        {
            if named_entry_exists(&directory, name)? {
                return Ok(Some((Self::lock(&directory)?, directory)));
            }
        }
        Ok(None)
    }

    fn lock(directory: &File) -> Result<Self> {
        use rustix::fs::{FileType, FlockOperation, Mode, OFlags, flock, fstat, openat};
        let fd = openat(
            directory,
            LOCK,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(super::io_error)?;
        let stat = fstat(&fd).map_err(super::io_error)?;
        if stat.st_uid != rustix::process::geteuid().as_raw()
            || stat.st_mode & 0o7777 != 0o600
            || stat.st_nlink != 1
            || FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        {
            return Err(OperationError::invalid(
                "Configuration lock must be a private, owned regular file with one link",
            ));
        }
        let file = File::from(fd);
        flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            if error == rustix::io::Errno::WOULDBLOCK {
                OperationError::new(
                    openwave_core::model::ErrorCode::Busy,
                    "Another OpenWave controller owns this configuration",
                )
            } else {
                super::io_error(error)
            }
        })?;
        Ok(Self(file))
    }
}

impl Drop for ConfigurationLease {
    fn drop(&mut self) {
        // Explicit unlock also handles a descriptor temporarily inherited by a
        // forked helper before its CLOEXEC takes effect.
        if let Err(error) = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock) {
            log::error!("Cannot release configuration lock: {error}");
        }
    }
}

fn open_directory(root: &Path) -> rustix::io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
}

pub(super) fn directory(root: &Path) -> Result<File> {
    open_directory(root).map_err(super::io_error)
}

fn named_entry_exists(directory: &File, name: &str) -> Result<bool> {
    use rustix::fs::{AtFlags, statat};
    match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(error) => Err(super::io_error(error)),
    }
}

pub(super) fn require_no_pending_restore(directory: &File) -> Result<()> {
    if named_entry_exists(directory, JOURNAL)? {
        return Err(OperationError::unavailable(
            "Resolve the pending configuration restore in OpenWave before updating",
        ));
    }
    Ok(())
}

fn regular_or_absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(OperationError::invalid(
            "Restore refuses a nonregular configuration entry",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Retain a synced, independently readable pre-restore backup, then publish a
/// durable target journal before touching the five stores. The caller must stop
/// consumers and hold the configuration lease for this entire operation.
pub fn restore_configuration(root: &Path, inspection: &RestoreInspection) -> Result<PathBuf> {
    restore_with(root, inspection, |_| Ok(()))
}

fn restore_with(
    root: &Path,
    inspection: &RestoreInspection,
    mut checkpoint: impl FnMut(usize) -> Result<()>,
) -> Result<PathBuf> {
    let directory = directory(root)?;
    if regular_or_absent(&root.join(JOURNAL))? {
        return Err(OperationError::unavailable(
            "Recover the unfinished configuration restore first",
        ));
    }
    let target_bytes = inspection.target.encode()?;
    inspection.recheck_in(&directory, &|| Ok(()))?;
    let reset_marker = matches!(
        &inspection.current,
        RestoreCurrent::Damaged {
            reset_marker: true,
            ..
        }
    );
    // In particular, fail before publishing an intent if an existing media
    // blob conflicts. A durable journal must remain replayable.
    preflight(root, &directory, &inspection.target, reset_marker)?;
    let backup_path = match &inspection.current {
        RestoreCurrent::Valid(current) => {
            let name = format!(
                "openwave-before-restore-{}.json",
                uuid::Uuid::new_v4().simple()
            );
            prepare_archive_bytes(
                directory.try_clone()?,
                name.clone().into(),
                &current.encode()?,
                &|| Ok(()),
            )?
            .publish()?;
            root.join(name)
        }
        RestoreCurrent::Damaged { raw, .. } => raw.publish(root, &directory)?,
    };
    let journal = if reset_marker {
        [RECOVERY_JOURNAL, &target_bytes, b"}"].concat()
    } else {
        target_bytes
    };
    prepare_archive_bytes(directory.try_clone()?, JOURNAL.into(), &journal, &|| Ok(()))?
        .publish()?;
    checkpoint(0)?;
    install(
        root,
        &directory,
        &inspection.target,
        reset_marker,
        &mut checkpoint,
    )?;
    Ok(backup_path)
}

fn preflight(
    root: &Path,
    directory: &File,
    target: &ConfigurationBackup,
    reset_marker: bool,
) -> Result<()> {
    for name in CONFIG_FILES {
        regular_or_absent(&root.join(name))?;
    }
    if reset_marker {
        regular_or_absent(&root.join(VERSION_MARKER))?;
    }
    if let Some(soundboard) = &target.soundboard {
        regular_or_absent(&root.join(SOUNDBOARD_FILE))?;
        super::soundboard::preflight(directory, soundboard)?;
    }
    Ok(())
}

fn install(
    root: &Path,
    directory: &File,
    target: &ConfigurationBackup,
    reset_marker: bool,
    checkpoint: &mut impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    // Validate every destination before making the first change. Recheck at
    // use, since concurrent external editors do not hold our lease.
    preflight(root, directory, target, reset_marker)?;
    let mut step = 0;
    if let Some(soundboard) = &target.soundboard {
        super::soundboard::install(directory, soundboard, &mut || {
            step += 1;
            checkpoint(step)
        })?;
        super::soundboard::verify_installed(directory, soundboard)?;
    }
    for name in CONFIG_FILES {
        let path = root.join(name);
        let exists = regular_or_absent(&path)?;
        match &target.files[name] {
            Some(value) => crate::store::atomic_write(&path, &serde_json::to_vec_pretty(value)?)?,
            None if exists => fs::remove_file(&path)?,
            None => {}
        }
        directory.sync_all()?;
        step += 1;
        checkpoint(step)?;
    }
    if let Some(soundboard) = &target.soundboard {
        let path = root.join(SOUNDBOARD_FILE);
        let exists = regular_or_absent(&path)?;
        match &soundboard.library {
            Some(value) => crate::store::atomic_write(&path, &serde_json::to_vec_pretty(value)?)?,
            None if exists => fs::remove_file(&path)?,
            None => {}
        }
        directory.sync_all()?;
        step += 1;
        checkpoint(step)?;
    }
    if reset_marker {
        if regular_or_absent(&root.join(VERSION_MARKER))? {
            rustix::fs::unlinkat(directory, VERSION_MARKER, rustix::fs::AtFlags::empty())
                .map_err(super::io_error)?;
        }
        directory.sync_all()?;
        checkpoint(step + 1)?;
    }
    // All replacements/removals have reached the directory before clearing the
    // intent. Replaying a journal after any interruption is idempotent.
    fs::remove_file(root.join(JOURNAL))?;
    directory.sync_all()?;
    Ok(())
}

/// Complete an interrupted restore before loading stores or starting audio.
/// Call under the same exclusive configuration lease as restore_configuration.
/// A corrupt/unsafe journal fails closed and remains available for diagnosis.
pub fn recover_restore(root: &Path) -> Result<bool> {
    if !regular_or_absent(&root.join(JOURNAL))? {
        return Ok(false);
    }
    let directory = directory(root)?;
    use rustix::fs::{Mode, OFlags, openat};
    let mut file = match openat(
        &directory,
        JOURNAL,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(error) => return Err(super::io_error(error)),
    };
    if !file.metadata()?.is_file() {
        return Err(OperationError::invalid(
            "Configuration restore journal is not a regular file",
        ));
    }
    let bytes = read_bounded(
        &mut file,
        MAX_ARCHIVE_BYTES + RECOVERY_JOURNAL.len() + 1,
        &|| Ok(()),
    )?;
    let recovery = bytes
        .strip_prefix(RECOVERY_JOURNAL)
        .and_then(|bytes| bytes.strip_suffix(b"}"));
    let target = ConfigurationBackup::decode(recovery.unwrap_or(&bytes))?;
    install(root, &directory, &target, recovery.is_some(), &mut |_| {
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::super::{InspectionPreview, capture_configuration, read_archive};
    use super::*;
    use serde_json::json;

    #[test]
    fn configuration_lease_excludes_owners_and_releases_inherited_description() {
        let root = tempfile::tempdir().unwrap();
        let owner = ConfigurationLease::acquire(root.path()).unwrap();
        let inherited = owner.0.try_clone().unwrap();
        assert!(ConfigurationLease::acquire(root.path()).is_err());
        drop(owner);
        let next = ConfigurationLease::acquire(root.path()).unwrap();
        drop(inherited);
        assert!(ConfigurationLease::acquire(root.path()).is_err());
        drop(next);
        assert!(ConfigurationLease::acquire(root.path()).is_ok());
        assert!(root.path().join(".openwave-config.lock").exists());
    }

    fn fixture(root: &Path) -> RestoreInspection {
        fs::write(root.join("sources.json"), br#"{}"#).unwrap();
        fs::write(
            root.join("ui-state.json"),
            br#"{"future":"keep-in-backup"}"#,
        )
        .unwrap();
        let current = capture_configuration(root, 42).unwrap();
        let mut target = current.clone();
        target.files.insert(
            "sources.json".into(),
            Some(json!({"music":{"kind":"app","name":"Music"}})),
        );
        target.files.insert("ui-state.json".into(), None);
        target.files.insert(
            "mixes.json".into(),
            Some(json!({"outputs":{"personal":"headphones"}})),
        );
        RestoreInspection::compare(current, target).unwrap()
    }

    #[test]
    fn interrupted_restore_recovers_at_every_store_boundary() {
        for stop in 0..=CONFIG_FILES.len() {
            let root = tempfile::tempdir().unwrap();
            let inspection = fixture(root.path());
            assert!(
                restore_with(root.path(), &inspection, |step| {
                    if step == stop {
                        Err(OperationError::unavailable("simulated interruption"))
                    } else {
                        Ok(())
                    }
                })
                .is_err()
            );
            assert!(root.path().join(JOURNAL).exists());
            let saved = fs::read_dir(root.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("openwave-before-restore-")
                })
                .unwrap();
            assert_eq!(
                read_archive(&saved).unwrap().files,
                inspection.current_configuration().unwrap().files
            );
            assert!(recover_restore(root.path()).unwrap());
            assert_eq!(
                capture_configuration(root.path(), 0).unwrap().files,
                inspection.target.files
            );
            assert!(!recover_restore(root.path()).unwrap());
            assert!(saved.exists());
        }
    }

    #[test]
    fn interrupted_recovery_preserves_raw_files_and_replays_version_marker_reset() {
        // After journal publication, after configuration replacement and after
        // the marker's durable removal, before the journal is cleared.
        for stop in [0, CONFIG_FILES.len(), CONFIG_FILES.len() + 2] {
            let root = tempfile::tempdir().unwrap();
            let destination = root.path();
            let _lease = ConfigurationLease::acquire(destination).unwrap();
            let target = fixture(destination).target;
            let archive = tempfile::NamedTempFile::new().unwrap();
            fs::write(archive.path(), target.encode().unwrap()).unwrap();
            let malformed_sources = b"{\xff\xfe";
            let malformed_marker = br#"{"schema":1,"version":false}"#;
            fs::write(destination.join("sources.json"), malformed_sources).unwrap();
            fs::write(destination.join(VERSION_MARKER), malformed_marker).unwrap();
            let inspection = super::super::inspect_restore(destination, archive.path()).unwrap();
            assert!(
                matches!(&inspection.preview, InspectionPreview::Recover(preview) if preview.damaged == ["sources.json", VERSION_MARKER])
            );
            assert_eq!(
                fs::read(destination.join("sources.json")).unwrap(),
                malformed_sources
            );
            assert!(
                restore_with(destination, &inspection, |step| {
                    if step == stop {
                        return Err(OperationError::unavailable("simulated interruption"));
                    }
                    Ok(())
                })
                .is_err()
            );

            let journal_path = destination.join(JOURNAL);
            let journal: serde_json::Value =
                serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
            assert_eq!(journal["reset_version_marker"], true);
            let before = fs::read_dir(destination)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("openwave-before-recovery-")
                })
                .unwrap();
            assert_eq!(
                fs::read(before.join("sources.json")).unwrap(),
                malformed_sources
            );
            assert_eq!(
                fs::read(before.join(VERSION_MARKER)).unwrap(),
                malformed_marker
            );
            assert!(recover_restore(destination).unwrap());
            assert!(!journal_path.exists());
            assert!(!destination.join(VERSION_MARKER).exists());
            assert_eq!(
                capture_configuration(destination, target.created_unix_seconds).unwrap(),
                target
            );
            super::super::versions::snapshot_before_version(destination, "1.2.0", 99).unwrap();
            assert!(destination.join(VERSION_MARKER).is_file());
            assert_eq!(
                fs::read(before.join(VERSION_MARKER)).unwrap(),
                malformed_marker
            );
        }
    }

    #[test]
    fn damaged_soundboard_needs_an_archive_with_media_and_a_current_preview() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path();
        let _lease = ConfigurationLease::acquire(destination).unwrap();
        let original = soundboard_inspection(destination);
        let retained_asset = fs::read_dir(destination.join("soundboard-assets"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let retained_bytes = fs::read(&retained_asset).unwrap();
        let target = original.target;
        let mut legacy = target.clone();
        legacy.schema = 1;
        legacy.soundboard = None;
        let archive = tempfile::NamedTempFile::new().unwrap();
        fs::write(archive.path(), legacy.encode().unwrap()).unwrap();
        let library = destination.join(SOUNDBOARD_FILE);
        fs::write(&library, b"{invalid").unwrap();
        let error = super::super::inspect_restore(destination, archive.path()).unwrap_err();
        assert!(error.to_string().contains("includes Soundboard"));

        fs::write(archive.path(), target.encode().unwrap()).unwrap();
        let stale = super::super::inspect_restore(destination, archive.path()).unwrap();
        fs::write(&library, b"{another damaged copy").unwrap();
        assert!(restore_configuration(destination, &stale).is_err());
        assert!(!destination.join(JOURNAL).exists());
        assert!(!fs::read_dir(destination).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("openwave-before-recovery-")
        }));

        let inspection = super::super::inspect_restore(destination, archive.path()).unwrap();
        let before = restore_configuration(destination, &inspection).unwrap();
        assert_eq!(
            fs::read(before.join(SOUNDBOARD_FILE)).unwrap(),
            b"{another damaged copy"
        );
        assert_eq!(
            capture_configuration(destination, target.created_unix_seconds).unwrap(),
            target
        );
        assert_eq!(fs::read(&retained_asset).unwrap(), retained_bytes);
    }

    #[test]
    fn legacy_recovery_must_be_able_to_leave_the_soundboard_usable() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path();
        let _lease = ConfigurationLease::acquire(destination).unwrap();
        let mut target = soundboard_inspection(destination).target;
        target.schema = 1;
        target.soundboard = None;
        let archive = tempfile::NamedTempFile::new().unwrap();
        fs::write(archive.path(), target.encode().unwrap()).unwrap();
        // All the ordinary settings are readable. The marker alone requires
        // recovery and a legacy target promises to retain Soundboard.
        fs::write(destination.join(VERSION_MARKER), b"{invalid").unwrap();
        let preview = super::super::inspect_restore(destination, archive.path()).unwrap();
        assert!(
            matches!(&preview.preview, InspectionPreview::Recover(preview) if preview.damaged == [VERSION_MARKER] && !preview.restores_soundboard)
        );

        let asset = fs::read_dir(destination.join("soundboard-assets"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::remove_file(asset).unwrap();
        assert!(
            restore_configuration(destination, &preview)
                .unwrap_err()
                .to_string()
                .contains("includes Soundboard")
        );
        assert!(
            super::super::inspect_restore(destination, archive.path())
                .unwrap_err()
                .to_string()
                .contains("includes Soundboard")
        );
        assert!(!destination.join(JOURNAL).exists());
        assert_eq!(
            fs::read(destination.join(VERSION_MARKER)).unwrap(),
            b"{invalid"
        );
    }

    #[test]
    fn stale_preview_and_corrupt_journal_do_not_change_stores() {
        let root = tempfile::tempdir().unwrap();
        let inspection = fixture(root.path());
        fs::write(
            root.path().join("sources.json"),
            br#"{"extra":{"kind":"app","name":"New"}}"#,
        )
        .unwrap();
        let before = capture_configuration(root.path(), 0).unwrap();
        assert!(restore_configuration(root.path(), &inspection).is_err());
        assert!(!root.path().join(JOURNAL).exists());
        fs::write(root.path().join(JOURNAL), b"{broken").unwrap();
        assert!(recover_restore(root.path()).is_err());
        assert_eq!(capture_configuration(root.path(), 0).unwrap(), before);
        assert_eq!(fs::read(root.path().join(JOURNAL)).unwrap(), b"{broken");
    }

    #[test]
    fn completed_restore_retains_backup_and_recovery_refuses_symlinked_destinations() {
        let root = tempfile::tempdir().unwrap();
        let inspection = fixture(root.path());
        let backup = restore_configuration(root.path(), &inspection).unwrap();
        assert_eq!(
            read_archive(&backup).unwrap().files,
            inspection.current_configuration().unwrap().files
        );
        assert_eq!(
            capture_configuration(root.path(), 0).unwrap().files,
            inspection.target.files
        );
        assert!(!root.path().join(JOURNAL).exists());

        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"do not replace").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("ui-state.json")).unwrap();
        fs::write(
            root.path().join(JOURNAL),
            inspection.target.encode().unwrap(),
        )
        .unwrap();
        let sources = fs::read(root.path().join("sources.json")).unwrap();
        assert!(recover_restore(root.path()).is_err());
        assert_eq!(fs::read(outside.path()).unwrap(), b"do not replace");
        assert_eq!(fs::read(root.path().join("sources.json")).unwrap(), sources);
        assert!(root.path().join(JOURNAL).exists());
    }

    fn soundboard_inspection(root: &Path) -> RestoreInspection {
        super::super::soundboard::test_fixture(root, "old");
        let current = capture_configuration(root, 1).unwrap();
        let source = tempfile::tempdir().unwrap();
        super::super::soundboard::test_fixture(source.path(), "new");
        let target = capture_configuration(source.path(), 2).unwrap();
        RestoreInspection::compare(current, target).unwrap()
    }

    #[test]
    fn soundboard_restore_recovers_each_asset_and_store_boundary_without_losing_old_media() {
        // Two referenced blobs, five configuration stores and Soundboard metadata.
        for stop in 0..=8 {
            let root = tempfile::tempdir().unwrap();
            let inspection = soundboard_inspection(root.path());
            let old = inspection
                .current_configuration()
                .unwrap()
                .soundboard
                .as_ref()
                .unwrap()
                .clone();
            assert!(
                restore_with(root.path(), &inspection, |step| {
                    if step == stop {
                        Err(OperationError::unavailable("simulated interruption"))
                    } else {
                        Ok(())
                    }
                })
                .is_err()
            );
            assert!(root.path().join(JOURNAL).exists());
            assert!(recover_restore(root.path()).unwrap());
            let restored = capture_configuration(root.path(), 2).unwrap();
            assert_eq!(restored, inspection.target);
            for (name, blobs, limit) in [
                (
                    "soundboard-assets",
                    old.media,
                    openwave_core::backup::MAX_SOUND_MEDIA_BYTES,
                ),
                (
                    "soundboard-images",
                    old.artwork,
                    openwave_core::backup::MAX_SOUND_IMAGE_BYTES,
                ),
            ] {
                for (id, encoded) in blobs {
                    assert_eq!(
                        fs::read(root.path().join(name).join(id)).unwrap(),
                        openwave_core::backup::decode_blob(&encoded, limit).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn legacy_restore_and_recovery_leave_soundboard_metadata_and_media_alone() {
        let root = tempfile::tempdir().unwrap();
        let mut inspection = soundboard_inspection(root.path());
        inspection.target.schema = 1;
        inspection.target.soundboard = None;
        inspection.preview = InspectionPreview::Compare(
            inspection
                .target
                .preview_against(inspection.current_configuration().unwrap())
                .unwrap(),
        );
        let original = fs::read(root.path().join(SOUNDBOARD_FILE)).unwrap();
        assert!(
            restore_with(root.path(), &inspection, |step| {
                if step == 1 {
                    Err(OperationError::unavailable("interrupted legacy restore"))
                } else {
                    Ok(())
                }
            })
            .is_err()
        );
        assert!(recover_restore(root.path()).unwrap());
        assert_eq!(
            fs::read(root.path().join(SOUNDBOARD_FILE)).unwrap(),
            original
        );
        assert_eq!(
            capture_configuration(root.path(), 0).unwrap().soundboard,
            inspection.current_configuration().unwrap().soundboard
        );
    }

    #[test]
    fn absent_soundboard_metadata_is_restored_without_deleting_unreferenced_media() {
        let root = tempfile::tempdir().unwrap();
        let mut inspection = soundboard_inspection(root.path());
        inspection.target.soundboard = Some(openwave_core::backup::SoundboardBackup {
            library: None,
            media: Default::default(),
            artwork: Default::default(),
        });
        inspection.preview = InspectionPreview::Compare(
            inspection
                .target
                .preview_against(inspection.current_configuration().unwrap())
                .unwrap(),
        );
        let before = inspection
            .current_configuration()
            .unwrap()
            .soundboard
            .as_ref()
            .unwrap()
            .clone();
        let saved = restore_configuration(root.path(), &inspection).unwrap();
        assert!(!root.path().join(SOUNDBOARD_FILE).exists());
        assert_eq!(
            read_archive(&saved).unwrap().soundboard,
            Some(before.clone())
        );
        for id in before.media.keys() {
            assert!(root.path().join("soundboard-assets").join(id).exists());
        }
        for id in before.artwork.keys() {
            assert!(root.path().join("soundboard-images").join(id).exists());
        }
    }

    #[test]
    fn soundboard_collision_and_symlink_targets_fail_before_changing_metadata() {
        use std::os::unix::fs::symlink;
        for linked in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let inspection = soundboard_inspection(root.path());
            let id = inspection
                .target
                .soundboard
                .as_ref()
                .unwrap()
                .media
                .keys()
                .next()
                .unwrap();
            let path = root.path().join("soundboard-assets").join(id);
            let outside = tempfile::NamedTempFile::new().unwrap();
            fs::write(outside.path(), b"outside").unwrap();
            if linked {
                symlink(outside.path(), &path).unwrap();
            } else {
                fs::write(&path, b"corrupt existing blob").unwrap();
            }
            let original = fs::read(root.path().join(SOUNDBOARD_FILE)).unwrap();
            assert!(restore_configuration(root.path(), &inspection).is_err());
            assert_eq!(
                fs::read(root.path().join(SOUNDBOARD_FILE)).unwrap(),
                original
            );
            assert_eq!(fs::read(outside.path()).unwrap(), b"outside");
            let journal = root.path().join(JOURNAL);
            assert!(!journal.exists());
            fs::write(&journal, inspection.target.encode().unwrap()).unwrap();
            assert!(recover_restore(root.path()).is_err());
            assert!(journal.exists());
        }
    }

    #[test]
    fn changed_soundboard_since_preview_blocks_restore_before_journaling() {
        let root = tempfile::tempdir().unwrap();
        let inspection = soundboard_inspection(root.path());
        let old = inspection
            .current_configuration()
            .unwrap()
            .soundboard
            .as_ref()
            .unwrap();
        let id = old.media.keys().next().unwrap();
        fs::write(
            root.path().join("soundboard-assets").join(id),
            b"changed media",
        )
        .unwrap();
        assert!(restore_configuration(root.path(), &inspection).is_err());
        assert!(!root.path().join(JOURNAL).exists());
        assert_eq!(
            fs::read(root.path().join(SOUNDBOARD_FILE)).unwrap(),
            serde_json::to_vec_pretty(old.library.as_ref().unwrap()).unwrap()
        );
    }

    #[test]
    fn recovery_refuses_a_symlinked_soundboard_asset_directory_before_store_changes() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        super::super::soundboard::test_fixture(source.path(), "new");
        let target = capture_configuration(source.path(), 0).unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("sources.json"),
            br#"{"keep":{"kind":"app","name":"Keep"}}"#,
        )
        .unwrap();
        let before = fs::read(root.path().join("sources.json")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("soundboard-assets")).unwrap();
        fs::write(root.path().join(JOURNAL), target.encode().unwrap()).unwrap();
        assert!(recover_restore(root.path()).is_err());
        assert_eq!(fs::read(root.path().join("sources.json")).unwrap(), before);
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert!(root.path().join(JOURNAL).exists());
    }

    #[test]
    fn exported_soundboard_media_restores_into_a_fresh_library_and_decodes_identically() {
        use crate::soundboard::{DecodeBudget, LibraryStore};
        use openwave_core::soundboard::{Player, library::Category};
        use std::{sync::atomic::AtomicBool, time::Duration};

        let source_root = tempfile::tempdir().unwrap();
        let source_lease = ConfigurationLease::acquire(source_root.path()).unwrap();
        let source_cache = tempfile::tempdir().unwrap();
        let source = source_root.path().join("selected.wav");
        let samples: Vec<[f32; 2]> = (0..96)
            .map(|frame| {
                let left = if frame % 4 < 2 { 0.25 } else { -0.25 };
                [left, -left * 2.0]
            })
            .collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36u32 + 96 * 4).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // signed 16-bit PCM
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&192000u32.to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(96u32 * 4).to_le_bytes());
        // The archive must preserve the admitted original, not a decoded cache.
        // Build signed PCM bytes explicitly rather than relying on FFmpeg to
        // create the import fixture.
        for sample in samples.iter().flatten() {
            wav.extend_from_slice(&((*sample * 32768.0) as i16).to_le_bytes());
        }
        fs::write(&source, &wav).unwrap();
        let active = AtomicBool::new(false);
        let budget = || DecodeBudget {
            bytes: 4096,
            timeout: Duration::from_secs(10),
        };
        let mut store = LibraryStore::open(source_root.path()).unwrap();
        let mut settings = store.current().clone();
        settings.multiple = true;
        settings.background_shortcuts = true;
        settings.gain = 0.75;
        settings.categories.push(Category {
            id: "effects".into(),
            name: "Effects".into(),
        });
        store.save_metadata(settings).unwrap();
        let imported = store
            .import(
                &source,
                "Backup tone".into(),
                Some("effects".into()),
                source_cache.path(),
                budget(),
                &active,
            )
            .unwrap();
        assert_eq!(imported.frame_count(), samples.len());
        let mut player = Player::default();
        player
            .trigger(imported.clone(), store.current().sounds[0].playback)
            .unwrap();
        let mut before = vec![[0.0; 2]; samples.len()];
        player.render(&mut before).unwrap();
        assert_eq!(before, samples);
        drop(player);

        let image_path = source_root.path().join("selected.png");
        let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([20, 40, 80, 255]));
        image.save(&image_path).unwrap();
        let prepared = store
            .plan_artwork(&store.current().sounds[0])
            .unwrap()
            .prepare(&image_path, &active)
            .unwrap();
        store.commit_artwork(prepared, &active).unwrap();
        let mut metadata = store.current().clone();
        metadata.sounds[0].name = "Restored tone".into();
        metadata.sounds[0].shortcut = Some("F8".into());
        metadata.sounds[0].playback.start = 8;
        metadata.sounds[0].playback.end = 80;
        metadata.sounds[0].playback.gain = 0.5;
        store.save_metadata(metadata.clone()).unwrap();
        let id = metadata.sounds[0].id.clone();

        let archive_root = tempfile::tempdir().unwrap();
        let archive_path = archive_root.path().join("complete.json");
        super::super::export_configuration(source_root.path(), &archive_path, 42).unwrap();
        let captured = read_archive(&archive_path).unwrap();
        assert_eq!(captured.schema, 2);
        let soundboard = captured.soundboard.as_ref().unwrap();
        assert_eq!(soundboard.media.len(), 1);
        assert_eq!(soundboard.artwork.len(), 1);
        assert_eq!(
            openwave_core::backup::decode_blob(
                &soundboard.media[&metadata.sounds[0].asset],
                openwave_core::backup::MAX_SOUND_MEDIA_BYTES
            )
            .unwrap(),
            wav
        );

        // Restoration cannot borrow the original selection, managed assets or
        // decoded cache: all of them are gone before opening the new library.
        drop(imported);
        drop(store);
        drop(source_lease);
        source_root.close().unwrap();
        source_cache.close().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let _destination_lease = ConfigurationLease::acquire(destination.path()).unwrap();
        let inspection = super::super::inspect_restore(destination.path(), &archive_path).unwrap();
        restore_configuration(destination.path(), &inspection).unwrap();
        let restored = LibraryStore::open(destination.path()).unwrap();
        assert_eq!(restored.current(), &metadata);
        let restored_cache = tempfile::tempdir().unwrap();
        let prepared = restored
            .plan_playback(&id)
            .unwrap()
            .prepare(restored_cache.path(), budget(), &active)
            .unwrap();
        let (clip, playback) = restored.resolve_playback(prepared, &active).unwrap();
        assert_eq!(clip.frame_count(), samples.len());
        assert_eq!(playback, metadata.sounds[0].playback);
        let mut player = Player::default();
        player.set_gain(restored.current().gain).unwrap();
        player.trigger(clip, playback).unwrap();
        let mut actual = vec![[0.0; 2]; 73];
        player.render(&mut actual).unwrap();
        let expected: Vec<_> = samples[8..80]
            .iter()
            .map(|frame| [frame[0] * 0.375, frame[1] * 0.375])
            .chain(std::iter::once([0.0; 2]))
            .collect();
        assert_eq!(actual, expected);
        let prepared = restored
            .plan_artwork_load(&id)
            .unwrap()
            .prepare(&active)
            .unwrap();
        let png = restored.resolve_artwork(prepared, &active).unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8(), image);
    }
}

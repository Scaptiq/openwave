//! Durable roll-forward restoration. Call only while holding exclusive ownership
//! of the configuration directory and before starting/reloading any consumers.
//! An error after journal publication requires recovery before normal edits resume.
use super::{RestoreInspection, capture_configuration, read_archive};
use openwave_core::{
    backup::{CONFIG_FILES, ConfigurationBackup},
    model::{OperationError, Result},
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

const JOURNAL: &str = ".openwave-restore-pending.json";

/// Held for the entire controller lifetime, including startup recovery. Never
/// unlink the lock file: another owner could otherwise lock a different inode.
pub(crate) struct ConfigurationLease(File);

impl ConfigurationLease {
    pub(crate) fn acquire(root: &Path) -> Result<Self> {
        use rustix::fs::{FileType, FlockOperation, Mode, OFlags, flock, fstat, openat};
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let directory = directory(root)?;
        let fd = openat(
            &directory,
            ".openwave-config.lock",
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

fn directory(root: &Path) -> Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    Ok(File::from(
        open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(super::io_error)?,
    ))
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
    inspection.target.validate()?;
    inspection.current.validate()?;
    let current = capture_configuration(root, inspection.current.created_unix_seconds)?;
    if current.files != inspection.current.files {
        return Err(OperationError::unavailable(
            "Configuration changed after preview; preview the backup again",
        ));
    }
    let target_bytes = inspection.target.encode()?;
    let mut previous = tempfile::Builder::new()
        .prefix("openwave-before-restore-")
        .suffix(".json")
        .tempfile_in(root)?;
    previous.write_all(&current.encode()?)?;
    previous.as_file().sync_all()?;
    let (_, backup_path) = previous
        .keep()
        .map_err(|error| OperationError::from(error.error))?;
    directory.sync_all()?;
    let mut journal = tempfile::Builder::new()
        .prefix(".openwave-restore-")
        .tempfile_in(root)?;
    journal.write_all(&target_bytes)?;
    journal.as_file().sync_all()?;
    journal
        .persist_noclobber(root.join(JOURNAL))
        .map_err(|error| OperationError::from(error.error))?;
    directory.sync_all()?;
    checkpoint(0)?;
    install(root, &directory, &inspection.target, &mut checkpoint)?;
    Ok(backup_path)
}

fn install(
    root: &Path,
    directory: &File,
    target: &ConfigurationBackup,
    checkpoint: &mut impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    // Validate every destination before making the first change. Recheck each
    // destination at use as well; concurrent external editors are unsupported.
    for name in CONFIG_FILES {
        regular_or_absent(&root.join(name))?;
    }
    for (index, name) in CONFIG_FILES.into_iter().enumerate() {
        let path = root.join(name);
        let exists = regular_or_absent(&path)?;
        match &target.files[name] {
            Some(value) => crate::store::atomic_write(&path, &serde_json::to_vec_pretty(value)?)?,
            None if exists => fs::remove_file(&path)?,
            None => {}
        }
        directory.sync_all()?;
        checkpoint(index + 1)?;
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
    let journal = root.join(JOURNAL);
    if !regular_or_absent(&journal)? {
        return Ok(false);
    }
    let directory = directory(root)?;
    let target = read_archive(&journal)?;
    install(root, &directory, &target, &mut |_| Ok(()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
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
        RestoreInspection {
            preview: target.preview_against(&current).unwrap(),
            current,
            target,
        }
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
                inspection.current.files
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
            inspection.current.files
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
}

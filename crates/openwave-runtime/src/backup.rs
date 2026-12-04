//! Read a persisted configuration snapshot without following file symlinks.
pub mod restore;
pub mod versions;
use openwave_core::{
    backup::{CONFIG_FILES, ConfigurationBackup, MAX_ARCHIVE_BYTES, RestorePreview},
    model::{OperationError, Result},
};
use rustix::fs::{Mode, OFlags, open, openat};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::Path,
};

/// Validated in-memory contents of the selected archive and the configuration
/// observed for its preview. This is not authorization to overwrite either one.
#[derive(Debug)]
pub struct RestoreInspection {
    pub current: ConfigurationBackup,
    pub target: ConfigurationBackup,
    pub preview: RestorePreview,
}

/// Read a selected regular archive with a bounded allocation. Never open a
/// symlink, device or blocking FIFO as a configuration archive.
pub fn read_archive(path: &Path) -> Result<ConfigurationBackup> {
    let file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(OperationError::invalid(
            "Select a regular configuration backup file",
        ));
    }
    if metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(OperationError::invalid(
            "Configuration backup exceeds 64 MiB",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ConfigurationBackup::decode(&bytes)
}

/// Serialize this operation with application configuration edits. The returned
/// target is the exact archive decoded for the preview; a future restore must
/// use that value rather than reopen the selected path, and must recheck current
/// configuration before committing. This operation only reads files.
pub fn inspect_restore(root: &Path, archive: &Path) -> Result<RestoreInspection> {
    let target = read_archive(archive)?;
    let current = capture_configuration(root, 0)?;
    let preview = target.preview_against(&current)?;
    Ok(RestoreInspection {
        current,
        target,
        preview,
    })
}

/// Publish a new archive atomically; existing files are never overwritten.
pub fn export_configuration(
    root: &Path,
    destination: &Path,
    created_unix_seconds: u64,
) -> Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| OperationError::invalid("Backup needs a destination directory"))?;
    let parent = std::fs::canonicalize(parent)?;
    if parent == std::fs::canonicalize(root)?
        && destination
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| CONFIG_FILES.contains(&name))
    {
        return Err(OperationError::invalid(
            "A backup cannot replace an application configuration file",
        ));
    }
    let bytes = capture_configuration(root, created_unix_seconds)?.encode()?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".openwave-backup-")
        .tempfile_in(&parent)?;
    temporary.write_all(&bytes)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| OperationError::from(error.error))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn io_error(error: rustix::io::Errno) -> OperationError {
    std::io::Error::from(error).into()
}
fn read_files(directory: &File) -> Result<BTreeMap<String, Option<Vec<u8>>>> {
    let mut remaining = MAX_ARCHIVE_BYTES;
    let mut files = BTreeMap::new();
    for name in CONFIG_FILES {
        let descriptor = match openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(descriptor) => descriptor,
            Err(rustix::io::Errno::NOENT) => {
                files.insert(name.into(), None);
                continue;
            }
            Err(error) => return Err(io_error(error)),
        };
        let file = File::from(descriptor);
        if !file.metadata()?.is_file() {
            return Err(OperationError::invalid(format!(
                "Backup requires a regular configuration file: {name}"
            )));
        }
        let mut bytes = Vec::new();
        file.take(remaining as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > remaining {
            return Err(OperationError::invalid(
                "Configuration exceeds the backup size limit",
            ));
        }
        remaining -= bytes.len();
        files.insert(name.into(), Some(bytes));
    }
    Ok(files)
}

/// The caller must serialize this with all application configuration mutations.
/// A second read rejects detected external edits; it is not a transaction lock
/// against arbitrary other processes. No archive is written by this operation.
pub fn capture_configuration(
    root: &Path,
    created_unix_seconds: u64,
) -> Result<ConfigurationBackup> {
    let directory = File::from(
        open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    let original = read_files(&directory)?;
    let files = original
        .iter()
        .map(|(name, bytes)| {
            Ok((
                name.clone(),
                bytes
                    .as_ref()
                    .map(|bytes| serde_json::from_slice(bytes))
                    .transpose()?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let archive = ConfigurationBackup {
        schema: 1,
        application_version: openwave_core::VERSION.into(),
        created_unix_seconds,
        files,
    };
    archive.validate()?;
    if read_files(&directory)? != original {
        return Err(OperationError::unavailable(
            "Configuration changed during backup; retry after edits finish",
        ));
    }
    // Serialized JSON expansion must fit the archive's limit as well.
    archive.encode()?;
    Ok(archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};
    #[test]
    fn restore_inspection_retains_selected_contents_without_modifying_configuration() {
        let root = tempfile::tempdir().unwrap();
        let archive = tempfile::NamedTempFile::new().unwrap();
        let config_path = root.path().join("mixes.json");
        let before = br#"{"outputs":{"personal":"speakers"},"future":1}"#;
        fs::write(&config_path, before).unwrap();
        // Build a target with a different output while preserving extension data.
        let mut target = capture_configuration(root.path(), 42).unwrap();
        target
            .files
            .get_mut("mixes.json")
            .unwrap()
            .as_mut()
            .unwrap()["outputs"]["personal"] = serde_json::json!("headphones");
        fs::write(archive.path(), target.encode().unwrap()).unwrap();
        let inspection = inspect_restore(root.path(), archive.path()).unwrap();
        assert_eq!(inspection.target, target);
        assert_eq!(
            inspection
                .preview
                .files
                .iter()
                .find(|file| file.name == "mixes.json")
                .unwrap()
                .action,
            openwave_core::backup::RestoreAction::Replace
        );
        assert_eq!(fs::read(&config_path).unwrap(), before);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        // Replacing the chosen file cannot change the contents already inspected.
        fs::write(archive.path(), b"{corrupt replacement").unwrap();
        assert_eq!(inspection.target, target);
        assert!(inspect_restore(root.path(), archive.path()).is_err());
        assert_eq!(fs::read(&config_path).unwrap(), before);
        fs::write(archive.path(), target.encode().unwrap()).unwrap();
        fs::write(&config_path, b"{corrupt current configuration").unwrap();
        assert!(inspect_restore(root.path(), archive.path()).is_err());
        assert_eq!(
            fs::read(&config_path).unwrap(),
            b"{corrupt current configuration"
        );
    }

    #[test]
    fn archive_reader_rejects_oversize_corrupt_symlink_directory_and_fifo() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("archive.json");
        fs::write(&path, b"{broken").unwrap();
        assert!(read_archive(&path).is_err());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_ARCHIVE_BYTES as u64 + 1)
            .unwrap();
        assert!(read_archive(&path).is_err());
        fs::remove_file(&path).unwrap();
        symlink("missing-target", &path).unwrap();
        assert!(read_archive(&path).is_err());
        fs::remove_file(&path).unwrap();
        assert!(read_archive(directory.path()).is_err());
        rustix::fs::mkfifoat(rustix::fs::CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert!(read_archive(&path).is_err());
    }

    #[test]
    fn capture_preserves_missing_files_and_unknown_fields_without_writes() {
        let root = tempfile::tempdir().unwrap();
        let bytes = br#"{"future":{"keep":[1,2]},"outputs":{"personal":"headphones"}}"#;
        fs::write(root.path().join("mixes.json"), bytes).unwrap();
        let archive = capture_configuration(root.path(), 42).unwrap();
        assert_eq!(archive.created_unix_seconds, 42);
        assert!(archive.files["sources.json"].is_none());
        assert_eq!(
            archive.files["mixes.json"].as_ref().unwrap()["future"]["keep"],
            serde_json::json!([1, 2])
        );
        assert_eq!(fs::read(root.path().join("mixes.json")).unwrap(), bytes);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
    #[test]
    fn capture_refuses_corrupt_symlinked_and_nonregular_configuration() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sources.json");
        fs::write(&path, b"{broken").unwrap();
        assert!(capture_configuration(root.path(), 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
        fs::remove_file(&path).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"{}").unwrap();
        symlink(outside.path(), &path).unwrap();
        assert!(capture_configuration(root.path(), 1).is_err());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(capture_configuration(root.path(), 1).is_err());
    }
}

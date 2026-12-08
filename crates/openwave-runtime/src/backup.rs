//! Read a persisted configuration snapshot without following file symlinks.
pub mod history;
mod raw_restore;
pub mod restore;
mod soundboard;
pub mod versions;
use openwave_core::{
    backup::{
        CONFIG_FILES, ConfigurationBackup, ConfigurationSummary, MAX_ARCHIVE_BYTES,
        MAX_CONFIGURATION_BYTES, RestorePreview, SOUNDBOARD_FILE, validate_configuration_file,
    },
    model::{ErrorCode, OperationError, Result},
    soundboard::library::Library,
};
use raw_restore::{RawConfiguration, VERSION_MARKER};
use rustix::fs::{
    AtFlags, Mode, OFlags, RenameFlags, open, openat, renameat_with, statat, unlinkat,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

/// Validated in-memory contents of the selected archive and the configuration
/// observed for its preview. This is not authorization to overwrite either one.
#[derive(Debug)]
pub struct RestoreInspection {
    current: RestoreCurrent,
    pub target: ConfigurationBackup,
    pub preview: InspectionPreview,
}

#[derive(Debug)]
enum RestoreCurrent {
    Valid(ConfigurationBackup),
    Damaged {
        raw: RawConfiguration,
        reset_marker: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum InspectionPreview {
    Compare(RestorePreview),
    Recover(RecoveryPreview),
}

#[derive(Debug, PartialEq, Eq)]
pub struct RecoveryPreview {
    pub damaged: Vec<&'static str>,
    pub after: ConfigurationSummary,
    pub restores_soundboard: bool,
}

impl RestoreInspection {
    pub fn compare(current: ConfigurationBackup, target: ConfigurationBackup) -> Result<Self> {
        let preview = InspectionPreview::Compare(target.preview_against(&current)?);
        Ok(Self {
            current: RestoreCurrent::Valid(current),
            target,
            preview,
        })
    }

    pub fn current_configuration(&self) -> Option<&ConfigurationBackup> {
        match &self.current {
            RestoreCurrent::Valid(current) => Some(current),
            RestoreCurrent::Damaged { .. } => None,
        }
    }

    pub(crate) fn recheck(&self, root: &Path, check: &dyn Fn() -> Result<()>) -> Result<()> {
        let directory = restore::directory(root)?;
        restore::require_no_pending_restore(&directory)?;
        self.recheck_in(&directory, check)
    }

    fn recheck_in(&self, directory: &File, check: &dyn Fn() -> Result<()>) -> Result<()> {
        let matches = match &self.current {
            RestoreCurrent::Valid(expected) => {
                expected.validate()?;
                let current =
                    capture_from_directory(directory, expected.created_unix_seconds, check)?;
                current.files == expected.files
                    && current.soundboard == expected.soundboard
                    && !versions::marker_is_damaged(directory)?
            }
            RestoreCurrent::Damaged { raw, .. } => {
                let unchanged = &RawConfiguration::read(directory, check)? == raw;
                if unchanged && self.target.soundboard.is_none() {
                    require_healthy_soundboard(directory, check)?;
                }
                unchanged
            }
        };
        if !matches {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Configuration changed after preview; preview the backup again",
            ));
        }
        check()
    }
}

/// Read a selected regular archive with a bounded allocation. Never open a
/// symlink, device or blocking FIFO as a configuration archive.
pub fn read_archive(path: &Path) -> Result<ConfigurationBackup> {
    read_archive_with(path, &|| Ok(()))
}
pub(crate) fn read_archive_with(
    path: &Path,
    check: &dyn Fn() -> Result<()>,
) -> Result<ConfigurationBackup> {
    check()?;
    let file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    decode_archive(file, check)
}

fn decode_archive(mut file: File, check: &dyn Fn() -> Result<()>) -> Result<ConfigurationBackup> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(OperationError::invalid(
            "Select a regular configuration backup file",
        ));
    }
    if metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(OperationError::invalid(
            "Configuration backup exceeds 256 MiB",
        ));
    }
    let bytes = read_bounded(&mut file, MAX_ARCHIVE_BYTES, check)?;
    check()?;
    let archive = ConfigurationBackup::decode(&bytes)?;
    check()?;
    Ok(archive)
}

/// Serialize this operation with application configuration edits. The returned
/// target is the exact archive decoded for the preview; a future restore must
/// use that value rather than reopen the selected path, and must recheck current
/// configuration before committing. This operation only reads files.
pub fn inspect_restore(root: &Path, archive: &Path) -> Result<RestoreInspection> {
    inspect_restore_with(root, archive, &|| Ok(()))
}
pub(crate) fn inspect_restore_with(
    root: &Path,
    archive: &Path,
    check: &dyn Fn() -> Result<()>,
) -> Result<RestoreInspection> {
    let target = read_archive_with(archive, check)?;
    let directory = restore::directory(root)?;
    restore::require_no_pending_restore(&directory)?;
    let marker_damaged = versions::marker_is_damaged(&directory)?;
    let validation = capture_from_directory(&directory, 0, check).and_then(|current| {
        current.encode()?;
        check()?;
        Ok(current)
    });
    match (marker_damaged, validation) {
        (false, Ok(current)) => return RestoreInspection::compare(current, target),
        (_, Err(error)) if matches!(error.code, ErrorCode::Cancelled | ErrorCode::Busy) => {
            return Err(error);
        }
        (marker_damaged, validation) => {
            inspect_recovery(&directory, target, validation.err(), marker_damaged, check)
        }
    }
}

fn require_healthy_soundboard(directory: &File, check: &dyn Fn() -> Result<()>) -> Result<()> {
    self::soundboard::capture_with(directory, check)
        .map(drop)
        .map_err(|error| match error.code {
            ErrorCode::Cancelled | ErrorCode::Busy => error,
            _ => OperationError::invalid(format!(
                "Choose a backup that includes Soundboard to recover its library or media: {error}"
            )),
        })
}

fn inspect_recovery(
    directory: &File,
    target: ConfigurationBackup,
    capture_error: Option<OperationError>,
    marker_damaged: bool,
    check: &dyn Fn() -> Result<()>,
) -> Result<RestoreInspection> {
    let raw = RawConfiguration::read(directory, check)?;
    let invalid = |name| {
        raw.bytes(name).is_some_and(|bytes| {
            serde_json::from_slice(bytes).map_or(true, |value| {
                validate_configuration_file(name, value).is_err()
            })
        })
    };
    let mut damaged: Vec<_> = CONFIG_FILES
        .into_iter()
        .filter(|name| invalid(*name))
        .collect();
    if raw
        .bytes(SOUNDBOARD_FILE)
        .is_some_and(|bytes| Library::decode(bytes).is_err())
    {
        damaged.push(SOUNDBOARD_FILE);
    }
    let reset_marker = raw
        .bytes(VERSION_MARKER)
        .is_some_and(versions::marker_bytes_are_invalid);
    if reset_marker {
        damaged.push(VERSION_MARKER);
    }
    if (marker_damaged && !reset_marker) || damaged.is_empty() {
        return Err(capture_error.unwrap_or_else(|| {
            OperationError::unavailable("Configuration changed during preview; try again")
        }));
    }
    // Verify media destinations without creating anything. Recovery preserves
    // incumbent content-addressed media and refuses conflicting files.
    if let Some(soundboard) = &target.soundboard {
        self::soundboard::preflight(directory, soundboard)?;
    } else {
        require_healthy_soundboard(directory, check)?;
    }
    check()?;
    let preview = InspectionPreview::Recover(RecoveryPreview {
        damaged,
        after: target.summary()?,
        restores_soundboard: target.soundboard.is_some(),
    });
    Ok(RestoreInspection {
        current: RestoreCurrent::Damaged { raw, reset_marker },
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
    prepare_export(root, destination, created_unix_seconds, &|| Ok(()))?.publish()
}

/// A durable but unpublished archive. Keep/drop it on a worker: cancellation
/// cleanup unlinks its temporary file and must not run on the audio actor.
pub(crate) struct PreparedExport {
    file: File,
    temporary: String,
    destination: std::ffi::OsString,
    parent: File,
}
impl PreparedExport {
    pub(crate) fn publish(self) -> Result<()> {
        let held = self.file.metadata()?;
        let named = statat(
            &self.parent,
            self.temporary.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(io_error)?;
        if held.dev() != named.st_dev || held.ino() != named.st_ino {
            return Err(OperationError::unavailable(
                "Prepared backup file changed before publication",
            ));
        }
        renameat_with(
            &self.parent,
            self.temporary.as_str(),
            &self.parent,
            self.destination.as_os_str(),
            RenameFlags::NOREPLACE,
        )
        .map_err(io_error)?;
        let published = statat(
            &self.parent,
            self.destination.as_os_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(io_error)?;
        if held.dev() != published.st_dev || held.ino() != published.st_ino {
            return Err(OperationError::unavailable(
                "Backup destination changed during publication",
            ));
        }
        self.parent.sync_all()?;
        Ok(())
    }
}
impl Drop for PreparedExport {
    fn drop(&mut self) {
        if let Ok(held) = self.file.metadata()
            && let Ok(named) = statat(
                &self.parent,
                self.temporary.as_str(),
                AtFlags::SYMLINK_NOFOLLOW,
            )
            && held.dev() == named.st_dev
            && held.ino() == named.st_ino
        {
            let _ = unlinkat(&self.parent, self.temporary.as_str(), AtFlags::empty());
        }
    }
}
pub(crate) fn prepare_export(
    root: &Path,
    destination: &Path,
    created_unix_seconds: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<PreparedExport> {
    check()?;
    let parent = destination
        .parent()
        .ok_or_else(|| OperationError::invalid("Backup needs a destination directory"))?;
    let parent = std::fs::canonicalize(parent)?;
    if parent == std::fs::canonicalize(root)?
        && destination
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                CONFIG_FILES.contains(&name)
                    || name == SOUNDBOARD_FILE
                    || name.starts_with(".openwave-")
            })
    {
        return Err(OperationError::invalid(
            "A backup cannot replace an application configuration file",
        ));
    }
    let archive = capture_validated(root, created_unix_seconds, check)?;
    check()?;
    let bytes = archive.encode()?;
    check()?;
    let destination = destination
        .file_name()
        .ok_or_else(|| OperationError::invalid("Backup needs a filename"))?
        .to_owned();
    let parent = File::from(
        open(
            &parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    prepare_archive_bytes(parent, destination, &bytes, check)
}

fn prepare_archive_bytes(
    parent: File,
    destination: std::ffi::OsString,
    bytes: &[u8],
    check: &dyn Fn() -> Result<()>,
) -> Result<PreparedExport> {
    let temporary = format!(".openwave-backup-{}", uuid::Uuid::new_v4().simple());
    let file = File::from(
        openat(
            &parent,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(io_error)?,
    );
    let mut prepared = PreparedExport {
        file,
        temporary,
        destination,
        parent,
    };
    for chunk in bytes.chunks(65536) {
        check()?;
        prepared.file.write_all(chunk)?;
    }
    prepared.file.flush()?;
    prepared.file.sync_all()?;
    check()?;
    Ok(prepared)
}

fn io_error(error: rustix::io::Errno) -> OperationError {
    std::io::Error::from(error).into()
}
pub(super) fn read_bounded(
    file: &mut File,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 65536];
    loop {
        check()?;
        let length = buffer.len().min(limit.saturating_sub(bytes.len()) + 1);
        let read = file.read(&mut buffer[..length])?;
        if read == 0 {
            break;
        }
        if read > limit.saturating_sub(bytes.len()) {
            return Err(OperationError::invalid(
                "Configuration exceeds the backup size limit",
            ));
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    check()?;
    Ok(bytes)
}
fn read_files(
    directory: &File,
    check: &dyn Fn() -> Result<()>,
) -> Result<BTreeMap<String, Option<Vec<u8>>>> {
    let mut remaining = MAX_CONFIGURATION_BYTES;
    let mut files = BTreeMap::new();
    for name in CONFIG_FILES {
        check()?;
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
        let mut file = File::from(descriptor);
        if !file.metadata()?.is_file() {
            return Err(OperationError::invalid(format!(
                "Backup requires a regular configuration file: {name}"
            )));
        }
        let bytes = read_bounded(&mut file, remaining, check)?;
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
    capture_configuration_with(root, created_unix_seconds, &|| Ok(()))
}
pub(crate) fn capture_configuration_with(
    root: &Path,
    created_unix_seconds: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<ConfigurationBackup> {
    let archive = capture_validated(root, created_unix_seconds, check)?;
    // Serialized JSON expansion must fit the archive's limit as well.
    archive.encode()?;
    check()?;
    Ok(archive)
}

fn capture_validated(
    root: &Path,
    created_unix_seconds: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<ConfigurationBackup> {
    check()?;
    let directory = File::from(
        open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    capture_from_directory(&directory, created_unix_seconds, check)
}

fn capture_from_directory(
    directory: &File,
    created_unix_seconds: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<ConfigurationBackup> {
    let original = read_files(directory, check)?;
    let original_soundboard = soundboard::capture_with(directory, check)?;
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
    check()?;
    if read_files(directory, check)? != original
        || soundboard::capture_with(directory, check)? != original_soundboard
    {
        return Err(OperationError::unavailable(
            "Configuration changed during backup; retry after edits finish",
        ));
    }
    let archive = ConfigurationBackup {
        schema: 2,
        application_version: openwave_core::VERSION.into(),
        created_unix_seconds,
        files,
        soundboard: Some(original_soundboard.backup),
    };
    check()?;
    archive.validate()?;
    check()?;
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
        let InspectionPreview::Compare(preview) = &inspection.preview else {
            panic!("expected a comparison")
        };
        assert_eq!(
            preview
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
        let recovery = inspect_restore(root.path(), archive.path()).unwrap();
        assert!(
            matches!(recovery.preview, InspectionPreview::Recover(preview) if preview.damaged == ["mixes.json"])
        );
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
    fn export_cannot_create_application_control_files_even_through_a_parent_alias() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("configuration");
        let alias = directory.path().join("configuration-alias");
        fs::create_dir(&root).unwrap();
        symlink(&root, &alias).unwrap();
        for parent in [&root, &alias] {
            for name in [
                ".openwave-restore-pending.json",
                ".openwave-config.lock",
                ".openwave-config-version.json",
                "soundboard.json",
                "mixes.json",
            ] {
                let destination = parent.join(name);
                assert!(
                    export_configuration(&root, &destination, 42).is_err(),
                    "{name}"
                );
                assert!(
                    !destination.exists(),
                    "reserved destination was published: {name}"
                );
            }
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        // A user-named archive in the same folder remains supported.
        let destination = alias.join("my-backup.json");
        export_configuration(&root, &destination, 42).unwrap();
        assert_eq!(read_archive(&destination).unwrap().created_unix_seconds, 42);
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

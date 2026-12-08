//! Rolling, private full-configuration archives. The controller's configuration
//! lease serializes this history with manual export and restore.
use super::{
    PreparedExport, capture_from_directory, decode_archive, io_error, prepare_archive_bytes,
};
use openwave_core::{
    backup::{ConfigurationBackup, MAX_ARCHIVE_BYTES},
    model::{ErrorCode, OperationError, Result},
};
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Stat, mkdirat, open, openat, statat, unlinkat,
};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const HISTORY: &str = "backup-history";
const AUTOMATIC: &str = "automatic";
const ARCHIVE_PREFIX: &str = "openwave-auto-";
const STAGING_PREFIX: &str = ".openwave-backup-";
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const RETAINED_ARCHIVES: usize = 5;
const RETAINED_BYTES: u64 = 512 * 1024 * 1024;

pub fn directory(root: &Path) -> PathBuf {
    root.join(HISTORY).join(AUTOMATIC)
}

fn changed() -> OperationError {
    OperationError::new(
        ErrorCode::CorruptStore,
        "Automatic backup history contains an unexpected or changed entry",
    )
}

struct Location {
    root: PathBuf,
    config: File,
    history: File,
    automatic: File,
}

fn child_directory(parent: &File, name: &str, create: bool) -> Result<File> {
    if create {
        let mode = Mode::RUSR | Mode::WUSR | Mode::XUSR;
        match mkdirat(parent, name, mode) {
            Ok(()) => parent.sync_all()?,
            Err(error) if error == rustix::io::Errno::EXIST => (),
            Err(error) => return Err(io_error(error)),
        }
    }
    let child = File::from(openat(parent, name, DIRECTORY_FLAGS, Mode::empty()).map_err(io_error)?);
    let metadata = child.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o7777 != 0o700 {
        return Err(changed());
    }
    Ok(child)
}

impl Location {
    fn open(root: &Path, create: bool) -> Result<Self> {
        let config = File::from(open(root, DIRECTORY_FLAGS, Mode::empty()).map_err(io_error)?);
        Self::from_config(root, config, create)
    }

    fn from_config(root: &Path, config: File, create: bool) -> Result<Self> {
        let history = child_directory(&config, HISTORY, create)?;
        let automatic = child_directory(&history, AUTOMATIC, create)?;
        Ok(Self {
            root: root.into(),
            config,
            history,
            automatic,
        })
    }

    fn verify(&self) -> Result<()> {
        let current = Self::open(&self.root, false)?;
        for (held, named) in [
            (&self.config, &current.config),
            (&self.history, &current.history),
            (&self.automatic, &current.automatic),
        ] {
            let (held, named) = (held.metadata()?, named.metadata()?);
            if held.dev() != named.dev() || held.ino() != named.ino() {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn stat(&self, name: &str) -> Result<Stat> {
        statat(&self.automatic, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io_error)
    }

    fn remove(&self, file: &NamedFile) -> Result<()> {
        self.verify()?;
        if !same_file(&file.stat, &self.stat(&file.name)?) {
            return Err(changed());
        }
        unlinkat(&self.automatic, file.name.as_str(), AtFlags::empty()).map_err(io_error)
    }
}

struct NamedFile {
    name: String,
    stat: Stat,
}

fn same_file(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_size == b.st_size
        && a.st_uid == b.st_uid
        && a.st_mode == b.st_mode
        && a.st_nlink == b.st_nlink
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
}

fn private_file(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o7777 == 0o600
        && stat.st_nlink == 1
        && u64::try_from(stat.st_size).is_ok_and(|size| size <= MAX_ARCHIVE_BYTES as u64)
}

struct Entry {
    file: NamedFile,
    sequence: u64,
    created: u64,
    digest: String,
}

impl Entry {
    fn parse(file: NamedFile) -> Result<Self> {
        let (sequence, created, digest) = (|| {
            let value = file
                .name
                .strip_prefix(ARCHIVE_PREFIX)?
                .strip_suffix(".json")?;
            let (sequence, rest) = value.split_once('-')?;
            let (created, digest) = rest.split_once('-')?;
            if sequence.len() != 20
                || !sequence.bytes().all(|byte| byte.is_ascii_digit())
                || created.is_empty()
                || !created.bytes().all(|byte| byte.is_ascii_digit())
                || !is_lower_hex(digest, 64)
            {
                return None;
            }
            Some((sequence.parse().ok()?, created.parse().ok()?, digest.into()))
        })()
        .ok_or_else(changed)?;
        if sequence == 0
            || file.stat.st_size == 0
            || file.name != format!("{ARCHIVE_PREFIX}{sequence:020}-{created}-{digest}.json")
        {
            return Err(changed());
        }
        Ok(Self {
            file,
            sequence,
            created,
            digest,
        })
    }

    fn size(&self) -> u64 {
        self.file.stat.st_size as u64
    }

    fn verify(&self, location: &Location, check: &dyn Fn() -> Result<()>) -> Result<()> {
        check()?;
        let file = File::from(
            openat(
                &location.automatic,
                self.file.name.as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io_error)?,
        );
        if !same_file(
            &self.file.stat,
            &rustix::fs::fstat(&file).map_err(io_error)?,
        ) {
            return Err(changed());
        }
        let archive = decode_archive(file, check)?;
        if archive.schema != 2
            || archive.created_unix_seconds != self.created
            || fingerprint(&archive)? != self.digest
            || !same_file(&self.file.stat, &location.stat(&self.file.name)?)
        {
            return Err(changed());
        }
        Ok(())
    }
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn scan(location: &Location) -> Result<(Vec<Entry>, Option<NamedFile>)> {
    let mut archives = Vec::new();
    let mut staging = None;
    for item in Dir::read_from(&location.automatic).map_err(io_error)? {
        let item = item.map_err(io_error)?;
        let name = item.file_name();
        let archive = name.to_bytes().starts_with(ARCHIVE_PREFIX.as_bytes());
        let scratch = name.to_bytes().starts_with(STAGING_PREFIX.as_bytes());
        if !archive && !scratch {
            continue;
        }
        let name = name.to_str().map_err(|_| changed())?;
        let stat = location.stat(name)?;
        if !private_file(&stat) || stat.st_ino != item.ino() {
            return Err(changed());
        }
        let file = NamedFile {
            name: name.into(),
            stat,
        };
        if let Some(id) = name.strip_prefix(STAGING_PREFIX) {
            if !is_lower_hex(id, 32) {
                return Err(changed());
            }
            if staging.replace(file).is_some() {
                return Err(changed());
            }
        } else {
            archives.push(Entry::parse(file)?);
            if archives.len() > RETAINED_ARCHIVES + 1 {
                return Err(changed());
            }
        }
    }
    archives.sort_unstable_by_key(|entry| entry.sequence);
    if archives
        .windows(2)
        .any(|pair| pair[0].sequence == pair[1].sequence)
    {
        return Err(changed());
    }
    Ok((archives, staging))
}

/// Validated media IDs in the library are the content hashes of the archived
/// audio and artwork. Including the library captures every reference without
/// hashing a second copy of the large blobs.
fn fingerprint(archive: &ConfigurationBackup) -> Result<String> {
    struct HashWriter(Sha256);
    impl Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Sha256::new());
    let library = archive.soundboard.as_ref().and_then(|s| s.library.as_ref());
    serde_json::to_writer(&mut writer, &(&archive.files, library))?;
    let mut digest = String::with_capacity(64);
    for byte in writer.0.finalize() {
        write!(&mut digest, "{byte:02x}").expect("writing to a String");
    }
    Ok(digest)
}

/// Archives are ordered by publication sequence so a wall-clock correction
/// cannot cause the last successful snapshot to be deduplicated or pruned out.
fn discard_count(
    archives: &[Entry],
    staged_size: Option<u64>,
    limit_count: usize,
    limit_bytes: u64,
) -> usize {
    let count = archives.len() + usize::from(staged_size.is_some());
    let mut bytes = staged_size.unwrap_or_default() + archives.iter().map(Entry::size).sum::<u64>();
    let mut discard = 0;
    while count - discard > 1 && (count - discard > limit_count || bytes > limit_bytes) {
        bytes -= archives[discard].size();
        discard += 1;
    }
    discard
}

pub(crate) struct PreparedAutomaticBackup {
    location: Location,
    archive: PreparedExport,
    previous: Vec<Entry>,
    discard: usize,
}

impl PreparedAutomaticBackup {
    pub(crate) fn publish(self) -> Result<()> {
        let Self {
            location,
            archive,
            previous,
            discard,
        } = self;
        location.verify()?;
        let (archives, staging) = scan(&location)?;
        if !staging.is_some_and(|file| file.name == archive.temporary)
            || archives.len() != previous.len()
            || archives.iter().zip(&previous).any(|(now, then)| {
                now.file.name != then.file.name || !same_file(&now.file.stat, &then.file.stat)
            })
        {
            return Err(changed());
        }
        archive.publish()?;
        for entry in &previous[..discard] {
            location.remove(&entry.file)?;
        }
        location.automatic.sync_all()?;
        Ok(())
    }
}

pub(crate) fn prepare(
    root: &Path,
    created: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<PreparedAutomaticBackup>> {
    check()?;
    let config = File::from(open(root, DIRECTORY_FLAGS, Mode::empty()).map_err(io_error)?);
    let archive = capture_from_directory(&config, created, check)?;
    let library_is_absent = archive
        .soundboard
        .as_ref()
        .is_none_or(|s| s.library.is_none());
    if archive.files.values().all(Option::is_none) && library_is_absent {
        return Ok(None);
    }
    let digest = fingerprint(&archive)?;
    check()?;
    let location = Location::from_config(root, config, true)?;
    location.verify()?;
    let (mut previous, abandoned) = scan(&location)?;

    // A prior crash can leave a single stage or a durably published archive
    // whose pruning was interrupted. Verify the newest snapshot and all
    // affected entries before recovering the existing history.
    let excess = discard_count(&previous, None, RETAINED_ARCHIVES, RETAINED_BYTES);
    let newest = previous.last();
    let unchanged = newest.is_some_and(|entry| entry.digest == digest);
    let archive = (!unchanged).then_some(archive);
    if (unchanged || excess > 0)
        && let Some(entry) = newest
    {
        entry.verify(&location, check)?;
    }
    for entry in &previous[..excess] {
        entry.verify(&location, check)?;
    }
    if abandoned.is_some() || excess > 0 {
        check()?;
        // Make a recovered publication durable before discarding its predecessor.
        location.verify()?;
        location.automatic.sync_all()?;
        if let Some(file) = abandoned {
            location.remove(&file)?;
        }
        for entry in previous.drain(..excess) {
            location.remove(&entry.file)?;
        }
        location.automatic.sync_all()?;
    }
    let Some(archive) = archive else {
        return Ok(None);
    };

    let sequence = previous
        .last()
        .map_or(Some(1), |entry| entry.sequence.checked_add(1))
        .ok_or_else(changed)?;
    let bytes = archive.encode()?;
    drop(archive);
    check()?;
    let discard = discard_count(
        &previous,
        Some(bytes.len() as u64),
        RETAINED_ARCHIVES,
        RETAINED_BYTES,
    );
    for entry in &previous[..discard] {
        entry.verify(&location, check)?;
    }
    let name = format!("{ARCHIVE_PREFIX}{sequence:020}-{created}-{digest}.json");
    let archive =
        prepare_archive_bytes(location.automatic.try_clone()?, name.into(), &bytes, check)?;
    Ok(Some(PreparedAutomaticBackup {
        location,
        archive,
        previous,
        discard,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::{
        inspect_restore, read_archive, restore::restore_configuration, soundboard,
    };
    use std::{
        fs,
        os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    };

    fn write_preferences(root: &Path, width: u32) {
        fs::write(
            root.join("ui-state.json"),
            format!(r#"{{"width":{width}}}"#),
        )
        .unwrap();
    }

    fn take_backup(root: &Path, created: u64) {
        prepare(root, created, &|| Ok(()))
            .unwrap()
            .unwrap()
            .publish()
            .unwrap();
    }

    fn names(root: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = fs::read_dir(directory(root))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|file| {
                file.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(ARCHIVE_PREFIX)
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn full_automatic_archive_deduplicates_across_opens_and_restores_deleted_media() {
        let root = tempfile::tempdir().unwrap();
        assert!(prepare(root.path(), 1, &|| Ok(())).unwrap().is_none());
        assert!(!directory(root.path()).exists());

        let expected = soundboard::test_fixture(root.path(), "tone");
        take_backup(root.path(), 30);
        let history = names(root.path());
        assert_eq!(history.len(), 1);
        assert_eq!(
            read_archive(&history[0]).unwrap().soundboard,
            Some(expected.clone())
        );
        assert!(prepare(root.path(), 29, &|| Ok(())).unwrap().is_none());
        assert_eq!(names(root.path()), history);

        fs::remove_file(root.path().join(openwave_core::backup::SOUNDBOARD_FILE)).unwrap();
        for (dir, blobs) in [
            ("soundboard-assets", &expected.media),
            ("soundboard-images", &expected.artwork),
        ] {
            for id in blobs.keys() {
                fs::remove_file(root.path().join(dir).join(id)).unwrap();
            }
        }
        let inspection = inspect_restore(root.path(), &history[0]).unwrap();
        assert_eq!(inspection.target.soundboard.as_ref(), Some(&expected));
        assert!(
            inspection
                .current_configuration()
                .unwrap()
                .soundboard
                .as_ref()
                .unwrap()
                .library
                .is_none()
        );
        restore_configuration(root.path(), &inspection).unwrap();
        assert_eq!(
            soundboard::capture(&File::open(root.path()).unwrap())
                .unwrap()
                .backup,
            expected
        );
    }

    #[test]
    fn pruning_preserves_newest_sequences_and_outside_manual_archives() {
        let root = tempfile::tempdir().unwrap();
        let manual = root.path().join("manual.json");
        fs::write(&manual, b"preserve").unwrap();
        for index in 0..RETAINED_ARCHIVES + 2 {
            write_preferences(root.path(), 1000 + index as u32);
            take_backup(root.path(), 50 - index as u64);
        }
        let files = names(root.path());
        assert_eq!(files.len(), RETAINED_ARCHIVES);
        assert_eq!(read_archive(&files[0]).unwrap().created_unix_seconds, 48);
        assert_eq!(
            read_archive(files.last().unwrap())
                .unwrap()
                .created_unix_seconds,
            44
        );
        assert!(prepare(root.path(), 90, &|| Ok(())).unwrap().is_none());
        assert_eq!(fs::read(&manual).unwrap(), b"preserve");

        let location = Location::open(root.path(), false).unwrap();
        let entries = scan(&location).unwrap().0;
        let newest = entries.last().unwrap().size();
        assert_eq!(
            discard_count(&entries, None, RETAINED_ARCHIVES, newest),
            entries.len() - 1
        );
        assert_eq!(
            discard_count(&entries, Some(newest), RETAINED_ARCHIVES, newest),
            entries.len()
        );
    }

    #[test]
    fn foreign_names_are_ignored_and_a_replaced_directory_blocks_publication() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..RETAINED_ARCHIVES {
            write_preferences(root.path(), 1000 + index as u32);
            take_backup(root.path(), index as u64);
        }
        write_preferences(root.path(), 1010);
        let prepared = prepare(root.path(), 2, &|| Ok(())).unwrap().unwrap();
        let foreign = directory(root.path()).join("manual.json");
        fs::write(&foreign, b"leave in place").unwrap();
        fs::create_dir(directory(root.path()).join("extras")).unwrap();
        prepared.publish().unwrap();
        let original = names(root.path());
        assert_eq!(original.len(), RETAINED_ARCHIVES);
        assert_eq!(fs::read(&foreign).unwrap(), b"leave in place");
        assert!(prepare(root.path(), 2, &|| Ok(())).unwrap().is_none());

        write_preferences(root.path(), 1020);
        let prepared = prepare(root.path(), 2, &|| Ok(())).unwrap().unwrap();
        let reserved = directory(root.path()).join("openwave-auto-foreign.json");
        fs::write(&reserved, b"leave in place").unwrap();
        assert!(prepared.publish().is_err());
        assert_eq!(names(root.path()).len(), RETAINED_ARCHIVES + 1);
        assert_eq!(fs::read(&reserved).unwrap(), b"leave in place");
        assert!(prepare(root.path(), 2, &|| Ok(())).is_err());
        fs::remove_file(&reserved).unwrap();

        let prepared = prepare(root.path(), 2, &|| Ok(())).unwrap().unwrap();
        let parked = root.path().join("parked");
        fs::rename(directory(root.path()), &parked).unwrap();
        symlink(&parked, directory(root.path())).unwrap();
        assert!(prepared.publish().is_err());
        assert!(prepare(root.path(), 2, &|| Ok(())).is_err());
        assert_eq!(
            fs::read_dir(&parked).unwrap().count(),
            RETAINED_ARCHIVES + 2
        );
        assert_eq!(
            read_archive(&parked.join(original[0].file_name().unwrap()))
                .unwrap()
                .created_unix_seconds,
            1
        );
    }

    #[test]
    fn interrupted_pruning_recovers_without_duplicating_the_newest_archive() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..RETAINED_ARCHIVES {
            write_preferences(root.path(), 1100 + index as u32);
            take_backup(root.path(), index as u64);
        }
        write_preferences(root.path(), 1200);
        let prepared = prepare(root.path(), 70, &|| Ok(())).unwrap().unwrap();
        let location = prepared.location;
        prepared.archive.publish().unwrap();
        assert_eq!(names(root.path()).len(), RETAINED_ARCHIVES + 1);

        let abandoned = directory(root.path()).join(format!("{STAGING_PREFIX}{}", "0".repeat(32)));
        File::options()
            .mode(0o600)
            .create_new(true)
            .write(true)
            .open(&abandoned)
            .unwrap();
        drop(location);
        assert!(prepare(root.path(), 71, &|| Ok(())).unwrap().is_none());
        assert!(!abandoned.exists());
        let files = names(root.path());
        assert_eq!(files.len(), RETAINED_ARCHIVES);
        assert_eq!(read_archive(&files[0]).unwrap().created_unix_seconds, 1);
        assert_eq!(
            read_archive(files.last().unwrap())
                .unwrap()
                .created_unix_seconds,
            70
        );
    }

    #[test]
    fn history_rejects_non_private_paths_and_archive_links() {
        let root = tempfile::tempdir().unwrap();
        write_preferences(root.path(), 1000);
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.path().join(HISTORY)).unwrap();
        assert!(prepare(root.path(), 1, &|| Ok(())).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        fs::remove_file(root.path().join(HISTORY)).unwrap();

        take_backup(root.path(), 1);
        let name = names(root.path()).pop().unwrap();
        let moved = outside.path().join("manual.json");
        fs::rename(&name, &moved).unwrap();
        symlink(&moved, &name).unwrap();
        assert!(prepare(root.path(), 2, &|| Ok(())).is_err());
        fs::remove_file(&name).unwrap();
        fs::hard_link(&moved, &name).unwrap();
        assert!(prepare(root.path(), 2, &|| Ok(())).is_err());
        assert!(moved.exists() && name.exists());
        fs::remove_file(&name).unwrap();
        fs::set_permissions(directory(root.path()), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare(root.path(), 2, &|| Ok(())).is_err());
    }

    #[test]
    fn prepared_archive_cannot_follow_history_into_another_configuration() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("config");
        let parked = parent.path().join("parked");
        fs::create_dir(&root).unwrap();
        write_preferences(&root, 1000);
        take_backup(&root, 1);
        write_preferences(&root, 1010);
        let prepared = prepare(&root, 2, &|| Ok(())).unwrap().unwrap();

        fs::rename(&root, &parked).unwrap();
        fs::create_dir(&root).unwrap();
        write_preferences(&root, 1200);
        fs::rename(parked.join(HISTORY), root.join(HISTORY)).unwrap();
        assert!(prepared.publish().is_err());
        assert_eq!(names(&root).len(), 1);
        assert_eq!(
            read_archive(&names(&root)[0]).unwrap().created_unix_seconds,
            1
        );
    }
}

//! Byte-exact safety copies for restores whose current stores cannot be parsed.
use super::{io_error, read_bounded};
use openwave_core::{
    backup::{CONFIG_FILES, MAX_CONFIGURATION_BYTES, SOUNDBOARD_FILE, encode_blob},
    model::{OperationError, Result},
    soundboard::library::MAX_LIBRARY_BYTES,
};
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, fchmod, fstat, mkdirat, openat,
    renameat_with, statat, unlinkat,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) const VERSION_MARKER: &str = ".openwave-config-version.json";
// The normal marker parser is limited to 1 KiB. Retain oversized corruption
// too, up to a single 4 KiB page.
const MAX_MARKER_BYTES: usize = 4096;
const MANIFEST: &str = "manifest.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
}

impl From<&Stat> for Identity {
    fn from(stat: &Stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
        }
    }
}

struct Revision(Stat);

impl PartialEq for Revision {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (&self.0, &other.0);
        Identity::from(a) == Identity::from(b)
            && a.st_size == b.st_size
            && a.st_uid == b.st_uid
            && a.st_gid == b.st_gid
            && a.st_mode == b.st_mode
            && a.st_nlink == b.st_nlink
            && a.st_mtime == b.st_mtime
            && a.st_mtime_nsec == b.st_mtime_nsec
            && a.st_ctime == b.st_ctime
            && a.st_ctime_nsec == b.st_ctime_nsec
    }
}

impl Eq for Revision {}

#[derive(PartialEq, Eq)]
struct RawFile {
    revision: Revision,
    bytes: Vec<u8>,
}

impl fmt::Debug for RawFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawFile")
            .field("identity", &Identity::from(&self.revision.0))
            .field("size", &self.bytes.len())
            .finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RawConfiguration {
    root: Identity,
    files: BTreeMap<&'static str, Option<RawFile>>,
}

fn changed() -> OperationError {
    OperationError::unavailable("Configuration changed during recovery; preview the backup again")
}

fn named_stat(directory: &File, name: &str) -> Result<Option<Stat>> {
    match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn owned(stat: &Stat, file_type: FileType) -> bool {
    FileType::from_raw_mode(stat.st_mode) == file_type
        && stat.st_uid == rustix::process::geteuid().as_raw()
}

fn read_file(
    directory: &File,
    name: &str,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<RawFile>> {
    check()?;
    let Some(named) = named_stat(directory, name)? else {
        return Ok(None);
    };
    if !owned(&named, FileType::RegularFile) || named.st_nlink != 1 {
        return Err(OperationError::invalid(format!(
            "Recovery requires an owned regular file with one link: {name}"
        )));
    }
    let size = usize::try_from(named.st_size).map_err(|_| changed())?;
    if size > limit {
        return Err(OperationError::invalid(format!(
            "Configuration exceeds the recovery size limit: {name}"
        )));
    }
    let mut file = File::from(
        openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    let revision = Revision(named);
    if Revision(fstat(&file).map_err(io_error)?) != revision {
        return Err(changed());
    }
    let bytes = read_bounded(&mut file, size, check)?;
    if bytes.len() != size || Revision(fstat(&file).map_err(io_error)?) != revision {
        return Err(changed());
    }
    Ok(Some(RawFile { revision, bytes }))
}

impl RawConfiguration {
    pub(super) fn read(directory: &File, check: &dyn Fn() -> Result<()>) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut remaining = MAX_CONFIGURATION_BYTES;
        for name in CONFIG_FILES {
            let file = read_file(directory, name, remaining, check)?;
            remaining -= file.as_ref().map_or(0, |file| file.bytes.len());
            files.insert(name, file);
        }
        files.insert(
            SOUNDBOARD_FILE,
            read_file(directory, SOUNDBOARD_FILE, MAX_LIBRARY_BYTES, check)?,
        );
        files.insert(
            VERSION_MARKER,
            read_file(directory, VERSION_MARKER, MAX_MARKER_BYTES, check)?,
        );
        let configuration = Self {
            root: Identity::from(&fstat(directory).map_err(io_error)?),
            files,
        };
        configuration.verify(directory, check)?;
        Ok(configuration)
    }

    pub(super) fn bytes(&self, name: &str) -> Option<&[u8]> {
        self.files
            .get(name)?
            .as_ref()
            .map(|file| file.bytes.as_slice())
    }

    fn verify(&self, directory: &File, check: &dyn Fn() -> Result<()>) -> Result<()> {
        if self.root != Identity::from(&fstat(directory).map_err(io_error)?) {
            return Err(changed());
        }
        for (&name, file) in &self.files {
            check()?;
            let named = named_stat(directory, name)?.map(Revision);
            if named.as_ref() != file.as_ref().map(|file| &file.revision) {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn verify_root_path(&self, root: &Path) -> Result<()> {
        let current = super::restore::directory(root)?;
        if self.root != Identity::from(&fstat(&current).map_err(io_error)?) {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn publish(&self, root: &Path, directory: &File) -> Result<PathBuf> {
        self.verify(directory, &|| Ok(()))?;
        self.verify_root_path(root)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let destination = format!("openwave-before-recovery-{id}");
        let mut stage = Stage::create(directory, format!(".openwave-recovery-{id}"))?;
        let mut manifest = Manifest {
            schema: 1,
            files: Vec::with_capacity(self.files.len()),
        };
        for (&name, file) in &self.files {
            if let Some(file) = file {
                stage.write(name, &file.bytes)?;
            }
            manifest.files.push(ManifestFile {
                name,
                present: file.is_some(),
                size: file.as_ref().map(|file| file.bytes.len()),
                sha256: file
                    .as_ref()
                    .map(|file| encode_blob(&Sha256::digest(&file.bytes))),
            });
        }
        stage.write(MANIFEST, &serde_json::to_vec_pretty(&manifest)?)?;
        self.verify(directory, &|| Ok(()))?;
        self.verify_root_path(root)?;
        stage.publish(&destination)?;
        self.verify_root_path(root)?;
        Ok(root.join(destination))
    }
}

#[derive(Serialize)]
struct Manifest {
    schema: u32,
    files: Vec<ManifestFile>,
}

#[derive(Serialize)]
struct ManifestFile {
    name: &'static str,
    present: bool,
    size: Option<usize>,
    sha256: Option<String>,
}

struct Stage<'a> {
    parent: &'a File,
    name: String,
    identity: Identity,
    directory: Option<File>,
    files: Vec<StagedFile>,
    published: bool,
}

struct StagedFile {
    name: &'static str,
    file: File,
    revision: Option<Revision>,
}

impl<'a> Stage<'a> {
    fn create(parent: &'a File, name: String) -> Result<Self> {
        mkdirat(parent, name.as_str(), Mode::RWXU).map_err(io_error)?;
        let stat = named_stat(parent, &name)?.ok_or_else(changed)?;
        if !owned(&stat, FileType::Directory) {
            return Err(changed());
        }
        let mut stage = Self {
            parent,
            name,
            identity: Identity::from(&stat),
            directory: None,
            files: Vec::new(),
            published: false,
        };
        let directory = File::from(
            openat(
                parent,
                stage.name.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io_error)?,
        );
        if Identity::from(&fstat(&directory).map_err(io_error)?) != stage.identity {
            return Err(changed());
        }
        fchmod(&directory, Mode::RWXU).map_err(io_error)?;
        stage.directory = Some(directory);
        Ok(stage)
    }

    fn write(&mut self, name: &'static str, bytes: &[u8]) -> Result<()> {
        let directory = self.directory.as_ref().expect("opened stage");
        let mode = Mode::RUSR | Mode::WUSR;
        let file = File::from(
            openat(
                directory,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                mode,
            )
            .map_err(io_error)?,
        );
        self.files.push(StagedFile {
            name,
            file,
            revision: None,
        });
        let staged = self.files.last_mut().expect("added stage file");
        fchmod(&staged.file, mode).map_err(io_error)?;
        staged.file.write_all(bytes)?;
        staged.revision = Some(Revision(fstat(&staged.file).map_err(io_error)?));
        staged.file.sync_all()?;
        Ok(())
    }

    fn verify_name(&self, name: &str) -> Result<()> {
        let stat = named_stat(self.parent, name)?.ok_or_else(changed)?;
        if Identity::from(&stat) != self.identity
            || !owned(&stat, FileType::Directory)
            || stat.st_mode & 0o7777 != 0o700
        {
            return Err(changed());
        }
        Ok(())
    }

    fn publish(mut self, destination: &str) -> Result<()> {
        let directory = self.directory.as_ref().expect("opened stage");
        directory.sync_all()?;
        for staged in &self.files {
            let named = named_stat(directory, staged.name)?.ok_or_else(changed)?;
            if !owned(&named, FileType::RegularFile)
                || named.st_nlink != 1
                || named.st_mode & 0o7777 != 0o600
                || Some(Revision(named)).as_ref() != staged.revision.as_ref()
            {
                return Err(changed());
            }
        }
        self.verify_name(&self.name)?;
        renameat_with(
            self.parent,
            self.name.as_str(),
            self.parent,
            destination,
            RenameFlags::NOREPLACE,
        )
        .map_err(io_error)?;
        // A failed post-rename sync must not remove a published before-image.
        self.published = true;
        self.parent.sync_all()?;
        self.verify_name(destination)
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        if let Some(directory) = &self.directory {
            for staged in &self.files {
                if let Ok(Some(named)) = named_stat(directory, staged.name)
                    && let Ok(held) = fstat(&staged.file)
                    && Identity::from(&named) == Identity::from(&held)
                {
                    let _ = unlinkat(directory, staged.name, AtFlags::empty());
                }
            }
        }
        if let Ok(Some(named)) = named_stat(self.parent, &self.name)
            && Identity::from(&named) == self.identity
        {
            let _ = unlinkat(self.parent, self.name.as_str(), AtFlags::REMOVEDIR);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn preserves_original_bytes_in_a_durable_private_directory() {
        let root = tempfile::tempdir().unwrap();
        let directory = super::super::restore::directory(root.path()).unwrap();
        let originals: &[(&str, &[u8])] = &[
            ("sources.json", b"{\xff\0\n   "),
            (SOUNDBOARD_FILE, b""),
            (VERSION_MARKER, b"old \r\n"),
        ];
        for (name, contents) in originals {
            fs::write(root.path().join(name), contents).unwrap();
        }
        fs::write(root.path().join("unmanaged"), b"leave here").unwrap();

        let raw = RawConfiguration::read(&directory, &|| Ok(())).unwrap();
        assert_eq!(raw.bytes("sources.json"), Some(originals[0].1));
        assert_eq!(raw.bytes("scenes.json"), None);
        let path = raw.publish(root.path(), &directory).unwrap();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("openwave-before-recovery-")
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o700
        );
        for (name, contents) in originals {
            let recovered = path.join(name);
            assert_eq!(fs::read(&recovered).unwrap(), *contents);
            assert_eq!(
                fs::metadata(recovered).unwrap().permissions().mode() & 0o7777,
                0o600
            );
            assert_eq!(fs::read(root.path().join(name)).unwrap(), *contents);
        }
        let manifest = path.join(MANIFEST);
        assert_eq!(
            fs::metadata(&manifest).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
        assert_eq!(manifest["schema"], 1);
        let files = manifest["files"].as_array().unwrap();
        assert_eq!(files.len(), CONFIG_FILES.len() + 2);
        for (name, contents) in originals {
            let entry = files.iter().find(|entry| entry["name"] == *name).unwrap();
            assert_eq!(entry["present"], true);
            assert_eq!(entry["size"], contents.len());
            assert_eq!(entry["sha256"], encode_blob(&Sha256::digest(contents)));
        }
        let absent = files
            .iter()
            .find(|entry| entry["name"] == "scenes.json")
            .unwrap();
        assert_eq!(absent["present"], false);
        assert!(absent["size"].is_null() && absent["sha256"].is_null());
        assert!(!path.join("unmanaged").exists());
        assert_eq!(
            fs::read(root.path().join("unmanaged")).unwrap(),
            b"leave here"
        );
        assert_eq!(fs::read_dir(path).unwrap().count(), originals.len() + 1);
    }

    #[test]
    fn rejects_symlinks_hardlinks_and_oversized_markers() {
        let root = tempfile::tempdir().unwrap();
        let directory = super::super::restore::directory(root.path()).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"private contents").unwrap();
        let name = root.path().join("sources.json");
        std::os::unix::fs::symlink(outside.path(), &name).unwrap();
        assert!(RawConfiguration::read(&directory, &|| Ok(())).is_err());
        fs::remove_file(&name).unwrap();
        fs::hard_link(outside.path(), &name).unwrap();
        assert!(RawConfiguration::read(&directory, &|| Ok(())).is_err());
        fs::remove_file(&name).unwrap();
        assert_eq!(fs::read(outside.path()).unwrap(), b"private contents");

        let marker = File::create(root.path().join(VERSION_MARKER)).unwrap();
        marker.set_len((MAX_MARKER_BYTES + 1) as u64).unwrap();
        assert!(RawConfiguration::read(&directory, &|| Ok(())).is_err());
    }

    #[test]
    fn rejects_stale_identity_even_if_an_editor_replaces_identical_bytes() {
        let root = tempfile::tempdir().unwrap();
        let directory = super::super::restore::directory(root.path()).unwrap();
        let source = root.path().join("sources.json");
        fs::write(&source, b"old").unwrap();
        let raw = RawConfiguration::read(&directory, &|| Ok(())).unwrap();
        let replacement = root.path().join("replacement");
        fs::write(&replacement, b"old").unwrap();
        fs::rename(replacement, &source).unwrap();
        let after = RawConfiguration::read(&directory, &|| Ok(())).unwrap();
        assert_eq!(raw.bytes("sources.json"), after.bytes("sources.json"));
        assert_ne!(raw, after);
        assert!(raw.publish(root.path(), &directory).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_publication_cleans_the_stage_but_preserves_the_destination() {
        let root = tempfile::tempdir().unwrap();
        let directory = super::super::restore::directory(root.path()).unwrap();
        let occupied = root.path().join("openwave-before-recovery-occupied");
        fs::create_dir(&occupied).unwrap();
        let sentinel = occupied.join("keep");
        fs::write(&sentinel, b"keep me").unwrap();
        let mut stage = Stage::create(&directory, ".stage".into()).unwrap();
        stage.write("sources.json", b"staged").unwrap();
        assert!(stage.publish("openwave-before-recovery-occupied").is_err());
        assert!(!root.path().join(".stage").exists());
        assert_eq!(fs::read(sentinel).unwrap(), b"keep me");
    }

    #[test]
    fn refuses_a_replaced_staged_file_without_removing_it() {
        let root = tempfile::tempdir().unwrap();
        let directory = super::super::restore::directory(root.path()).unwrap();
        let mut stage = Stage::create(&directory, ".stage".into()).unwrap();
        stage.write("sources.json", b"copied").unwrap();
        let staged = root.path().join(".stage/sources.json");
        fs::remove_file(&staged).unwrap();
        fs::write(&staged, b"unrelated").unwrap();
        assert!(stage.publish("openwave-before-recovery-replaced").is_err());
        assert!(
            !root
                .path()
                .join("openwave-before-recovery-replaced")
                .exists()
        );
        assert_eq!(fs::read(staged).unwrap(), b"unrelated");
    }
}

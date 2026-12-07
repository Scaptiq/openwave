//! Capture and restore only the managed blobs referenced by Soundboard metadata.
//! Publication is content-addressed and precedes metadata; unreferenced existing
//! blobs are never deleted or overwritten by restore.
use super::io_error;
use openwave_core::{
    backup::{
        MAX_SOUND_BACKUP_BYTES, MAX_SOUND_IMAGE_BYTES, MAX_SOUND_MEDIA_BYTES, SOUNDBOARD_FILE,
        SoundboardBackup, decode_blob, encode_blob,
    },
    model::{OperationError, Result},
    soundboard::library::{Library, MAX_LIBRARY_BYTES},
};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with, unlinkat};
use std::{collections::BTreeMap, fs::File, io::Write, os::unix::fs::MetadataExt};
#[cfg(test)]
use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

#[derive(Debug, PartialEq)]
pub(super) struct Captured {
    original: Option<Vec<u8>>,
    pub backup: SoundboardBackup,
}

fn read(directory: &File, name: &str, limit: usize) -> Result<Option<Vec<u8>>> {
    read_with(directory, name, limit, &|| Ok(()))
}
fn read_with(
    directory: &File,
    name: &str,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Vec<u8>>> {
    check()?;
    let fd = match openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(io_error(error)),
    };
    let mut file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(OperationError::invalid(format!(
            "Backup requires a bounded regular Soundboard file: {name}"
        )));
    }
    let bytes = super::read_bounded(&mut file, limit, check)?;
    if bytes.len() > limit {
        return Err(OperationError::invalid(
            "Soundboard backup exceeds media limit",
        ));
    }
    let after = file.metadata()?;
    if metadata.dev() != after.dev()
        || metadata.ino() != after.ino()
        || metadata.len() != after.len()
        || metadata.mode() != after.mode()
        || metadata.uid() != after.uid()
        || metadata.gid() != after.gid()
        || metadata.mtime() != after.mtime()
        || metadata.mtime_nsec() != after.mtime_nsec()
        || metadata.ctime() != after.ctime()
        || metadata.ctime_nsec() != after.ctime_nsec()
        || bytes.len() as u64 != metadata.len()
    {
        return Err(OperationError::unavailable(
            "Soundboard file changed while reading the backup",
        ));
    }
    Ok(Some(bytes))
}

fn asset_directory(root: &File, name: &str) -> Result<Option<File>> {
    match openat(
        root,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

#[cfg(test)]
pub(super) fn capture(root: &File) -> Result<Captured> {
    capture_with(root, &|| Ok(()))
}
pub(super) fn capture_with(root: &File, check: &dyn Fn() -> Result<()>) -> Result<Captured> {
    let original = read_with(root, SOUNDBOARD_FILE, MAX_LIBRARY_BYTES, check)?;
    let mut backup = SoundboardBackup {
        library: None,
        media: BTreeMap::new(),
        artwork: BTreeMap::new(),
    };
    if let Some(bytes) = &original {
        Library::decode(bytes)?;
        backup.library = Some(serde_json::from_slice(bytes)?);
    }
    let (media, artwork) = backup.referenced()?;
    let mut remaining = MAX_SOUND_BACKUP_BYTES;
    for (name, references, limit, blobs) in [
        (
            "soundboard-assets",
            media,
            MAX_SOUND_MEDIA_BYTES,
            &mut backup.media,
        ),
        (
            "soundboard-images",
            artwork,
            MAX_SOUND_IMAGE_BYTES,
            &mut backup.artwork,
        ),
    ] {
        if references.is_empty() {
            continue;
        }
        let directory = asset_directory(root, name)?
            .ok_or_else(|| OperationError::invalid("Referenced Soundboard assets are missing"))?;
        for id in references {
            check()?;
            let bytes =
                read_with(&directory, &id, limit.min(remaining), check)?.ok_or_else(|| {
                    OperationError::invalid(format!("Referenced Soundboard asset is missing: {id}"))
                })?;
            remaining -= bytes.len();
            blobs.insert(id, encode_blob(&bytes));
        }
    }
    backup.validate()?;
    check()?;
    Ok(Captured { original, backup })
}

fn require_private(directory: &File) -> Result<()> {
    let meta = directory.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(OperationError::invalid(
            "Soundboard restore requires private owned asset directories",
        ));
    }
    Ok(())
}

/// Verify all existing collision targets before publishing any blob or metadata.
pub(super) fn preflight(root: &File, backup: &SoundboardBackup) -> Result<()> {
    check_assets(root, backup, false)
}

pub(super) fn verify_installed(root: &File, backup: &SoundboardBackup) -> Result<()> {
    check_assets(root, backup, true)
}

fn check_assets(root: &File, backup: &SoundboardBackup, required: bool) -> Result<()> {
    for (name, blobs, limit) in [
        ("soundboard-assets", &backup.media, MAX_SOUND_MEDIA_BYTES),
        ("soundboard-images", &backup.artwork, MAX_SOUND_IMAGE_BYTES),
    ] {
        if blobs.is_empty() {
            continue;
        }
        if let Some(directory) = asset_directory(root, name)? {
            require_private(&directory)?;
            for (id, encoded) in blobs {
                if let Some(existing) = read(&directory, id, limit)? {
                    if encode_blob(&existing) != *encoded {
                        return Err(OperationError::invalid(
                            "Existing Soundboard asset conflicts with the backup",
                        ));
                    }
                } else if required {
                    return Err(OperationError::unavailable(
                        "Restored Soundboard asset disappeared",
                    ));
                }
            }
        } else if required {
            return Err(OperationError::unavailable(
                "Restored Soundboard directory disappeared",
            ));
        }
    }
    Ok(())
}

pub(super) fn install(
    root: &File,
    backup: &SoundboardBackup,
    published: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    for (name, blobs, limit) in [
        ("soundboard-assets", &backup.media, MAX_SOUND_MEDIA_BYTES),
        ("soundboard-images", &backup.artwork, MAX_SOUND_IMAGE_BYTES),
    ] {
        if blobs.is_empty() {
            continue;
        }
        match mkdirat(root, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
            Ok(()) => root.sync_all()?,
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io_error(error)),
        }
        let directory = asset_directory(root, name)?
            .ok_or_else(|| OperationError::invalid("Soundboard asset directory disappeared"))?;
        require_private(&directory)?;
        for (id, encoded) in blobs {
            // Recheck the no-clobber identity at publication as well as preflight.
            if let Some(existing) = read(&directory, id, limit)? {
                if encode_blob(&existing) != *encoded {
                    return Err(OperationError::invalid(
                        "Existing Soundboard asset conflicts with the backup",
                    ));
                }
            } else {
                let bytes = decode_blob(encoded, limit)?;
                publish(&directory, id, &bytes, limit)?;
            }
            let current = asset_directory(root, name)?.ok_or_else(|| {
                OperationError::unavailable("Soundboard directory disappeared during restore")
            })?;
            let expected = directory.metadata()?;
            let actual = current.metadata()?;
            if expected.dev() != actual.dev() || expected.ino() != actual.ino() {
                return Err(OperationError::unavailable(
                    "Soundboard directory changed during restore",
                ));
            }
            published()?;
        }
    }
    Ok(())
}

fn publish(directory: &File, id: &str, bytes: &[u8], limit: usize) -> Result<()> {
    let name = format!(".restore-{}", uuid::Uuid::new_v4().simple());
    let fd = openat(
        directory,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(io_error)?;
    let mut file = File::from(fd);
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        // Both names are resolved against the pinned directory, even if an
        // external editor renames/replaces its former path under the root.
        match renameat_with(
            directory,
            name.as_str(),
            directory,
            id,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io_error(error)),
        }
        if read(directory, id, limit)?.as_deref() != Some(bytes) {
            return Err(OperationError::invalid(
                "Soundboard asset changed during restore",
            ));
        }
        directory.sync_all()?;
        Ok(())
    })();
    let cleanup = match unlinkat(directory, name.as_str(), AtFlags::empty()) {
        Ok(()) => directory.sync_all().map_err(Into::into),
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(io_error(error)),
    };
    result.and(cleanup)
}

#[cfg(test)]
pub(super) fn test_fixture(root: &Path, tag: &str) -> SoundboardBackup {
    use sha2::{Digest, Sha256};
    let media = format!("managed audio {tag}").into_bytes();
    let image = format!("managed image {tag}").into_bytes();
    let media_id = encode_blob(&Sha256::digest(&media));
    let image_id = encode_blob(&Sha256::digest(&image));
    let library = serde_json::json!({
        "schema":1,"output_source":null,"multiple":true,"background_shortcuts":false,"gain":0.6,
        "categories":[{"id":"music","name":"Music"}],
        "sounds":[{"id":tag,"name":tag,"category":"music","asset":media_id,"image":image_id,
            "frames":48,"shortcut":null,"playback":{"mode":"loop","start":0,"end":48,"fade_in":0,"fade_out":0,"gain":1.0}}]
    });
    for (name, id, bytes) in [
        ("soundboard-assets", &media_id, &media),
        ("soundboard-images", &image_id, &image),
    ] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(name))
            .unwrap();
        fs::write(root.join(name).join(id), bytes).unwrap();
    }
    fs::write(
        root.join(SOUNDBOARD_FILE),
        serde_json::to_vec_pretty(&library).unwrap(),
    )
    .unwrap();
    SoundboardBackup {
        library: Some(library),
        media: [(media_id, encode_blob(&media))].into(),
        artwork: [(image_id, encode_blob(&image))].into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_keeps_exact_referenced_assets_and_does_not_create_missing_state() {
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        let absent = capture(&directory).unwrap();
        assert!(absent.backup.library.is_none());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        let expected = test_fixture(root.path(), "tone");
        fs::write(
            root.path().join("soundboard-assets/unreferenced"),
            b"preserve",
        )
        .unwrap();
        assert_eq!(capture(&directory).unwrap().backup, expected);
        assert!(root.path().join("soundboard-assets/unreferenced").exists());
    }

    #[test]
    fn capture_refuses_missing_corrupt_oversized_and_symlinked_media() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let expected = test_fixture(root.path(), "tone");
        let id = expected.media.keys().next().unwrap();
        let path = root.path().join("soundboard-assets").join(id);
        let directory = File::open(root.path()).unwrap();
        fs::write(&path, b"corrupt").unwrap();
        assert!(capture(&directory).is_err());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_SOUND_MEDIA_BYTES as u64 + 1)
            .unwrap();
        assert!(capture(&directory).is_err());
        fs::remove_file(&path).unwrap();
        assert!(capture(&directory).is_err());
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"outside").unwrap();
        symlink(outside.path(), &path).unwrap();
        assert!(capture(&directory).is_err());
        assert_eq!(fs::read(outside.path()).unwrap(), b"outside");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(root.path().join("soundboard-assets")).unwrap();
        symlink(
            outside.path().parent().unwrap(),
            root.path().join("soundboard-assets"),
        )
        .unwrap();
        assert!(capture(&directory).is_err());
    }

    #[test]
    fn capture_refuses_nonregular_or_linked_soundboard_metadata_without_opening_it() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        let path = root.path().join(SOUNDBOARD_FILE);
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"outside metadata").unwrap();
        symlink(outside.path(), &path).unwrap();
        assert!(capture(&directory).is_err());
        assert_eq!(fs::read(outside.path()).unwrap(), b"outside metadata");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(capture(&directory).is_err());
        fs::remove_dir(&path).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert!(capture(&directory).is_err());
    }

    #[test]
    fn publication_stays_in_the_pinned_directory_after_its_path_is_replaced() {
        use sha2::{Digest, Sha256};
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = root.path().join("soundboard-assets");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root_fd = File::open(root.path()).unwrap();
        let pinned = asset_directory(&root_fd, "soundboard-assets")
            .unwrap()
            .unwrap();
        let moved = root.path().join("moved-assets");
        fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(outside.path(), &path).unwrap();
        let bytes = b"verified asset";
        let id = encode_blob(&Sha256::digest(bytes));
        publish(&pinned, &id, bytes, MAX_SOUND_MEDIA_BYTES).unwrap();
        assert_eq!(fs::read(moved.join(&id)).unwrap(), bytes);
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert!(asset_directory(&root_fd, "soundboard-assets").is_err());
    }

    #[test]
    fn final_verification_detects_a_directory_replaced_by_an_empty_private_one() {
        let source = tempfile::tempdir().unwrap();
        let backup = test_fixture(source.path(), "restore");
        let destination = tempfile::tempdir().unwrap();
        let root = File::open(destination.path()).unwrap();
        assert!(preflight(&root, &backup).is_ok());
        assert!(verify_installed(&root, &backup).is_err());
        install(&root, &backup, &mut || Ok(())).unwrap();
        assert!(verify_installed(&root, &backup).is_ok());
        fs::rename(
            destination.path().join("soundboard-assets"),
            destination.path().join("moved-assets"),
        )
        .unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(destination.path().join("soundboard-assets"))
            .unwrap();
        assert!(verify_installed(&root, &backup).is_err());
    }
}

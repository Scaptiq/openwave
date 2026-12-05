//! Managed media staging. A staged blob is not a playable library entry until
//! a decoder has verified its content and measured its decoded frame count.
mod artwork;
mod decode;
mod library;
mod output;
mod session;
mod worker;
pub use decode::{DecodeBudget, DecodedMedia, decode_media, decode_media_in};
pub use library::{
    ArtworkLoadPlan, ArtworkPlan, ImportPlan, LibraryStore, LoadedArtwork, PlaybackPlan,
    PreparedArtwork, PreparedImport, PreparedPlayback, PreparedWaveform,
};
use openwave_core::model::{OperationError, Result};
pub use output::PlaybackOutput;
use rustix::fs::{Mode, OFlags, open};
pub use session::{PlaybackSession, SessionEvent};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
};
pub use worker::{PlaybackCommand, PlaybackReply, PlaybackWorker};

/// Wave Link's documented per-import limit is 50 MB (decimal bytes).
pub const MAX_IMPORT_BYTES: u64 = 50_000_000;
const EXTENSIONS: [&str; 7] = ["mp3", "wav", "ogg", "m4a", "aac", "flac", "wma"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedAsset {
    pub id: String,
    pub bytes: u64,
}

fn io_error(error: rustix::io::Errno) -> OperationError {
    std::io::Error::from(error).into()
}
fn regular(path: &Path) -> Result<File> {
    let file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_IMPORT_BYTES {
        return Err(OperationError::invalid(
            "Sound import requires a nonempty regular file no larger than 50 MB",
        ));
    }
    Ok(file)
}
fn copy_hash(mut input: File, mut output: impl Write) -> Result<StagedAsset> {
    let mut buffer = [0u8; 8192];
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > MAX_IMPORT_BYTES {
            return Err(OperationError::invalid("Sound import exceeds 50 MB"));
        }
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    if bytes == 0 {
        return Err(OperationError::invalid(
            "Sound import became empty while reading",
        ));
    }
    Ok(StagedAsset {
        id: crate::installation::digest_hex(hash.finalize()),
        bytes,
    })
}

/// Stage bytes under their SHA-256, with no overwrite and no source mutation.
/// Caller holds configuration ownership. `assets` is an application-managed
/// private directory, whose parent must already exist. Extensions are only an
/// admission filter; this operation does not claim codec/content validation.
pub fn stage_media(source: &Path, assets: &Path) -> Result<StagedAsset> {
    let extension = source
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !EXTENSIONS.contains(&extension.as_str()) {
        return Err(OperationError::invalid(
            "Choose MP3, WAV, OGG, M4A, AAC, FLAC or WMA audio",
        ));
    }
    let input = regular(source)?;
    let directory = asset_directory(assets)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".import-")
        .tempfile_in(assets)?;
    let asset = copy_hash(input, temporary.as_file_mut())?;
    temporary.as_file().sync_all()?;
    let destination = assets.join(&asset.id);
    match temporary.persist_noclobber(&destination) {
        Ok(_) => {}
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = copy_hash(regular(&destination)?, std::io::sink())?;
            if existing != asset {
                return Err(OperationError::invalid(
                    "Existing soundboard asset does not match its content hash",
                ));
            }
        }
        Err(error) => return Err(error.error.into()),
    }
    directory.sync_all()?;
    Ok(asset)
}

fn asset_directory(assets: &Path) -> Result<File> {
    match fs::DirBuilder::new().mode(0o700).create(assets) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let directory = File::from(
        open(
            assets,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_error)?,
    );
    let metadata = directory.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
        return Err(OperationError::invalid(
            "Soundboard assets require a private owned directory",
        ));
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn staging_is_content_addressed_and_does_not_change_selected_files() {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("assets");
        let first = root.path().join("first.WAV");
        let second = root.path().join("second.wav");
        // Staging is intentionally codec-agnostic: decoder validation follows.
        let bytes = b"selected media bytes";
        fs::write(&first, bytes).unwrap();
        fs::write(&second, bytes).unwrap();
        let a = stage_media(&first, &assets).unwrap();
        let b = stage_media(&second, &assets).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.bytes, bytes.len() as u64);
        assert_eq!(fs::read(assets.join(&a.id)).unwrap(), bytes);
        assert_eq!(fs::read(&first).unwrap(), bytes);
        assert_eq!(fs::read(&second).unwrap(), bytes);
        assert_eq!(fs::read_dir(&assets).unwrap().count(), 1);
        fs::write(assets.join(&a.id), b"tampered").unwrap();
        assert!(stage_media(&first, &assets).is_err());
        assert_eq!(fs::read(assets.join(&a.id)).unwrap(), b"tampered");
        assert_eq!(fs::read_dir(&assets).unwrap().count(), 1);
    }
    #[test]
    fn invalid_inputs_never_publish_assets() {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("assets");
        let source = root.path().join("clip.wav");
        fs::write(&source, b"").unwrap();
        assert!(stage_media(&source, &assets).is_err());
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_len(MAX_IMPORT_BYTES + 1)
            .unwrap();
        assert!(stage_media(&source, &assets).is_err());
        fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink("missing", &source).unwrap();
        assert!(stage_media(&source, &assets).is_err());
        fs::remove_file(&source).unwrap();
        fs::create_dir(&source).unwrap();
        assert!(stage_media(&source, &assets).is_err());
        let text = root.path().join("not-a-sound.txt");
        fs::write(&text, b"data").unwrap();
        assert!(stage_media(&text, &assets).is_err());
        assert!(!assets.exists());
    }
    #[test]
    fn existing_asset_symlink_is_not_followed_or_replaced() {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("assets");
        let source = root.path().join("clip.flac");
        fs::write(&source, b"media").unwrap();
        let asset = stage_media(&source, &assets).unwrap();
        fs::remove_file(assets.join(&asset.id)).unwrap();
        std::os::unix::fs::symlink(&source, assets.join(&asset.id)).unwrap();
        assert!(stage_media(&source, &assets).is_err());
        assert!(
            fs::symlink_metadata(assets.join(&asset.id))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(fs::read(&source).unwrap(), b"media");
    }
}

use super::{asset_directory, regular};
use openwave_core::{
    model::{OperationError, Result},
    soundboard::artwork::{Artwork, MAX_INPUT_BYTES, normalize},
};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
};

pub(super) fn selected(source: &Path, check: impl FnMut() -> Result<()>) -> Result<Artwork> {
    normalize(&read(source)?, check)
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>> {
    let file = regular(path)?;
    if file.metadata()?.len() > MAX_INPUT_BYTES as u64 {
        return Err(OperationError::invalid("Sound image exceeds 8 MiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(OperationError::invalid("Sound image exceeds 8 MiB"));
    }
    Ok(bytes)
}

pub(super) fn stage(artwork: &Artwork, directory: &Path) -> Result<String> {
    let owned = asset_directory(directory)?;
    let id = crate::installation::digest_hex(Sha256::digest(artwork.png()));
    let mut temporary = tempfile::Builder::new()
        .prefix(".image-")
        .tempfile_in(directory)?;
    temporary.write_all(artwork.png())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(directory.join(&id)) {
        Ok(_) => {}
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if read(&directory.join(&id))? != artwork.png() {
                return Err(OperationError::invalid(
                    "Stored sound image does not match its content hash",
                ));
            }
        }
        Err(error) => return Err(error.error.into()),
    }
    owned.sync_all()?;
    Ok(id)
}

pub(super) fn load(
    directory: &Path,
    id: &str,
    mut check: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    check()?;
    let bytes = read(&directory.join(id))?;
    if crate::installation::digest_hex(Sha256::digest(&bytes)) != id {
        return Err(OperationError::invalid(
            "Stored sound image does not match its content hash",
        ));
    }
    check()?;
    // Decode under the same bounds even after restart: a valid hash alone says
    // nothing about whether metadata imported from disk names a valid image.
    Ok(normalize(&bytes, check)?.png().to_vec())
}

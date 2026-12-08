//! Private local key material and public pairing codes for Wave Cast.

use super::transport::Identity;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use openwave_core::model::{ErrorCode, OperationError, Result};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, fchmod, openat, renameat_with, unlinkat};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

// Configuration backup and restore use their fixed file allowlist. The
// identity intentionally stays local when settings move to another machine.
const IDENTITY_FILE: &str = ".wavecast-identity";
const MAGIC: &[u8; 4] = b"OWI1";
const HEADER_BYTES: usize = 8;
const MAX_CERTIFICATE_BYTES: usize = 4096;
const MAX_KEY_BYTES: usize = 4096;
const MAX_FILE_BYTES: usize = HEADER_BYTES + MAX_CERTIFICATE_BYTES + MAX_KEY_BYTES;
const CODE_PREFIX: &str = "openwave-cast-v1:";

fn io_error(error: rustix::io::Errno) -> OperationError {
    std::io::Error::from(error).into()
}

fn corrupt() -> OperationError {
    OperationError::new(
        ErrorCode::CorruptStore,
        "The local Wave Cast identity is invalid or not private. Its existing file was preserved.",
    )
}

/// Reuse this installation's pairing identity. Concurrent callers see the
/// same pair, and an existing invalid credential never gets replaced.
pub fn load_or_create(config_root: &Path) -> Result<Identity> {
    let uid = rustix::process::geteuid().as_raw();
    let directory = File::from(crate::paths::open_directory_for_uid(
        config_root,
        true,
        uid,
    )?);
    if let Some(identity) = read(&directory, uid)? {
        // A concurrent creator could have just renamed the inode and still
        // be syncing its directory. Do not return that identity before the
        // name is durable.
        directory.sync_all()?;
        return Ok(identity);
    }
    let identity = Identity::generate().map_err(|error| {
        OperationError::unavailable(format!(
            "Could not generate the local Wave Cast identity: {error}"
        ))
    })?;
    publish(&directory, &identity)?;
    // A competing creator may already have published a different key. Always
    // return what was persisted rather than the candidate generated here.
    read(&directory, uid)?.ok_or_else(corrupt)
}

fn read(directory: &File, uid: u32) -> Result<Option<Identity>> {
    let file = match openat(
        directory,
        IDENTITY_FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(rustix::io::Errno::LOOP) => return Err(corrupt()),
        Err(error) => return Err(io_error(error)),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o600
        || !(HEADER_BYTES as u64..=MAX_FILE_BYTES as u64).contains(&metadata.len())
    {
        return Err(corrupt());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let header = bytes.get(..HEADER_BYTES).ok_or_else(corrupt)?;
    let certificate_size = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let key_size = usize::from(u16::from_be_bytes([header[6], header[7]]));
    if &header[..4] != MAGIC
        || !(1..=MAX_CERTIFICATE_BYTES).contains(&certificate_size)
        || !(1..=MAX_KEY_BYTES).contains(&key_size)
        || bytes.len() != HEADER_BYTES + certificate_size + key_size
    {
        return Err(corrupt());
    }
    let (certificate, private_key) = bytes[HEADER_BYTES..].split_at(certificate_size);
    Identity::from_der(certificate.to_vec(), private_key.to_vec())
        .map(Some)
        .map_err(|_| corrupt())
}

fn publish(directory: &File, identity: &Identity) -> Result<()> {
    let certificate = identity.certificate_der();
    let key = identity.private_key_pkcs8_der();
    if !(1..=MAX_CERTIFICATE_BYTES).contains(&certificate.len())
        || !(1..=MAX_KEY_BYTES).contains(&key.len())
    {
        return Err(OperationError::invalid(
            "Invalid local Wave Cast identity size",
        ));
    }
    let name = format!(".wavecast-key-{}", uuid::Uuid::new_v4().simple());
    let file_mode = Mode::RUSR | Mode::WUSR;
    let mut file = File::from(
        openat(
            directory,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            file_mode,
        )
        .map_err(io_error)?,
    );
    let result = (|| {
        fchmod(&file, file_mode).map_err(io_error)?;
        file.write_all(MAGIC)?;
        file.write_all(&(certificate.len() as u16).to_be_bytes())?;
        file.write_all(&(key.len() as u16).to_be_bytes())?;
        file.write_all(certificate)?;
        file.write_all(key)?;
        file.sync_all()?;
        match renameat_with(
            directory,
            name.as_str(),
            directory,
            IDENTITY_FILE,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
            Err(error) => Err(io_error(error)),
        }
    })();
    let cleanup = match unlinkat(directory, name.as_str(), AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(io_error(error)),
    };
    result.and(cleanup)?;
    directory.sync_all()?;
    Ok(())
}

fn validate_certificate(certificate: &[u8]) -> Result<()> {
    if !(1..=MAX_CERTIFICATE_BYTES).contains(&certificate.len())
        || rustls::RootCertStore::empty()
            .add(rustls::pki_types::CertificateDer::from(certificate))
            .is_err()
    {
        return Err(OperationError::invalid(
            "Invalid Wave Cast public certificate",
        ));
    }
    Ok(())
}

/// Encode only the public certificate in a versioned, pasteable ASCII code.
pub fn encode_share_code(certificate: &[u8]) -> Result<String> {
    validate_certificate(certificate)?;
    Ok(format!(
        "{CODE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(certificate)
    ))
}

pub fn decode_share_code(code: &str) -> Result<Vec<u8>> {
    let encoded = code
        .trim()
        .strip_prefix(CODE_PREFIX)
        .filter(|value| !value.is_empty() && value.len() <= MAX_CERTIFICATE_BYTES.div_ceil(3) * 4)
        .ok_or_else(|| OperationError::invalid("Invalid Wave Cast pairing code"))?;
    let certificate = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| OperationError::invalid("Invalid Wave Cast pairing code"))?;
    validate_certificate(&certificate)?;
    Ok(certificate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, sync::Barrier, thread};

    #[test]
    fn concurrent_creators_reuse_one_private_pair() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let start = Barrier::new(4);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        load_or_create(root).unwrap()
                    })
                })
                .collect();
            let persisted = load_or_create(root).unwrap();
            for worker in workers {
                let identity = worker.join().unwrap();
                assert_eq!(persisted.certificate_der(), identity.certificate_der());
                assert!(persisted.private_key_pkcs8_der() == identity.private_key_pkcs8_der());
            }
        });
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(root.join(IDENTITY_FILE)).unwrap().mode() & 0o7777,
            0o600
        );
    }

    #[test]
    fn invalid_or_nonprivate_identity_is_never_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = root.join(IDENTITY_FILE);
        load_or_create(root).unwrap();
        let original = fs::read(&path).unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            load_or_create(root).err().unwrap().code,
            ErrorCode::CorruptStore
        );
        assert!(fs::read(&path).unwrap() == original);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let other = root.join("other");
        fs::hard_link(&path, &other).unwrap();
        assert_eq!(
            load_or_create(root).err().unwrap().code,
            ErrorCode::CorruptStore
        );
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert_eq!(
            load_or_create(root).err().unwrap().code,
            ErrorCode::CorruptStore
        );
        assert!(fs::read(&other).unwrap() == original);

        fs::remove_file(&path).unwrap();
        fs::rename(&other, &path).unwrap();
        let mut malformed = original;
        malformed.push(0);
        fs::write(&path, &malformed).unwrap();
        assert_eq!(
            load_or_create(root).err().unwrap().code,
            ErrorCode::CorruptStore
        );
        assert!(fs::read(&path).unwrap() == malformed);
    }

    #[test]
    fn pairing_codes_round_trip_only_public_der() {
        let identity = Identity::generate().unwrap();
        let code = encode_share_code(identity.certificate_der()).unwrap();
        assert_eq!(
            decode_share_code(&format!("  {code}\n")).unwrap(),
            identity.certificate_der()
        );
        assert!(encode_share_code(identity.private_key_pkcs8_der()).is_err());
        assert!(decode_share_code(&code.replace(CODE_PREFIX, "wrong-version:")).is_err());
        assert!(decode_share_code(&format!("{CODE_PREFIX}{}", "a".repeat(8000))).is_err());
    }
}

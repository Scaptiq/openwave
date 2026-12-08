//! Private automatic OBS archives. A manifest is published before retention
//! removes anything, so a crash can leave an orphan but cannot erase a backup
//! that the durable manifest still advertises as active.
use openwave_core::{
    model::{ErrorCode, OperationError, Result},
    obs_backup::{MAX_ARCHIVE_BYTES, ObsAudioArchive},
};
use rustix::fs::{
    AtFlags, FlockOperation, Mode, OFlags, RenameFlags, flock, open, openat, renameat_with, statat,
    unlinkat,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

const MANIFEST: &str = ".obs-history.json";
const LOCK: &str = ".obs-history-lock";
const MAX_MANIFEST_BYTES: usize = 128 * 1024;
pub const RETAINED_ARCHIVES: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Connected,
    Changed,
    BeforeUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub path: PathBuf,
    pub created_unix_seconds: u64,
    pub reason: Reason,
    pub app_version: String,
    pub scene_collection: String,
    pub input_count: usize,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    created_unix_seconds: u64,
    reason: Reason,
    app_version: String,
    scene_collection: String,
    input_count: usize,
    bytes: u64,
    inode: u64,
    sha256: String,
    state_sha256: String,
}
impl Record {
    fn name(&self) -> String {
        format!("obs-auto-{}.json", self.id)
    }
    fn entry(&self, root: &Path) -> Entry {
        Entry {
            id: self.id.clone(),
            path: root.join(self.name()),
            created_unix_seconds: self.created_unix_seconds,
            reason: self.reason,
            app_version: self.app_version.clone(),
            scene_collection: self.scene_collection.clone(),
            input_count: self.input_count,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    entries: Vec<Record>,
    retired: Vec<Record>,
}
impl Default for Manifest {
    fn default() -> Self {
        Self {
            schema: 1,
            entries: Vec::new(),
            retired: Vec::new(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Witness {
    inode: u64,
    bytes: u64,
    sha256: String,
}
struct ReadFile {
    bytes: Vec<u8>,
    witness: Witness,
}

pub struct Store {
    root: PathBuf,
    directory: File,
    lock: File,
    manifest: Manifest,
    witness: Option<Witness>,
    poisoned: bool,
}

fn io(error: rustix::io::Errno) -> OperationError {
    std::io::Error::from(error).into()
}
fn changed() -> OperationError {
    OperationError::new(
        ErrorCode::Busy,
        "Automatic OBS history changed; preserve its files and reopen the connection",
    )
}
fn corrupt() -> OperationError {
    OperationError::new(
        ErrorCode::CorruptStore,
        "Automatic OBS history is invalid or modified; its existing files were preserved",
    )
}
fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Store {
    /// Keep a single store on the OBS worker. A second opener cannot prune or
    /// append while this owner retains its nonblocking exclusive history lock.
    pub fn open(root: &Path) -> Result<Self> {
        let root = std::path::absolute(root)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let directory = File::from(
            open(
                &root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io)?,
        );
        let held = directory.metadata()?;
        let named = std::fs::symlink_metadata(&root)?;
        if !held.is_dir()
            || held.uid() != rustix::process::getuid().as_raw()
            || held.mode() & 0o7777 != 0o700
            || !named.is_dir()
            || named.dev() != held.dev()
            || named.ino() != held.ino()
        {
            return Err(changed());
        }
        let lock = match openat(
            &directory,
            LOCK,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::EXIST) => File::from(
                openat(
                    &directory,
                    LOCK,
                    OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(io)?,
            ),
            Err(error) => return Err(io(error)),
        };
        let mut store = Self {
            root,
            directory,
            lock,
            manifest: Manifest::default(),
            witness: None,
            poisoned: false,
        };
        store.verify_directory()?;
        let held = store.lock.metadata()?;
        if !store.private_file(&held) || held.len() != 0 {
            return Err(corrupt());
        }
        flock(&store.lock, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            if error == rustix::io::Errno::WOULDBLOCK || error == rustix::io::Errno::AGAIN {
                OperationError::new(
                    ErrorCode::Busy,
                    "Automatic OBS history is already owned by another connection",
                )
            } else {
                io(error)
            }
        })?;
        if let Some(file) = store.read_named(MANIFEST, MAX_MANIFEST_BYTES)? {
            store.manifest = serde_json::from_slice(&file.bytes).map_err(|_| corrupt())?;
            store.witness = Some(file.witness);
        }
        store.validate_manifest()?;
        // A missing active archive was explicitly removed or lost externally.
        // Drop only that reference; never adopt unreferenced files by filename.
        let mut reconciled = store.manifest.clone();
        reconciled.entries.clear();
        for record in &store.manifest.entries {
            if store.read_record(record)?.is_some() {
                reconciled.entries.push(record.clone());
            }
        }
        if reconciled.entries.len() != store.manifest.entries.len() {
            store.publish_manifest(reconciled)?;
        }
        store.finish_retention()?;
        Ok(store)
    }

    pub fn snapshot(
        &mut self,
        archive: &ObsAudioArchive,
        reason: Reason,
        app_version: &str,
    ) -> Result<Option<Entry>> {
        self.verify()?;
        archive.validate()?;
        if !text(app_version, 128) {
            return Err(OperationError::invalid(
                "Invalid automatic OBS backup version",
            ));
        }
        for record in &self.manifest.entries {
            if self.read_record(record)?.is_none() {
                return Err(changed());
            }
        }
        let state_sha256 = state_digest(archive)?;
        if let Some(previous) = self.manifest.entries.first() {
            // Metadata does not manufacture an audio change. BeforeUpdate is
            // an explicit caller-supplied event that always keeps a fresh
            // capture, even when a fork update retains its producer version.
            if previous.state_sha256 == state_sha256 && reason != Reason::BeforeUpdate {
                return Ok(None);
            }
        }
        let bytes = archive.encode()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("obs-auto-{id}.json");
        let witness = self.publish_new(&name, &bytes)?;
        let record = Record {
            id,
            created_unix_seconds: archive.created_unix_seconds,
            reason,
            app_version: app_version.into(),
            scene_collection: archive.scene_collection.clone(),
            input_count: archive.inputs.len(),
            bytes: witness.bytes,
            inode: witness.inode,
            sha256: witness.sha256,
            state_sha256,
        };
        let entry = record.entry(&self.root);
        let mut manifest = self.manifest.clone();
        manifest.entries.insert(0, record);
        let retained = RETAINED_ARCHIVES.min(manifest.entries.len());
        manifest.retired.extend(manifest.entries.drain(retained..));
        self.publish_manifest(manifest)?;
        self.finish_retention()?;
        Ok(Some(entry))
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        self.verify()?;
        for record in &self.manifest.entries {
            if self.read_record(record)?.is_none() {
                return Err(changed());
            }
        }
        Ok(self
            .manifest
            .entries
            .iter()
            .map(|record| record.entry(&self.root))
            .collect())
    }

    pub fn load(&self, id: &str) -> Result<ObsAudioArchive> {
        self.verify()?;
        let record = self
            .manifest
            .entries
            .iter()
            .find(|record| record.id == id)
            .ok_or_else(|| OperationError::invalid("Select an existing automatic OBS backup"))?;
        self.read_record(record)?.ok_or_else(changed)
    }

    fn private_file(&self, metadata: &std::fs::Metadata) -> bool {
        metadata.is_file()
            && metadata.dev()
                == self
                    .directory
                    .metadata()
                    .map_or(u64::MAX, |metadata| metadata.dev())
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.mode() & 0o7777 == 0o600
            && metadata.nlink() == 1
    }
    fn verify_directory(&self) -> Result<()> {
        let held = self.directory.metadata()?;
        let named = std::fs::symlink_metadata(&self.root)?;
        if !held.is_dir()
            || held.uid() != rustix::process::getuid().as_raw()
            || held.mode() & 0o7777 != 0o700
            || !named.is_dir()
            || named.dev() != held.dev()
            || named.ino() != held.ino()
        {
            return Err(changed());
        }
        let lock = self.lock.metadata()?;
        let named = statat(&self.directory, LOCK, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        if !self.private_file(&lock)
            || lock.len() != 0
            || lock.dev() != named.st_dev
            || lock.ino() != named.st_ino
        {
            return Err(changed());
        }
        Ok(())
    }
    fn verify(&self) -> Result<()> {
        if self.poisoned {
            return Err(changed());
        }
        self.verify_directory()?;
        let actual = self
            .read_named(MANIFEST, MAX_MANIFEST_BYTES)?
            .map(|file| file.witness);
        if actual != self.witness {
            return Err(changed());
        }
        Ok(())
    }
    fn validate_manifest(&self) -> Result<()> {
        if self.manifest.schema != 1
            || self.manifest.entries.len() > RETAINED_ARCHIVES
            || self.manifest.retired.len() > RETAINED_ARCHIVES
        {
            return Err(corrupt());
        }
        let mut ids = BTreeSet::new();
        for record in self.manifest.entries.iter().chain(&self.manifest.retired) {
            if !hex(&record.id, 32)
                || !hex(&record.sha256, 64)
                || !hex(&record.state_sha256, 64)
                || record.inode == 0
                || record.bytes == 0
                || record.bytes > MAX_ARCHIVE_BYTES as u64
                || !text(&record.app_version, 128)
                || !text(&record.scene_collection, 1024)
                || record.input_count > openwave_core::obs_backup::MAX_INPUTS
                || !ids.insert(&record.id)
            {
                return Err(corrupt());
            }
        }
        Ok(())
    }
    fn read_named(&self, name: &str, limit: usize) -> Result<Option<ReadFile>> {
        let mut file = match openat(
            &self.directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(io(error)),
        };
        let before = file.metadata()?;
        if !self.private_file(&before) || before.len() > limit as u64 {
            return Err(corrupt());
        }
        let mut bytes = Vec::new();
        Read::take(&mut file, limit as u64 + 1).read_to_end(&mut bytes)?;
        let after = file.metadata()?;
        let named = statat(&self.directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
        if !self.private_file(&after)
            || before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.len() != after.len()
            || before.mtime() != after.mtime()
            || before.mtime_nsec() != after.mtime_nsec()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
            || bytes.len() as u64 != before.len()
            || after.dev() != named.st_dev
            || after.ino() != named.st_ino
        {
            return Err(changed());
        }
        Ok(Some(ReadFile {
            witness: Witness {
                inode: after.ino(),
                bytes: after.len(),
                sha256: digest(&bytes),
            },
            bytes,
        }))
    }
    fn read_record(&self, record: &Record) -> Result<Option<ObsAudioArchive>> {
        let Some(file) = self.read_named(&record.name(), MAX_ARCHIVE_BYTES)? else {
            return Ok(None);
        };
        if file.witness.inode != record.inode
            || file.witness.bytes != record.bytes
            || file.witness.sha256 != record.sha256
        {
            return Err(corrupt());
        }
        let archive = ObsAudioArchive::decode(&file.bytes)?;
        if archive.created_unix_seconds != record.created_unix_seconds
            || archive.scene_collection != record.scene_collection
            || archive.inputs.len() != record.input_count
            || state_digest(&archive)? != record.state_sha256
        {
            return Err(corrupt());
        }
        Ok(Some(archive))
    }
    fn stage(&self, bytes: &[u8]) -> Result<(String, Witness)> {
        let name = format!(".obs-history-tmp-{}", uuid::Uuid::new_v4().simple());
        let mut file = File::from(
            openat(
                &self.directory,
                name.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(io)?,
        );
        let write = (|| -> Result<Witness> {
            file.write_all(bytes)?;
            file.sync_all()?;
            let held = file.metadata()?;
            let named =
                statat(&self.directory, name.as_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
            if !self.private_file(&held) || held.dev() != named.st_dev || held.ino() != named.st_ino
            {
                return Err(changed());
            }
            Ok(Witness {
                inode: held.ino(),
                bytes: held.len(),
                sha256: digest(bytes),
            })
        })();
        // A failed/uncertain write remains an unreferenced private file. Never
        // unlink an unexpected name on a failure path merely to tidy it up.
        write.map(|witness| (name, witness))
    }
    fn publish_new(&mut self, name: &str, bytes: &[u8]) -> Result<Witness> {
        self.verify()?;
        let (temporary, witness) = self.stage(bytes)?;
        let result = (|| -> Result<()> {
            self.verify()?;
            renameat_with(
                &self.directory,
                temporary.as_str(),
                &self.directory,
                name,
                RenameFlags::NOREPLACE,
            )
            .map_err(io)?;
            self.directory.sync_all()?;
            self.verify_directory()?;
            if self
                .read_named(name, MAX_ARCHIVE_BYTES)?
                .map(|file| file.witness)
                != Some(witness.clone())
            {
                return Err(changed());
            }
            Ok(())
        })();
        if self
            .read_named(&temporary, MAX_ARCHIVE_BYTES)
            .ok()
            .flatten()
            .map(|file| file.witness)
            == Some(witness.clone())
        {
            let _ = unlinkat(&self.directory, temporary.as_str(), AtFlags::empty());
        }
        if let Err(error) = result {
            self.poisoned = true;
            return Err(error);
        }
        Ok(witness)
    }
    fn publish_manifest(&mut self, manifest: Manifest) -> Result<()> {
        self.verify()?;
        let bytes = serde_json::to_vec(&manifest)?;
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(corrupt());
        }
        let (temporary, witness) = self.stage(&bytes)?;
        let previous = self.witness.clone();
        let result = (|| -> Result<()> {
            self.verify()?;
            if previous.is_some() {
                // Exchange preserves the displaced file until its identity and
                // bytes have been checked. An external replacement is never
                // silently overwritten or deleted as an old manifest.
                renameat_with(
                    &self.directory,
                    temporary.as_str(),
                    &self.directory,
                    MANIFEST,
                    RenameFlags::EXCHANGE,
                )
                .map_err(io)?;
                if self
                    .read_named(&temporary, MAX_MANIFEST_BYTES)
                    .ok()
                    .flatten()
                    .map(|file| file.witness)
                    != previous
                {
                    if self
                        .read_named(MANIFEST, MAX_MANIFEST_BYTES)
                        .ok()
                        .flatten()
                        .map(|file| file.witness)
                        == Some(witness.clone())
                    {
                        let _ = renameat_with(
                            &self.directory,
                            temporary.as_str(),
                            &self.directory,
                            MANIFEST,
                            RenameFlags::EXCHANGE,
                        );
                        let _ = self.directory.sync_all();
                    }
                    return Err(changed());
                }
            } else {
                renameat_with(
                    &self.directory,
                    temporary.as_str(),
                    &self.directory,
                    MANIFEST,
                    RenameFlags::NOREPLACE,
                )
                .map_err(io)?;
            }
            self.directory.sync_all()?;
            self.verify_directory()?;
            if self
                .read_named(MANIFEST, MAX_MANIFEST_BYTES)?
                .map(|file| file.witness)
                != Some(witness.clone())
            {
                return Err(changed());
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.poisoned = true;
            return Err(error);
        }
        // Only a positively verified displaced manifest belongs to us. The
        // initial publication moved the temporary name and needs no cleanup.
        if let Some(previous) = previous {
            if self
                .read_named(&temporary, MAX_MANIFEST_BYTES)
                .ok()
                .flatten()
                .map(|file| file.witness)
                != Some(previous)
            {
                self.poisoned = true;
                return Err(changed());
            }
            if let Err(error) = unlinkat(&self.directory, temporary.as_str(), AtFlags::empty()) {
                self.poisoned = true;
                return Err(io(error));
            }
            if let Err(error) = self.directory.sync_all() {
                self.poisoned = true;
                return Err(error.into());
            }
        }
        self.manifest = manifest;
        self.witness = Some(witness);
        Ok(())
    }
    fn finish_retention(&mut self) -> Result<()> {
        self.verify()?;
        if self.manifest.retired.is_empty() {
            return Ok(());
        }
        // Validate every pending deletion first, so a foreign file cannot make
        // recovery partially prune other entries before reporting corruption.
        for record in &self.manifest.retired {
            let _ = self.read_record(record)?;
        }
        for record in &self.manifest.retired {
            self.verify()?;
            if self.read_record(record)?.is_none() {
                continue;
            }
            let quarantine = format!(
                ".obs-retired-{}-{}",
                record.id,
                uuid::Uuid::new_v4().simple()
            );
            renameat_with(
                &self.directory,
                record.name().as_str(),
                &self.directory,
                quarantine.as_str(),
                RenameFlags::NOREPLACE,
            )
            .map_err(io)?;
            let moved = self
                .read_named(&quarantine, MAX_ARCHIVE_BYTES)
                .ok()
                .flatten();
            let expected = Witness {
                inode: record.inode,
                bytes: record.bytes,
                sha256: record.sha256.clone(),
            };
            if moved.as_ref().map(|file| &file.witness) != Some(&expected) {
                // Preserve an unexpected replacement even when it raced the
                // preflight. If its old name was reoccupied, keep quarantine.
                let _ = renameat_with(
                    &self.directory,
                    quarantine.as_str(),
                    &self.directory,
                    record.name().as_str(),
                    RenameFlags::NOREPLACE,
                );
                let _ = self.directory.sync_all();
                self.poisoned = true;
                return Err(changed());
            }
            self.verify()?;
            unlinkat(&self.directory, quarantine.as_str(), AtFlags::empty()).map_err(io)?;
            self.directory.sync_all()?;
        }
        let mut manifest = self.manifest.clone();
        manifest.retired.clear();
        self.publish_manifest(manifest)
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = flock(&self.lock, FlockOperation::Unlock);
    }
}

/// A state change is an OBS audio/identity change, not a capture timestamp,
/// device display-label, distribution/version provenance or association hint.
fn state_digest(archive: &ObsAudioArchive) -> Result<String> {
    #[derive(Serialize)]
    struct Input<'a> {
        name: &'a str,
        uuid: &'a Option<String>,
        kind: &'a str,
        muted: bool,
        volume: f32,
        tracks: [bool; 6],
        balance: f32,
        offset: i64,
        monitor: openwave_core::obs_backup::MonitorType,
        device: Option<&'a str>,
    }
    #[derive(Serialize)]
    struct Audio<'a> {
        scene_collection: &'a str,
        inputs: Vec<Input<'a>>,
    }
    let mut inputs: Vec<_> = archive
        .inputs
        .iter()
        .map(|input| Input {
            name: &input.name,
            uuid: &input.uuid,
            kind: &input.kind,
            muted: input.muted,
            volume: if input.volume_mul == 0.0 {
                0.0
            } else {
                input.volume_mul as f32
            },
            tracks: input.tracks,
            balance: if input.balance == 0.0 {
                0.0
            } else {
                input.balance as f32
            },
            offset: input.sync_offset_ms,
            monitor: input.monitor_type,
            device: input.device.as_ref().map(|device| device.value.as_str()),
        })
        .collect();
    inputs.sort_by(|left, right| {
        (&left.name, &left.uuid, &left.kind).cmp(&(&right.name, &right.uuid, &right.kind))
    });
    Ok(digest(&serde_json::to_vec(&Audio {
        scene_collection: &archive.scene_collection,
        inputs,
    })?))
}

#[cfg(test)]
mod tests;

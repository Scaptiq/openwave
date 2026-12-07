//! Persisted library transactions. Caller holds the configuration lease and
//! serializes changes. Failed decoding never publishes a playable entry.
use super::{DecodeBudget, StagedAsset, decode_media, regular, stage_media};
use openwave_core::{
    model::{ErrorCode, OperationError, Result},
    soundboard::{
        Clip, Playback, PlaybackMode, Waveform,
        library::{Library, MAX_LIBRARY_BYTES, Sound},
    },
};
use rustix::fs::{Mode, OFlags, open};
use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct LibraryStore {
    root: PathBuf,
    directory: File,
    original: Option<Vec<u8>>,
    library: Library,
    uncertain: bool,
    backup_witness: Arc<()>,
    undo: VecDeque<Vec<u8>>,
    redo: VecDeque<Vec<u8>>,
}
const HISTORY_ENTRIES: usize = 64;
const HISTORY_BYTES: usize = 16 * 1024 * 1024;
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let fd = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(std::io::Error::from(error).into()),
    };
    let file = File::from(fd);
    if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_LIBRARY_BYTES as u64 {
        return Err(OperationError::invalid("Invalid soundboard library file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_LIBRARY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LIBRARY_BYTES {
        return Err(OperationError::invalid(
            "Soundboard library exceeds size limit",
        ));
    }
    Ok(Some(bytes))
}
impl LibraryStore {
    /// Root must already exist and belong to the controller's configuration
    /// lease. Missing metadata stays absent; malformed metadata is never reset.
    pub fn open(root: &Path) -> Result<Self> {
        let directory = File::from(
            open(
                root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?,
        );
        let original = read(&root.join("soundboard.json"))?;
        let library = original
            .as_deref()
            .map(Library::decode)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            root: root.into(),
            directory,
            original,
            library,
            uncertain: false,
            backup_witness: Arc::new(()),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        })
    }
    pub fn current(&self) -> &Library {
        &self.library
    }
    pub(crate) fn backup_witness(&self) -> Arc<()> {
        self.backup_witness.clone()
    }

    pub fn plan_artwork(&self, expected: &Sound) -> Result<ArtworkPlan> {
        self.require_sound(expected)?;
        Ok(ArtworkPlan {
            root: self.root.clone(),
            expected: expected.clone(),
        })
    }

    /// Capture image identity without file IO; preparation runs on a worker.
    pub fn plan_artwork_load(&self, sound: &str) -> Result<ArtworkLoadPlan> {
        let sound = self
            .library
            .sounds
            .iter()
            .find(|entry| entry.id == sound)
            .ok_or_else(|| OperationError::unavailable("Sound no longer exists"))?;
        let image = sound
            .image
            .clone()
            .ok_or_else(|| OperationError::unavailable("Sound has no image"))?;
        Ok(ArtworkLoadPlan {
            root: self.root.clone(),
            sound: sound.id.clone(),
            image,
        })
    }

    pub fn resolve_artwork(
        &self,
        prepared: LoadedArtwork,
        cancel: &AtomicBool,
    ) -> Result<Arc<Vec<u8>>> {
        check_cancel(cancel)?;
        if prepared.root != self.root
            || !self.library.sounds.iter().any(|sound| {
                sound.id == prepared.sound
                    && sound.image.as_deref() == Some(prepared.image.as_str())
            })
        {
            return Err(OperationError::unavailable(
                "Sound image changed while loading",
            ));
        }
        Ok(prepared.png)
    }

    fn require_sound(&self, expected: &Sound) -> Result<()> {
        if self
            .library
            .sounds
            .iter()
            .find(|sound| sound.id == expected.id)
            != Some(expected)
        {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Sound changed; reopen its image settings",
            ));
        }
        Ok(())
    }

    pub fn commit_artwork(&mut self, prepared: PreparedArtwork, cancel: &AtomicBool) -> Result<()> {
        check_cancel(cancel)?;
        if prepared.root != self.root {
            return Err(OperationError::invalid(
                "Sound image belongs to a different library",
            ));
        }
        self.require_sound(&prepared.expected)?;
        let id = super::artwork::stage(&prepared.artwork, &self.root.join("soundboard-images"))?;
        check_cancel(cancel)?;
        self.set_artwork(&prepared.expected, Some(id))
    }

    pub fn clear_artwork(&mut self, expected: &Sound) -> Result<()> {
        self.set_artwork(expected, None)
    }

    fn set_artwork(&mut self, expected: &Sound, image: Option<String>) -> Result<()> {
        self.require_sound(expected)?;
        let mut candidate = self.library.clone();
        candidate
            .sounds
            .iter_mut()
            .find(|sound| sound.id == expected.id)
            .unwrap()
            .image = image;
        self.publish(candidate)
    }

    fn publish(&mut self, candidate: Library) -> Result<()> {
        let previous = self.library.encode()?;
        let changed = candidate != self.library;
        self.persist(candidate)?;
        if changed {
            self.undo.push_back(previous);
            self.redo.clear();
            self.trim_history();
            // Collection is maintenance after the durable metadata commit.
            // A cleanup error must not report the already-saved edit as failed.
            let _ = self.collect_unused_artwork();
        }
        Ok(())
    }

    fn trim_history(&mut self) {
        while self.undo.len() + self.redo.len() > HISTORY_ENTRIES
            || self
                .undo
                .iter()
                .chain(&self.redo)
                .map(Vec::len)
                .sum::<usize>()
                > HISTORY_BYTES
        {
            if self.undo.pop_front().is_none() {
                self.redo.pop_front();
            }
        }
    }

    /// Delete only verified content-addressed images unreachable from current
    /// metadata or retained undo/redo snapshots. Call after serialized changes.
    pub fn collect_unused_artwork(&self) -> Result<usize> {
        let mut retained: std::collections::HashSet<String> = self
            .library
            .sounds
            .iter()
            .filter_map(|sound| sound.image.clone())
            .collect();
        for bytes in self.undo.iter().chain(&self.redo) {
            let snapshot = Library::decode(bytes)?;
            retained.extend(snapshot.sounds.into_iter().filter_map(|sound| sound.image));
        }
        super::artwork::collect(&self.root.join("soundboard-images"), &retained)
    }

    pub fn can_undo(&self) -> bool {
        !self.uncertain && !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.uncertain && !self.redo.is_empty()
    }

    /// Restore a committed in-session snapshot, including removed/imported
    /// identities. Original managed assets are retained; playback revalidates
    /// them normally. The controller must stop affected audio before calling.
    pub fn undo(&mut self) -> Result<()> {
        self.restore_history(false)
    }

    pub fn redo(&mut self) -> Result<()> {
        self.restore_history(true)
    }

    /// Inspect the next restoration so the controller can validate references
    /// before stopping playback or changing the library.
    pub fn history_candidate(&self, redo: bool) -> Result<Library> {
        let stack = if redo { &self.redo } else { &self.undo };
        let previous = stack
            .back()
            .ok_or_else(|| OperationError::invalid("No soundboard change to restore"))?;
        Library::decode(previous)
    }

    fn restore_history(&mut self, redo: bool) -> Result<()> {
        let candidate = self.history_candidate(redo)?;
        let current = self.library.encode()?;
        // Keep both stacks intact unless the durable transaction succeeds.
        // External edits and uncertain writes use the normal save guards.
        self.persist(candidate)?;
        let (source, destination) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        source.pop_back();
        destination.push_back(current);
        self.trim_history();
        // History now contains exactly the snapshots that can still be restored.
        let _ = self.collect_unused_artwork();
        Ok(())
    }

    fn persist(&mut self, candidate: Library) -> Result<()> {
        let bytes = candidate.encode()?;
        if self.uncertain {
            return Err(OperationError::unavailable(
                "Reopen the soundboard library after its previous save failure",
            ));
        }
        if read(&self.root.join("soundboard.json"))? != self.original {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Soundboard library changed externally; reload before saving",
            ));
        }
        // Once writing begins, an IO failure may leave a committed rename.
        // Freeze edits until reopen instead of claiming the old in-memory view.
        self.uncertain = true;
        self.backup_witness = Arc::new(());
        crate::store::atomic_write(&self.root.join("soundboard.json"), &bytes)?;
        self.directory.sync_all()?;
        self.original = Some(bytes);
        self.library = candidate;
        self.uncertain = false;
        Ok(())
    }

    /// Edit settings, categories, sound order, trims or remove entries. New
    /// media identities/lengths must come through validated import, not metadata.
    pub fn save_metadata(&mut self, candidate: Library) -> Result<()> {
        // The current library is validated and has unique IDs. Index it once:
        // gain/category/order edits must not scan up to 10,000 old sounds for
        // every candidate entry while the controller owns the transaction.
        let originals: std::collections::HashMap<_, _> = self
            .library
            .sounds
            .iter()
            .map(|sound| (sound.id.as_str(), sound))
            .collect();
        for sound in &candidate.sounds {
            if !originals.get(sound.id.as_str()).is_some_and(|old| {
                old.asset == sound.asset && old.frames == sound.frames && old.image == sound.image
            }) {
                return Err(OperationError::invalid(
                    "Sound media must be imported before saving metadata",
                ));
            }
        }
        self.publish(candidate)
    }

    /// Build a movable preparation request without doing disk IO. The caller
    /// keeps configuration ownership until preparation has joined or cancelled.
    pub fn plan_import(&self, name: String, category: Option<String>) -> Result<ImportPlan> {
        let mut candidate = self.library.clone();
        let id = uuid::Uuid::new_v4().to_string();
        // Validate user metadata before copying or decoding any media.
        candidate.sounds.push(Sound {
            id,
            name,
            category,
            asset: "0".repeat(64),
            image: None,
            frames: 1,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 0,
                end: 1,
                fade_in: 0,
                fade_out: 0,
                gain: 1.0,
            },
            shortcut: None,
        });
        candidate.validate()?;
        Ok(ImportPlan {
            root: self.root.clone(),
            sound: candidate.sounds.pop().expect("validated import candidate"),
        })
    }

    /// Publish against the current library, preserving intervening edits. A
    /// removed category or another invalidated reference rejects the import.
    pub fn commit_import(
        &mut self,
        prepared: PreparedImport,
        cancel: &AtomicBool,
    ) -> Result<Arc<Clip>> {
        check_cancel(cancel)?;
        if prepared.root != self.root {
            return Err(OperationError::invalid(
                "Prepared sound belongs to a different library",
            ));
        }
        let mut candidate = self.library.clone();
        candidate.sounds.push(prepared.sound);
        self.publish(candidate)?;
        Ok(prepared.clip)
    }

    pub fn import(
        &mut self,
        source: &Path,
        name: String,
        category: Option<String>,
        cache: &Path,
        budget: DecodeBudget,
        cancel: &AtomicBool,
    ) -> Result<Arc<Clip>> {
        let prepared = self
            .plan_import(name, category)?
            .prepare(source, cache, budget, cancel)?;
        self.commit_import(prepared, cancel)
    }

    /// Rebuild a cache from the managed original after restart. Never trust a
    /// persisted frame count or hash without rechecking the decoded media.
    pub fn load_clip(
        &self,
        id: &str,
        cache: &Path,
        budget: DecodeBudget,
        cancel: &AtomicBool,
    ) -> Result<Arc<Clip>> {
        let prepared = self.plan_playback(id)?.prepare(cache, budget, cancel)?;
        Ok(self.resolve_playback(prepared, cancel)?.0)
    }

    /// Capture media identity without IO so decoding can run off the controller.
    pub fn plan_playback(&self, id: &str) -> Result<PlaybackPlan> {
        let sound = self
            .library
            .sounds
            .iter()
            .find(|sound| sound.id == id)
            .ok_or_else(|| OperationError::invalid("Unknown sound"))?;
        Ok(PlaybackPlan {
            root: self.root.clone(),
            sound: sound.clone(),
        })
    }

    /// Recheck a background load against current metadata before triggering.
    /// Use current trims/gain/mode; removal or replacement invalidates the load.
    pub fn resolve_playback(
        &self,
        prepared: PreparedPlayback,
        cancel: &AtomicBool,
    ) -> Result<(Arc<Clip>, Playback)> {
        check_cancel(cancel)?;
        let sound = self
            .library
            .sounds
            .iter()
            .find(|sound| {
                sound.id == prepared.sound.id
                    && sound.asset == prepared.sound.asset
                    && sound.frames == prepared.sound.frames
            })
            .filter(|_| self.root == prepared.root)
            .ok_or_else(|| {
                OperationError::unavailable("Sound changed or was removed while loading")
            })?;
        Ok((prepared.clip, sound.playback))
    }

    /// Analysis is valid across metadata edits, but never across removed media
    /// or a different configuration root. No library writes are performed.
    pub fn resolve_waveform(
        &self,
        prepared: PreparedWaveform,
        cancel: &AtomicBool,
    ) -> Result<Arc<Waveform>> {
        check_cancel(cancel)?;
        if self.root != prepared.root
            || !self.library.sounds.iter().any(|sound| {
                sound.id == prepared.sound.id
                    && sound.asset == prepared.sound.asset
                    && sound.frames == prepared.sound.frames
            })
        {
            return Err(OperationError::unavailable(
                "Sound changed or was removed while analysing its waveform",
            ));
        }
        Ok(prepared.waveform)
    }
}

/// No metadata writes occur during preparation. Fields are private so only a
/// successfully decoded original can become a PreparedImport.
pub struct ImportPlan {
    root: PathBuf,
    sound: Sound,
}
pub struct ArtworkPlan {
    root: PathBuf,
    expected: Sound,
}
pub struct ArtworkLoadPlan {
    root: PathBuf,
    sound: String,
    image: String,
}
pub struct LoadedArtwork {
    root: PathBuf,
    sound: String,
    image: String,
    png: Arc<Vec<u8>>,
}
impl ArtworkLoadPlan {
    pub fn prepare(self, cancel: &AtomicBool) -> Result<LoadedArtwork> {
        let png = super::artwork::load(&self.root.join("soundboard-images"), &self.image, || {
            check_cancel(cancel)
        })?;
        Ok(LoadedArtwork {
            root: self.root,
            sound: self.sound,
            image: self.image,
            png: Arc::new(png),
        })
    }
}
pub struct PreparedArtwork {
    root: PathBuf,
    expected: Sound,
    artwork: openwave_core::soundboard::artwork::Artwork,
}
impl ArtworkPlan {
    pub fn prepare(self, source: &Path, cancel: &AtomicBool) -> Result<PreparedArtwork> {
        check_cancel(cancel)?;
        let artwork = super::artwork::selected(source, || check_cancel(cancel))?;
        Ok(PreparedArtwork {
            root: self.root,
            expected: self.expected,
            artwork,
        })
    }
}
pub struct PreparedImport {
    root: PathBuf,
    sound: Sound,
    clip: Arc<Clip>,
}
pub struct PlaybackPlan {
    root: PathBuf,
    sound: Sound,
}
pub struct PreparedPlayback {
    root: PathBuf,
    sound: Sound,
    clip: Arc<Clip>,
}
pub struct PreparedWaveform {
    root: PathBuf,
    sound: Sound,
    waveform: Arc<Waveform>,
}
impl PlaybackPlan {
    /// Run off the controller/UI thread. Decode and analyse under one deadline;
    /// the decoded cache drops before returning the small peak envelope.
    pub fn prepare_waveform(
        self,
        cache: &Path,
        budget: DecodeBudget,
        points: usize,
        cancel: &AtomicBool,
    ) -> Result<PreparedWaveform> {
        if !(1..=4096).contains(&points) {
            return Err(OperationError::invalid(
                "Waveform resolution must be between 1 and 4096",
            ));
        }
        let started = std::time::Instant::now();
        let timeout = budget.timeout;
        let prepared = self.prepare(cache, budget, cancel)?;
        let waveform = prepared.clip.waveform(points, || {
            check_cancel(cancel)?;
            if started.elapsed() >= timeout {
                return Err(OperationError::unavailable("Waveform analysis timed out"));
            }
            Ok(())
        })?;
        Ok(PreparedWaveform {
            root: prepared.root,
            sound: prepared.sound,
            waveform: Arc::new(waveform),
        })
    }
    /// Decode only the managed original; retain the directory until the clip drops.
    pub fn prepare(
        self,
        cache: &Path,
        budget: DecodeBudget,
        cancel: &AtomicBool,
    ) -> Result<PreparedPlayback> {
        check_cancel(cancel)?;
        let assets = self.root.join("soundboard-assets");
        let bytes = regular(&assets.join(&self.sound.asset))?.metadata()?.len();
        let decoded = decode_media(
            &assets,
            &StagedAsset {
                id: self.sound.asset.clone(),
                bytes,
            },
            cache,
            budget,
            cancel,
        )?;
        if decoded.frame_count() != self.sound.frames as u64 {
            return Err(OperationError::invalid(
                "Decoded sound length differs from its saved library entry",
            ));
        }
        let clip = Arc::new(decoded.into_clip(self.sound.id.clone())?);
        check_cancel(cancel)?;
        Ok(PreparedPlayback {
            root: self.root,
            sound: self.sound,
            clip,
        })
    }
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(OperationError::new(
            ErrorCode::Cancelled,
            "Sound operation cancelled",
        ));
    }
    Ok(())
}
impl ImportPlan {
    /// Execute on an import worker. The cache directory must outlive the returned
    /// clip; the controller remains the sole owner of library metadata writes.
    pub fn prepare(
        mut self,
        source: &Path,
        cache: &Path,
        budget: DecodeBudget,
        cancel: &AtomicBool,
    ) -> Result<PreparedImport> {
        check_cancel(cancel)?;
        let assets = self.root.join("soundboard-assets");
        let asset = stage_media(source, &assets)?;
        let decoded = decode_media(&assets, &asset, cache, budget, cancel)?;
        self.sound.frames = usize::try_from(decoded.frame_count())
            .map_err(|_| OperationError::invalid("Sound exceeds supported frame count"))?;
        self.sound.playback.end = self.sound.frames;
        self.sound.asset = asset.id;
        let clip = Arc::new(decoded.into_clip(self.sound.id.clone())?);
        check_cancel(cancel)?;
        Ok(PreparedImport {
            root: self.root,
            sound: self.sound,
            clip,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn artwork_publication_is_guarded_reversible_and_never_overwrites_corruption() {
        use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
        let root = tempfile::tempdir().unwrap();
        let mut store = LibraryStore::open(root.path()).unwrap();
        let mut library = store.current().clone();
        library.sounds.push(Sound {
            id: "image-test".into(),
            name: "Reaction".into(),
            category: None,
            asset: "a".repeat(64),
            image: None,
            frames: 48000,
            shortcut: None,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 0,
                end: 48000,
                fade_in: 0,
                fade_out: 0,
                gain: 1.0,
            },
        });
        store.publish(library).unwrap();
        let mut bytes = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(3, 2, Rgba([10, 20, 30, 128])))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let source = root.path().join("selected.png");
        std::fs::write(&source, bytes.get_ref()).unwrap();
        let active = AtomicBool::new(false);
        let expected = store.current().sounds[0].clone();
        let prepared = store
            .plan_artwork(&expected)
            .unwrap()
            .prepare(&source, &active)
            .unwrap();
        let mut renamed = store.current().clone();
        renamed.sounds[0].name = "Renamed".into();
        store.save_metadata(renamed).unwrap();
        assert!(store.commit_artwork(prepared, &active).is_err());
        assert!(!root.path().join("soundboard-images").exists());
        let expected = store.current().sounds[0].clone();
        let prepared = store
            .plan_artwork(&expected)
            .unwrap()
            .prepare(&source, &active)
            .unwrap();
        store.commit_artwork(prepared, &active).unwrap();
        let image = store.current().sounds[0].image.clone().unwrap();
        let managed = root.path().join("soundboard-images").join(&image);
        let stored = std::fs::read(&managed).unwrap();
        let plan = store.plan_artwork_load(&expected.id).unwrap();
        let loaded = std::thread::spawn(move || plan.prepare(&AtomicBool::new(false)))
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(
            store.resolve_artwork(loaded, &active).unwrap().as_ref(),
            &stored
        );
        let loaded = store
            .plan_artwork_load(&expected.id)
            .unwrap()
            .prepare(&active)
            .unwrap();
        assert!(
            store
                .resolve_artwork(loaded, &AtomicBool::new(true))
                .is_err()
        );
        assert!(
            store
                .plan_artwork_load(&expected.id)
                .unwrap()
                .prepare(&AtomicBool::new(true))
                .is_err()
        );
        assert_eq!(std::fs::read(&source).unwrap(), *bytes.get_ref());
        assert_eq!(
            openwave_core::soundboard::artwork::normalize(&stored, || Ok(()))
                .unwrap()
                .dimensions(),
            (3, 2)
        );
        store.undo().unwrap();
        assert!(store.current().sounds[0].image.is_none());
        store.redo().unwrap();
        assert_eq!(
            store.current().sounds[0].image.as_deref(),
            Some(image.as_str())
        );
        let expected = store.current().sounds[0].clone();
        let loaded = store
            .plan_artwork_load(&expected.id)
            .unwrap()
            .prepare(&active)
            .unwrap();
        store.clear_artwork(&expected).unwrap();
        assert!(store.resolve_artwork(loaded, &active).is_err());
        assert!(store.plan_artwork_load(&expected.id).is_err());
        assert!(store.current().sounds[0].image.is_none());
        assert_eq!(
            std::fs::read(&managed).unwrap(),
            stored,
            "history retains managed images"
        );
        store.undo().unwrap();
        assert_eq!(
            LibraryStore::open(root.path()).unwrap().current().sounds[0].image,
            Some(image)
        );
        let expected = store.current().sounds[0].clone();
        let prepared = store
            .plan_artwork(&expected)
            .unwrap()
            .prepare(&source, &active)
            .unwrap();
        let metadata = std::fs::read(root.path().join("soundboard.json")).unwrap();
        std::fs::write(&managed, b"damaged image").unwrap();
        assert!(
            store
                .plan_artwork_load(&expected.id)
                .unwrap()
                .prepare(&active)
                .is_err()
        );
        assert!(store.commit_artwork(prepared, &active).is_err());
        assert_eq!(std::fs::read(&managed).unwrap(), b"damaged image");
        assert_eq!(
            std::fs::read(root.path().join("soundboard.json")).unwrap(),
            metadata
        );
        let linked = root.path().join("linked.png");
        std::os::unix::fs::symlink(&source, &linked).unwrap();
        assert!(
            store
                .plan_artwork(&expected)
                .unwrap()
                .prepare(&linked, &active)
                .is_err()
        );
        assert!(
            store
                .plan_artwork(&expected)
                .unwrap()
                .prepare(&source, &AtomicBool::new(true))
                .is_err()
        );
    }
    #[test]
    fn history_restores_committed_metadata_and_branches_only_after_success() {
        let root = tempfile::tempdir().unwrap();
        let mut store = LibraryStore::open(root.path()).unwrap();
        assert!(!store.can_undo() && !store.can_redo());
        assert!(store.undo().is_err());
        let original = store.current().clone();
        let mut first = original.clone();
        first.gain = 0.4;
        first
            .categories
            .push(openwave_core::soundboard::library::Category {
                id: "music".into(),
                name: "Music".into(),
            });
        store.save_metadata(first.clone()).unwrap();
        let mut second = first.clone();
        second.multiple = true;
        store.save_metadata(second.clone()).unwrap();
        store.undo().unwrap();
        assert_eq!(store.current(), &first);
        assert_eq!(LibraryStore::open(root.path()).unwrap().current(), &first);
        store.save_metadata(first.clone()).unwrap();
        assert!(store.can_redo(), "a no-op must preserve redo");
        let mut invalid = first.clone();
        invalid.gain = f32::NAN;
        assert!(store.save_metadata(invalid).is_err());
        assert!(store.can_redo(), "rejected edits must preserve redo");
        store.redo().unwrap();
        assert_eq!(store.current(), &second);
        store.undo().unwrap();
        store.undo().unwrap();
        assert_eq!(store.current(), &original);
        assert!(!store.can_undo() && store.can_redo());
        store.redo().unwrap();
        let mut branch = first.clone();
        branch.gain = 0.75;
        store.save_metadata(branch.clone()).unwrap();
        assert!(!store.can_redo());
        assert!(store.redo().is_err());
        store.undo().unwrap();
        assert_eq!(store.current(), &first);
        let reopened = LibraryStore::open(root.path()).unwrap();
        assert!(
            !reopened.can_undo() && !reopened.can_redo(),
            "history is session-local"
        );

        let path = root.path().join("soundboard.json");
        let external = original.encode().unwrap();
        std::fs::write(&path, &external).unwrap();
        let undo = store.undo.clone();
        let redo = store.redo.clone();
        assert!(store.undo().is_err());
        assert!(store.redo().is_err());
        assert_eq!(store.undo, undo);
        assert_eq!(store.redo, redo);
        assert_eq!(store.current(), &first);
        assert_eq!(std::fs::read(path).unwrap(), external);
    }

    #[test]
    fn history_retention_is_bounded_and_uncertain_saves_disable_restoration() {
        let root = tempfile::tempdir().unwrap();
        let mut store = LibraryStore::open(root.path()).unwrap();
        for index in 0..HISTORY_ENTRIES + 2 {
            let mut candidate = store.current().clone();
            candidate.gain = (index + 1) as f32 / 100.0;
            store.save_metadata(candidate).unwrap();
        }
        assert_eq!(store.undo.len(), HISTORY_ENTRIES);
        store.uncertain = true;
        let undo = store.undo.clone();
        assert!(!store.can_undo() && !store.can_redo());
        assert!(store.undo().is_err());
        assert_eq!(store.undo, undo);
        // Test the encoded-byte cap independently of the entry cap.
        store.undo = (0..5).map(|_| vec![0; MAX_LIBRARY_BYTES]).collect();
        store.redo.clear();
        store.trim_history();
        assert_eq!(store.undo.len(), 4);
        assert_eq!(
            store.undo.iter().map(Vec::len).sum::<usize>(),
            HISTORY_BYTES
        );
    }
    #[test]
    fn library_roundtrip_and_external_changes_preserve_existing_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("soundboard.json");
        let mut store = LibraryStore::open(root.path()).unwrap();
        assert!(!path.exists());
        let mut candidate = store.current().clone();
        candidate.gain = 0.4;
        candidate.multiple = true;
        store.save_metadata(candidate.clone()).unwrap();
        assert_eq!(
            LibraryStore::open(root.path()).unwrap().current(),
            &candidate
        );
        let external = b"{}";
        std::fs::write(&path, external).unwrap();
        assert!(store.save_metadata(candidate).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), external);
        assert!(LibraryStore::open(root.path()).is_err());
    }
    #[test]
    fn nonregular_library_and_symlinks_are_never_loaded_or_replaced() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("soundboard.json");
        let mut store = LibraryStore::open(root.path()).unwrap();
        let other = root.path().join("other.json");
        std::fs::write(&other, Library::default().encode().unwrap()).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(LibraryStore::open(root.path()).is_err());
        assert!(store.save_metadata(Library::default()).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(LibraryStore::open(root.path()).is_err());
    }
}

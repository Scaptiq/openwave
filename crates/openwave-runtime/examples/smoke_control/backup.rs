//! External installed-app acceptance for automatic, pre-update and manual
//! backup and restore through the staged runtime and actual GTK dialogs.
use super::*;
use openwave_core::{
    backup::{CONFIG_FILES, ConfigurationBackup, SOUNDBOARD_FILE, decode_blob, encode_blob},
    soundboard::library::Library,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, OpenOptions},
    io::Read,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::PathBuf,
    process::Child,
};

const ROOT: &str = "/work/config/openwave";
const EVIDENCE: &str = "/work/evidence";
const EXPECTED: &str = "/work/evidence/soundboard-backup-expected.json";
const ARCHIVE: &str = "/work/evidence/soundboard-backup.json";
const AUTOMATIC_HISTORY: &str = "/work/config/openwave/backup-history/automatic";
const AUTOMATIC_CHOOSER_TITLE: &str = "Choose an automatic configuration backup";
const AUTOMATIC_RESULT: &str = "/work/evidence/soundboard-backup-automatic-result.json";
const BEFORE_UPDATE_RESULT: &str = "/work/evidence/soundboard-backup-before-update.json";
const BEFORE_UPDATE_EXPECTED: &str = "/work/evidence/soundboard-backup-before-update-expected.json";
const DAMAGED_FIXTURE: &str = "/work/evidence/damaged-config-originals.json";
const VERSION_MARKER: &str = ".openwave-config-version.json";
const PRE_RESTORE_MUSIC_LEVEL: f64 = 0.375;
const UPDATE_ARCHIVE_MUSIC_LEVEL: f64 = 0.625;
const UPDATE_DISPLACED_MUSIC_LEVEL: f64 = 0.25;
const WAV: &str = "/work/backup-original.wav";
const PNG: &str = "/work/backup-original.png";
const NAME: &str = "Backup <b>tone</b> & echo";
const CATEGORY: &str = "Backup <b>clips</b> & samples";
const COLOR: [u8; 4] = [215, 61, 137, 255];
const PEAK: f64 = 0.001;

#[derive(Serialize, Deserialize)]
struct Expected {
    library: Library,
    files: BTreeMap<String, Option<Value>>,
    media: BTreeMap<String, String>,
    artwork: BTreeMap<String, String>,
    sentinels: BTreeMap<String, String>,
}

pub(super) fn run(phase: &str) -> Result {
    require_sandbox()?;
    guarded_root()?;
    match phase {
        "prepare" => prepare(),
        "automatic" => automatic(),
        "export" => export(),
        "forget" => forget(false),
        "automatic-forget" => forget(true),
        "preview-cancel" => preview_cancel(),
        "restore" => restore(false),
        "automatic-restore" => restore(true),
        "verify-offline" => verify_offline(false),
        "automatic-verify-offline" => verify_offline(true),
        "verify-playback" => verify_playback(),
        "before-update" => before_update(),
        "before-update-forget" => before_update_forget(),
        "before-update-restore" => before_update_restore(),
        "before-update-verify-offline" => before_update_verify_offline(),
        "damage-config" => damage_config(),
        "recover-config" => recover_config(),
        "verify-recovery" => verify_recovery(),
        "verify-relaunch" => verify_relaunch(),
        _ => Err("Unknown Soundboard backup acceptance phase".into()),
    }
}

fn require(condition: bool, message: impl Into<String>) -> Result {
    if condition {
        Ok(())
    } else {
        Err(message.into().into())
    }
}

fn guarded_root() -> Result<PathBuf> {
    require(
        std::env::var("XDG_CONFIG_HOME").as_deref() == Ok("/work/config"),
        "Backup acceptance requires the exact private /work/config root",
    )?;
    for path in ["/work", "/work/config", ROOT, EVIDENCE] {
        let metadata = fs::symlink_metadata(path)?;
        require(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == rustix::process::geteuid().as_raw(),
            format!("Unsafe backup fixture directory: {path}"),
        )?;
        require(
            fs::canonicalize(path)? == Path::new(path),
            format!("Backup fixture directory resolves elsewhere: {path}"),
        )?;
    }
    require(
        fs::metadata(ROOT)?.mode() & 0o7777 == 0o700,
        "Backup fixture configuration root must be private mode 0700",
    )?;
    Ok(PathBuf::from(ROOT))
}

fn read_regular(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let mut file = File::from(fd);
    let before = file.metadata()?;
    require(
        before.is_file()
            && before.uid() == rustix::process::geteuid().as_raw()
            && before.len() <= limit as u64,
        format!(
            "Expected a bounded owned regular fixture file: {}",
            path.display()
        ),
    )?;
    let mut bytes = Vec::new();
    Read::take(&mut file, limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    require(
        bytes.len() <= limit
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "Backup fixture changed during its bounded read",
    )?;
    Ok(bytes)
}

fn new_file(path: &Path, bytes: &[u8]) -> Result {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn json_file(path: &str, value: &impl Serialize) -> Result {
    new_file(Path::new(path), &serde_json::to_vec_pretty(value)?)
}

fn expected() -> Result<Expected> {
    Ok(serde_json::from_slice(&read_regular(
        Path::new(EXPECTED),
        openwave_core::backup::MAX_ARCHIVE_BYTES,
    )?)?)
}

fn library() -> Result<Library> {
    Ok(Library::decode(&read_regular(
        &Path::new(ROOT).join("soundboard.json"),
        openwave_core::soundboard::library::MAX_LIBRARY_BYTES,
    )?)?)
}

fn config_files() -> Result<BTreeMap<String, Option<Value>>> {
    CONFIG_FILES
        .iter()
        .map(|&name| {
            let path = Path::new(ROOT).join(name);
            let value = match fs::symlink_metadata(&path) {
                Ok(_) => Some(serde_json::from_slice(&read_regular(
                    &path,
                    openwave_core::backup::MAX_CONFIGURATION_BYTES,
                )?)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Ok((name.to_owned(), value))
        })
        .collect()
}

fn hash(bytes: &[u8]) -> String {
    encode_blob(&Sha256::digest(bytes))
}

fn asset_path(directory: &str, id: &str) -> Result<PathBuf> {
    require(
        matches!(directory, "soundboard-assets" | "soundboard-images")
            && id.len() == 64
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Unexpected fixture asset identity",
    )?;
    let root = guarded_root()?;
    let parent = root.join(directory);
    let metadata = fs::symlink_metadata(&parent)?;
    require(
        metadata.is_dir()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o7777 == 0o700
            && fs::canonicalize(&parent)? == parent,
        "Managed fixture asset directory must be private and must not be a symlink",
    )?;
    Ok(parent.join(id))
}

fn blobs(library: &Library, artwork: bool) -> Result<BTreeMap<String, String>> {
    let ids = library.sounds.iter().filter_map(|sound| {
        if artwork {
            sound.image.clone()
        } else {
            Some(sound.asset.clone())
        }
    });
    let directory = if artwork {
        "soundboard-images"
    } else {
        "soundboard-assets"
    };
    ids.map(|id| {
        let bytes = read_regular(&asset_path(directory, &id)?, 50_000_000)?;
        require(
            hash(&bytes) == id,
            "Managed fixture blob does not match its SHA-256",
        )?;
        Ok((id, encode_blob(&bytes)))
    })
    .collect()
}

fn only_sound(expected: &Expected) -> Result<&openwave_core::soundboard::library::Sound> {
    require(
        expected.library.sounds.len() == 1,
        "Expected exactly one backup fixture sound",
    )?;
    Ok(&expected.library.sounds[0])
}

fn app_present() -> Result<bool> {
    Ok(call(
        &session()?,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&(APP,).to_variant()),
    )?
    .get::<(bool,)>()
    .ok_or("Invalid D-Bus ownership reply")?
    .0)
}

fn offline() -> Result<File> {
    require(
        !app_present()?,
        "Offline backup phase refuses to run while the installed app owns its bus name",
    )?;
    // The parent also joins the app PID. Hold the same configuration flock as
    // production, proving that no remaining controller owns these files.
    let file = File::from(rustix::fs::open(
        Path::new(ROOT).join(".openwave-config.lock"),
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?);
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    no_caches()?;
    Ok(file)
}

fn no_caches() -> Result {
    for entry in fs::read_dir(guarded_root()?)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        require(
            ![
                ".soundboard-cache-",
                ".soundboard-playback-",
                ".soundboard-waveform-",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix)),
            format!("Owned decoder cache survived shutdown: {name}"),
        )?;
    }
    Ok(())
}

fn public_metadata(expected: &Expected, snapshot: &Value) -> Result {
    let sounds: Vec<_> = expected
        .library
        .sounds
        .iter()
        .map(|sound| {
            json!({
                "id":sound.id,"name":sound.name,"category":sound.category,
                "frames":sound.frames,"playback":sound.playback,
            })
        })
        .collect();
    require(
        snapshot["available"] == true
            && snapshot["error"].is_null()
            && snapshot["sounds"] == json!(sounds)
            && snapshot["categories"] == json!(expected.library.categories)
            && snapshot["gain"] == json!(expected.library.gain)
            && snapshot["multiple"] == expected.library.multiple
            && snapshot["output_source"] == json!(expected.library.output_source)
            && snapshot["errors"].as_array().is_some_and(Vec::is_empty),
        format!("Installed public Soundboard metadata differs: {snapshot}"),
    )
}

fn prepare() -> Result {
    require(
        !Path::new(EXPECTED).exists() && !Path::new(ARCHIVE).exists(),
        "Backup acceptance requires fresh evidence paths",
    )?;
    let initial = state("soundboard")?;
    require(
        initial["sounds"].as_array().is_some_and(Vec::is_empty),
        "Backup fixture requires an initially empty installed Soundboard",
    )?;
    let frames = 48_000u32 * 60;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + frames * 8).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&3u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&384_000u32.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(&32u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames * 8).to_le_bytes());
    for index in 0..frames {
        let sample = (0.25 * (std::f64::consts::TAU * f64::from(index % 48) / 48.0).sin()) as f32;
        wav.extend_from_slice(&sample.to_le_bytes());
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    new_file(Path::new(WAV), &wav)?;
    let image = image::RgbaImage::from_pixel(32, 32, image::Rgba(COLOR));
    let mut image_bytes = io::Cursor::new(Vec::new());
    image.write_to(&mut image_bytes, image::ImageFormat::Png)?;
    new_file(Path::new(PNG), image_bytes.get_ref())?;
    activate(
        APP_PATH,
        "import-sound",
        Some(&(WAV, NAME).to_variant().print(true)),
    )?;
    let sound_id = wait_for("installed backup sound import", || {
        let snapshot = state("soundboard")?;
        let sounds = snapshot["sounds"]
            .as_array()
            .ok_or("Missing public sound list")?;
        let sound = sounds
            .iter()
            .find(|sound| sound["name"] == NAME)
            .ok_or("Sound import is pending")?;
        Ok(sound["id"]
            .as_str()
            .ok_or("Missing imported sound ID")?
            .to_owned())
    })?;
    activate(
        APP_PATH,
        "create-sound-category",
        Some(&CATEGORY.to_variant().print(true)),
    )?;
    let category = wait_for("installed backup category", || {
        let snapshot = state("soundboard")?;
        let category = snapshot["categories"]
            .as_array()
            .and_then(|categories| {
                categories
                    .iter()
                    .find(|category| category["name"] == CATEGORY)
            })
            .ok_or("Category is pending")?;
        Ok(category["id"]
            .as_str()
            .ok_or("Missing category ID")?
            .to_owned())
    })?;
    activate(
        APP_PATH,
        "place-sound",
        Some(&(sound_id.as_str(), "", "").to_variant().print(true)),
    )?;
    // place-sound preserves category by contract. Select the new category in
    // the actual editor instead of adding a private metadata mutation action.
    activate("/com/github/openwave/window/1", "soundboard", None)?;
    ui("click", &format!("Edit {NAME}"), Some("push button"))?;
    editor_category(&category)?;
    activate(APP_PATH, "set-soundboard-volume", Some("0.5"))?;
    activate(APP_PATH, "set-soundboard-multiple", Some("true"))?;
    activate(APP_PATH, "set-soundboard-output", Some("'music'"))?;
    wait_for("installed backup metadata edits", || {
        let observed = library()?;
        require(
            observed.gain == 0.5
                && observed.multiple
                && observed
                    .output_source
                    .as_ref()
                    .is_some_and(|id| id.as_str() == "music")
                && observed.sounds.len() == 1
                && observed.sounds[0].category.as_deref() == Some(category.as_str()),
            "Backup metadata edits are pending",
        )
    })?;
    let bus = accessibility_bus()?;
    let mut previous = None;
    wait_for(
        "stable Soundboard controls after metadata publication",
        || {
            let identity = accessible_find(
                &bus,
                &format!("More actions for {NAME}"),
                false,
                Some("toggle button"),
            )?;
            match &previous {
                Some((seen, since))
                    if seen == &identity
                        && Instant::now().duration_since(*since) >= Duration::from_millis(250) =>
                {
                    Ok(())
                }
                Some((seen, _)) if seen == &identity => {
                    Err("Soundboard controls are still settling".into())
                }
                _ => {
                    previous = Some((identity, Instant::now()));
                    Err("Waiting for the current Soundboard row".into())
                }
            }
        },
    )?;
    ui(
        "click",
        &format!("More actions for {NAME}"),
        Some("toggle button"),
    )?;
    ui("click", "Choose image…", None)?;
    choose_file(&format!("Choose image for {NAME}"), PNG, "Open")?;
    let library = wait_for("installed managed artwork publication", || {
        let observed = library()?;
        require(
            observed.sounds.len() == 1 && observed.sounds[0].image.is_some(),
            "Artwork import is pending",
        )?;
        Ok(observed)
    })?;
    let media = blobs(&library, false)?;
    let artwork = blobs(&library, true)?;
    require(
        media.len() == 1 && artwork.len() == 1,
        "Backup requires both original media and artwork",
    )?;
    require(
        hash(&wav) == library.sounds[0].asset,
        "Imported original audio changed",
    )?;
    validate_color(&decode_blob(
        artwork.values().next().unwrap(),
        8 * 1024 * 1024,
    )?)?;
    let mut sentinels = BTreeMap::new();
    for path in [
        format!("{ROOT}/soundboard-assets/foreign-kept.txt"),
        format!("{ROOT}/soundboard-images/foreign-kept.txt"),
        "/work/backup-outside-sentinel.txt".into(),
    ] {
        let bytes = format!(
            "Owned backup acceptance sentinel {}\n",
            uuid::Uuid::new_v4()
        );
        new_file(Path::new(&path), bytes.as_bytes())?;
        sentinels.insert(path, encode_blob(bytes.as_bytes()));
    }
    let expected = Expected {
        library,
        files: config_files()?,
        media,
        artwork,
        sentinels,
    };
    public_metadata(&expected, &state("soundboard")?)?;
    json_file(EXPECTED, &expected)?;
    // The archive must rely on the managed content, not the import locations.
    fs::remove_file(WAV)?;
    fs::remove_file(PNG)?;
    thumbnail("soundboard-backup-before.png")?;
    json_file(
        "/work/evidence/soundboard-backup-prepared.json",
        &state("soundboard")?,
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_PREPARED");
    Ok(())
}

fn validate_color(bytes: &[u8]) -> Result {
    let image = image::load_from_memory(bytes)?.to_rgba8();
    require(
        image.dimensions() == (32, 32) && image.pixels().all(|pixel| pixel.0 == COLOR),
        "Restored artwork does not retain the 32×32 fixture color",
    )
}

fn sentinels(expected: &Expected) -> Result {
    for (path, encoded) in &expected.sentinels {
        require(
            read_regular(Path::new(path), 4096)? == decode_blob(encoded, 4096)?,
            format!("Unrelated fixture sentinel changed: {path}"),
        )?;
    }
    Ok(())
}

fn archive(expected: &Expected) -> Result<ConfigurationBackup> {
    archive_at(Path::new(ARCHIVE), expected)
}

fn archive_at(path: &Path, expected: &Expected) -> Result<ConfigurationBackup> {
    let archive = ConfigurationBackup::decode(&read_regular(
        path,
        openwave_core::backup::MAX_ARCHIVE_BYTES,
    )?)?;
    require(
        archive.schema == 2 && archive.files == expected.files,
        "Archive does not contain schema 2 and the exact five expected configuration files",
    )?;
    let soundboard = archive
        .soundboard
        .as_ref()
        .ok_or("Schema-2 archive omitted Soundboard")?;
    require(
        soundboard.library.as_ref() == Some(&serde_json::to_value(&expected.library)?)
            && soundboard.media == expected.media
            && soundboard.artwork == expected.artwork,
        "Archived Soundboard metadata or exact referenced blobs differ",
    )?;
    require(
        fs::metadata(path)?.mode() & 0o7777 == 0o600,
        "Archive must be private mode 0600",
    )?;
    Ok(archive)
}

fn automatic() -> Result {
    let expected = expected()?;
    let history = Path::new(AUTOMATIC_HISTORY);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(75);
    let mut examined = HashSet::new();
    let mut last_mismatch = None;
    let mut response_times = Vec::new();
    let path = 'poll: loop {
        let started_read = Instant::now();
        public_metadata(&expected, &state("soundboard")?)?;
        response_times.push(started_read.elapsed().as_millis());

        match fs::symlink_metadata(history) {
            Ok(metadata) => {
                require(
                    metadata.is_dir()
                        && metadata.uid() == rustix::process::geteuid().as_raw()
                        && metadata.mode() & 0o7777 == 0o700
                        && fs::canonicalize(history)? == history,
                    "Automatic history must be a private directory in the fixture configuration",
                )?;
                for entry in fs::read_dir(history)? {
                    let entry = entry?;
                    let filename = entry.file_name();
                    let Some(name) = filename.to_str() else {
                        continue;
                    };
                    if !name.starts_with("openwave-auto-")
                        || !name.ends_with(".json")
                        || !examined.insert(filename)
                    {
                        continue;
                    }
                    let path = entry.path();
                    match archive_at(&path, &expected) {
                        Ok(_) => break 'poll path,
                        Err(error) => last_mismatch = Some(format!("{}: {error}", path.display())),
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        require(
            Instant::now() < deadline,
            format!(
                "Installed app did not create an automatic full backup for the edited Soundboard: {}",
                last_mismatch
                    .as_deref()
                    .unwrap_or("no automatic archives appeared")
            ),
        )?;
        thread::sleep(Duration::from_secs(1));
    };
    let elapsed_ms = start.elapsed().as_millis();
    let started_read = Instant::now();
    public_metadata(&expected, &state("soundboard")?)?;
    response_times.push(started_read.elapsed().as_millis());

    let before = current_proof()?;
    open_automatic_preview(
        &path,
        "/work/evidence/soundboard-backup-automatic-chooser-accessibility.json",
    )?;
    let shown = tree()?;
    json_file(
        "/work/evidence/soundboard-backup-automatic-preview-accessibility.json",
        &shown,
    )?;
    close_preview(&shown)?;
    require(
        app_present()? && current_proof()? == before,
        "Closing the automatic history preview changed the installed app or its configuration",
    )?;
    sentinels(&expected)?;
    json_file(
        AUTOMATIC_RESULT,
        &json!({
            "history_archive": path.strip_prefix(ROOT)?,
            "schema": 2,
            "matched_configuration_files": expected.files.len(),
            "matched_audio_blobs": expected.media.len(),
            "matched_artwork_blobs": expected.artwork.len(),
            "waited_ms": elapsed_ms,
            "completed_state_reads": response_times.len(),
            "max_state_read_ms": response_times.iter().max(),
            "initial_history_listing_verified": true,
            "preview_cancelled_without_changes": true,
        }),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_AUTOMATIC");
    Ok(())
}

fn restore_archive_path(automatic: bool) -> Result<PathBuf> {
    if !automatic {
        return Ok(PathBuf::from(ARCHIVE));
    }
    let evidence: Value =
        serde_json::from_slice(&read_regular(Path::new(AUTOMATIC_RESULT), 8192)?)?;
    let relative = evidence["history_archive"]
        .as_str()
        .ok_or("Automatic history evidence omitted the selected archive")?;
    let path = Path::new(ROOT).join(relative);
    require(
        path.parent() == Some(Path::new(AUTOMATIC_HISTORY))
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("openwave-auto-") && name.ends_with(".json")),
        "Selected archive is outside the expected automatic history directory",
    )?;
    Ok(path)
}

fn export() -> Result {
    let expected = expected()?;
    public_metadata(&expected, &state("soundboard")?)?;
    let id = only_sound(&expected)?.id.clone();
    activate(APP_PATH, "play-sound", Some(&id.to_variant().print(true)))?;
    let outcome = (|| -> Result {
        wait_for("backup fixture playback", || {
            let snapshot = state("soundboard")?;
            require(
                snapshot["active_voices"] == 1 && snapshot["loading_sound"].is_null(),
                "Sound has not started",
            )
        })?;
        let mut recorder = Recorder::start("/work/evidence/soundboard-backup-export.f32")?;
        let warmup = recorder.stable_start()?;
        recorder.wait_frames(warmup + 48_000)?;
        let before = recorder.frames()?;
        let progress_before = state("soundboard")?;
        activate("/com/github/openwave/window/1", "export-backup", None)?;
        choose_file("Export new configuration backup", ARCHIVE, "Save")?;
        wait_for("published installed configuration backup", || {
            require(Path::new(ARCHIVE).is_file(), "Archive is not published")
        })?;
        wait_visible_name("Configuration backup saved.")?;
        let after = recorder.frames()?;
        recorder.wait_frames(after + 96_000)?;
        let progress_after = state("soundboard")?;
        let checked = recorder.finish(warmup)?;
        require(
            before >= warmup + 48_000 && after > before,
            "Export did not occur inside a continuous PCM recording",
        )?;
        let position = |value: &Value| {
            value["progress"]
                .as_array()
                .and_then(|voices| voices.iter().find(|voice| voice["sound"] == id))
                .and_then(|voice| voice["position"].as_u64())
        };
        require(
            position(&progress_after)
                .zip(position(&progress_before))
                .is_some_and(|(after, before)| after > before),
            "Playback progress did not advance while the real chooser/export ran",
        )?;
        archive(&expected)?;
        sentinels(&expected)?;
        json_file(
            "/work/evidence/soundboard-backup-export-result.json",
            &json!({"schema":2,"before":progress_before,"after":progress_after,"warmup_frames":warmup,"action_start_frame":before,"action_end_frame":after,"checked_frames":checked,"expected_peak":PEAK,"rms_window_frames":480,"export_ui_completion":true,"native_chooser":true}),
        )?;
        Ok(())
    })();
    let stopped = activate(APP_PATH, "stop-soundboard", None);
    outcome?;
    stopped?;
    wait_for("backup playback stop", || {
        require(
            state("soundboard")?["active_voices"] == 0,
            "Playback still active",
        )
    })?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_EXPORTED");
    Ok(())
}

fn forget(automatic: bool) -> Result {
    let _lease = offline()?;
    let expected = expected()?;
    forget_archive(
        &restore_archive_path(automatic)?,
        &expected,
        if automatic {
            "/work/evidence/soundboard-backup-automatic-forgotten.json"
        } else {
            "/work/evidence/soundboard-backup-forgotten.json"
        },
    )
}

fn forget_archive(path: &Path, expected: &Expected, evidence: &str) -> Result {
    archive_at(path, expected)?;
    require(
        library()? == expected.library,
        "Current library changed before offline fixture reset",
    )?;
    sentinels(expected)?;
    for (directory, blobs) in [
        ("soundboard-assets", &expected.media),
        ("soundboard-images", &expected.artwork),
    ] {
        for (id, encoded) in blobs {
            let path = asset_path(directory, id)?;
            let bytes = read_regular(&path, 50_000_000)?;
            require(
                hash(&bytes) == *id && encode_blob(&bytes) == *encoded,
                "Refusing to delete an unexpected managed fixture blob",
            )?;
        }
    }
    // Offline fixture preparation, not the restore path under test. Keep all
    // five app stores and all unrelated files; remove only known media bytes.
    let path = Path::new(ROOT).join("soundboard.json");
    let temporary = Path::new(ROOT).join(".smoke-empty-soundboard.json");
    new_file(&temporary, &Library::default().encode()?)?;
    guarded_root()?;
    fs::rename(&temporary, &path)?;
    File::open(ROOT)?.sync_all()?;
    for (directory, blobs) in [
        ("soundboard-assets", &expected.media),
        ("soundboard-images", &expected.artwork),
    ] {
        for (id, encoded) in blobs {
            let path = asset_path(directory, id)?;
            require(
                encode_blob(&read_regular(&path, 50_000_000)?) == *encoded,
                "Fixture blob changed before removal",
            )?;
            fs::remove_file(path)?;
        }
        File::open(Path::new(ROOT).join(directory))?.sync_all()?;
    }
    require(
        !Path::new(WAV).exists() && !Path::new(PNG).exists(),
        "External import originals survived fixture preparation",
    )?;
    no_caches()?;
    require(
        library()? == Library::default(),
        "Offline fixture reset is not a valid empty library",
    )?;
    sentinels(expected)?;
    json_file(
        evidence,
        &json!({"external_originals_absent":true,"managed_originals_absent":true,"decoded_caches_absent":true,"app_bus_owner_absent":true,"configuration_lease_available":true,"sentinels_unchanged":true}),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_FORGOTTEN");
    Ok(())
}

fn current_proof() -> Result<Value> {
    Ok(json!({"files":config_files()?,"soundboard":library()?,"public":state("soundboard")?}))
}

fn originals_absent(expected: &Expected) -> Result {
    for (directory, blobs) in [
        ("soundboard-assets", &expected.media),
        ("soundboard-images", &expected.artwork),
    ] {
        for id in blobs.keys() {
            let path = asset_path(directory, id)?;
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => {
                    return Err(format!(
                        "Managed media appeared before confirmed restore: {}",
                        path.display()
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

fn open_preview() -> Result {
    activate("/com/github/openwave/window/1", "preview-backup", None)?;
    choose_file("Preview configuration backup", ARCHIVE, "Open")?;
    wait_preview()
}

fn open_automatic_preview(path: &Path, chooser_evidence: &str) -> Result {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Automatic history archive has no UTF-8 filename")?;
    activate(
        "/com/github/openwave/window/1",
        "restore-automatic-backup",
        None,
    )?;
    let shown = wait_for(
        "automatic archive in the initial native history chooser",
        || {
            let shown = tree()?;
            let dialog = shown
                .iter()
                .position(|node| {
                    node.visible && node.name == AUTOMATIC_CHOOSER_TITLE && node.role == "dialog"
                })
                .ok_or("Native history chooser is not exposed yet")?;
            require(
                shown.iter().enumerate().any(|(index, node)| {
                    node.visible
                        && node.name.contains(filename)
                        && common_ancestor(&shown, dialog, index) == Some(dialog)
                }),
                format!("Initial history listing does not show {filename}"),
            )?;
            Ok(shown)
        },
    )?;
    json_file(chooser_evidence, &shown)?;
    choose_file(
        AUTOMATIC_CHOOSER_TITLE,
        path.to_str().ok_or("Automatic history path is not UTF-8")?,
        "Open",
    )?;
    wait_preview()
}

fn wait_preview() -> Result {
    wait_for("actual installed backup preview", || {
        let tree = tree()?;
        let _ = preview_button(&tree, "Close")?;
        Ok(())
    })
}

fn close_preview(shown: &[Accessible]) -> Result {
    click_node(&preview_button(shown, "Close")?)?;
    wait_for("backup preview cancellation", || {
        require(
            tree()?
                .iter()
                .all(|node| !node.visible || node.name != "Backup preview"),
            "Backup preview is still open",
        )
    })
}

fn preview_cancel() -> Result {
    let expected = expected()?;
    require(
        library()? == Library::default(),
        "Preview cancellation requires the empty current fixture",
    )?;
    let before = current_proof()?;
    originals_absent(&expected)?;
    open_preview()?;
    let shown = tree()?;
    json_file(
        "/work/evidence/soundboard-backup-preview-accessibility.json",
        &shown,
    )?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/soundboard-backup-preview.png",
        ],
    )?;
    close_preview(&shown)?;
    require(
        current_proof()? == before,
        "Cancelling preview changed configuration or public state",
    )?;
    require(
        app_present()?,
        "Cancelling preview stopped the installed app",
    )?;
    sentinels(&expected)?;
    originals_absent(&expected)?;
    json_file(
        "/work/evidence/soundboard-backup-preview-cancelled.json",
        &json!({"unchanged":true,"app_running":true,"real_chooser":true,"scoped_close":true}),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_PREVIEW_CANCELLED");
    Ok(())
}

fn music_source_level(files: &BTreeMap<String, Option<Value>>) -> Option<f64> {
    files.get("sources.json")?.as_ref()?["music"]["level"].as_f64()
}

fn change_live_music_level(level: f64) -> Result {
    activate(
        APP_PATH,
        "set-source-level",
        Some(&("music", level).to_variant().print(true)),
    )?;
    wait_for("live Music level change persisted before restore", || {
        require(
            music_source_level(&config_files()?) == Some(level),
            "Installed app has not persisted the changed Music level",
        )
    })
}

fn restore(automatic: bool) -> Result {
    let expected = expected()?;
    originals_absent(&expected)?;
    require(
        library()? == Library::default(),
        "Restore requires the valid empty current fixture",
    )?;
    if automatic {
        let path = restore_archive_path(true)?;
        archive_at(&path, &expected)?;
        require(
            music_source_level(&expected.files)
                .is_some_and(|level| level != PRE_RESTORE_MUSIC_LEVEL),
            "Automatic restore fixture must change a different saved Music level",
        )?;
        change_live_music_level(PRE_RESTORE_MUSIC_LEVEL)?;
        open_automatic_preview(
            &path,
            "/work/evidence/soundboard-backup-automatic-restore-chooser-accessibility.json",
        )?;
    } else {
        open_preview()?;
    }
    let shown = tree()?;
    if automatic {
        require(
            shown.iter().any(|node| {
                node.visible
                    && node
                        .name
                        .contains("Sources and effects: Replace with backup")
                    && node
                        .name
                        .contains("Soundboard and media: Replace with backup")
            }),
            "Automatic restore preview omitted the persisted level and Soundboard changes",
        )?;
    }
    json_file(
        if automatic {
            "/work/evidence/soundboard-backup-automatic-restore-accessibility.json"
        } else {
            "/work/evidence/soundboard-backup-restore-accessibility.json"
        },
        &shown,
    )?;
    originals_absent(&expected)?;
    click_node(&preview_button(&shown, "Restore and close OpenWave")?)?;
    // The shell owns and joins this installed app; this driver does not kill it
    // or start a replacement that could conceal a failed restore lifecycle.
    if automatic {
        println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_AUTOMATIC_RESTORE_CONFIRMED");
    } else {
        println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_RESTORE_CONFIRMED");
    }
    Ok(())
}

fn verify_offline(automatic: bool) -> Result {
    let _lease = offline()?;
    let expected = expected()?;
    let archive_path = restore_archive_path(automatic)?;
    let archive = verify_restored_archive(&archive_path, &expected)?;
    let mut recovery = Vec::new();
    let mut changed_recovery = None;
    for entry in fs::read_dir(ROOT)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("openwave-before-restore-") && name.ends_with(".json") {
            let backup = ConfigurationBackup::decode(&read_regular(
                &entry.path(),
                openwave_core::backup::MAX_ARCHIVE_BYTES,
            )?)?;
            require(
                backup
                    .soundboard
                    .as_ref()
                    .and_then(|soundboard| soundboard.library.as_ref())
                    == Some(&serde_json::to_value(Library::default())?),
                "Before-image did not retain the actual empty pre-restore library",
            )?;
            if music_source_level(&backup.files) == Some(PRE_RESTORE_MUSIC_LEVEL) {
                require(
                    changed_recovery.replace(name.clone()).is_none(),
                    "Several before-images contain the automatic restore's changed Music level",
                )?;
            }
            recovery.push(name);
        }
    }
    require(
        recovery.len() == if automatic { 2 } else { 1 },
        "Expected a durable recovery archive for each confirmed restore",
    )?;
    require(
        !automatic || changed_recovery.is_some(),
        "Automatic restore's before-image omitted the live Music level change",
    )?;
    if automatic {
        json_file(
            "/work/evidence/soundboard-backup-automatic-restore-result.json",
            &json!({
                "history_archive": archive_path.strip_prefix(ROOT)?,
                "app_exited": true,
                "exact_config_files": true,
                "exact_library": true,
                "recreated_audio": true,
                "recreated_artwork": true,
                "journal_absent": true,
                "before_restore_music_level": PRE_RESTORE_MUSIC_LEVEL,
                "restored_music_level": music_source_level(&archive.files),
                "automatic_restore_recovery_archive": changed_recovery,
                "caches_absent": true,
                "sentinels_unchanged": true,
            }),
        )?;
        println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_AUTOMATIC_RESTORE_VERIFIED");
        return Ok(());
    }
    json_file(
        "/work/evidence/soundboard-backup-offline-result.json",
        &json!({"app_exited":true,"exact_config_files":true,"exact_library":true,"exact_media":true,"exact_artwork":true,"png_dimensions":[32,32],"png_rgba":COLOR,"journal_absent":true,"recovery_archives":recovery,"caches_absent":true,"sentinels_unchanged":true}),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_OFFLINE_VERIFIED");
    Ok(())
}

fn verify_restored_archive(path: &Path, expected: &Expected) -> Result<ConfigurationBackup> {
    let archive = archive_at(path, expected)?;
    require(
        config_files()? == archive.files,
        "Restored five configuration files differ from the selected archive",
    )?;
    require(
        library()? == expected.library,
        "Restored complete Soundboard metadata differs",
    )?;
    require(
        blobs(&expected.library, false)? == expected.media
            && blobs(&expected.library, true)? == expected.artwork,
        "Restored managed originals/artwork differ byte-for-byte",
    )?;
    for encoded in expected.artwork.values() {
        validate_color(&decode_blob(encoded, 8 * 1024 * 1024)?)?;
    }
    require(
        !Path::new(ROOT)
            .join(".openwave-restore-pending.json")
            .exists(),
        "Restore journal remains after successful installed-app exit",
    )?;
    sentinels(expected)?;
    require(
        !Path::new(WAV).exists() && !Path::new(PNG).exists(),
        "Offline verification found an external import original",
    )?;
    Ok(archive)
}

fn capture_before_update_fixture() -> Result<Expected> {
    let mut expected = expected()?;
    let current = config_files()?;
    require(
        current.iter().all(|(name, contents)| {
            name == "ui-state.json" || expected.files.get(name) == Some(contents)
        }),
        "A persisted mixer store changed before the update fixture was saved",
    )?;
    // GTK may persist new window geometry on the prepare app's first exit.
    expected.files = current;
    let level = expected
        .files
        .get_mut("sources.json")
        .and_then(Option::as_mut)
        .and_then(|sources| sources.get_mut("music"))
        .and_then(|music| music.get_mut("level"))
        .ok_or("Before-update fixture has no Music level")?;
    require(
        level
            .as_f64()
            .is_some_and(|old| old != UPDATE_ARCHIVE_MUSIC_LEVEL),
        "Before-update archive must differ from the manual and automatic fixtures",
    )?;
    *level = json!(UPDATE_ARCHIVE_MUSIC_LEVEL);
    Ok(expected)
}

fn expected_before_update() -> Result<Expected> {
    Ok(serde_json::from_slice(&read_regular(
        Path::new(BEFORE_UPDATE_EXPECTED),
        openwave_core::backup::MAX_ARCHIVE_BYTES,
    )?)?)
}

fn before_update_archive_name(name: &str) -> bool {
    name.strip_prefix("openwave-before-update-")
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn before_update_archives() -> Result<HashSet<PathBuf>> {
    let mut archives = HashSet::new();
    for entry in fs::read_dir(guarded_root()?)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(before_update_archive_name)
        {
            archives.insert(entry.path());
        }
    }
    Ok(archives)
}

fn durable_file_witness() -> Result<BTreeMap<&'static str, Value>> {
    CONFIG_FILES
        .into_iter()
        .chain(["soundboard.json", VERSION_MARKER])
        .map(|name| {
            let path = Path::new(ROOT).join(name);
            let bytes = read_regular(&path, openwave_core::backup::MAX_CONFIGURATION_BYTES)?;
            let metadata = fs::symlink_metadata(path)?;
            let witness = json!({
                "digest": hash(&bytes),
                "device": metadata.dev(),
                "inode": metadata.ino(),
                "mode": metadata.mode(),
                "size": metadata.len(),
                "mtime": [metadata.mtime(), metadata.mtime_nsec()],
                "ctime": [metadata.ctime(), metadata.ctime_nsec()],
            });
            if name == VERSION_MARKER {
                let marker: Value = serde_json::from_slice(&bytes)?;
                require(
                    marker["schema"] == 1
                        && marker["version"].as_str().is_some_and(|v| !v.is_empty()),
                    "Existing configuration version marker is missing or malformed",
                )?;
            }
            Ok((name, witness))
        })
        .collect()
}

fn before_update() -> Result {
    let lease = offline()?;
    let expected = capture_before_update_fixture()?;
    // Give this archive a different source level from both previous archives.
    // This private fixture edit precedes the CLI and the unchanged-file checks.
    let source = Path::new(ROOT).join("sources.json");
    let fixture = Path::new(ROOT).join(".smoke-update-sources.json");
    new_file(
        &fixture,
        &serde_json::to_vec(&expected.files["sources.json"])?,
    )?;
    fs::rename(&fixture, &source)?;
    File::open(guarded_root()?)?.sync_all()?;
    require(
        config_files()? == expected.files && library()? == expected.library,
        "Before-update snapshot input differs from the incumbent fixture",
    )?;
    json_file(BEFORE_UPDATE_EXPECTED, &expected)?;
    let before = durable_file_witness()?;
    let previous = before_update_archives()?;
    drop(lease);

    let output = Command::new("timeout")
        .args([
            "--kill-after=3",
            "45",
            "/installed/libexec/openwave-maintenance",
            "backup-before-update",
        ])
        .output()?;
    require(
        output.status.success(),
        format!(
            "Installed backup-before-update failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;

    let _lease = offline()?;
    let after = before_update_archives()?;
    let created: Vec<_> = after.difference(&previous).collect();
    require(
        created.len() == 1 && previous.is_subset(&after),
        "Installed maintenance must add exactly one pre-update restore point",
    )?;
    let path = created[0];
    require(
        Path::new(String::from_utf8(output.stdout)?.trim()) == path,
        "Installed maintenance reported a different archive path",
    )?;
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Before-update archive has no UTF-8 name")?;
    let archive = verify_restored_archive(path, &expected)?;
    require(
        before == durable_file_witness()?,
        "Before-update command changed a live store or the version marker",
    )?;
    json_file(
        BEFORE_UPDATE_RESULT,
        &json!({
            "history_archive": filename,
            "saved_music_level": music_source_level(&archive.files),
            "configuration_stores_unchanged": true,
            "soundboard_store_and_media_unchanged": true,
            "version_marker_unchanged": true,
            "exact_audio_and_artwork": true,
        }),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_BEFORE_UPDATE_SAVED");
    Ok(())
}

fn before_update_archive_path() -> Result<PathBuf> {
    let result: Value =
        serde_json::from_slice(&read_regular(Path::new(BEFORE_UPDATE_RESULT), 8192)?)?;
    let name = result["history_archive"]
        .as_str()
        .filter(|name| before_update_archive_name(name))
        .ok_or("Before-update evidence does not name an archive in configuration history")?;
    Ok(Path::new(ROOT).join(name))
}

fn before_update_forget() -> Result {
    let _lease = offline()?;
    forget_archive(
        &before_update_archive_path()?,
        &expected_before_update()?,
        "/work/evidence/soundboard-backup-before-update-forgotten.json",
    )
}

fn open_before_update_preview(path: &Path) -> Result<String> {
    let seconds = fs::symlink_metadata(path)?.mtime();
    let date = glib::DateTime::from_unix_local(seconds)?.format("%x %X")?;
    require(
        date != glib::DateTime::from_unix_utc(seconds)?.format("%x %X")?,
        "Before-update history test requires a time zone whose display differs from UTC",
    )?;
    activate("/com/github/openwave/window/1", "backups", None)?;
    let selection = wait_for(
        "dated pre-installation archive in the GTK backup dialog",
        || {
            let shown = tree()?;
            let find = |name| {
                shown
                    .iter()
                    .position(|node| node.visible && node.name == name)
                    .ok_or_else(|| format!("Backup dialog label {name:?} is missing"))
            };
            let title = find("Configuration backups")?;
            let before = find("Before updates")?;
            let automatic = find("Automatic history")?;
            let dialog = common_ancestor(&shown, title, before)
                .ok_or("The Before updates group is outside the backup dialog")?;
            let in_dialog = |index| common_ancestor(&shown, dialog, index) == Some(dialog);
            require(
                in_dialog(automatic),
                "Automatic history is outside the backup dialog",
            )?;
            let contains = |row, phrase: &str| {
                shown.iter().enumerate().any(|(index, node)| {
                    node.visible
                        && common_ancestor(&shown, row, index) == Some(row)
                        && [node.name.as_str(), node.description.as_str()]
                            .iter()
                            .any(|value| value.contains(phrase))
                })
            };
            let row = shown
                .iter()
                .enumerate()
                .find_map(|(index, node)| {
                    (node.visible
                        && in_dialog(index)
                        && node.role == "list item"
                        && node.name == date.as_str()
                        && contains(index, "Before installation · "))
                    .then_some(index)
                })
                .ok_or_else(|| format!("No Before installation row for local saved date {date}"))?;
            require(
                shown.iter().enumerate().any(|(index, node)| {
                    node.visible
                        && in_dialog(index)
                        && node.role == "list item"
                        && contains(index, "Before a version change · ")
                }),
                "Backup dialog omitted the existing startup version backup",
            )?;
            let candidates: Vec<_> = shown
                .iter()
                .enumerate()
                .filter(|(index, node)| {
                    node.visible
                        && common_ancestor(&shown, row, *index) == Some(row)
                        && node.name == "Preview"
                        && matches!(node.role.as_str(), "push button" | "button")
                })
                .map(|(_, node)| node.clone())
                .collect();
            require(
                candidates.len() == 1,
                format!(
                    "Expected a unique preview action for local saved date {date}, found {}",
                    candidates.len()
                ),
            )?;
            Ok((shown, candidates.into_iter().next().unwrap()))
        },
    );
    if selection.is_err() {
        if let Ok(shown) = tree() {
            let _ = json_file(
                "/work/evidence/soundboard-backup-before-update-dialog-failed-accessibility.json",
                &shown,
            );
        }
        let _ = command(
            "import",
            &[
                "-window",
                "root",
                "/work/evidence/soundboard-backup-before-update-dialog-failed.png",
            ],
        );
    }
    let (shown, button) = selection?;
    json_file(
        "/work/evidence/soundboard-backup-before-update-dialog-accessibility.json",
        &shown,
    )?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/soundboard-backup-before-update-dialog.png",
        ],
    )?;
    click_node(&button)?;
    wait_preview()?;
    Ok(date.to_string())
}

fn before_update_restore() -> Result {
    let expected = expected_before_update()?;
    let path = before_update_archive_path()?;
    archive_at(&path, &expected)?;
    originals_absent(&expected)?;
    require(
        library()? == Library::default(),
        "Before-update restore requires the valid empty current fixture",
    )?;
    change_live_music_level(UPDATE_DISPLACED_MUSIC_LEVEL)?;
    let date = open_before_update_preview(&path)?;
    let shown = tree()?;
    require(
        shown.iter().any(|node| {
            node.visible
                && node
                    .name
                    .contains("Sources and effects: Replace with backup")
                && node
                    .name
                    .contains("Soundboard and media: Replace with backup")
        }),
        "Pre-update preview omitted the incumbent Music and Soundboard changes",
    )?;
    json_file(
        "/work/evidence/soundboard-backup-before-update-preview-accessibility.json",
        &shown,
    )?;
    json_file(
        "/work/evidence/soundboard-backup-before-update-selected.json",
        &json!({"formatted_local_date": date,"before_updates_section":true,"selected_in_gtk":true}),
    )?;
    originals_absent(&expected)?;
    click_node(&preview_button(&shown, "Restore and close OpenWave")?)?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_BEFORE_UPDATE_RESTORE_CONFIRMED");
    Ok(())
}

fn before_update_verify_offline() -> Result {
    let _lease = offline()?;
    let path = before_update_archive_path()?;
    let archive = verify_restored_archive(&path, &expected_before_update()?)?;
    let mut recovery = None;
    for entry in fs::read_dir(guarded_root()?)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("openwave-before-restore-") && name.ends_with(".json") {
            let before = ConfigurationBackup::decode(&read_regular(
                &entry.path(),
                openwave_core::backup::MAX_ARCHIVE_BYTES,
            )?)?;
            if music_source_level(&before.files) == Some(UPDATE_DISPLACED_MUSIC_LEVEL) {
                require(
                    before
                        .soundboard
                        .as_ref()
                        .and_then(|soundboard| soundboard.library.as_ref())
                        == Some(&serde_json::to_value(Library::default())?),
                    "Before-update restore did not preserve the displaced empty library",
                )?;
                require(
                    recovery.replace(name).is_none(),
                    "Ambiguous pre-restore archive",
                )?;
            }
        }
    }
    let recovery =
        recovery.ok_or("Configuration recovery snapshot omitted the displaced Music level")?;
    json_file(
        "/work/evidence/soundboard-backup-before-update-restore-result.json",
        &json!({
            "app_exited": true,
            "history_archive": path.strip_prefix(ROOT)?,
            "exact_config_files": true,
            "recreated_audio_and_artwork": true,
            "restored_music_level": music_source_level(&archive.files),
            "before_restore_music_level": UPDATE_DISPLACED_MUSIC_LEVEL,
            "before_restore_archive": recovery,
        }),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_BEFORE_UPDATE_RESTORE_VERIFIED");
    Ok(())
}

type FixtureFiles = BTreeMap<String, Option<String>>;

fn fixture_bytes(directory: &Path) -> Result<FixtureFiles> {
    CONFIG_FILES
        .into_iter()
        .chain([SOUNDBOARD_FILE, VERSION_MARKER])
        .map(|name| {
            let path = directory.join(name);
            let bytes = match fs::symlink_metadata(&path) {
                Ok(_) => Some(encode_blob(&read_regular(
                    &path,
                    openwave_core::backup::MAX_CONFIGURATION_BYTES,
                )?)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Ok((name.into(), bytes))
        })
        .collect()
}

fn damaged_fixture() -> Result<FixtureFiles> {
    Ok(serde_json::from_slice(&read_regular(
        Path::new(DAMAGED_FIXTURE),
        openwave_core::backup::MAX_ARCHIVE_BYTES,
    )?)?)
}

fn raw_recovery_directories(root: &Path) -> Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix("openwave-before-recovery-"))
        {
            require(
                id.len() == 32
                    && id
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
                "Unexpected raw recovery directory name",
            )?;
            directories.push(entry.path());
        }
    }
    Ok(directories)
}

fn damage_config() -> Result {
    let _lease = offline()?;
    let root = guarded_root()?;
    let expected = expected_before_update()?;
    archive_at(&before_update_archive_path()?, &expected)?;
    originals_absent(&expected)?;
    require(
        raw_recovery_directories(&root)?.is_empty()
            && config_files()? == expected.files
            && library()? == Library::default(),
        "Recovery fixture requires the original configuration and an empty current Soundboard",
    )?;
    for (name, contents) in [
        ("sources.json", &b"{\"music\":\xff\0\n"[..]),
        (VERSION_MARKER, &b"{\"schema\": 1,\n"[..]),
    ] {
        let current = root.join(name);
        read_regular(&current, openwave_core::backup::MAX_CONFIGURATION_BYTES)?;
        let damaged = root.join(format!(".smoke-broken-{name}"));
        new_file(&damaged, contents)?;
        fs::rename(damaged, current)?;
    }
    File::open(&root)?.sync_all()?;
    json_file(DAMAGED_FIXTURE, &fixture_bytes(&root)?)?;
    println!("OPENWAVE_SMOKE_CONFIG_DAMAGED");
    Ok(())
}

fn recovery_button(shown: &[Accessible], label: &str) -> Result<Accessible> {
    dialog_button(shown, "Recover configuration", label, |body| {
        [
            "Damaged settings",
            "sources.json",
            VERSION_MARKER,
            "Saved in this backup",
            "The Soundboard library and its media will match this backup.",
            "private folder",
            "Restoring stops audio and closes OpenWave",
        ]
        .iter()
        .all(|expected| body.contains(expected))
    })
}

fn recover_config() -> Result {
    let root = guarded_root()?;
    let expected = expected_before_update()?;
    let before = damaged_fixture()?;
    wait_for(
        "installed read-only configuration with no Personal route",
        || {
            require(
                state("snapshot")?["mixes"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                    && graph()?.iter().all(|entry| {
                        entry["info"]["props"]["node.name"] != "openwave_capture_personal"
                    }),
                "Damaged startup unexpectedly published mixer routes",
            )
        },
    )?;
    let archive = before_update_archive_path()?;
    activate("/com/github/openwave/window/1", "preview-backup", None)?;
    choose_file(
        "Preview configuration backup",
        archive
            .to_str()
            .ok_or("Recovery fixture path is not UTF-8")?,
        "Open",
    )?;
    let (shown, button) = wait_for("actual installed Recover configuration dialog", || {
        let shown = tree()?;
        let button = recovery_button(&shown, "Restore and close OpenWave")?;
        Ok((shown, button))
    })?;
    require(
        fixture_bytes(&root)? == before && raw_recovery_directories(&root)?.is_empty(),
        "Opening the preview changed a store or wrote a recovery copy before confirmation",
    )?;
    originals_absent(&expected)?;
    json_file(
        "/work/evidence/damaged-config-dialog-accessibility.json",
        &shown,
    )?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/damaged-config-dialog.png",
        ],
    )?;
    click_node(&button)?;
    println!("OPENWAVE_SMOKE_CONFIG_RECOVERY_CONFIRMED");
    Ok(())
}

fn verify_recovery() -> Result {
    let _lease = offline()?;
    let root = guarded_root()?;
    let archive = before_update_archive_path()?;
    verify_restored_archive(&archive, &expected_before_update()?)?;
    let directories = raw_recovery_directories(&root)?;
    let [directory] = directories.as_slice() else {
        return Err("Expected exactly one private raw recovery directory".into());
    };
    let directory_metadata = fs::symlink_metadata(directory)?;
    require(
        directory_metadata.is_dir()
            && directory_metadata.uid() == rustix::process::geteuid().as_raw()
            && directory_metadata.mode() & 0o7777 == 0o700,
        "Raw recovery directory is not private and owned",
    )?;
    let before = damaged_fixture()?;
    require(
        fixture_bytes(directory)? == before,
        "Raw recovery directory does not retain every original file byte-for-byte",
    )?;
    require(
        fs::read_dir(directory)?.count() == before.values().flatten().count() + 1,
        "Raw recovery directory contains unexpected entries",
    )?;
    let manifest: Value =
        serde_json::from_slice(&read_regular(&directory.join("manifest.json"), 8192)?)?;
    let records = manifest["files"]
        .as_array()
        .ok_or("Recovery manifest has no file list")?;
    require(
        manifest["schema"] == 1 && records.len() == before.len(),
        "Recovery manifest has an unexpected schema or number of files",
    )?;
    for record in records {
        let name = record["name"]
            .as_str()
            .ok_or("Recovery manifest has an invalid filename")?;
        let original = before
            .get(name)
            .ok_or("Recovery manifest contains an unknown filename")?;
        require(
            records.iter().filter(|other| other["name"] == name).count() == 1,
            "Recovery manifest names a file more than once",
        )?;
        let contents = original
            .as_ref()
            .map(|bytes| decode_blob(bytes, openwave_core::backup::MAX_CONFIGURATION_BYTES))
            .transpose()?;
        require(
            record["present"] == contents.is_some()
                && record["size"] == json!(contents.as_ref().map(Vec::len))
                && record["sha256"] == json!(contents.as_ref().map(|bytes| hash(bytes))),
            format!("Recovery manifest does not describe the original file {name}"),
        )?;
    }
    for entry in fs::read_dir(directory)? {
        let metadata = fs::symlink_metadata(entry?.path())?;
        require(
            metadata.is_file() && metadata.mode() & 0o7777 == 0o600 && metadata.nlink() == 1,
            "Raw recovery entry is not a private regular file with one link",
        )?;
    }
    require(
        matches!(fs::symlink_metadata(root.join(VERSION_MARKER)), Err(error) if error.kind() == io::ErrorKind::NotFound),
        "Damaged marker was not cleared before the relaunch",
    )?;
    json_file(
        "/work/evidence/damaged-config-recovered.json",
        &json!({
            "read_only_before_restore":true,"preview_left_original_bytes":true,
            "archive": archive.strip_prefix(ROOT)?, "raw_recovery": directory.strip_prefix(ROOT)?,
            "private_byte_exact_before_image": true, "manifest_verified": true,
            "configuration_and_media_restored": true, "damaged_marker_cleared": true,
        }),
    )?;
    println!("OPENWAVE_SMOKE_CONFIG_RECOVERY_VERIFIED");
    Ok(())
}

fn verify_relaunch() -> Result {
    let expected = expected_before_update()?;
    let (snapshot, soundboard, personal) = wait_for(
        "normally routed relaunch after recovery",
        || {
            let snapshot = state("snapshot")?;
            let soundboard = state("soundboard")?;
            public_metadata(&expected, &soundboard)?;
            let sources = snapshot["sources"]
                .as_array()
                .ok_or("Missing public sources")?;
            let mixes = snapshot["mixes"].as_array().ok_or("Missing public mixes")?;
            require(
                sources.iter().any(|source| {
                    source["id"] == "music"
                        && source["level"].as_f64() == music_source_level(&expected.files)
                }) && mixes.iter().any(|mix| mix["id"] == "personal")
                    && soundboard["output_available"] == true,
                "Relaunch did not restore the expected Music source, Personal mix and Soundboard route",
            )?;
            Ok((
                snapshot,
                soundboard,
                identity(&graph()?, "openwave_capture_personal")?,
            ))
        },
    )?;
    let marker: Value =
        serde_json::from_slice(&read_regular(&guarded_root()?.join(VERSION_MARKER), 1024)?)?;
    let installed_version = fs::read_to_string("/installed/share/openwave/VERSION")?;
    require(
        marker["schema"] == 1 && marker["version"] == installed_version.trim(),
        "Healthy relaunch did not install the correct version marker",
    )?;
    json_file(
        "/work/evidence/damaged-config-relaunch.json",
        &json!({
            "marker": marker, "snapshot": snapshot, "soundboard": soundboard, "personal_route": personal,
        }),
    )?;
    println!("OPENWAVE_SMOKE_CONFIG_RECOVERY_RELAUNCHED");
    Ok(())
}

fn verify_playback() -> Result {
    let expected = expected()?;
    no_caches()?;
    require(
        library()? == expected.library,
        "Fresh installed app did not load the restored complete library",
    )?;
    let snapshot = wait_for("restored public Soundboard metadata and target", || {
        let snapshot = state("soundboard")?;
        public_metadata(&expected, &snapshot)?;
        require(
            snapshot["output_available"] == true
                && snapshot["active_voices"] == 0
                && snapshot["loading_sound"].is_null(),
            "Restored output is not ready or playback started implicitly",
        )?;
        Ok(snapshot)
    })?;
    activate("/com/github/openwave/window/1", "soundboard", None)?;
    ui("focus", &format!("Play {NAME}"), Some("push button"))?;
    thumbnail("soundboard-backup-restored.png")?;
    let id = only_sound(&expected)?.id.clone();
    activate(APP_PATH, "play-sound", Some(&id.to_variant().print(true)))?;
    let outcome = (|| -> Result {
        wait_for("cold restored playback", || {
            let snapshot = state("soundboard")?;
            public_metadata(&expected, &snapshot)?;
            require(
                snapshot["active_voices"] == 1 && snapshot["loading_sound"].is_null(),
                "Restored original has not decoded and started",
            )
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-backup-restored.f32",
            PEAK,
        )
    })();
    let stopped = activate(APP_PATH, "stop-soundboard", None);
    outcome?;
    stopped?;
    wait_for("restored playback stop", || {
        let value = state("soundboard")?;
        require(
            value["active_voices"] == 0
                && value["loading_sound"].is_null()
                && value["progress"].as_array().is_some_and(Vec::is_empty),
            "Restored playback did not stop",
        )
    })?;
    record(
        "openwave_capture_personal",
        "/work/evidence/soundboard-backup-restored-stopped.f32",
        0.0,
    )?;
    // Cold load and Stop must not rebuild the scrolled library and hide this
    // already-visible row. Do not refocus or scroll to make this proof pass.
    thumbnail("soundboard-backup-after-stop.png")?;
    let bus = accessibility_bus()?;
    wait_for(
        "native repeat Play available after recorder teardown",
        || {
            require(
                state("soundboard")?["output_available"] == true,
                "Playback target is refreshing",
            )?;
            let (destination, path) =
                accessible_find(&bus, &format!("Play {NAME}"), false, Some("push button"))?;
            let (words,) = call(
                &bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetState",
                None,
            )?
            .get::<(Vec<u32>,)>()
            .ok_or("Invalid Play state")?;
            require(
                words.first().is_some_and(|bits| bits & (1 << 24) != 0),
                "Native Play is not sensitive yet",
            )
        },
    )?;
    ui("click", &format!("Play {NAME}"), Some("push button"))?;
    wait_for("native repeated playback", || {
        require(
            state("soundboard")?["active_voices"] == 1,
            "Native Play did not start a voice",
        )
    })?;
    record(
        "openwave_capture_personal",
        "/work/evidence/soundboard-backup-native-repeat.f32",
        PEAK,
    )?;
    ui("click", &format!("Stop {NAME}"), Some("push button"))?;
    wait_for("native repeated Stop", || {
        require(
            state("soundboard")?["active_voices"] == 0,
            "Native Stop did not clear the voice",
        )
    })?;
    record(
        "openwave_capture_personal",
        "/work/evidence/soundboard-backup-native-repeat-stopped.f32",
        0.0,
    )?;
    thumbnail("soundboard-backup-after-repeat.png")?;
    sentinels(&expected)?;
    json_file(
        "/work/evidence/soundboard-backup-playback-result.json",
        &json!({"fresh_installed_app":true,"cold_cache_before_play":true,"metadata":snapshot,"thumbnail_visible":true,"thumbnail_visible_after_play_stop":true,"native_repeat_play_stop":true,"expected_peak":PEAK,"stopped_peak":0.0,"original_locations_absent":!Path::new(WAV).exists() && !Path::new(PNG).exists()}),
    )?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_PLAYBACK_VERIFIED");
    Ok(())
}

struct Recorder {
    child: Option<Child>,
    path: PathBuf,
    started: Instant,
}
impl Recorder {
    fn start(path: &str) -> Result<Self> {
        let output = OpenOptions::new().write(true).create_new(true).open(path)?;
        let recorder = format!("smoke_recorder_{}", std::process::id());
        let properties =
            format!("--properties={{ node.name = {recorder} node.autoconnect = false }}");
        let raw = openwave_runtime::audio::pw_cat_raw_supported()?.then_some("--raw");
        let child = Command::new("timeout")
            .args([
                "--signal=INT",
                "--kill-after=2",
                "70",
                "pw-cat",
                "--record",
                "--format=f32",
                "--rate=48000",
                "--channels=2",
                "--target=0",
                &properties,
                "-",
            ])
            .args(raw)
            .process_group(0)
            .stdout(Stdio::from(output))
            .spawn()?;
        let mut owned = Self {
            child: Some(child),
            path: path.into(),
            started: Instant::now(),
        };
        wait_for("backup recorder stereo links", || {
            owned.alive()?;
            link_fixture("openwave_capture_personal", &recorder)
        })?;
        Ok(owned)
    }
    fn alive(&mut self) -> Result {
        require(
            self.started.elapsed() < Duration::from_secs(65),
            "Backup action recording exceeded its bounded test budget",
        )?;
        require(
            self.child
                .as_mut()
                .ok_or("Recorder already joined")?
                .try_wait()?
                .is_none(),
            "Backup PCM recorder exited before completion",
        )
    }
    fn frames(&mut self) -> Result<usize> {
        self.alive()?;
        let bytes = fs::metadata(&self.path)?.len();
        require(
            bytes % 8 == 0,
            "Backup PCM recorder has an incomplete stereo frame",
        )?;
        Ok(bytes as usize / 8)
    }
    fn wait_frames(&mut self, frames: usize) -> Result {
        wait_for("continuous backup PCM interval", || {
            require(
                self.frames()? >= frames,
                "Recorder has not captured the required interval",
            )
        })
    }
    fn stable_start(&mut self) -> Result<usize> {
        // A fixed three-second warmup ends before any export action. Nothing
        // from the actual chooser/hash/publication interval is discarded.
        self.wait_frames(4 * 48_000)?;
        // A live recorder only appends. Read a fixed, already-complete prefix;
        // checking its growing file's mtime/length would reject valid recording.
        let samples = sample_prefix(&self.path, 4 * 48_000)?;
        let start = 3 * 48_000;
        verify_samples(&samples[start * 2..4 * 48_000 * 2])?;
        Ok(start)
    }
    fn finish(mut self, start: usize) -> Result<usize> {
        self.alive()?;
        self.stop()?;
        let samples = samples(&self.path)?;
        require(
            samples.len() / 2 > start + 3 * 48_000,
            "Backup action recording is too short",
        )?;
        let end = (samples.len() / 2 / 480) * 480;
        verify_samples(&samples[start * 2..end * 2])?;
        Ok(end - start)
    }
    fn stop(&mut self) -> Result {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let group = rustix::process::Pid::from_raw(child.id() as i32)
            .ok_or("Invalid owned recorder process group")?;
        // process_group(0) created this private group; never signal a discovered
        // executable or any unrelated audio process.
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::INT);
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
                child.wait()?;
                return Err("Owned backup recorder did not stop after SIGINT".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        child.wait()?;
        Ok(())
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
fn samples(path: &Path) -> Result<Vec<f32>> {
    let bytes = read_regular(path, 70 * 48_000 * 8)?;
    require(
        bytes.len() % 8 == 0,
        "Recorded backup PCM is not complete stereo f32",
    )?;
    Ok(bytes
        .chunks_exact(4)
        .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()))
        .collect())
}
fn sample_prefix(path: &Path, frames: usize) -> Result<Vec<f32>> {
    let mut file = File::from(rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?);
    require(
        file.metadata()?.is_file() && file.metadata()?.len() >= (frames * 8) as u64,
        "Recorder has not completed its fixed prefix",
    )?;
    let mut bytes = vec![0; frames * 8];
    file.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(4)
        .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()))
        .collect())
}
fn verify_samples(samples: &[f32]) -> Result {
    require(
        samples.len() >= 48_000 * 2 && samples.iter().all(|sample| sample.is_finite()),
        "Insufficient or nonfinite backup PCM",
    )?;
    verify_tone_continuity(samples, PEAK)?;
    let tolerance = PEAK * 0.02;
    for (index, window) in samples.chunks_exact(4800 * 2).enumerate() {
        for channel in 0..2 {
            let peak = window
                .iter()
                .skip(channel)
                .step_by(2)
                .fold(0.0_f64, |peak, sample| peak.max(f64::from(sample.abs())));
            require(
                (peak - PEAK).abs() < tolerance,
                format!(
                    "Backup PCM peak changed in 100 ms window {index}, channel {channel}: {peak}"
                ),
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Serialize)]
struct Accessible {
    destination: String,
    path: String,
    name: String,
    description: String,
    role: String,
    visible: bool,
    parent: Option<usize>,
    depth: usize,
}

fn tree() -> Result<Vec<Accessible>> {
    let bus = accessibility_bus()?;
    let mut queue = std::collections::VecDeque::from([(
        "org.a11y.atspi.Registry".to_owned(),
        "/org/a11y/atspi/accessible/root".to_owned(),
        None,
        0usize,
    )]);
    let mut visited = std::collections::HashSet::new();
    let mut result = Vec::new();
    while let Some((destination, path, parent, depth)) = queue.pop_front() {
        if depth > 40 || !visited.insert((destination.clone(), path.clone())) {
            continue;
        }
        require(
            visited.len() <= 5000,
            "Backup accessibility tree exceeded its bound",
        )?;
        let attribute = |name| {
            property(&bus, &destination, &path, "org.a11y.atspi.Accessible", name)
                .ok()
                .and_then(|value| value.get::<String>())
                .unwrap_or_default()
        };
        let state = call(
            &bus,
            &destination,
            &path,
            "org.a11y.atspi.Accessible",
            "GetState",
            None,
        )
        .ok()
        .and_then(|value| value.get::<(Vec<u32>,)>());
        let visible = state.is_some_and(|(words,)| {
            words
                .first()
                .is_some_and(|bits| bits & ((1 << 25) | (1 << 30)) == ((1 << 25) | (1 << 30)))
        });
        let role = call(
            &bus,
            &destination,
            &path,
            "org.a11y.atspi.Accessible",
            "GetRoleName",
            None,
        )
        .ok()
        .and_then(|value| value.get::<(String,)>())
        .map(|(role,)| role)
        .unwrap_or_default();
        let index = result.len();
        result.push(Accessible {
            name: attribute("Name"),
            description: attribute("Description"),
            destination: destination.clone(),
            path: path.clone(),
            role,
            visible,
            parent,
            depth,
        });
        let Ok(children) = call(
            &bus,
            &destination,
            &path,
            "org.a11y.atspi.Accessible",
            "GetChildren",
            None,
        ) else {
            continue;
        };
        for child in 0..children.child_value(0).n_children() {
            let child = children.child_value(0).child_value(child);
            let Some(destination) = child.child_value(0).get::<String>() else {
                continue;
            };
            let path = child.child_value(1);
            let Some(path) = path.str() else {
                continue;
            };
            if path != "/org/a11y/atspi/null" {
                queue.push_back((destination, path.to_owned(), Some(index), depth + 1));
            }
        }
    }
    Ok(result)
}

fn common_ancestor(tree: &[Accessible], mut left: usize, right: usize) -> Option<usize> {
    let mut right_ancestors = std::collections::HashSet::new();
    let mut current = Some(right);
    while let Some(index) = current {
        right_ancestors.insert(index);
        current = tree[index].parent;
    }
    loop {
        if right_ancestors.contains(&left) {
            return Some(left);
        }
        left = tree[left].parent?;
    }
}

fn preview_button(tree: &[Accessible], label: &str) -> Result<Accessible> {
    dialog_button(tree, "Backup preview", label, |body| {
        body.contains("Soundboard and media")
            && body.contains("Restoring stops audio and closes OpenWave")
    })
}

fn dialog_button(
    tree: &[Accessible],
    heading_label: &str,
    label: &str,
    matches_body: impl Fn(&str) -> bool,
) -> Result<Accessible> {
    let headings: Vec<_> = tree
        .iter()
        .enumerate()
        .filter(|(_, node)| node.visible && node.name == heading_label)
        .map(|(index, _)| index)
        .collect();
    let bodies: Vec<_> = tree
        .iter()
        .enumerate()
        .filter(|(_, node)| node.visible && matches_body(&node.name))
        .map(|(index, _)| index)
        .collect();
    require(
        !headings.is_empty() && !bodies.is_empty(),
        format!("Installed dialog omitted its {heading_label:?} heading or required disclosure"),
    )?;
    let mut candidates = Vec::new();
    for (index, button) in tree.iter().enumerate().filter(|(_, node)| {
        node.visible && node.name == label && matches!(node.role.as_str(), "push button" | "button")
    }) {
        for &heading in &headings {
            for &body in &bodies {
                if let Some(ancestor) = common_ancestor(tree, heading, body)
                    .and_then(|ancestor| common_ancestor(tree, ancestor, index))
                {
                    candidates.push((tree[ancestor].depth, index));
                }
            }
        }
        let _ = button;
    }
    let depth = candidates
        .iter()
        .map(|(depth, _)| *depth)
        .max()
        .ok_or("Preview confirmation button is missing")?;
    let candidates: std::collections::HashSet<_> = candidates
        .into_iter()
        .filter(|(candidate, _)| *candidate == depth)
        .map(|(_, index)| index)
        .collect();
    require(
        candidates.len() == 1,
        format!("Preview button {label:?} is ambiguous within the actual dialog"),
    )?;
    Ok(tree[*candidates.iter().next().unwrap()].clone())
}

fn click_node(node: &Accessible) -> Result {
    let activated = accessible_activate(&accessibility_bus()?, &node.destination, &node.path)?;
    require(
        activated,
        format!("Actual GTK button refused activation: {}", node.name),
    )
}

fn wait_visible_name(name: &str) -> Result {
    wait_for("actual installed UI completion", || {
        require(
            tree()?.iter().any(|node| node.visible && node.name == name),
            format!("Installed UI has not exposed {name:?}"),
        )
    })
}

fn chooser_window(title: &str) -> Result<Option<String>> {
    let mut pattern = "^".to_owned();
    for ch in title.chars() {
        if ".^$[]()|*+?{}\\".contains(ch) {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('$');
    let output = Command::new("timeout")
        .args([
            "3",
            "xdotool",
            "search",
            "--onlyvisible",
            "--name",
            &pattern,
        ])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    require(
        output.status.success(),
        "Cannot inspect actual native chooser window",
    )?;
    let text = String::from_utf8(output.stdout)?;
    let windows: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
    require(
        windows.len() == 1,
        "Native file chooser title is not unique",
    )?;
    Ok(Some(windows[0].to_owned()))
}

fn choose_file(title: &str, path: &str, button: &str) -> Result {
    require(
        path.starts_with("/work/") && Path::new(path).is_absolute(),
        "Chooser fixture path is outside /work",
    )?;
    let window = wait_for("actual native GTK file chooser", || {
        chooser_window(title)?
            .ok_or_else(|| format!("Native chooser {title:?} is not visible").into())
    })?;
    command("xdotool", &["windowfocus", "--sync", &window])?;
    command("xdotool", &["key", "--clearmodifiers", "ctrl+l"])?;
    let bus = accessibility_bus()?;
    let entry = wait_for("focused native chooser location entry", || {
        let shown = tree()?;
        let dialog = shown
            .iter()
            .position(|node| node.visible && node.name == title && node.role == "dialog")
            .ok_or("Native chooser dialog is not exposed yet")?;
        let mut focused = Vec::new();
        for (index, node) in shown.iter().enumerate() {
            if !node.visible
                || !matches!(node.role.as_str(), "text box" | "text" | "entry")
                || common_ancestor(&shown, dialog, index) != Some(dialog)
            {
                continue;
            }
            let (words,) = call(
                &bus,
                &node.destination,
                &node.path,
                "org.a11y.atspi.Accessible",
                "GetState",
                None,
            )?
            .get::<(Vec<u32>,)>()
            .ok_or("Invalid chooser entry state")?;
            if words.first().is_some_and(|bits| bits & (1 << 12) != 0) {
                focused.push(node.clone());
            }
        }
        require(
            focused.len() == 1,
            "Native chooser has no unique focused location entry",
        )?;
        Ok(focused.remove(0))
    })?;
    let (accepted,) = call(
        &bus,
        &entry.destination,
        &entry.path,
        "org.a11y.atspi.EditableText",
        "SetTextContents",
        Some(&(path,).to_variant()),
    )?
    .get::<(bool,)>()
    .ok_or("Invalid chooser text edit response")?;
    require(accepted, "Native chooser rejected its location text")?;
    wait_for("native chooser location readback", || {
        let count = property(
            &bus,
            &entry.destination,
            &entry.path,
            "org.a11y.atspi.Text",
            "CharacterCount",
        )?
        .get::<i32>()
        .ok_or("Invalid chooser character count")?;
        require(
            (0..=4096).contains(&count),
            "Chooser location text exceeds its bound",
        )?;
        let (actual,) = call(
            &bus,
            &entry.destination,
            &entry.path,
            "org.a11y.atspi.Text",
            "GetText",
            Some(&(0_i32, count).to_variant()),
        )?
        .get::<(String,)>()
        .ok_or("Invalid chooser location text")?;
        require(
            actual == path,
            "Native chooser location has not accepted the complete path",
        )
    })?;
    let screenshot = if title.starts_with("Choose image for ") {
        "/work/evidence/backup-artwork-chooser.png"
    } else if title == "Export new configuration backup" {
        "/work/evidence/backup-export-chooser.png"
    } else if title == AUTOMATIC_CHOOSER_TITLE {
        if Path::new("/work/evidence/backup-automatic-chooser.png").exists() {
            "/work/evidence/backup-automatic-chooser-restore.png"
        } else {
            "/work/evidence/backup-automatic-chooser.png"
        }
    } else if !Path::new("/work/evidence/backup-preview-chooser.png").exists() {
        "/work/evidence/backup-preview-chooser.png"
    } else {
        "/work/evidence/backup-preview-chooser-restore.png"
    };
    command("import", &["-window", "root", screenshot])?;
    command("xdotool", &["key", "--clearmodifiers", "Return"])?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while chooser_window(title)?.is_some() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    if chooser_window(title)?.is_some() {
        // Some GTK versions activate the location entry before the dialog's
        // default response. Click its real button once, scoped to this chooser.
        let shown = tree()?;
        let headings: Vec<_> = shown
            .iter()
            .enumerate()
            .filter(|(_, node)| node.visible && node.name == title)
            .map(|(index, _)| index)
            .collect();
        let mut candidates = Vec::new();
        for (index, node) in shown.iter().enumerate().filter(|(_, node)| {
            node.visible
                && node.name == button
                && matches!(node.role.as_str(), "push button" | "button")
        }) {
            for &heading in &headings {
                if let Some(parent) = common_ancestor(&shown, heading, index) {
                    candidates.push((shown[parent].depth, node));
                }
            }
        }
        let depth = candidates
            .iter()
            .map(|(depth, _)| *depth)
            .max()
            .ok_or("Native chooser confirmation button is missing")?;
        let candidates: Vec<_> = candidates
            .into_iter()
            .filter(|(candidate, _)| *candidate == depth)
            .map(|(_, node)| node)
            .collect();
        require(
            candidates.len() == 1,
            "Native chooser confirmation button is ambiguous",
        )?;
        click_node(candidates[0])?;
    }
    wait_for("native chooser completion", || {
        require(
            chooser_window(title)?.is_none(),
            format!("Native chooser {title:?} did not close"),
        )
    })
}

fn editor_category(category: &str) -> Result {
    // Use the real GTK editor's category combobox and keyboard selection. The
    // fixture creates one category, following the Uncategorized placeholder.
    let expected_category = category.to_owned();
    let shown = wait_for("mapped sound editor category control", || {
        let shown = tree()?;
        require(
            shown
                .iter()
                .any(|node| node.visible && node.name == "Category" && node.role == "combo box"),
            "Actual sound editor Category control is not mapped yet",
        )?;
        Ok(shown)
    })?;
    json_file(
        "/work/evidence/soundboard-backup-editor-accessibility.json",
        &shown,
    )?;
    // A ComboRow exposes its category label through the row; its Action opens
    // the native list. Existing external ui helper climbs to that owning row.
    ui("click", "Category", None)?;
    wait_visible_name(CATEGORY)?;
    // Selecting an AT-SPI ListBox child does not emit GtkComboRow's row-
    // activated signal. Use the actual popup's keyboard navigation. There is
    // one fixture category, after Uncategorized, and commit its focused row.
    require(
        library()?.categories.len() == 1,
        "Expected one fixture category",
    )?;
    command("xdotool", &["key", "--clearmodifiers", "End", "Return"])?;
    wait_for("native category selection before saving", || {
        let shown = tree()?;
        let combo = shown
            .iter()
            .position(|node| node.visible && node.name == "Category" && node.role == "combo box")
            .ok_or("Category combo is unavailable")?;
        require(
            shown.iter().enumerate().any(|(index, node)| {
                node.visible
                    && node.name == CATEGORY
                    && common_ancestor(&shown, combo, index) == Some(combo)
            }),
            "The Category control has not selected the fixture category",
        )
    })?;
    ui("click", "Save", Some("push button"))?;
    wait_for("native category editor save", || {
        require(
            library()?
                .sounds
                .first()
                .is_some_and(|sound| sound.category.as_deref() == Some(expected_category.as_str())),
            "Edited category has not been published",
        )
    })
}

fn thumbnail(filename: &str) -> Result {
    wait_for("actual restored Soundboard image rendering", || {
        let shown = tree()?;
        let image = shown
            .iter()
            .find(|node| node.visible && node.name == format!("Reload image for {NAME}"))
            .ok_or("Actual Soundboard thumbnail button is missing")?;
        require(
            image.description == "Reload sound image",
            "Thumbnail is still loading or unavailable",
        )
    })?;
    let path = format!("{EVIDENCE}/{filename}");
    command("import", &["-window", "root", &path])?;
    let screenshot = image::open(&path)?.to_rgba8();
    let pixels = screenshot
        .pixels()
        .filter(|pixel| pixel.0[..3] == COLOR[..3])
        .count();
    require(
        pixels >= 256,
        "Actual installed screenshot does not contain the restored fixture thumbnail color",
    )?;
    Ok(())
}

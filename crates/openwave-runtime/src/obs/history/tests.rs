use super::*;
use openwave_core::{
    model::MixId,
    obs_backup::{DeviceBinding, MonitorType, ObsAudioInput, SCHEMA},
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

fn archive(volume: f64, created: u64) -> ObsAudioArchive {
    ObsAudioArchive {
        schema: SCHEMA,
        created_unix_seconds: created,
        obs_version: "33.0.3".into(),
        websocket_version: "5.7.6".into(),
        platform: "arch".into(),
        scene_collection: "Broadcast / 私の音".into(),
        inputs: vec![ObsAudioInput {
            name: "Microphone".into(),
            uuid: Some("fixture-microphone".into()),
            kind: "pulse_input_capture".into(),
            muted: false,
            volume_mul: volume,
            tracks: [true, false, false, true, false, true],
            balance: 0.5,
            sync_offset_ms: -50,
            monitor_type: MonitorType::MonitorOnly,
            device: Some(DeviceBinding {
                value: "openwave_capture_voice".into(),
                label: Some("Voice".into()),
                openwave_mix: Some(MixId::new("voice").unwrap()),
            }),
        }],
    }
}
fn private_write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn private_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    directory
}

#[test]
fn captured_audio_roundtrips_with_private_permissions_and_exclusive_ownership() {
    let root = private_directory();
    let history = root.path().join("automatic");
    let mut store = Store::open(&history).unwrap();
    assert_eq!(fs::metadata(&history).unwrap().mode() & 0o777, 0o700);
    assert!(matches!(Store::open(&history), Err(error) if error.code == ErrorCode::Busy));
    let expected = archive(0.375, 10);
    let entry = store
        .snapshot(&expected, Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    assert_eq!(entry.created_unix_seconds, 10);
    assert_eq!(entry.reason, Reason::Connected);
    assert_eq!(entry.input_count, 1);
    assert_eq!(entry.scene_collection, expected.scene_collection);
    assert_eq!(fs::metadata(&entry.path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(history.join(MANIFEST)).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(store.load(&entry.id).unwrap(), expected);
    assert_eq!(store.list().unwrap(), vec![entry.clone()]);
    drop(store);
    let reopened = Store::open(&history).unwrap();
    assert_eq!(reopened.list().unwrap(), vec![entry.clone()]);
    assert_eq!(reopened.load(&entry.id).unwrap(), expected);
    assert!(reopened.load("../../other.json").is_err());
}

#[test]
fn dedupe_ignores_capture_provenance_labels_and_input_order_but_tracks_real_audio() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let mut original = archive(0.375, 10);
    let mut other = original.inputs[0].clone();
    other.name = "Desktop".into();
    other.uuid = None;
    original.inputs.push(other);
    store
        .snapshot(&original, Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    let mut display_change = original.clone();
    display_change.created_unix_seconds = 50;
    display_change.obs_version = "34.0.0".into();
    display_change.websocket_version = "5.9.0".into();
    display_change.platform = "ubuntu".into();
    display_change.inputs.reverse();
    for input in &mut display_change.inputs {
        let device = input.device.as_mut().unwrap();
        device.label = Some("A new friendly label".into());
        device.openwave_mix = None;
    }
    assert!(
        store
            .snapshot(&display_change, Reason::Changed, "1.3.0")
            .unwrap()
            .is_none()
    );
    assert_eq!(store.list().unwrap().len(), 1);
    let mut changed = display_change;
    changed.inputs[0].muted = true;
    assert!(
        store
            .snapshot(&changed, Reason::Changed, "1.3.0")
            .unwrap()
            .is_some()
    );
    changed.scene_collection = "Recording".into();
    assert!(
        store
            .snapshot(&changed, Reason::Changed, "1.3.0")
            .unwrap()
            .is_some()
    );
    changed.inputs[0].device.as_mut().unwrap().value = "replacement".into();
    assert!(
        store
            .snapshot(&changed, Reason::Changed, "1.3.0")
            .unwrap()
            .is_some()
    );
}

#[test]
fn before_update_is_explicit_and_always_retains_a_fresh_capture() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let mut current = archive(0.5, 1);
    store
        .snapshot(&current, Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    current.created_unix_seconds = 2;
    assert!(
        store
            .snapshot(&current, Reason::Connected, "1.3.0")
            .unwrap()
            .is_none(),
        "startup does not invent a pre-update event"
    );
    let before = store
        .snapshot(&current, Reason::BeforeUpdate, "1.3.0")
        .unwrap()
        .unwrap();
    assert_eq!(before.reason, Reason::BeforeUpdate);
    assert_eq!(before.app_version, "1.3.0");
    assert!(
        store
            .snapshot(&current, Reason::BeforeUpdate, "1.3.0")
            .unwrap()
            .is_some(),
        "actual updates can retain the same producer version"
    );
    assert!(
        store
            .snapshot(&current, Reason::BeforeUpdate, "1.2.0")
            .unwrap()
            .is_some(),
        "the producer version does not infer a target version or event"
    );
}

#[test]
fn every_observed_audio_field_and_input_identity_changes_the_state() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let baseline = archive(0.375, 10);
    let changes: [fn(&mut ObsAudioArchive); 12] = [
        |state| state.scene_collection.push_str(" changed"),
        |state| state.inputs[0].name.push_str(" changed"),
        |state| state.inputs[0].uuid = None,
        |state| state.inputs[0].kind = "pulse_output_capture".into(),
        |state| state.inputs[0].muted = true,
        |state| state.inputs[0].volume_mul = 0.625,
        |state| state.inputs[0].tracks[4] = true,
        |state| state.inputs[0].balance = 0.25,
        |state| state.inputs[0].sync_offset_ms = 25,
        |state| state.inputs[0].monitor_type = MonitorType::MonitorAndOutput,
        |state| {
            state.inputs[0]
                .device
                .as_mut()
                .unwrap()
                .value
                .push_str(" changed")
        },
        |state| state.inputs[0].device = None,
    ];
    for change in changes {
        store
            .snapshot(&baseline, Reason::BeforeUpdate, "1.2.0")
            .unwrap()
            .unwrap();
        let mut changed = baseline.clone();
        change(&mut changed);
        assert!(
            store
                .snapshot(&changed, Reason::Changed, "1.2.0")
                .unwrap()
                .is_some()
        );
    }
    let mut added = baseline.clone();
    added.inputs[0].name = "Another input".into();
    added.inputs[0].uuid = None;
    added.inputs.push(baseline.inputs[0].clone());
    store
        .snapshot(&baseline, Reason::BeforeUpdate, "1.2.0")
        .unwrap();
    assert!(
        store
            .snapshot(&added, Reason::Changed, "1.2.0")
            .unwrap()
            .is_some()
    );
    added.inputs.clear();
    assert!(
        store
            .snapshot(&added, Reason::Changed, "1.2.0")
            .unwrap()
            .is_some()
    );
}

#[test]
fn retention_is_bounded_and_never_adopts_or_removes_foreign_or_manual_files() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let foreign = root
        .path()
        .join("obs-auto-00000000000000000000000000000000.json");
    private_write(&foreign, &archive(0.9, 0).encode().unwrap());
    let manual = root.path().join("my-export.json");
    private_write(&manual, b"unrelated manual export");
    let beforeimage = root.path().join("before-restore-1111.json");
    private_write(&beforeimage, b"unrelated before-image");
    let mut saved = Vec::new();
    for number in 0..35 {
        saved.push(
            store
                .snapshot(
                    &archive(number as f64 / 100.0, number),
                    Reason::Changed,
                    "1.2.0",
                )
                .unwrap()
                .unwrap(),
        );
    }
    let entries = store.list().unwrap();
    assert_eq!(entries.len(), RETAINED_ARCHIVES);
    assert_eq!(entries[0], saved[34]);
    for entry in &saved[..5] {
        assert!(!entry.path.exists());
    }
    for entry in &saved[5..] {
        assert!(entry.path.exists());
    }
    assert!(foreign.exists());
    assert_eq!(fs::read(manual).unwrap(), b"unrelated manual export");
    assert_eq!(fs::read(beforeimage).unwrap(), b"unrelated before-image");
    drop(store);
    assert_eq!(
        Store::open(root.path()).unwrap().list().unwrap().len(),
        RETAINED_ARCHIVES
    );
}

#[test]
fn modified_or_identically_replaced_archives_are_never_pruned() {
    for identical in [false, true] {
        let root = private_directory();
        let mut store = Store::open(root.path()).unwrap();
        let oldest = store
            .snapshot(&archive(0.1, 1), Reason::Connected, "1.2.0")
            .unwrap()
            .unwrap();
        for number in 2..=30 {
            store
                .snapshot(
                    &archive(number as f64 / 100.0, number),
                    Reason::Changed,
                    "1.2.0",
                )
                .unwrap()
                .unwrap();
        }
        let contents = if identical {
            fs::read(&oldest.path).unwrap()
        } else {
            archive(0.8, 1).encode().unwrap()
        };
        let replacement = root.path().join("replacement");
        private_write(&replacement, &contents);
        fs::rename(&replacement, &oldest.path).unwrap();
        let before = fs::read(root.path().join(MANIFEST)).unwrap();
        assert!(
            store
                .snapshot(&archive(0.95, 31), Reason::Changed, "1.2.0")
                .is_err()
        );
        assert_eq!(fs::read(&oldest.path).unwrap(), contents);
        assert_eq!(fs::read(root.path().join(MANIFEST)).unwrap(), before);
        drop(store);
        assert!(Store::open(root.path()).is_err());
        assert_eq!(fs::read(&oldest.path).unwrap(), contents);
    }
}

#[test]
fn directory_lock_manifest_and_archive_symlinks_or_shared_modes_are_rejected() {
    let outside = private_directory();
    let root = private_directory();
    let alias = root.path().join("alias");
    symlink(outside.path(), &alias).unwrap();
    assert!(Store::open(&alias).is_err());
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Store::open(root.path()).is_err());
    assert!(!root.path().join(LOCK).exists());
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let foreign = outside.path().join("foreign");
    private_write(&foreign, b"foreign bytes");
    symlink(&foreign, root.path().join(LOCK)).unwrap();
    assert!(Store::open(root.path()).is_err());
    fs::remove_file(root.path().join(LOCK)).unwrap();
    symlink(&foreign, root.path().join(MANIFEST)).unwrap();
    assert!(Store::open(root.path()).is_err());
    fs::remove_file(root.path().join(MANIFEST)).unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let entry = store
        .snapshot(&archive(0.2, 1), Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    fs::remove_file(&entry.path).unwrap();
    symlink(&foreign, &entry.path).unwrap();
    assert!(store.load(&entry.id).is_err());
    assert!(
        store
            .snapshot(&archive(0.3, 2), Reason::Changed, "1.2.0")
            .is_err()
    );
    assert_eq!(fs::read(foreign).unwrap(), b"foreign bytes");
}

#[test]
fn publication_without_a_manifest_entry_remains_an_unreferenced_orphan() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let orphan = format!("obs-auto-{}.json", uuid::Uuid::new_v4().simple());
    let bytes = archive(0.5, 10).encode().unwrap();
    store.publish_new(&orphan, &bytes).unwrap();
    drop(store);
    let mut recovered = Store::open(root.path()).unwrap();
    assert!(recovered.list().unwrap().is_empty());
    recovered
        .snapshot(&archive(0.6, 11), Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    assert_eq!(recovered.list().unwrap().len(), 1);
    assert_eq!(fs::read(root.path().join(orphan)).unwrap(), bytes);
}

#[test]
fn interrupted_retention_rolls_forward_after_publication_or_after_unlink() {
    for already_unlinked in [false, true] {
        let root = private_directory();
        let mut store = Store::open(root.path()).unwrap();
        let old = store
            .snapshot(&archive(0.25, 1), Reason::Connected, "1.2.0")
            .unwrap()
            .unwrap();
        let latest = store
            .snapshot(&archive(0.5, 2), Reason::Changed, "1.2.0")
            .unwrap()
            .unwrap();
        let mut interrupted = store.manifest.clone();
        interrupted.retired.push(interrupted.entries.remove(1));
        store.publish_manifest(interrupted).unwrap();
        if already_unlinked {
            fs::remove_file(&old.path).unwrap();
        }
        drop(store);
        let recovered = Store::open(root.path()).unwrap();
        assert_eq!(recovered.list().unwrap(), vec![latest.clone()]);
        assert!(!old.path.exists());
        assert!(latest.path.exists());
        assert!(recovered.manifest.retired.is_empty());
    }
}

#[test]
fn tampered_retention_journal_preserves_unverified_bytes_and_other_archives() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let old = store
        .snapshot(&archive(0.25, 1), Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    let latest = store
        .snapshot(&archive(0.5, 2), Reason::Changed, "1.2.0")
        .unwrap()
        .unwrap();
    let mut interrupted = store.manifest.clone();
    interrupted.retired.push(interrupted.entries.remove(1));
    store.publish_manifest(interrupted).unwrap();
    drop(store);
    private_write(&old.path, b"foreign replacement");
    let before = fs::read(root.path().join(MANIFEST)).unwrap();
    assert!(Store::open(root.path()).is_err());
    assert_eq!(fs::read(old.path).unwrap(), b"foreign replacement");
    assert!(latest.path.exists());
    assert_eq!(fs::read(root.path().join(MANIFEST)).unwrap(), before);
}

#[test]
fn external_manifest_edits_directory_replacement_and_invalid_entries_never_get_overwritten() {
    let root = private_directory();
    let history = root.path().join("automatic");
    let mut store = Store::open(&history).unwrap();
    store
        .snapshot(&archive(0.1, 1), Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    let manifest = history.join(MANIFEST);
    let mut changed = fs::read(&manifest).unwrap();
    changed.push(b' ');
    private_write(&manifest, &changed);
    assert!(
        store
            .snapshot(&archive(0.2, 2), Reason::Changed, "1.2.0")
            .is_err()
    );
    assert_eq!(fs::read(&manifest).unwrap(), changed);
    drop(store);
    let store = Store::open(&history).unwrap();
    fs::rename(&history, root.path().join("moved")).unwrap();
    fs::create_dir(&history).unwrap();
    fs::set_permissions(&history, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(store.list().is_err());
    assert_eq!(fs::read_dir(&history).unwrap().count(), 0);
    drop(store);
    private_write(
        &history.join(MANIFEST),
        br#"{"schema":1,"entries":[{"id":"../../foreign"}],"retired":[]}"#,
    );
    let bytes = fs::read(history.join(MANIFEST)).unwrap();
    assert!(Store::open(&history).is_err());
    assert_eq!(fs::read(history.join(MANIFEST)).unwrap(), bytes);
}

#[test]
fn missing_archives_can_be_reconciled_without_adopting_unreferenced_files() {
    let root = private_directory();
    let mut store = Store::open(root.path()).unwrap();
    let removed = store
        .snapshot(&archive(0.1, 1), Reason::Connected, "1.2.0")
        .unwrap()
        .unwrap();
    let retained = store
        .snapshot(&archive(0.2, 2), Reason::Changed, "1.2.0")
        .unwrap()
        .unwrap();
    drop(store);
    fs::remove_file(&removed.path).unwrap();
    let recovered = Store::open(root.path()).unwrap();
    assert_eq!(recovered.list().unwrap(), vec![retained]);
}

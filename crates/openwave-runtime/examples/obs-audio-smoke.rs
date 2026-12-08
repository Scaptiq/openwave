//! Actual OBS acceptance, restricted to packaging/smoke-obs.sh's private sandbox.
//! This is external test tooling, not a way to control an existing OBS profile.
use openwave_core::{
    model::{ErrorCode, Mix, MixId, Mixes},
    obs_backup::{MonitorType, ObsAudioArchive, ObsAudioInput},
};
use openwave_runtime::obs::{
    audio,
    client::{ObsClient, ObsRequest},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const MIC: &str = "OpenWave fixture microphone";
const DESKTOP: &str = "OpenWave fixture desktop";
const COLOR: &str = "OpenWave fixture video";
const SOURCE: &str = "openwave_capture_obsfixture";
const MONITOR: &str = "openwave_obsfixture_mix.monitor";
const REPLACEMENT_SOURCE: &str = "fixture_obs_replacement";
const REPLACEMENT_MONITOR: &str = "fixture_obs_spare.monitor";

fn call(client: &mut ObsClient, kind: &str, data: Value) -> Result<Value> {
    Ok(client.request(kind, data)?)
}
fn require(condition: bool, message: &str) -> Result {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}
fn connect(port: u16, password: &str) -> Result<ObsClient> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match ObsClient::connect(port, password, Arc::new(AtomicBool::new(false))) {
            Ok(client) => return Ok(client),
            Err(error) if Instant::now() >= deadline => return Err(error.into()),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}
fn guard() -> Result<(u16, String, String, PathBuf)> {
    require(
        std::env::var("OPENWAVE_OBS_DISPOSABLE").as_deref() == Ok("1")
            && std::env::var("HOME").as_deref() == Ok("/work/home")
            && std::env::var("XDG_CONFIG_HOME").as_deref() == Ok("/work/config")
            && std::env::var("XDG_RUNTIME_DIR").as_deref() == Ok("/work/run")
            && std::env::var("PULSE_SERVER").as_deref() == Ok("unix:/work/run/pulse/native")
            && !Path::new("/dev/snd").exists()
            && !Path::new("/dev/bus/usb").exists(),
        "OBS smoke requires the private disposable OBS sandbox",
    )?;
    let collection = std::env::var("OPENWAVE_OBS_COLLECTION")?;
    require(
        collection.starts_with("OpenWave OBS Smoke ")
            && fs::read_to_string("/work/disposable-proof")?.trim() == collection,
        "Missing unique disposable OBS collection proof",
    )?;
    let port: u16 = std::env::var("OPENWAVE_OBS_PORT")?.parse()?;
    require(port != 0, "Invalid disposable OBS port")?;
    let password = std::env::var("OPENWAVE_OBS_PASSWORD")?;
    require(
        !password.is_empty(),
        "Disposable OBS authentication must be enabled",
    )?;
    let output = Path::new("/work/evidence").canonicalize()?;
    require(
        output == Path::new("/work/evidence"),
        "Unexpected evidence destination",
    )?;
    Ok((port, password, collection, output))
}
fn set_audio(client: &mut ObsClient, name: &str, alternate: bool) -> Result {
    for (kind, key, value) in [
        (
            "SetInputVolume",
            "inputVolumeMul",
            json!(if alternate { 1.125 } else { 0.375 }),
        ),
        ("SetInputMute", "inputMuted", json!(alternate)),
        (
            "SetInputAudioBalance",
            "inputAudioBalance",
            json!(if alternate { 0.75 } else { 0.25 }),
        ),
        (
            "SetInputAudioSyncOffset",
            "inputAudioSyncOffset",
            json!(if alternate { 275 } else { -125 }),
        ),
        (
            "SetInputAudioMonitorType",
            "monitorType",
            json!(if alternate {
                MonitorType::MonitorOnly.as_str()
            } else {
                MonitorType::None.as_str()
            }),
        ),
        (
            "SetInputAudioTracks",
            "inputAudioTracks",
            json!({"1":!alternate,"2":alternate,"3":!alternate,"4":alternate,"5":alternate,"6":!alternate}),
        ),
    ] {
        let mut data = json!({"inputName":name});
        data[key] = value;
        call(client, kind, data)?;
    }
    Ok(())
}
fn set_device(client: &mut ObsClient, name: &str, device: &str) -> Result {
    call(
        client,
        "SetInputSettings",
        json!({"inputName":name,"inputSettings":{"device_id":device},"overlay":true}),
    )?;
    Ok(())
}
fn available(client: &mut ObsClient, name: &str, value: &str) -> Result {
    let options = call(
        client,
        "GetInputPropertiesListPropertyItems",
        json!({"inputName":name,"propertyName":"device_id"}),
    )?;
    require(
        options["propertyItems"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["itemValue"] == value && item["itemEnabled"] == true)
        }),
        "Private audio fixture is not advertised as an enabled OBS device",
    )
}
fn input<'a>(archive: &'a ObsAudioArchive, name: &str) -> Result<&'a ObsAudioInput> {
    archive
        .inputs
        .iter()
        .find(|input| input.name == name)
        .ok_or_else(|| format!("Missing fixture input {name}").into())
}
fn same_audio(left: &ObsAudioArchive, right: &ObsAudioArchive) -> bool {
    left.scene_collection == right.scene_collection
        && left.inputs.len() == right.inputs.len()
        && left.inputs.iter().all(|a| {
            right
                .inputs
                .iter()
                .find(|b| b.name == a.name)
                .is_some_and(|b| {
                    a.uuid == b.uuid
                        && a.kind == b.kind
                        && a.muted == b.muted
                        && a.volume_mul as f32 == b.volume_mul as f32
                        && a.balance as f32 == b.balance as f32
                        && a.tracks == b.tracks
                        && a.sync_offset_ms == b.sync_offset_ms
                        && a.monitor_type == b.monitor_type
                        && a.device.as_ref().map(|v| &v.value)
                            == b.device.as_ref().map(|v| &v.value)
                })
        })
}
fn unrelated(client: &mut ObsClient, scene: &str) -> Result<Value> {
    let mut device_extras = BTreeMap::new();
    for name in [MIC, DESKTOP] {
        let mut settings = call(client, "GetInputSettings", json!({"inputName":name}))?;
        settings["inputSettings"]
            .as_object_mut()
            .ok_or("Missing input settings")?
            .remove("device_id");
        device_extras.insert(name, settings);
    }
    Ok(json!({
        "video":call(client,"GetVideoSettings",json!({}))?,
        "program_scene":call(client,"GetCurrentProgramScene",json!({}))?,
        "scene_items":call(client,"GetSceneItemList",json!({"sceneName":scene}))?,
        "color":call(client,"GetInputSettings",json!({"inputName":COLOR}))?,
        "mic_filters":call(client,"GetSourceFilterList",json!({"sourceName":MIC}))?,
        "desktop_filters":call(client,"GetSourceFilterList",json!({"sourceName":DESKTOP}))?,
        "device_extras":device_extras,
    }))
}
fn run() -> Result {
    let (port, password, collection, evidence) = guard()?;
    let mut client = connect(port, &password)?;
    // The WebSocket listener starts before OBS finishes loading its collection.
    // Wait for that read-only identity proof before making any change.
    let ready_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if call(&mut client, "GetSceneCollectionList", json!({}))
            .is_ok_and(|state| state["currentSceneCollectionName"] == collection)
        {
            break;
        }
        require(
            Instant::now() < ready_deadline,
            "Connected OBS is not the unique disposable scene collection",
        )?;
        thread::sleep(Duration::from_millis(100));
    }
    // Nothing above changes OBS, and no mutations follow without this proof.
    require(
        ObsClient::connect(
            port,
            "intentionally-wrong-fixture-password",
            Arc::new(AtomicBool::new(false)),
        )
        .is_err(),
        "OBS accepted an incorrect password",
    )?;
    println!("OBS_AUTHENTICATION_PASSED");
    let scene_list = call(&mut client, "GetSceneList", json!({}))?;
    let scene = scene_list["currentProgramSceneName"]
        .as_str()
        .ok_or("Missing seeded private scene")?
        .to_owned();
    let kinds = call(
        &mut client,
        "GetInputKindList",
        json!({"unversioned":false}),
    )?;
    let color_kind = ["color_source_v3", "color_source_v2", "color_source"]
        .into_iter()
        .find(|kind| {
            kinds["inputKinds"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|value| value.as_str() == Some(*kind)))
        })
        .ok_or("Missing bundled color-source plugin")?;
    for (name, kind, settings) in [
        (
            MIC,
            "pulse_input_capture",
            json!({"device_id":"default","openwave_fixture_extension":"leave microphone extension unchanged"}),
        ),
        (
            DESKTOP,
            "pulse_output_capture",
            json!({"device_id":"default","openwave_fixture_extension":"leave desktop extension unchanged"}),
        ),
        (
            COLOR,
            color_kind,
            json!({"color":4_280_504_886u64,"width":320,"height":180}),
        ),
    ] {
        call(
            &mut client,
            "CreateInput",
            json!({"sceneName":scene,"inputName":name,"inputKind":kind,"inputSettings":settings,"sceneItemEnabled":true}),
        )?;
    }
    for (name, value) in [
        (MIC, SOURCE),
        (DESKTOP, MONITOR),
        (MIC, REPLACEMENT_SOURCE),
        (DESKTOP, REPLACEMENT_MONITOR),
    ] {
        available(&mut client, name, value)?;
    }
    set_device(&mut client, MIC, SOURCE)?;
    set_device(&mut client, DESKTOP, MONITOR)?;
    for name in [MIC, DESKTOP] {
        set_audio(&mut client, name, false)?;
    }
    call(
        &mut client,
        "CreateSourceFilter",
        json!({"sourceName":MIC,"filterName":"Unrelated gain filter","filterKind":"gain_filter","filterSettings":{"db":-6.0}}),
    )?;
    let mut mix = Mix::new("OBS private fixture".into());
    mix.id = MixId::new("obsfixture")?;
    mix.sink = "openwave_obsfixture_mix".into();
    let mixes: Mixes = [(mix.id.clone(), mix)].into_iter().collect();
    let mut original = audio::capture(&mut client)?;
    audio::bind_mixes(&mut original, &mixes);
    require(
        !original.inputs.iter().any(|input| input.name == COLOR),
        "Non-audio input entered the audio archive",
    )?;
    require(
        input(&original, MIC)?
            .device
            .as_ref()
            .and_then(|value| value.openwave_mix.as_ref())
            .is_some(),
        "Published input was not bound to its OpenWave mix",
    )?;
    let archive_path = evidence.join("obs-audio-backup.json");
    audio::write_archive(&archive_path, &original)?;
    let original = audio::read_archive(&archive_path)?;
    require(
        fs::metadata(&archive_path)?.permissions().mode() & 0o077 == 0,
        "OBS backup permissions are not private",
    )?;
    println!(
        "OBS_REAL_AUDIO_EXPORT_PASSED {} inputs",
        original.inputs.len()
    );

    for name in [MIC, DESKTOP] {
        set_audio(&mut client, name, true)?;
    }
    set_device(&mut client, MIC, REPLACEMENT_SOURCE)?;
    set_device(&mut client, DESKTOP, REPLACEMENT_MONITOR)?;
    call(
        &mut client,
        "SetSourceFilterSettings",
        json!({"sourceName":MIC,"filterName":"Unrelated gain filter","filterSettings":{"db":-9.0},"overlay":true}),
    )?;
    let before_extras = unrelated(&mut client, &scene)?;
    fs::write(
        evidence.join("unrelated-before.json"),
        serde_json::to_vec_pretty(&before_extras)?,
    )?;
    let mut retired = original.clone();
    for saved in &mut retired.inputs {
        if [MIC, DESKTOP].contains(&saved.name.as_str()) {
            saved
                .device
                .as_mut()
                .ok_or("Missing captured device")?
                .value = format!("retired-{}", saved.name);
        }
    }
    audio::write_archive(&evidence.join("obs-audio-retired-devices.json"), &retired)?;
    let preview = audio::inspect(&mut client, Arc::new(retired), &mixes)?;
    for (name, expected) in [(MIC, SOURCE), (DESKTOP, MONITOR)] {
        require(
            preview
                .inputs
                .iter()
                .any(|row| row.name == name && row.suggested_device.as_deref() == Some(expected)),
            "OBS relink preview did not use the correct actual device namespace",
        )?;
    }
    let beforeimage = evidence.join("before-restore.json");
    let report = audio::restore(&mut client, &preview, &BTreeMap::new(), &beforeimage)?;
    require(
        report.complete && !report.outcome_unknown && report.issues.is_empty(),
        "OBS restore did not verify every input",
    )?;
    let saved_before = audio::read_archive(&beforeimage)?;
    require(
        input(&saved_before, MIC)?
            .device
            .as_ref()
            .map(|v| v.value.as_str())
            == Some(REPLACEMENT_SOURCE),
        "OBS restore did not retain the actual before-image",
    )?;
    let restored = audio::capture(&mut client)?;
    require(
        same_audio(&original, &restored),
        "Restored OBS audio differs from the exported state",
    )?;
    let after_extras = unrelated(&mut client, &scene)?;
    fs::write(
        evidence.join("unrelated-after.json"),
        serde_json::to_vec_pretty(&after_extras)?,
    )?;
    require(
        before_extras == after_extras,
        "OBS restore changed unrelated video, scene, filter or plugin settings",
    )?;
    println!(
        "OBS_REAL_AUDIO_RELINK_RESTORE_PASSED {} verified inputs, {} setters",
        report.verified_inputs.len(),
        report.completed_requests
    );

    let preview = audio::inspect(&mut client, Arc::new(original.clone()), &mixes)?;
    call(
        &mut client,
        "SetInputMute",
        json!({"inputName":MIC,"inputMuted":true}),
    )?;
    let stale_before = audio::capture(&mut client)?;
    let stale_path = evidence.join("must-not-exist-stale.json");
    let error = audio::restore(&mut client, &preview, &BTreeMap::new(), &stale_path)
        .expect_err("stale preview must fail before mutation");
    require(
        error.code == ErrorCode::Busy && !stale_path.exists(),
        "Stale OBS preview did not fail before publication",
    )?;
    require(
        same_audio(&stale_before, &audio::capture(&mut client)?),
        "Stale preview mutated OBS audio",
    )?;
    call(
        &mut client,
        "SetInputMute",
        json!({"inputName":MIC,"inputMuted":false}),
    )?;
    println!("OBS_STALE_PREVIEW_PASSED");

    let mut missing = original.clone();
    let missing_device = missing
        .inputs
        .iter_mut()
        .find(|input| input.name == MIC)
        .and_then(|input| input.device.as_mut())
        .ok_or("Missing microphone binding")?;
    missing_device.value = "unavailable-device-without-an-implicit-default".into();
    missing_device.openwave_mix = None;
    let preview = audio::inspect(&mut client, Arc::new(missing), &mixes)?;
    let missing_before = audio::capture(&mut client)?;
    let missing_path = evidence.join("must-not-exist-device.json");
    require(
        audio::restore(&mut client, &preview, &BTreeMap::new(), &missing_path).is_err()
            && !missing_path.exists(),
        "Missing device was restored implicitly",
    )?;
    require(
        same_audio(&missing_before, &audio::capture(&mut client)?),
        "Missing-device rejection changed OBS audio",
    )?;
    let mappings = [(MIC.to_owned(), REPLACEMENT_SOURCE.to_owned())]
        .into_iter()
        .collect();
    let report = audio::restore(
        &mut client,
        &preview,
        &mappings,
        &evidence.join("before-explicit-mapping.json"),
    )?;
    require(
        report.complete && !report.outcome_unknown,
        "Explicit available device mapping failed",
    )?;
    require(
        input(&audio::capture(&mut client)?, MIC)?
            .device
            .as_ref()
            .map(|device| device.value.as_str())
            == Some(REPLACEMENT_SOURCE),
        "Explicit device mapping did not persist",
    )?;
    println!("OBS_MISSING_DEVICE_AND_EXPLICIT_MAPPING_PASSED");

    call(&mut client, "RemoveInput", json!({"inputName":MIC}))?;
    let removed_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let inputs = call(&mut client, "GetInputList", json!({}))?;
        if inputs["inputs"]
            .as_array()
            .is_some_and(|inputs| inputs.iter().all(|input| input["inputName"] != MIC))
        {
            break;
        }
        require(
            Instant::now() < removed_deadline,
            "OBS did not retire the deleted fixture input",
        )?;
        thread::sleep(Duration::from_millis(50));
    }
    let preview = audio::inspect(&mut client, Arc::new(original), &mixes)?;
    require(
        preview
            .inputs
            .iter()
            .any(|row| row.name == MIC && row.issue.is_some()),
        "Deleted input was not marked unavailable",
    )?;
    let deleted_before = audio::capture(&mut client)?;
    let deleted_path = evidence.join("must-not-exist-deleted.json");
    require(
        audio::restore(&mut client, &preview, &BTreeMap::new(), &deleted_path).is_err()
            && !deleted_path.exists(),
        "Deleted input restore was silently accepted",
    )?;
    require(
        same_audio(&deleted_before, &audio::capture(&mut client)?),
        "Deleted-input rejection mutated other OBS audio",
    )?;
    println!("OBS_DELETED_INPUT_PASSED");
    fs::write(
        evidence.join("result.txt"),
        "PASS: actual disposable OBS authentication, audio archive, relink/restore, stale and missing-input/device guards; unrelated video/scene/filter/settings preserved.\nScope: private OBS/Pulse/PipeWire with no physical audio or recording acceptance.\n",
    )?;
    println!("OPENWAVE_OBS_DISPOSABLE_PASSED");
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("obs-audio-smoke: {error}");
        std::process::exit(1);
    }
}

//! External, non-installed smoke tooling. Talks only to public D-Bus/AT-SPI and
//! the private server's command-line clients; never imports the app controller.
use glib::variant::ToVariant;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
#[path = "smoke_control/audio_flow.rs"]
mod audio_flow;
#[cfg(target_os = "linux")]
#[path = "smoke_control/microphone_fx.rs"]
mod microphone_fx;
#[cfg(target_os = "linux")]
#[path = "smoke_control/plugin_editor.rs"]
mod plugin_editor;
#[path = "smoke_control/backup.rs"]
mod soundboard_backup;
#[cfg(target_os = "linux")]
#[path = "smoke_control/wavecast_ui.rs"]
mod wavecast_ui;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const APP: &str = "com.github.openwave";
const APP_PATH: &str = "/com/github/openwave";

fn require_sandbox() -> Result {
    if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() != Ok("1")
        || std::env::var("HOME").as_deref() != Ok("/work/home")
        || Path::new("/dev/bus/usb").exists()
        || Path::new("/dev/snd").exists()
        || (Path::new("/proc/asound").exists() && fs::read_dir("/proc/asound")?.next().is_some())
        || std::env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/work/run")
    {
        return Err(
            "Smoke driver requires the packaging/smoke-install.sh device-free sandbox".into(),
        );
    }
    Ok(())
}
fn session() -> Result<gio::DBusConnection> {
    Ok(gio::bus_get_sync(
        gio::BusType::Session,
        gio::Cancellable::NONE,
    )?)
}
fn call(
    bus: &gio::DBusConnection,
    name: &str,
    path: &str,
    iface: &str,
    method: &str,
    args: Option<&glib::Variant>,
) -> Result<glib::Variant> {
    Ok(bus.call_sync(
        Some(name),
        path,
        iface,
        method,
        args,
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        5000,
        gio::Cancellable::NONE,
    )?)
}
fn activate(path: &str, action: &str, parameter: Option<&str>) -> Result {
    let params = parameter
        .map(|text| glib::Variant::parse(None, text))
        .transpose()?
        .into_iter()
        .collect::<Vec<_>>();
    call(
        &session()?,
        APP,
        path,
        "org.gtk.Actions",
        "Activate",
        Some(&(action, params, HashMap::<String, glib::Variant>::new()).to_variant()),
    )?;
    Ok(())
}
fn state(action: &str) -> Result<Value> {
    if !matches!(
        action,
        "snapshot" | "scenes" | "levels" | "soundboard" | "control-sources" | "control-mixes"
    ) {
        return Err("Expected a JSON read action".into());
    }
    // Read actions refresh their public state when activated.
    activate(APP_PATH, action, None)?;
    let reply = call(
        &session()?,
        APP,
        APP_PATH,
        "org.gtk.Actions",
        "Describe",
        Some(&(action,).to_variant()),
    )?;
    if reply.type_().as_str() != "((bgav))" {
        return Err(format!("Invalid org.gtk.Actions.Describe reply: {}", reply.type_()).into());
    }
    let states = reply.child_value(0).child_value(2);
    if states.n_children() != 1 {
        return Err(format!("Action {action} must have one state").into());
    }
    let boxed = states.child_value(0);
    let value = boxed.as_variant().ok_or("Action state is not a variant")?;
    let text = value.str().ok_or("Action state is not JSON text")?;
    Ok(serde_json::from_str(text)?)
}
fn command(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("timeout")
        .args(["12", program])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}
fn graph() -> Result<Vec<Value>> {
    parse_graph(&command("pw-dump", &[])?)
}
fn parse_graph(text: &str) -> Result<Vec<Value>> {
    // Even a one-shot pw-dump can emit removals before or after its snapshot.
    // Apply batches in order so an old removal cannot erase a reused identity.
    let mut objects = HashMap::new();
    let mut observed = false;
    for batch in serde_json::Deserializer::from_str(text).into_iter::<Vec<Value>>() {
        observed = true;
        for object in batch? {
            let id = object["id"].as_u64().ok_or("PipeWire object lacks an ID")?;
            if object["type"].is_string() {
                objects.insert(id, object);
            } else if object.as_object().is_some_and(|fields| {
                fields.iter().all(|(key, value)| {
                    key == "id" || (matches!(key.as_str(), "info" | "props") && value.is_null())
                })
            }) {
                objects.remove(&id);
            } else {
                return Err("Invalid PipeWire removal record".into());
            }
        }
    }
    if !observed {
        return Err("Empty PipeWire graph output".into());
    }
    Ok(objects.into_values().collect())
}
fn node<'a>(graph: &'a [Value], name: &str) -> Result<&'a Value> {
    let nodes: Vec<_> = graph
        .iter()
        .filter(|v| {
            v["type"] == "PipeWire:Interface:Node" && v["info"]["props"]["node.name"] == name
        })
        .collect();
    if nodes.len() != 1 {
        return Err(format!("Expected exactly one node {name}, found {}", nodes.len()).into());
    }
    Ok(nodes[0])
}
fn identity(graph: &[Value], name: &str) -> Result<Value> {
    let core = graph
        .iter()
        .find(|v| v["type"] == "PipeWire:Interface:Core")
        .ok_or("No private Core identity")?;
    let n = node(graph, name)?;
    let serial = &n["info"]["props"]["object.serial"];
    if core["info"]["cookie"].is_null() || serial.is_null() {
        return Err("Missing Core cookie/node serial".into());
    }
    Ok(json!({"cookie":core["info"]["cookie"],"serial":serial}))
}
fn wait_for<T>(label: &str, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) if Instant::now() >= deadline => {
                return Err(format!("Timed out waiting for {label}: {error}").into());
            }
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}
fn fixtures(directory: &Path) -> Result {
    fs::create_dir_all(directory)?;
    let source = |id: &str, kind: &str, name: &str, binding: &str, group: &str, muted: bool| {
        json!({
            "id":id,"kind":kind,"name":name,"icon_name":if kind == "app" {"audio-x-generic-symbolic"} else {"audio-input-microphone-symbolic"},
            "match_app_names":if kind == "app" {vec![binding]} else {vec![]},"node_name":if kind == "device" {binding} else {""},
            "level":1.0,"muted":muted,"protected":false,"group":group
        })
    };
    let sources = json!({
        "music":source("music","app","Music","Fixture Music","",false),
        "voice":source("voice","app","Voice","Fixture Voice","",false),
        "mic_a":source("mic_a","device","Mic A","fixture_mic_a","Mics",false),
        "mic_b":source("mic_b","device","Mic B","fixture_mic_b","Mics",true)
    });
    let mut mixes = serde_json::Map::new();
    for (id, name, description) in [
        ("personal", "Personal", "Your monitor mix"),
        ("chat", "Chat", "Voice chat mix"),
        ("record", "Record", "Recording mix"),
    ] {
        mixes.insert(id.into(),json!({"id":id,"name":name,"description":description,"subtitle":description,"icon_name":"audio-card-symbolic","sink":format!("openwave_{id}_mix")}));
    }
    for (file, contents) in [
        ("sources.json", sources),
        ("mixdefs.json", Value::Object(mixes)),
        (
            "mixes.json",
            json!({"music.personal":{"volume":0.4,"muted":false},"outputs":{"personal":"none","chat":"missing_output","record":"none"},"volumes":{"personal":{"volume":1.0,"muted":false},"chat":{"volume":1.0,"muted":false},"record":{"volume":1.0,"muted":false}}}),
        ),
        (
            "ui-state.json",
            json!({"width":1280,"height":720,"maximized":false,"offered_capture_nodes":["fixture_mic_a","fixture_mic_b"],"gain_locked":false,"tray_icon_color":"white"}),
        ),
        (
            "scenes.json",
            json!({"scenes":{
                "app-eq":{"name":"App EQ fixture","sources":{"music":{"fx":{"eq_mid":-6.0}}}},
                "app-dry":{"name":"App dry fixture","sources":{"music":{"fx":null,"plugins":[]}}},
                "app-plugin":{"name":"App VST3 fixture","sources":{"music":{"fx":null,"plugins":[{
                    "id":"gain", "module":"/plugin-gain.so", "class_id":"4F50454E574156454741494E00000001", "parameters":{"0":0.25}
                }]}}},
                "app-plugin-bypass":{"name":"App VST3 bypass fixture","sources":{"music":{"plugins":[{
                    "id":"gain", "module":"/plugin-gain.so", "class_id":"4F50454E574156454741494E00000001", "parameters":{"0":0.25}, "bypassed":true
                }]}}}
            }}),
        ),
    ] {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(directory.join(file))?;
        file.write_all(&serde_json::to_vec_pretty(&contents)?)?;
    }
    Ok(())
}
fn tone() -> Result {
    // 48 frames is exactly one 1 kHz cycle at 48 kHz; no phase drift or clipping.
    let mut block = Vec::with_capacity(480 * 8);
    for i in 0..480 {
        let sample = (0.25 * (std::f64::consts::TAU * (i % 48) as f64 / 48.0).sin()) as f32;
        block.extend_from_slice(&sample.to_le_bytes());
        block.extend_from_slice(&sample.to_le_bytes());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    loop {
        if let Err(error) = out.write_all(&block) {
            return if error.kind() == io::ErrorKind::BrokenPipe {
                Ok(())
            } else {
                Err(error.into())
            };
        }
    }
}
fn soundboard_app() -> Result {
    // Exercise the installed controller only through its public actions. The
    // finite minute-long file outlasts both recordings without a loop shortcut.
    let source = "/work/controller-sound.wav";
    let frames = 48000u32 * 60;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + frames * 8).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&3u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&384000u32.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(&32u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames * 8).to_le_bytes());
    for i in 0..frames {
        let sample = (0.25 * (std::f64::consts::TAU * (i % 48) as f64 / 48.0).sin()) as f32;
        wav.extend_from_slice(&sample.to_le_bytes());
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(source, wav)?;
    activate(
        APP_PATH,
        "import-sound",
        Some("('/work/controller-sound.wav', 'Controller fixture')"),
    )?;
    let sound = wait_for("controller sound import", || {
        let snapshot = state("soundboard")?;
        fs::write(
            "/work/evidence/soundboard-import.json",
            serde_json::to_vec_pretty(&snapshot)?,
        )?;
        snapshot["sounds"]
            .as_array()
            .and_then(|sounds| {
                sounds
                    .iter()
                    .find(|sound| sound["name"] == "Controller fixture")
            })
            .and_then(|sound| sound["id"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("Import not published: {snapshot}").into())
    })?;
    fs::remove_file(source)?;
    activate(APP_PATH, "set-soundboard-output", Some("'music'"))?;
    wait_for("owned Soundboard intake", || {
        let snapshot = state("soundboard")?;
        if snapshot["output_available"] == true {
            Ok(())
        } else {
            Err(format!("Output not ready: {snapshot}").into())
        }
    })?;
    // Source and send gains use the normal cubic faders: .25 * .5^3 * .4^3.
    let outcome = (|| -> Result {
        activate(
            APP_PATH,
            "play-sound",
            Some(&sound.to_variant().print(true)),
        )?;
        wait_for("active controller voice", || {
            let snapshot = state("soundboard")?;
            if snapshot["active_voices"] == 1
                && snapshot["progress"].as_array().is_some_and(|voices| {
                    voices.len() == 1
                        && voices[0]["sound"] == sound
                        && voices[0]["position"]
                            .as_u64()
                            .is_some_and(|position| position > 0)
                })
            {
                Ok(())
            } else {
                Err(format!("Playback not active: {snapshot}").into())
            }
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-app.f32",
            0.002,
        )?;
        activate(APP_PATH, "set-soundboard-volume", Some("0.5"))?;
        wait_for("live Soundboard gain", || {
            let snapshot = state("soundboard")?;
            if snapshot["gain"] == 0.5 && snapshot["active_voices"] == 1 {
                Ok(())
            } else {
                Err(format!("Gain not applied: {snapshot}").into())
            }
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-app-gain.f32",
            0.001,
        )
    })();
    let stop = if outcome.is_ok() {
        activate(
            APP_PATH,
            "stop-sound",
            Some(&sound.to_variant().print(true)),
        )
    } else {
        activate(APP_PATH, "stop-soundboard", None)
    };
    fs::write(
        "/work/evidence/soundboard-after-playback.json",
        serde_json::to_vec_pretty(&state("soundboard")?)?,
    )?;
    outcome?;
    stop?;
    wait_for("controller Soundboard stop", || {
        let snapshot = state("soundboard")?;
        if snapshot["active_voices"] == 0
            && snapshot["loading_sound"].is_null()
            && snapshot["progress"].as_array().is_some_and(Vec::is_empty)
        {
            Ok(())
        } else {
            Err(format!("Stop not applied: {snapshot}").into())
        }
    })?;
    record(
        "openwave_capture_personal",
        "/work/evidence/soundboard-app-stopped.f32",
        0.0,
    )?;
    // The single-member category makes this transport assertion deterministic;
    // multi-member cycle ordering is covered by the core/reservation tests.
    // The original has been deleted and the first load is cached in the app.
    let shuffled = (|| -> Result {
        activate(APP_PATH, "shuffle-sound-category", Some("''"))?;
        wait_for("cached category shuffle", || {
            let snapshot = state("soundboard")?;
            fs::write(
                "/work/evidence/soundboard-shuffle.json",
                serde_json::to_vec_pretty(&snapshot)?,
            )?;
            if snapshot["active_voices"] == 1
                && snapshot["loading_sound"].is_null()
                && snapshot["errors"].as_array().is_some_and(Vec::is_empty)
            {
                Ok(())
            } else {
                // Retain routing state as well as Soundboard errors to diagnose
                // an unavailable or replaced owned output during admission.
                let controller = state("snapshot")?;
                fs::write(
                    "/work/evidence/soundboard-shuffle-controller.json",
                    serde_json::to_vec_pretty(&controller)?,
                )?;
                Err(format!("Shuffle not active: {snapshot}; controller: {controller}").into())
            }
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-app-shuffle.f32",
            0.001,
        )?;
        // The last committed edit was master gain 1.0 -> 0.5. Undo while
        // actively playing must restore it and stop the actual output stream.
        activate(APP_PATH, "undo-soundboard", None)?;
        wait_for("Soundboard undo stops playback", || {
            let snapshot = state("soundboard")?;
            fs::write(
                "/work/evidence/soundboard-undo.json",
                serde_json::to_vec_pretty(&snapshot)?,
            )?;
            if snapshot["gain"] == 1.0
                && snapshot["can_redo"] == true
                && snapshot["active_voices"] == 0
                && snapshot["loading_sound"].is_null()
                && snapshot["progress"].as_array().is_some_and(Vec::is_empty)
                && snapshot["errors"].as_array().is_some_and(Vec::is_empty)
            {
                Ok(())
            } else {
                Err(format!("Undo not applied: {snapshot}").into())
            }
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-undo-silence.f32",
            0.0,
        )?;
        activate(APP_PATH, "redo-soundboard", None)?;
        wait_for("Soundboard redo remains stopped", || {
            let snapshot = state("soundboard")?;
            if snapshot["gain"] == 0.5
                && snapshot["can_redo"] == false
                && snapshot["active_voices"] == 0
                && snapshot["output_available"] == true
                && snapshot["errors"].as_array().is_some_and(Vec::is_empty)
            {
                Ok(())
            } else {
                Err(format!("Redo not applied: {snapshot}").into())
            }
        })?;
        activate(
            APP_PATH,
            "play-sound",
            Some(&sound.to_variant().print(true)),
        )?;
        wait_for("Soundboard playback after redo", || {
            let snapshot = state("soundboard")?;
            if snapshot["active_voices"] == 1 {
                Ok(())
            } else {
                Err(format!("Restored sound not playing: {snapshot}").into())
            }
        })?;
        record(
            "openwave_capture_personal",
            "/work/evidence/soundboard-redo-playback.f32",
            0.001,
        )
    })();
    let stopped = activate(APP_PATH, "stop-soundboard", None);
    shuffled?;
    stopped?;
    activate(APP_PATH, "set-soundboard-volume", Some("1.0"))?;
    activate(APP_PATH, "set-soundboard-output", Some("''"))?;
    println!("OPENWAVE_SMOKE_SOUNDBOARD_APP_PASSED");
    Ok(())
}
fn soundboard_output() -> Result {
    use openwave_core::{
        model::NodeIdentity,
        soundboard::{Playback, PlaybackMode},
    };
    use openwave_runtime::soundboard::{
        DecodeBudget, PlaybackCommand, PlaybackSession, SessionEvent, decode_media_in, stage_media,
    };
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let observe = || -> Result<NodeIdentity> {
        let value = identity(&graph()?, "fixture_output")?;
        Ok(NodeIdentity {
            server_cookie: u32::try_from(value["cookie"].as_u64().ok_or("Invalid core cookie")?)?,
            object_serial: value["serial"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value["serial"].to_string()),
        })
    };
    let target = observe()?;
    let paths = openwave_runtime::paths::RuntimePaths::for_executable(Path::new(
        "/installed/bin/openwave",
    ))?;
    let frames: Vec<[f32; 2]> = (0..48)
        .map(|i| {
            let sample = (0.25 * (std::f64::consts::TAU * i as f64 / 48.0).sin()) as f32;
            [sample; 2]
        })
        .collect();
    let fixture = tempfile::tempdir_in("/work")?;
    let source = fixture.path().join("tone.wav");
    let assets = fixture.path().join("assets");
    // IEEE float WAV preserves the exact fixture samples without quantization.
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36u32 + 48 * 8).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&3u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&384000u32.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(&32u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(48u32 * 8).to_le_bytes());
    for sample in frames.iter().flatten() {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(&source, wav)?;
    let asset = stage_media(&source, &assets)?;
    fs::remove_file(&source)?;
    let decoded = decode_media_in(
        &paths,
        &assets,
        &asset,
        fixture.path(),
        DecodeBudget {
            bytes: 48 * 8,
            timeout: Duration::from_secs(10),
        },
        &AtomicBool::new(false),
    )?;
    if decoded.frame_count() != 48 {
        return Err("Decoded fixture frame count changed".into());
    }
    let clip = Arc::new(decoded.into_clip("fixture-soundboard".into())?);
    let mut session = PlaybackSession::spawn_in(paths, target.clone())?;
    session
        .submit(PlaybackCommand::Trigger {
            clip,
            playback: Playback {
                mode: PlaybackMode::Loop,
                start: 0,
                end: 48,
                fade_in: 0,
                fade_out: 0,
                gain: 0.5,
            },
        })?
        .recv_timeout(Duration::from_secs(2))??;
    // Observe independently so pw-dump startup cannot stall the PCM producer.
    let current = Arc::new(Mutex::new((Instant::now(), Some(target))));
    let monitoring = current.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let stopping = cancel.clone();
    let monitor = thread::spawn(move || {
        while !stopping.load(Ordering::Acquire) {
            let observed = observe().ok();
            *monitoring.lock().unwrap() = (Instant::now(), observed);
            thread::sleep(Duration::from_millis(100));
        }
    });
    let result = (|| -> Result {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = false;
        while !Path::new("/work/soundboard-stop").exists() {
            if Instant::now() >= deadline {
                return Err("Soundboard smoke stop deadline".into());
            }
            let (at, observed) = current.lock().unwrap().clone();
            session.observe_target(if at.elapsed() < Duration::from_secs(2) {
                observed
            } else {
                None
            })?;
            while let Some(event) = session.next_event() {
                if let SessionEvent::Stopped(result) = event {
                    result?;
                    return Err("Soundboard session stopped before requested".into());
                }
            }
            if !ready && session.active_voices() == 1 {
                fs::write("/work/soundboard-ready", b"ready")?;
                ready = true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        session
            .submit(PlaybackCommand::StopAll)?
            .recv_timeout(Duration::from_secs(2))??;
        Ok(())
    })();
    cancel.store(true, Ordering::Release);
    let stopped = session.stop();
    monitor
        .join()
        .map_err(|_| "Soundboard graph monitor panicked")?;
    result?;
    stopped?;
    fs::write("/work/soundboard-stopped", b"stopped")?;
    Ok(())
}
fn ports(graph: &[Value], id: &Value, direction: &str) -> Vec<(String, u64)> {
    let mut result: Vec<_> = graph
        .iter()
        .filter(|v| {
            v["type"] == "PipeWire:Interface:Port"
                && v["info"]["props"]["node.id"].to_string().trim_matches('"')
                    == id.to_string().trim_matches('"')
                && v["info"]["direction"] == direction
        })
        .filter_map(|v| {
            Some((
                v["info"]["props"]["audio.channel"].as_str()?.to_owned(),
                v["id"].as_u64()?,
            ))
        })
        .collect();
    result.sort();
    result
}
fn link_fixture(source: &str, target: &str) -> Result {
    // Fixture-only links. Never repair an OpenWave-owned route here.
    let recorder = target
        .strip_prefix("smoke_recorder_")
        .is_some_and(|pid| pid.parse::<u32>().is_ok());
    if !source.starts_with("fixture_") && !recorder {
        return Err("Only fixture/measurement links may be created by smoke tooling".into());
    }
    let g = graph()?;
    let outputs = ports(&g, &node(&g, source)?["id"], "output");
    let inputs = ports(&g, &node(&g, target)?["id"], "input");
    if outputs.len() != 2 || inputs.len() != 2 {
        return Err("Fixture stream does not have stereo ports yet".into());
    }
    for ((a, output), (b, input)) in outputs.iter().zip(&inputs) {
        if a != b {
            return Err("Mismatched measurement channel map".into());
        }
        let already = g.iter().any(|v| {
            v["type"] == "PipeWire:Interface:Link"
                && v["info"]["output-port-id"] == *output
                && v["info"]["input-port-id"] == *input
        });
        if !already {
            command("pw-link", &[&output.to_string(), &input.to_string()])?;
        }
    }
    Ok(())
}
fn verify_tone_continuity(samples: &[f32], expected_peak: f64) -> Result {
    // At 48 kHz, 480 frames contain exactly ten cycles of the fixture's 1 kHz
    // sine regardless of phase. Peak-only windows miss periodic silent blocks.
    let expected_rms = expected_peak / std::f64::consts::SQRT_2;
    let tolerance = (expected_rms * 0.02).max(0.00001);
    for (index, window) in samples.chunks_exact(480 * 2).enumerate() {
        for channel in 0..2 {
            let rms = (window
                .iter()
                .skip(channel)
                .step_by(2)
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>()
                / 480.0)
                .sqrt();
            if !rms.is_finite() || (rms - expected_rms).abs() >= tolerance {
                return Err(format!("PCM continuity: 10 ms window {index}, channel {channel}, RMS {rms}, expected {expected_rms} ± {tolerance}").into());
            }
        }
    }
    Ok(())
}
fn start_pcm_recorder(
    recorder: &str,
    output: fs::File,
    timeout_seconds: &str,
    label: Option<&str>,
) -> Result<std::process::Child> {
    let properties = if let Some(label) = label {
        let properties = json!({
            "node.name": recorder,
            "node.autoconnect": false,
            "application.name": label,
            "node.description": label,
        });
        format!("--properties={properties}")
    } else {
        format!("--properties={{ node.name = {recorder} node.autoconnect = false }}")
    };
    let raw = openwave_runtime::audio::pw_cat_raw_supported()?.then_some("--raw");
    Ok(Command::new("timeout")
        .args([
            "--signal=INT",
            "--kill-after=2",
            timeout_seconds,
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
        .stdout(Stdio::from(output))
        .spawn()?)
}
fn record(source: &str, file: &str, expected: f64) -> Result {
    record_with_client_check(source, file, expected, None, |_| Ok(()))
}
fn record_with_client_check(
    source: &str,
    file: &str,
    expected: f64,
    label: Option<&str>,
    check_client: impl FnOnce(&str) -> Result,
) -> Result {
    if !expected.is_finite() || expected < 0.0 {
        return Err("Invalid expected PCM peak".into());
    }
    // File is fresh, bounded by a ten-second timeout. Wait for initial link
    // establishment and filter settling, then check two seconds of continuous PCM.
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)?;
    // Independent taps must never attach to another recording's input ports.
    let recorder = format!("smoke_recorder_{}", std::process::id());
    let mut child = start_pcm_recorder(&recorder, output, "10", label)?;
    let outcome = (|| -> Result {
        wait_for("measurement stereo links", || {
            link_fixture(source, &recorder)
        })?;
        let measurement_ready = Instant::now() + Duration::from_secs(5);
        check_client(&recorder)?;
        thread::sleep(measurement_ready.saturating_duration_since(Instant::now()));
        let bytes = fs::read(file)?;
        let samples: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        if bytes.len() % 8 != 0 || samples.len() < 4 * 48_000 * 2 {
            return Err(format!("Insufficient complete stereo PCM: {} bytes", bytes.len()).into());
        }
        // A newly started filter can become audible after the fixed two-second
        // warm-up. Ignore the outgoing route's residual tone before that point.
        // Locate onset, allow 100 ms for its biquad transient, and retain
        // a hard three-second start deadline rather than widening peak tolerance.
        let start = if expected > 0.0 {
            let onset = samples
                .chunks_exact(2)
                .skip(96000)
                .position(|frame| {
                    frame
                        .iter()
                        .any(|sample| f64::from(sample.abs()) > expected * 0.01)
                })
                .ok_or_else(|| format!("PCM {file}: expected test tone never arrived"))?;
            96000 + onset + 4800
        } else {
            96000
        };
        if start > 144000 || samples.len() / 2 < start + 96000 {
            return Err("PCM did not settle in time for a complete measurement".into());
        }
        let measured = &samples[start * 2..(start + 96000) * 2];
        if measured.iter().any(|s| !s.is_finite()) {
            return Err("Nonfinite published PCM".into());
        }
        let left = measured
            .iter()
            .step_by(2)
            .fold(0.0_f32, |a, b| a.max(b.abs()));
        let right = measured
            .iter()
            .skip(1)
            .step_by(2)
            .fold(0.0_f32, |a, b| a.max(b.abs()));
        let tolerance = (expected * 0.02).max(0.00001);
        for window in measured.chunks_exact(4800 * 2) {
            for channel in 0..2 {
                let peak = window
                    .iter()
                    .skip(channel)
                    .step_by(2)
                    .fold(0.0_f32, |a, b| a.max(b.abs()));
                if (f64::from(peak) - expected).abs() >= tolerance {
                    return Err(format!(
                        "PCM {file}: 100 ms peak {peak}, expected {expected} ± {tolerance}"
                    )
                    .into());
                }
            }
        }
        verify_tone_continuity(measured, expected)
            .map_err(|error| format!("PCM {file}: {error}"))?;
        fs::write(
            format!("{file}.json"),
            serde_json::to_vec_pretty(
                &json!({"expected":expected,"left_peak":left,"right_peak":right,"tolerance":tolerance,"recorded_frames":samples.len()/2,"checked_frames":96000,"discarded_frames":start,"window_frames":4800,"rms_window_frames":480,"expected_rms":expected/std::f64::consts::SQRT_2}),
            )?,
        )?;
        println!("PCM {file}: L={left:.6}, R={right:.6}, expected={expected:.6}");
        Ok(())
    })();
    // Successful recording ends at our timeout's deadline. Killing pw-cat
    // early is ambiguous: its intentional SIGINT shutdown also returns 1.
    // An early measurement failure cancels only the captured timeout child.
    if outcome.is_err() {
        // Capture the graph before stopping the recorder: the outer shell's
        // failure snapshot otherwise loses the very links under measurement.
        // Diagnostics must neither replace the PCM failure nor hang cleanup.
        if let Ok(snapshot) = Command::new("timeout").args(["3", "pw-dump"]).output() {
            if snapshot.status.success() {
                let _ = fs::write(format!("{file}.failure-graph.json"), snapshot.stdout);
            }
        }
        if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
        }
    }
    let status = child.wait()?;
    if outcome.is_ok() && status.code() != Some(124) {
        return Err(format!("PCM recorder failed: {status}").into());
    }
    outcome
}
fn route_assert() -> Result {
    let g = graph()?;
    if g.iter().any(|v| {
        v["info"]["props"]["node.name"]
            .as_str()
            .is_some_and(|s| s.starts_with("openwave_loop_output_chat"))
    }) {
        return Err("Missing explicit Chat output gained an alternate monitor route".into());
    }
    node(&g, "openwave_capture_chat")?;
    let inputs: Vec<Value> = serde_json::from_str(&command(
        "pactl",
        &["--format=json", "list", "sink-inputs"],
    )?)?;
    let sinks: Vec<Value> =
        serde_json::from_str(&command("pactl", &["--format=json", "list", "sinks"])?)?;
    let intake = sinks
        .iter()
        .find(|s| s["name"] == "openwave_src_music")
        .ok_or("Missing persistent Music intake")?;
    let stream = inputs
        .iter()
        .find(|s| s["properties"]["application.name"] == "Fixture Music")
        .ok_or("Missing real Fixture Music Pulse stream")?;
    if stream["sink"] != intake["index"] {
        return Err("Music stream was not moved exclusively into its intake".into());
    }
    let stream_serial = &stream["properties"]["object.serial"];
    let stream_node = g
        .iter()
        .find(|n| {
            n["type"] == "PipeWire:Interface:Node"
                && n["info"]["props"]["object.serial"]
                    .to_string()
                    .trim_matches('"')
                    == stream_serial.to_string().trim_matches('"')
        })
        .ok_or("Missing native stream correlation")?;
    let links: Vec<_> = g
        .iter()
        .filter(|v| {
            v["type"] == "PipeWire:Interface:Link"
                && v["info"]["output-node-id"] == stream_node["id"]
        })
        .collect();
    let intake_node = node(&g, "openwave_src_music")?;
    if links.len() != 2
        || links
            .iter()
            .any(|v| v["info"]["input-node-id"] != intake_node["id"])
    {
        return Err("Music stream still bypasses intake or lacks stereo links".into());
    }
    Ok(())
}
fn break_link(file: &Path) -> Result {
    let g = graph()?;
    let route = node(&g, "openwave_loop_5_music_personal")?;
    if route["info"]["props"]["openwave.owner"]
        .as_str()
        .is_none_or(str::is_empty)
    {
        return Err("Refusing to break unowned route".into());
    }
    let link = g
        .iter()
        .find(|v| {
            v["type"] == "PipeWire:Interface:Link" && v["info"]["output-node-id"] == route["id"]
        })
        .ok_or("No live owned cell link to remove")?;
    let endpoints = json!({"output":link["info"]["output-port-id"],"input":link["info"]["input-port-id"],"publication":identity(&g,"openwave_capture_personal")?});
    fs::write(file, serde_json::to_vec_pretty(&endpoints)?)?;
    command(
        "pw-link",
        &[
            "--disconnect",
            &endpoints["output"].to_string(),
            &endpoints["input"].to_string(),
        ],
    )?;
    wait_for("normal reconciliation to repair lost route link", || {
        let g = graph()?;
        if identity(&g, "openwave_capture_personal")? != endpoints["publication"] {
            return Err("Publication changed during link repair".into());
        }
        if !g.iter().any(|v| {
            v["type"] == "PipeWire:Interface:Link"
                && v["info"]["output-port-id"] == endpoints["output"]
                && v["info"]["input-port-id"] == endpoints["input"]
        }) {
            return Err("Lost link not repaired".into());
        }
        Ok(())
    })
}
fn external_unmute(file: &Path) -> Result {
    let name = "openwave_loop_5_music_personal";
    let before = graph()?;
    let route = node(&before, name)?;
    let muted = |node: &Value| {
        node["info"]["params"]["Props"]
            .as_array()
            .is_some_and(|props| props.iter().any(|props| props["mute"] == true))
    };
    if route["info"]["props"]["openwave.owner"]
        .as_str()
        .is_none_or(str::is_empty)
        || !muted(route)
    {
        return Err("Expected an owned, observed-muted fixture route".into());
    }
    let original = identity(&before, name)?;
    command("wpctl", &["set-mute", &route["id"].to_string(), "0"])?;
    let restored = wait_for("external route unmute to be corrected", || {
        let after = graph()?;
        let route = node(&after, name)?;
        if identity(&after, name)? != original || !muted(route) {
            return Err("Original route is not observed muted".into());
        }
        Ok(route.clone())
    })?;
    fs::write(
        file,
        serde_json::to_vec_pretty(&json!({"before":route,"restored":restored}))?,
    )?;
    Ok(())
}
const WATCHER: &str = r#"<node><interface name="org.kde.StatusNotifierWatcher">
<method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
<method name="RegisterStatusNotifierHost"><arg type="s" direction="in"/></method>
<property name="RegisteredStatusNotifierItems" type="as" access="read"/>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
<property name="ProtocolVersion" type="i" access="read"/>
<signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
<signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
<signal name="StatusNotifierHostRegistered"/><signal name="StatusNotifierHostUnregistered"/>
</interface></node>"#;
fn watcher(item_file: &str, ready_file: &str) -> Result {
    let bus = session()?;
    let xml = gio::DBusNodeInfo::for_xml(WATCHER)?;
    let iface = xml
        .lookup_interface("org.kde.StatusNotifierWatcher")
        .ok_or("Invalid watcher XML")?;
    let item_file = item_file.to_owned();
    let items = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let method_items = items.clone();
    let _registration = bus
        .register_object("/StatusNotifierWatcher", &iface)
        .method_call(
            move |connection, sender, _, _, method, parameters, invocation| match method {
                "RegisterStatusNotifierItem" => {
                    let Some((service,)) = parameters.get::<(String,)>() else {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.InvalidArgs",
                            "Expected service",
                        );
                        return;
                    };
                    let (destination, path) = if service.starts_with('/') {
                        (sender.unwrap_or("").to_owned(), service)
                    } else {
                        (service, "/StatusNotifierItem".to_owned())
                    };
                    if destination.is_empty() {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.InvalidArgs",
                            "Missing sender",
                        );
                        return;
                    }
                    let address = format!("{destination}{path}");
                    let contents =
                        match serde_json::to_vec(&json!({"destination":destination,"path":path})) {
                            Ok(contents) => contents,
                            Err(error) => {
                                invocation.return_dbus_error(
                                    "org.freedesktop.DBus.Error.Failed",
                                    &error.to_string(),
                                );
                                return;
                            }
                        };
                    if let Err(error) = fs::write(&item_file, contents) {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.Failed",
                            &error.to_string(),
                        );
                        return;
                    }
                    method_items.borrow_mut().push(address.clone());
                    invocation.return_value(Some(&().to_variant()));
                    let _ = connection.emit_signal(
                        None,
                        "/StatusNotifierWatcher",
                        "org.kde.StatusNotifierWatcher",
                        "StatusNotifierItemRegistered",
                        Some(&(address,).to_variant()),
                    );
                }
                "RegisterStatusNotifierHost" => invocation.return_value(Some(&().to_variant())),
                _ => invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown watcher method",
                ),
            },
        )
        .property(move |_, _, _, _, property| match property {
            "RegisteredStatusNotifierItems" => items.borrow().to_variant(),
            "IsStatusNotifierHostRegistered" => true.to_variant(),
            "ProtocolVersion" => 0_i32.to_variant(),
            _ => ().to_variant(),
        })
        .build()?;
    let result = call(
        &bus,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        Some(&("org.kde.StatusNotifierWatcher", 4_u32).to_variant()),
    )?;
    if result.get::<(u32,)>() != Some((1,)) {
        return Err("Private watcher name already owned".into());
    }
    fs::write(ready_file, "ready\n")?;
    glib::MainLoop::new(None, false).run();
    Ok(())
}
fn tray(item_file: &str, operation: &str) -> Result {
    let item: Value = serde_json::from_slice(&fs::read(item_file)?)?;
    let destination = item["destination"]
        .as_str()
        .ok_or("Missing tray bus owner")?;
    let path = item["path"].as_str().ok_or("Missing tray path")?;
    let bus = session()?;
    match operation {
        "open" => {
            call(
                &bus,
                destination,
                path,
                "org.kde.StatusNotifierItem",
                "Activate",
                Some(&(0_i32, 0_i32).to_variant()),
            )?;
        }
        "quit" => {
            call(
                &bus,
                destination,
                "/MenuBar",
                "com.canonical.dbusmenu",
                "Event",
                Some(&(4_i32, "clicked", 0_i32.to_variant(), 0_u32).to_variant()),
            )?;
        }
        "assert-disconnected" => {
            let value = call(
                &bus,
                destination,
                "/MenuBar",
                "com.canonical.dbusmenu",
                "GetProperty",
                Some(&(2_i32, "enabled").to_variant()),
            )?;
            if value
                .child_value(0)
                .as_variant()
                .and_then(|v| v.get::<bool>())
                != Some(false)
            {
                return Err("Disconnected tray mute is enabled".into());
            }
        }
        _ => return Err("Unknown tray operation".into()),
    }
    Ok(())
}
fn accessibility_bus() -> Result<gio::DBusConnection> {
    let address = call(
        &session()?,
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
        None,
    )?
    .get::<(String,)>()
    .ok_or("Invalid AT-SPI address")?
    .0;
    Ok(gio::DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )?)
}
fn property(
    bus: &gio::DBusConnection,
    destination: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> Result<glib::Variant> {
    call(
        bus,
        destination,
        path,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(interface, name).to_variant()),
    )?
    .child_value(0)
    .as_variant()
    .ok_or_else(|| "Invalid property variant".into())
}
fn accessible_find(
    bus: &gio::DBusConnection,
    name: &str,
    dump: bool,
    required_role: Option<&str>,
) -> Result<(String, String)> {
    accessible_find_matching(bus, name, dump, required_role, |label| label == name)
}
fn accessible_find_matching(
    bus: &gio::DBusConnection,
    name: &str,
    dump: bool,
    required_role: Option<&str>,
    matches_name: impl Fn(&str) -> bool,
) -> Result<(String, String)> {
    let mut queue = std::collections::VecDeque::from([(
        "org.a11y.atspi.Registry".to_owned(),
        "/org/a11y/atspi/accessible/root".to_owned(),
        0_usize,
    )]);
    let mut found = Vec::new();
    let mut candidates = Vec::new();
    let mut visited = std::collections::HashSet::new();
    while let Some((destination, path, depth)) = queue.pop_front() {
        if depth > 40 || !visited.insert((destination.clone(), path.clone())) {
            continue;
        }
        if visited.len() > 5000 {
            return Err("AT-SPI tree exceeds smoke bound".into());
        }
        let label = property(
            bus,
            &destination,
            &path,
            "org.a11y.atspi.Accessible",
            "Name",
        )
        .ok()
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
        if dump {
            let role = call(
                bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetRoleName",
                None,
            )?
            .get::<(String,)>()
            .ok_or("Invalid accessible role")?
            .0;
            println!(
                "{}{} {} [{role}] {}",
                " ".repeat(depth),
                destination,
                path,
                label
            );
        }
        if !dump && matches_name(&label) {
            // Match exposed widgets. Prefer a named control over its text
            // child, but allow visible text to locate an otherwise unnamed row.
            let state = call(
                bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetState",
                None,
            )?
            .get::<(Vec<u32>,)>()
            .ok_or("Invalid accessible state")?
            .0;
            let exposed = (1_u32 << 25) | (1_u32 << 30); // SHOWING | VISIBLE
            let role = call(
                bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetRoleName",
                None,
            )?
            .get::<(String,)>()
            .ok_or("Invalid accessible role")?
            .0;
            candidates.push(format!("role={role:?}, state={state:?}"));
            if state.first().is_some_and(|bits| bits & exposed == exposed)
                && required_role.is_none_or(|required| {
                    role == required
                        // GTK 4.14 reports "checkbox"; other AT-SPI providers
                        // use "check box". Both denote this same boolean control.
                        || matches!((required, role.as_str()),
                            ("check box", "checkbox") | ("checkbox", "check box")
                                | ("button", "push button") | ("push button", "button"))
                })
            {
                found.push((
                    destination.clone(),
                    path.clone(),
                    role == "label" || role == "static",
                ));
            }
        }
        let children = match call(
            bus,
            &destination,
            &path,
            "org.a11y.atspi.Accessible",
            "GetChildren",
            None,
        ) {
            Ok(v) => v,
            Err(_) => continue,
        };
        for child in 0..children.child_value(0).n_children() {
            let item = children.child_value(0).child_value(child);
            let Some(destination) = item.child_value(0).get::<String>() else {
                continue;
            };
            let path = item.child_value(1);
            let Some(path) = path.str() else { continue };
            if path != "/org/a11y/atspi/null" {
                queue.push_back((destination, path.to_owned(), depth + 1));
            }
        }
    }
    if dump {
        return Ok((String::new(), String::new()));
    }
    if found.iter().any(|(_, _, text)| !*text) {
        found.retain(|(_, _, text)| !*text);
    }
    if found.len() != 1 {
        let message = format!(
            "Expected one accessible named {name:?} with role {required_role:?}, found {}; named candidates: {candidates:?}",
            found.len(),
        );
        return if found.is_empty() {
            Err(io::Error::new(io::ErrorKind::NotFound, message).into())
        } else {
            Err(message.into())
        };
    }
    let (destination, path, _) = found.remove(0);
    Ok((destination, path))
}
fn accessible_activate(bus: &gio::DBusConnection, destination: &str, path: &str) -> Result<bool> {
    let count = property(bus, destination, path, "org.a11y.atspi.Action", "NActions")?
        .get::<i32>()
        .ok_or("Invalid accessible action count")?;
    if !(0..=64).contains(&count) {
        return Err("Accessible action count exceeds the smoke bound".into());
    }
    let mut actions = Vec::new();
    for index in 0..count {
        let (name,) = call(
            bus,
            destination,
            path,
            "org.a11y.atspi.Action",
            "GetName",
            Some(&(index,).to_variant()),
        )?
        .get::<(String,)>()
        .ok_or("Invalid accessible action name")?;
        actions.push((index, name));
    }
    // Widget-installed application actions are also exposed here. Index zero
    // can mean sound.remove, for example; it is not a generic click contract.
    for activation in ["click", "activate", "press"] {
        let matching: Vec<_> = actions
            .iter()
            .filter(|(_, name)| name == activation)
            .collect();
        if matching.len() == 1 {
            return Ok(call(
                bus,
                destination,
                path,
                "org.a11y.atspi.Action",
                "DoAction",
                Some(&(matching[0].0,).to_variant()),
            )?
            .get::<(bool,)>()
            .ok_or("Invalid accessible action result")?
            .0);
        }
    }
    Err(format!("Accessible has no unique click/activate/press action: {actions:?}").into())
}
fn accessible_pointer_click(
    bus: &gio::DBusConnection,
    destination: &str,
    path: &str,
    name: &str,
) -> Result {
    // GTK exposes its widgets in window coordinates. Resolve the real X11
    // window so the pointer also lands correctly when that window is moved.
    const WINDOW_COORDINATES: u32 = 1;
    let (x, y, width, height) = wait_for("mapped accessible bounds", || {
        let ((x, y, width, height),) = call(
            bus,
            destination,
            path,
            "org.a11y.atspi.Component",
            "GetExtents",
            Some(&(WINDOW_COORDINATES,).to_variant()),
        )?
        .get::<((i32, i32, i32, i32),)>()
        .ok_or("Invalid accessible bounds")?;
        if width <= 0 || height <= 0 {
            return Err(
                format!("Empty accessible bounds for {path}: {x},{y} {width}x{height}").into(),
            );
        }
        Ok((x, y, width, height))
    })?;
    let windows = command(
        "xdotool",
        &["search", "--onlyvisible", "--name", "^OpenWave$"],
    )?;
    let mut windows = windows.split_whitespace();
    let window = windows.next().ok_or("No visible OpenWave X11 window")?;
    if windows.next().is_some() {
        return Err("More than one visible OpenWave X11 window".into());
    }
    let center_x = x.checked_add(width / 2).ok_or("Accessible X overflow")?;
    let center_y = y.checked_add(height / 2).ok_or("Accessible Y overflow")?;
    eprintln!(
        "Pointer click {name:?} {path}: window {window}, bounds {x},{y} {width}x{height}, center {center_x},{center_y}"
    );
    command(
        "xdotool",
        &[
            "mousemove",
            "--window",
            window,
            &center_x.to_string(),
            &center_y.to_string(),
            "click",
            "1",
        ],
    )?;
    Ok(())
}
fn ui(operation: &str, name: &str, value: Option<&str>) -> Result {
    ui_inner(operation, name, value)
        .map_err(|error| format!("UI {operation} {name:?}: {error}").into())
}
fn ui_inner(operation: &str, name: &str, value: Option<&str>) -> Result {
    let bus = accessibility_bus()?;
    let role = match operation {
        "click" | "focus" | "pointer" => value,
        "choose" => Some("list item"),
        _ => None,
    };
    let (destination, path, actual_role) = wait_for("real accessible widget", || {
        let (destination, path) = accessible_find(&bus, name, operation == "dump", role)?;
        let actual_role = if operation == "click" {
            call(
                &bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetRoleName",
                None,
            )?
            .get::<(String,)>()
            .ok_or("Invalid accessible role")?
            .0
        } else {
            String::new()
        };
        Ok((destination, path, actual_role))
    })?;
    match operation {
        "dump" => {}
        "pointer" => accessible_pointer_click(&bus, &destination, &path, name)?,
        "choose" => {
            // GtkDropDown keeps its own popup selection. AT-SPI SelectChild
            // may highlight the choice without committing it to the control.
            let (index,) = call(
                &bus,
                &destination,
                &path,
                "org.a11y.atspi.Accessible",
                "GetIndexInParent",
                None,
            )?
            .get::<(i32,)>()
            .ok_or("Invalid popup choice index")?;
            if !(0..64).contains(&index) {
                return Err(format!("Popup choice index outside smoke bound: {index}").into());
            }
            let mut keys = vec!["key", "--clearmodifiers", "Home"];
            keys.extend(std::iter::repeat_n("Down", index as usize));
            keys.push("Return");
            command("xdotool", &keys)?;
        }
        "focus" => {
            for _ in 0..64 {
                let (destination, path) = accessible_find(&bus, name, false, role)?;
                let (words,) = call(
                    &bus,
                    &destination,
                    &path,
                    "org.a11y.atspi.Accessible",
                    "GetState",
                    None,
                )?
                .get::<(Vec<u32>,)>()
                .ok_or("Invalid focus target state")?;
                if words.first().is_some_and(|bits| bits & (1 << 12) != 0) {
                    return Ok(());
                }
                command("xdotool", &["key", "--clearmodifiers", "Tab"])?;
                thread::sleep(Duration::from_millis(50));
            }
            return Err(format!("Control {name:?} did not receive keyboard focus").into());
        }
        "click" => {
            let combo = actual_role == "combo box";
            // GTK can expose CheckButton through Action with zero actions.
            // Focus the actual control and use its standard keyboard gesture.
            if matches!(role, Some("check box" | "checkbox"))
                || combo
                || actual_role == "toggle button"
            {
                let state = |destination: &str, path: &str| -> Result<u32> {
                    let reply = call(
                        &bus,
                        destination,
                        path,
                        "org.a11y.atspi.Accessible",
                        "GetState",
                        None,
                    )?;
                    let (words,) = reply
                        .get::<(Vec<u32>,)>()
                        .ok_or("Invalid accessible state set")?;
                    words
                        .first()
                        .copied()
                        .ok_or_else(|| "Empty accessible state set".into())
                };
                const CHECKED: u32 = 1 << 4;
                const FOCUSED: u32 = 1 << 12;
                let before = state(&destination, &path)? & CHECKED;
                // GTK 4.14 has no GrabFocus implementation and returns (0, 0)
                // for SCREEN coordinates. Navigate the real popover with Tab,
                // checking the target's focus rather than guessing coordinates.
                for _ in 0..64 {
                    if state(&destination, &path)? & FOCUSED != 0 {
                        break;
                    }
                    command("xdotool", &["key", "--clearmodifiers", "Tab"])?;
                    thread::sleep(Duration::from_millis(50));
                }
                if state(&destination, &path)? & FOCUSED == 0 {
                    return Err(format!("Checkbox {name:?} did not receive keyboard focus").into());
                }
                command("xdotool", &["key", "--clearmodifiers", "space"])?;
                if combo || actual_role == "toggle button" {
                    // Adwaita ComboRow also exposes Action with zero actions.
                    // Its standard focused Space gesture opens the real popup;
                    // the caller waits for and selects its actual list item.
                    return Ok(());
                }
                wait_for("checkbox state change", || {
                    // A successful toggle may rebuild the output picker. Resolve
                    // its replacement by the same unique name/role; never replay
                    // Space against a stale object and toggle the setting back.
                    let (destination, path) = accessible_find(&bus, name, false, role)?;
                    if state(&destination, &path)? & CHECKED != before {
                        Ok(())
                    } else {
                        Err(format!("Checkbox {name:?} did not toggle").into())
                    }
                })?;
                return Ok(());
            }
            // Popover surfaces need not expose global screen coordinates.
            // Use the real Action or Selection interface of the owning widget.
            let (mut destination, mut path) = (destination, path);
            let mut activated = false;
            for _ in 0..8 {
                let parent = property(
                    &bus,
                    &destination,
                    &path,
                    "org.a11y.atspi.Accessible",
                    "Parent",
                )?;
                let parent_destination = parent
                    .child_value(0)
                    .get::<String>()
                    .ok_or("Invalid accessible parent owner")?;
                let parent_path = parent.child_value(1);
                let parent_path = parent_path
                    .str()
                    .ok_or("Invalid accessible parent path")?
                    .to_owned();
                let has_parent =
                    !parent_destination.is_empty() && parent_path != "/org/a11y/atspi/null";
                if has_parent {
                    let interfaces = call(
                        &bus,
                        &parent_destination,
                        &parent_path,
                        "org.a11y.atspi.Accessible",
                        "GetInterfaces",
                        None,
                    )?
                    .get::<(Vec<String>,)>()
                    .ok_or("Invalid accessible interfaces")?
                    .0;
                    if interfaces
                        .iter()
                        .any(|interface| interface == "org.a11y.atspi.Selection")
                    {
                        let index = call(
                            &bus,
                            &destination,
                            &path,
                            "org.a11y.atspi.Accessible",
                            "GetIndexInParent",
                            None,
                        )?
                        .get::<(i32,)>()
                        .ok_or("Invalid accessible child index")?
                        .0;
                        activated = call(
                            &bus,
                            &parent_destination,
                            &parent_path,
                            "org.a11y.atspi.Selection",
                            "SelectChild",
                            Some(&(index,).to_variant()),
                        )?
                        .get::<(bool,)>()
                        .ok_or("Invalid accessible selection result")?
                        .0;
                        if activated {
                            break;
                        }
                        // A nonselectable preferences ListBox can expose the
                        // Selection interface without accepting SelectChild.
                        // Its ComboRow still has its own native action.
                    }
                }
                let interfaces = call(
                    &bus,
                    &destination,
                    &path,
                    "org.a11y.atspi.Accessible",
                    "GetInterfaces",
                    None,
                )?
                .get::<(Vec<String>,)>()
                .ok_or("Invalid accessible interfaces")?
                .0;
                if interfaces
                    .iter()
                    .any(|interface| interface == "org.a11y.atspi.Action")
                {
                    activated = accessible_activate(&bus, &destination, &path)?;
                    break;
                }
                if !has_parent {
                    break;
                }
                destination = parent_destination;
                path = parent_path;
            }
            if !activated {
                return Err(
                    format!("Accessible {name:?} did not accept an Action or Selection").into(),
                );
            }
        }
        "set" => {
            let value: f64 = value.ok_or("Missing accessible value")?.parse()?;
            if !value.is_finite() {
                return Err("Nonfinite accessible value".into());
            }
            call(
                &bus,
                &destination,
                &path,
                "org.freedesktop.DBus.Properties",
                "Set",
                Some(&("org.a11y.atspi.Value", "CurrentValue", value.to_variant()).to_variant()),
            )?;
            let actual = property(
                &bus,
                &destination,
                &path,
                "org.a11y.atspi.Value",
                "CurrentValue",
            )?
            .get::<f64>()
            .ok_or("Invalid accessible value")?;
            if (actual - value).abs() > 0.001 {
                return Err(
                    format!("Accessible value remained {actual}, requested {value}").into(),
                );
            }
        }
        _ => return Err("Unknown UI operation".into()),
    }
    Ok(())
}
fn run() -> Result {
    require_sandbox()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |index: usize| -> Result<&str> {
        args.get(index)
            .map(String::as_str)
            .ok_or_else(|| format!("Missing argument {index}").into())
    };
    match arg(0)? {
        "fixtures" => fixtures(Path::new(arg(1)?)),
        "inspect-plugin" => {
            let paths = openwave_runtime::paths::RuntimePaths::for_executable(Path::new("/installed/bin/openwave"))?;
            let report = openwave_runtime::plugins::inspect_module(&paths, Path::new(arg(1)?),
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))?;
            if report.classes.len() != 1 || report.classes[0].class_id != "4F50454E574156454741494E00000001" {
                return Err("Installed inspector returned unexpected fixture classes".into());
            }
            println!("{}", report.classes[0].name);
            Ok(())
        },
        "fixture-output" => {
            let (sink, title) = match args.get(1).map(String::as_str) {
                None => ("sink_name=fixture_output", "Fixture Output"),
                Some("secondary") => ("sink_name=fixture_output_secondary", "Fixture Secondary Output"),
                _ => return Err("Unknown fixture output".into()),
            };
            let properties = openwave_core::routing::pulse_properties(json!({"node.description":title}).as_object().expect("object"))?;
            println!("{}", command("pactl",&["load-module","module-null-sink",sink,"channels=2","channel_map=front-left,front-right",&format!("sink_properties={properties}")])?);
            Ok(())
        },
        "tone" => tone(),
        "soundboard-output" => soundboard_output(),
        "soundboard-app" => soundboard_app(),
        "soundboard-backup" => soundboard_backup::run(arg(1)?),
        #[cfg(target_os = "linux")]
        "audio-flow" => audio_flow::run(arg(1)?),
        #[cfg(target_os = "linux")]
        "microphone-fx" => microphone_fx::run(arg(1)?),
        #[cfg(target_os = "linux")]
        "plugin-editor" => plugin_editor::run(args.get(1).map_or("worker", String::as_str)),
        #[cfg(target_os = "linux")]
        "wavecast-ui" => wavecast_ui::run(&args[1..]),
        "state" => { println!("{}",state(arg(1)?)?); Ok(()) },
        "action" => activate(APP_PATH,arg(1)?,args.get(2).map(String::as_str)),
        "window-action" => activate(&format!("{APP_PATH}/window/{}",arg(1)?),arg(2)?,args.get(3).map(String::as_str)),
        "activate" => { call(&session()?,APP,APP_PATH,"org.freedesktop.Application","Activate",Some(&(HashMap::<String,glib::Variant>::new(),).to_variant()))?; Ok(()) },
        "identity" => { println!("{}",identity(&graph()?,arg(1)?)?); Ok(()) },
        "wait-node" => wait_for(arg(1)?,|| { node(&graph()?,arg(1)?)?; Ok(()) }),
        "link-fixture" => wait_for("fixture stereo links",||link_fixture(arg(1)?,arg(2)?)),
        "record" => record(arg(1)?,arg(2)?,arg(3)?.parse()?),
        "assert-routes" => wait_for("exclusive intake and missing-output silence",route_assert),
        "break-link" => break_link(Path::new(arg(1)?)),
        "external-unmute" => external_unmute(Path::new(arg(1)?)),
        "watcher" => watcher(arg(1)?,arg(2)?),
        "tray" => tray(arg(1)?,arg(2)?),
        "ui" => ui(arg(1)?,args.get(2).map_or("",String::as_str),args.get(3).map(String::as_str)),
        _ => Err("Commands: fixtures, fixture-output, tone, soundboard-backup, audio-flow, microphone-fx, plugin-editor, wavecast-ui, state, action, window-action, activate, identity, wait-node, link-fixture, record, assert-routes, break-link, external-unmute, watcher, tray, ui".into()),
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("smoke-control: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_continuity_rejects_dropouts_hidden_by_correct_peaks() {
        let tone: Vec<f32> = (0..4800)
            .flat_map(|frame| {
                let sample =
                    (0.25 * (std::f64::consts::TAU * frame as f64 / 48.0 + 0.37).sin()) as f32;
                [sample, -sample]
            })
            .collect();
        verify_tone_continuity(&tone, 0.25).unwrap();
        let mut interrupted = tone.clone();
        for (frame, stereo) in interrupted.chunks_exact_mut(2).enumerate() {
            if frame / 256 % 2 == 0 {
                stereo.fill(0.0);
            }
        }
        assert!(interrupted.iter().any(|sample| sample.abs() > 0.249));
        assert!(verify_tone_continuity(&interrupted, 0.25).is_err());
        let mut one_channel = tone;
        for stereo in one_channel.chunks_exact_mut(2).take(256) {
            stereo[1] = 0.0;
        }
        assert!(verify_tone_continuity(&one_channel, 0.25).is_err());
        verify_tone_continuity(&vec![0.0; 960], 0.0).unwrap();
    }

    #[test]
    fn graph_removals_preserve_reused_identities_and_remove_retired_nodes() {
        let objects = parse_graph(
            r#"[{"id":7,"info":null}]
            [{"id":0,"type":"PipeWire:Interface:Core","info":{"cookie":41}},
             {"id":7,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture_reused","object.serial":700}}},
             {"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"fixture_retired","object.serial":800}}}]
            [{"id":8,"info":null}]"#,
        )
        .unwrap();
        assert_eq!(
            identity(&objects, "fixture_reused").unwrap(),
            json!({"cookie":41,"serial":700})
        );
        assert!(node(&objects, "fixture_retired").is_err());
    }

    #[test]
    fn malformed_trailing_graph_data_never_returns_a_partial_snapshot() {
        assert!(
            parse_graph(r#"[{"id":7,"type":"PipeWire:Interface:Node"}] [{"id":7,"info":"#).is_err()
        );
    }
}

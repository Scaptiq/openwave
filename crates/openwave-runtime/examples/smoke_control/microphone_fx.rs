//! Verify the app-facing MicrophoneFX source with one real PipeWire recorder.
use super::{
    APP_PATH, Result, activate, graph, identity, link_fixture, node, start_pcm_recorder, state,
    verify_tone_continuity, wait_for,
};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::FileExt,
    process::Child,
};

const CAPTURE: &str = "openwave_fx_mic_a_vst3";
const SCENES: &str = "/work/config/openwave/scenes.json";
const EVIDENCE: &str = "/work/evidence";
const EQ_DB: f64 = -6.0;
const RAW_PEAK: f64 = 0.25;
const PLUGIN_GAIN: f64 = 0.25;
const STEREO_FRAME_BYTES: u64 = 8;
const PROBE_FRAMES: u64 = 4_800;
const MEASUREMENT_FRAMES: u64 = 96_000;

pub(super) fn run(phase: &str) -> Result {
    match phase {
        "prepare" => prepare(),
        "verify" => verify(),
        _ => Err("Usage: microphone-fx <prepare|verify>".into()),
    }
}

fn prepare() -> Result {
    let mut store: Value = serde_json::from_slice(&fs::read(SCENES)?)?;
    let scenes = store["scenes"]
        .as_object_mut()
        .ok_or("Missing smoke fixture scenes")?;
    for (scene, title, bypassed) in [
        ("microphone-vst", "Microphone VST fixture", false),
        ("microphone-bypass", "Microphone bypass fixture", true),
    ] {
        scenes.insert(
            scene.into(),
            json!({
                "name": title,
                "sources": {
                    "mic_a": {
                        "fx": {"eq_mid": EQ_DB},
                        "plugins": [{
                            "id": "gain",
                            "module": "/plugin-gain.so",
                            "class_id": "4F50454E574156454741494E00000001",
                            "parameters": {"0": PLUGIN_GAIN},
                            "bypassed": bypassed
                        }]
                    }
                }
            }),
        );
    }
    fs::write(SCENES, serde_json::to_vec_pretty(&store)?)?;
    Ok(())
}

fn apply_scene(bypassed: bool) -> Result {
    let scene = if bypassed {
        "'microphone-bypass'"
    } else {
        "'microphone-vst'"
    };
    activate(APP_PATH, "apply-scene", Some(scene))?;
    wait_for("the installed app to publish the microphone scene", || {
        let snapshot = state("snapshot")?;
        let microphone = snapshot["sources"]
            .as_array()
            .and_then(|sources| sources.iter().find(|source| source["id"] == "mic_a"))
            .ok_or("Missing fixture microphone in the running app")?;
        let plugins = microphone["plugins"]
            .as_array()
            .filter(|plugins| plugins.len() == 1)
            .ok_or("Expected one native gain plugin")?;
        let plugin = &plugins[0];
        if microphone["fx"]["eq_mid"] == EQ_DB
            && plugin["bypassed"] == bypassed
            && plugin["parameters"]["0"] == PLUGIN_GAIN
        {
            Ok(())
        } else {
            Err(format!("Microphone scene has not converged: {microphone}").into())
        }
    })
}

fn verify() -> Result {
    apply_scene(false)?;
    let mut recorder = Recorder::start()?;
    // Link the client exactly once. Subsequent phases only observe the graph.
    wait_for("MicrophoneFX recorder stereo links", || {
        link_fixture(CAPTURE, &recorder.name)
    })?;
    let initial = wait_for("MicrophoneFX and the live recording links", || {
        route_witness(&recorder.name)
    })?;
    write_evidence("microphone-fx-route", &initial)?;

    let dry_peak = RAW_PEAK * 10_f64.powf(EQ_DB / 20.0);
    for (phase, expected) in [
        ("wet", dry_peak * PLUGIN_GAIN),
        ("bypassed", dry_peak),
        ("wet-again", dry_peak * PLUGIN_GAIN),
    ] {
        if phase != "wet" {
            apply_scene(phase == "bypassed")?;
        }
        let boundary = recorder.next_frame()?;
        let mut measured = recorder.measure(phase, boundary, expected)?;
        let current = route_witness(&recorder.name)?;
        measured["route"] = current.clone();
        write_evidence(&format!("microphone-fx-{phase}"), &measured)?;
        if current != initial {
            return Err(format!(
                "MicrophoneFX or its established recording links changed during {phase}"
            )
            .into());
        }
    }
    Ok(())
}

fn route_witness(recorder: &str) -> Result<Value> {
    let graph = graph()?;
    let source = node(&graph, CAPTURE)?;
    let client = node(&graph, recorder)?;
    if source["info"]["props"]["media.class"] != "Audio/Source" {
        return Err("MicrophoneFX is not a PipeWire recording source".into());
    }
    let mut links = graph
        .iter()
        .filter(|entry| {
            entry["type"] == "PipeWire:Interface:Link"
                && entry["info"]["input-node-id"] == client["id"]
        })
        .map(|link| {
            if link["info"]["output-node-id"] != source["id"] {
                return Err("The recorder has an input link from a different source".into());
            }
            link["info"]["props"]["object.serial"]
                .as_u64()
                .ok_or_else(|| "A recording link lacks its PipeWire serial".into())
        })
        .collect::<Result<Vec<_>>>()?;
    links.sort_unstable();
    if links.len() != 2 || links[0] == links[1] {
        return Err("Expected two distinct stereo links into the same recorder".into());
    }
    Ok(json!({
        "capture": identity(&graph, CAPTURE)?,
        "recorder": identity(&graph, recorder)?,
        "link_serials": links
    }))
}

fn write_evidence(name: &str, value: &Value) -> Result {
    fs::write(
        format!("{EVIDENCE}/{name}.json"),
        serde_json::to_vec_pretty(value)?,
    )?;
    Ok(())
}

struct Recorder {
    child: Child,
    file: File,
    name: String,
}

impl Recorder {
    fn start() -> Result<Self> {
        let path = format!("{EVIDENCE}/microphone-fx-continuous.f32");
        let output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        let file = File::open(path)?;
        let name = format!("smoke_recorder_{}", std::process::id());
        let child = start_pcm_recorder(&name, output, "120", None)?;
        Ok(Self { child, file, name })
    }

    fn next_frame(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len().div_ceil(STEREO_FRAME_BYTES))
    }

    fn measure(&mut self, phase: &str, boundary: u64, expected: f64) -> Result<Value> {
        let mut frame = boundary;
        // The private worker can go briefly quiet during a replacement. Find
        // the first settled window after the scene commit, then check every
        // following 10 ms window for two continuous seconds.
        let start = wait_for(&format!("settled {phase} MicrophoneFX PCM"), || {
            self.check_running()?;
            let available = self.file.metadata()?.len() / STEREO_FRAME_BYTES;
            while frame + PROBE_FRAMES <= available {
                let samples = self.samples(frame, PROBE_FRAMES)?;
                let stable = verify_tone_continuity(&samples, expected).is_ok();
                frame += PROBE_FRAMES;
                if stable {
                    return Ok(frame);
                }
            }
            Err("No complete PCM window has the expected level yet".into())
        })?;
        let samples = wait_for(&format!("complete {phase} MicrophoneFX PCM"), || {
            self.check_running()?;
            self.samples(start, MEASUREMENT_FRAMES)
        })?;
        verify_tone_continuity(&samples, expected)
            .map_err(|error| format!("{phase} MicrophoneFX PCM: {error}"))?;
        let peak = |channel| {
            samples
                .iter()
                .skip(channel)
                .step_by(2)
                .fold(0.0_f64, |peak, sample| peak.max(f64::from(sample.abs())))
        };
        let left = peak(0);
        let right = peak(1);
        let tolerance = expected * 0.02;
        if (left - expected).abs() >= tolerance || (right - expected).abs() >= tolerance {
            return Err(format!(
                "{phase} MicrophoneFX peak L={left}, R={right}; expected {expected}"
            )
            .into());
        }
        println!(
            "OPENWAVE_SMOKE_MICROPHONE_FX {phase} L={left:.6} R={right:.6} expected={expected:.6}"
        );
        Ok(json!({
            "expected_peak": expected,
            "left_peak": left,
            "right_peak": right,
            "first_frame_after_scene_commit": boundary,
            "first_measured_frame": start,
            "checked_frames": MEASUREMENT_FRAMES
        }))
    }

    fn check_running(&mut self) -> Result {
        if let Some(status) = self.child.try_wait()? {
            return Err(format!("The long-lived PipeWire recorder exited: {status}").into());
        }
        Ok(())
    }

    fn samples(&self, frame: u64, frames: u64) -> Result<Vec<f32>> {
        let mut bytes = vec![0; (frames * STEREO_FRAME_BYTES) as usize];
        self.file
            .read_exact_at(&mut bytes, frame * STEREO_FRAME_BYTES)?;
        Ok(bytes
            .chunks_exact(4)
            .map(|sample| f32::from_le_bytes(sample.try_into().expect("four sample bytes")))
            .collect())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None))
            && let Some(pid) = Pid::from_raw(self.child.id() as i32)
        {
            let _ = kill_process(pid, Signal::INT);
        }
        let _ = self.child.wait();
    }
}

//! Check the installed Audio Flow UI as the private PipeWire fixture changes.
use super::{
    Result, accessibility_bus, accessible_find, accessible_find_matching, call, command, graph,
    identity, node, property, record_with_client_check, ui, wait_for,
};
use serde_json::{Value, json};
use std::{fs, io};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const BUTTON: &str = "push button";
const ISSUES_BUTTON: &str = "Potential issues";
const FIXTURE_INPUT: &str = "Fixture Music";
const FIXTURE_PRIMARY: &str = "Fixture Output";
const FIXTURE_SECONDARY: &str = "Fixture Secondary Output";
const DISCONNECTED_SECONDARY: &str = "fixture_output_secondary (disconnected)";
const SECONDARY_ISSUE: &str = "Personal → fixture_output_secondary — Output unavailable";
const CHAT_ISSUE: &str = "Chat → missing_output — Output unavailable";
const RECORD_NODE: &str = "openwave_capture_record";
const RECORD_CARD: &str = "record → Recording output";
const RECORD_LABEL: &str = "Recording output";
const RECORDER_LABEL: &str = "Fixture Recorder";
const FOCUSED: u32 = 1 << 12;

pub(super) fn run(phase: &str) -> Result {
    let bus = accessibility_bus()?;
    match phase {
        "open" => open_audio_flow(&bus)?,
        "baseline" => {
            open_audio_flow(&bus)?;
            trace_fixture_input(&bus)?;
            ui("click", &output_card(FIXTURE_SECONDARY), Some(BUTTON))?;
            wait_trace(&bus, FIXTURE_SECONDARY)?;
            // Start the hotplug phase on a different trace so it can only
            // succeed if selecting the issue jumps to the disconnected card.
            ui("click", &output_card(FIXTURE_PRIMARY), Some(BUTTON))?;
            wait_trace(&bus, FIXTURE_PRIMARY)?;
        }
        "disconnected" => {
            wait_trace(&bus, FIXTURE_PRIMARY)?;
            open_issues(&bus)?;
            wait_for("the disconnected output issue", || {
                accessible_find(&bus, SECONDARY_ISSUE, false, Some(BUTTON))
            })?;
            command(
                "import",
                &["-window", "root", "/work/evidence/audio-flow-issues.png"],
            )?;
            ui("click", SECONDARY_ISSUE, Some(BUTTON))?;
            wait_trace(&bus, DISCONNECTED_SECONDARY)?;
            wait_for("focused disconnected output card", || {
                let (destination, path) = accessible_find(
                    &bus,
                    &output_card(DISCONNECTED_SECONDARY),
                    false,
                    Some(BUTTON),
                )?;
                let (states,) = call(&bus, &destination, &path, ACCESSIBLE, "GetState", None)?
                    .get::<(Vec<u32>,)>()
                    .ok_or("Invalid output card state")?;
                if states.first().is_some_and(|bits| bits & FOCUSED != 0) {
                    Ok(())
                } else {
                    Err("The issue did not focus the disconnected output card".into())
                }
            })?;
        }
        "reconnected" => {
            // The same selected output changes from unavailable to live
            // without a second click. Other baseline issues must stay visible.
            wait_trace(&bus, FIXTURE_SECONDARY)?;
            open_issues(&bus)?;
            wait_for("the existing Chat output issue", || {
                accessible_find(&bus, CHAT_ISSUE, false, Some(BUTTON))
            })?;
            match accessible_find(&bus, SECONDARY_ISSUE, false, Some(BUTTON)) {
                Ok(_) => {
                    return Err("The reconnected output still appears in Potential issues".into());
                }
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
                Err(error) => return Err(error),
            }
            command("xdotool", &["key", "--clearmodifiers", "Escape"])?;
        }
        "recording" => {
            verify_channel_send_levels(&bus)?;
            verify_recording_output(&bus)?;
        }
        _ => {
            return Err(
                "Usage: audio-flow <open|baseline|disconnected|reconnected|recording>".into(),
            );
        }
    }
    println!("OPENWAVE_SMOKE_AUDIO_FLOW {phase}");
    Ok(())
}

fn open_audio_flow(bus: &gio::DBusConnection) -> Result {
    ui("click", "Audio Flow", Some(BUTTON))?;
    wait_for("the accessible Audio Flow window", || {
        accessible_find(bus, "Audio Flow — OpenWave", false, Some("window"))
    })?;
    Ok(())
}

fn output_card(label: &str) -> String {
    format!("personal → {label}")
}

fn verify_channel_send_levels(bus: &gio::DBusConnection) -> Result {
    wait_for("Music channel send levels", || {
        let (destination, path) = accessible_find(bus, "Music", false, Some(BUTTON))?;
        let detail = property(bus, &destination, &path, ACCESSIBLE, "Description")?
            .get::<String>()
            .ok_or("Music channel has no accessible description")?;
        for expected in ["Personal · 40%", "Chat · 0% · Off", "Record · 40%"] {
            if !detail.lines().any(|line| line == expected) {
                return Err(
                    format!("Missing {expected:?} on the Music channel card: {detail:?}").into(),
                );
            }
        }
        Ok(())
    })?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/audio-flow-channel-levels.png",
        ],
    )?;
    Ok(())
}

fn recording_detail(bus: &gio::DBusConnection) -> Result<String> {
    let (destination, path) = accessible_find(bus, RECORD_CARD, false, Some(BUTTON))?;
    property(bus, &destination, &path, ACCESSIBLE, "Description")?
        .get::<String>()
        .ok_or_else(|| "Recording output has no accessible description".into())
}

fn unmonitored_record_publication(graph: &[Value]) -> Result<Value> {
    let source = node(graph, RECORD_NODE)?;
    if source["info"]["props"]["media.class"] != "Audio/Source" {
        return Err("Record did not publish an application-facing PipeWire source".into());
    }
    if graph.iter().any(|entry| {
        entry["info"]["props"]["node.name"]
            .as_str()
            .is_some_and(|name| name.starts_with("openwave_loop_output_record"))
    }) {
        return Err("Record gained a playback route while monitoring is disabled".into());
    }
    identity(graph, RECORD_NODE)
}

fn verify_recording_output(bus: &gio::DBusConnection) -> Result {
    let before = wait_for("Record publication without a monitoring route", || {
        unmonitored_record_publication(&graph()?)
    })?;
    wait_for("Recording output with no connected apps", || {
        let detail = recording_detail(bus)?;
        if detail.contains("No connected apps") {
            Ok(())
        } else {
            Err(format!("Unexpected initial recording detail: {detail:?}").into())
        }
    })?;
    ui("focus", RECORD_CARD, Some(BUTTON))?;
    command("xdotool", &["key", "--clearmodifiers", "space"])?;
    wait_trace(bus, RECORD_LABEL)?;

    let mut recorder_name = String::new();
    // Fixture playback peak 0.25, source level 0.5 and Record send 0.4.
    record_with_client_check(
        RECORD_NODE,
        "/work/evidence/audio-flow-record.f32",
        0.002,
        Some(RECORDER_LABEL),
        |recorder| {
            recorder_name = recorder.to_owned();
            let detail = wait_for("native recorder displayed on Recording output", || {
                let detail = recording_detail(bus)?;
                if detail.contains("Connected apps") && detail.contains(RECORDER_LABEL) {
                    Ok(detail)
                } else {
                    Err(format!("Unexpected connected recording detail: {detail:?}").into())
                }
            })?;
            wait_trace(bus, RECORD_LABEL)?;
            let observed = graph()?;
            let capture = unmonitored_record_publication(&observed)?;
            if capture != before {
                return Err(
                    "Record recreated its published source when the recorder connected".into(),
                );
            }
            let capture_id = &node(&observed, RECORD_NODE)?["id"];
            let recorder_id = &node(&observed, recorder)?["id"];
            let links: Vec<_> = observed
                .iter()
                .filter(|entry| {
                    entry["type"] == "PipeWire:Interface:Link"
                        && &entry["info"]["input-node-id"] == recorder_id
                })
                .collect();
            if links.len() != 2
                || links
                    .iter()
                    .any(|entry| &entry["info"]["output-node-id"] != capture_id)
            {
                return Err(
                    "The recorder does not have exactly two direct links from the Record source"
                        .into(),
                );
            }
            fs::write(
                "/work/evidence/audio-flow-record-connected.json",
                serde_json::to_vec_pretty(&json!({
                    "capture": capture,
                    "recorder": identity(&observed, recorder)?,
                    "links": links,
                    "description": detail,
                }))?,
            )?;
            command(
                "import",
                &[
                    "-window",
                    "root",
                    "/work/evidence/audio-flow-record-connected.png",
                ],
            )?;
            Ok(())
        },
    )?;

    wait_for("Recorder removed from the same Recording output", || {
        let observed = graph()?;
        if observed
            .iter()
            .any(|entry| entry["info"]["props"]["node.name"] == recorder_name)
        {
            return Err("The recorder is still visible in the PipeWire graph".into());
        }
        if unmonitored_record_publication(&observed)? != before {
            return Err(
                "Record recreated or lost its published source after the recorder stopped".into(),
            );
        }
        let detail = recording_detail(bus)?;
        if detail.contains("No connected apps") && !detail.contains(RECORDER_LABEL) {
            Ok(())
        } else {
            Err(format!("Unexpected disconnected recording detail: {detail:?}").into())
        }
    })?;
    wait_trace(bus, RECORD_LABEL)?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/audio-flow-record-disconnected.png",
        ],
    )?;
    Ok(())
}

fn trace_fixture_input(bus: &gio::DBusConnection) -> Result {
    wait_for("Audio Flow Inputs column", || {
        accessible_find(bus, "Inputs", false, None)
    })?;
    ui("click", FIXTURE_INPUT, Some(BUTTON))?;
    let summary = format!("Signal trace for input '{FIXTURE_INPUT}'");
    wait_for(&summary, || accessible_find(bus, &summary, false, None))?;
    for step in [
        format!("Input '{FIXTURE_INPUT}' → Channel 'Music'"),
        "→ Mix 'Personal':".into(),
        format!("→ Output '{FIXTURE_PRIMARY}':"),
        format!("→ Output '{FIXTURE_SECONDARY}':"),
    ] {
        wait_for(&step, || {
            accessible_find_matching(bus, &step, false, None, |name| name.contains(step.as_str()))
        })?;
    }
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/audio-flow-input-trace.png",
        ],
    )?;
    println!("OPENWAVE_SMOKE_AUDIO_FLOW_INPUT {FIXTURE_INPUT}");
    Ok(())
}

fn wait_trace(bus: &gio::DBusConnection, label: &str) -> Result {
    let summary = format!("Signal trace for output '{label}'");
    wait_for(&summary, || accessible_find(bus, &summary, false, None))?;
    Ok(())
}

fn open_issues(bus: &gio::DBusConnection) -> Result {
    let button = wait_for("nonempty Potential issues menu", || {
        let (destination, path) =
            accessible_find_matching(bus, ISSUES_BUTTON, false, Some("toggle button"), |label| {
                label
                    .strip_prefix("Potential issues (")
                    .and_then(|label| label.strip_suffix(')'))
                    .and_then(|count| count.parse::<usize>().ok())
                    .is_some_and(|count| count > 0)
            })?;
        property(bus, &destination, &path, ACCESSIBLE, "Name")?
            .get::<String>()
            .ok_or_else(|| "Potential issues menu has no accessible name".into())
    })?;
    ui("click", &button, Some("toggle button"))
}

//! Check the installed Audio Flow UI as the private PipeWire fixture changes.
use super::{
    Result, accessibility_bus, accessible_find, accessible_find_matching, call, command, property,
    ui, wait_for,
};
use std::io;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const BUTTON: &str = "push button";
const ISSUES_BUTTON: &str = "Potential issues";
const FIXTURE_INPUT: &str = "Fixture Music";
const FIXTURE_PRIMARY: &str = "Fixture Output";
const FIXTURE_SECONDARY: &str = "Fixture Secondary Output";
const DISCONNECTED_SECONDARY: &str = "fixture_output_secondary (disconnected)";
const SECONDARY_ISSUE: &str = "Personal → fixture_output_secondary — Output unavailable";
const CHAT_ISSUE: &str = "Chat → missing_output — Output unavailable";
const FOCUSED: u32 = 1 << 12;

pub(super) fn run(phase: &str) -> Result {
    let bus = accessibility_bus()?;
    match phase {
        "baseline" => {
            ui("click", "Audio Flow", Some(BUTTON))?;
            wait_for("the accessible Audio Flow window", || {
                accessible_find(&bus, "Audio Flow — OpenWave", false, Some("window"))
            })?;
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
        _ => return Err("Usage: audio-flow <baseline|disconnected|reconnected>".into()),
    }
    println!("OPENWAVE_SMOKE_AUDIO_FLOW {phase}");
    Ok(())
}

fn output_card(label: &str) -> String {
    format!("personal → {label}")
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

//! Drive the installed application's Wave Cast controls over AT-SPI and
//! measure the received audio at its normal recording mix publication.
use super::{
    APP_PATH, Result, accessibility_bus, accessible_find, activate, call, command, property,
    record, state, ui, wait_for,
};
use glib::variant::ToVariant;
use openwave_runtime::wavecast::identity::{decode_share_code, encode_share_code};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::{SocketAddr, UdpSocket},
    path::Path,
};

const BIND: &str = "127.0.0.1:41400";
const INPUT: &str = "Wave Cast Smoke Input";
const PEER_MIX: &str = "wavecast_tx";
const SEND_MIX: &str = "personal";
const RECEIVE_MIX: &str = "record";
const MIX_RECEIVE_CAPTURE: &str = "openwave_capture_record";
const APP_CERT: &str = "/work/a.der";
const PEER_READY: &str = "/work/b.ready";
const PEER_CODE: &str = "Peer share code";
const LINK_DETAILS: &str = "Connection details";
const NETWORK_RTT: &str = "Network round-trip time";
const NETWORK_LOSS: &str = "Recently lost network packets";
const RECEIVED_BLOCKS: &str = "Received audio blocks";
const REMOTE_PERMISSION: &str = "Allow peer to control this mixer";
const REMOTE_CHANNEL: &str = "Wave Cast Remote Smoke Channel";
const REMOTE_APPLICATION: &str = "Wave Cast Remote Smoke App";
const REMOTE_MIX: &str = "Wave Cast Remote Smoke Mix";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const SHOWN: u32 = (1 << 25) | (1 << 30); // SHOWING | VISIBLE
const CHECKED: u32 = 1 << 4;

type Target = (String, String);

pub(super) fn run(args: &[String]) -> Result {
    match args {
        [phase, peer_certificate] if matches!(phase.as_str(), "prepare" | "prepare-remote") => {
            prepare(Path::new(peer_certificate), phase == "prepare-remote")
        }
        [phase] if phase == "verify" => verify(),
        [phase] if phase == "verify-remote-mixer" => verify_remote_mixer(),
        [phase] if matches!(phase.as_str(), "stop" | "stop-remote") => stop(phase == "stop-remote"),
        _ => Err("Usage: wavecast-ui <prepare|prepare-remote> <peer.der> | verify | verify-remote-mixer | stop | stop-remote".into()),
    }
}

fn prepare(peer_certificate: &Path, allow_remote: bool) -> Result {
    let remote_certificate = read_bounded(peer_certificate, 4096)?;
    let peer_code = encode_share_code(&remote_certificate)?;
    let bus = accessibility_bus()?;
    activate(&format!("{APP_PATH}/window/1"), "wavecast", None)?;
    let window = wait_for("Wave Cast dialog", || {
        let matches = command(
            "xdotool",
            &["search", "--onlyvisible", "--name", "^Wave Cast$"],
        )?;
        match matches.lines().collect::<Vec<_>>().as_slice() {
            [window] => Ok(window.to_string()),
            _ => Err("Expected one visible Wave Cast window".into()),
        }
    })?;
    command("xdotool", &["windowfocus", "--sync", &window])?;

    let certificate = wait_for("the application's public share code", || {
        let entry = find_entry(&bus, "Local share code", false)?;
        Ok(decode_share_code(&entry_text(&bus, &entry)?)?)
    })?;
    if certificate == remote_certificate {
        return Err("The installed application and fixture peer share an identity".into());
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(APP_CERT)?
        .write_all(&certificate)?;
    set_entry(&bus, "Local IP address and port", BIND)?;
    set_entry(&bus, PEER_CODE, &peer_code)?;
    if allow_remote {
        let role = wait_for("remote mixer permission switch", || permission_role(&bus))?;
        assert_remote_permission(&bus, role, false)?;
        ui("focus", REMOTE_PERMISSION, Some(role))?;
        command("xdotool", &["key", "--clearmodifiers", "space"])?;
        wait_for("enabled remote mixer permission", || {
            assert_remote_permission(&bus, role, true)
        })?;
        println!("OPENWAVE_SMOKE_WAVECAST_REMOTE_PERMISSION_GRANTED");
    }

    set_entry(&bus, "Receive input name", INPUT)?;
    ui("click", "Create receive input", Some("push button"))?;
    let input_id = wait_for("committed Wave Cast receive input", || {
        let snapshot = state("snapshot")?;
        read_id(&snapshot, "sources", "name", INPUT)
    })?;
    let desired = state("snapshot")?;
    let mix = select_choice(&desired, "mixes", SEND_MIX)?;
    // The receive selector exposes only Wave Cast inputs. This test creates
    // its sole input in the dialog, after the choose-input placeholder.
    ui("click", "Add outgoing mix", Some("push button"))?;
    select_combo(&bus, "Outgoing mix 1", &mix.0, mix.1)?;
    ui("click", "Add incoming mix", Some("push button"))?;
    set_entry(&bus, "Remote mix ID", PEER_MIX)?;
    select_combo(
        &bus,
        "Local receive input",
        &format!("{INPUT} ({input_id})"),
        1,
    )?;

    // Leave the received channel out of the sent mix. The standard matrix
    // actions make the input audible only on the separate recording mix.
    set_cell("music", SEND_MIX, 1.0)?;
    set_cell(&input_id, RECEIVE_MIX, 1.0)?;
    ui("click", "Listen", Some("push button"))?;
    wait_status(&bus, &format!("Waiting for a peer at {BIND}…"))?;
    assert_hidden(&bus, LINK_DETAILS)?;
    println!("OPENWAVE_SMOKE_WAVECAST_UI_WAITING {BIND}");
    Ok(())
}

fn verify() -> Result {
    let bus = accessibility_bus()?;
    let address: SocketAddr = std::str::from_utf8(&read_bounded(Path::new(PEER_READY), 128)?)?
        .trim()
        .parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("Invalid fixture peer address".into());
    }
    let message = format!("Streaming with {address}.");
    wait_status(&bus, &message)?;
    ui("click", LINK_DETAILS, Some("toggle button"))?;
    let rtt = wait_for("numeric Wave Cast network round-trip time", || {
        link_metric(&bus, NETWORK_RTT, |value| {
            let milliseconds = value.strip_suffix(" ms")?;
            if milliseconds == "<1" {
                return Some(value.to_owned());
            }
            let milliseconds = milliseconds.parse::<f64>().ok()?;
            (milliseconds.is_finite() && milliseconds >= 0.0).then(|| value.to_owned())
        })
    })?;
    let loss = wait_for("numeric Wave Cast network packet loss", || {
        link_metric(&bus, NETWORK_LOSS, |value| value.parse::<u64>().ok())
    })?;
    let before = active_received_blocks(&bus)?;
    command(
        "import",
        &[
            "-window",
            "root",
            "/work/evidence/wavecast-ui-streaming.png",
        ],
    )?;
    command("xdotool", &["key", "--clearmodifiers", "Escape"])?;
    wait_for("closed Wave Cast connection details", || {
        assert_hidden(&bus, NETWORK_RTT)
    })?;
    record(
        MIX_RECEIVE_CAPTURE,
        "/work/evidence/wavecast-ui-receive.f32",
        0.125,
    )?;
    wait_status(&bus, &message)?;
    ui("click", LINK_DETAILS, Some("toggle button"))?;
    let after = active_received_blocks(&bus)?;
    command("xdotool", &["key", "--clearmodifiers", "Escape"])?;
    wait_for("closed Wave Cast connection details", || {
        assert_hidden(&bus, NETWORK_RTT)
    })?;
    println!(
        "OPENWAVE_SMOKE_WAVECAST_LINK_DETAILS rtt={rtt:?} recent_network_loss={loss} received_before={before} received_after={after}"
    );
    println!("OPENWAVE_SMOKE_WAVECAST_UI_RECEIVED_PCM");
    Ok(())
}

fn permission_role(bus: &gio::DBusConnection) -> Result<&'static str> {
    for role in ["switch", "toggle button"] {
        if accessible_find(bus, REMOTE_PERMISSION, false, Some(role)).is_ok() {
            return Ok(role);
        }
    }
    Err("Remote mixer permission has no exposed switch".into())
}

fn assert_remote_permission(bus: &gio::DBusConnection, role: &str, enabled: bool) -> Result {
    let (destination, path) = accessible_find(bus, REMOTE_PERMISSION, false, Some(role))?;
    let (states,) = call(bus, &destination, &path, ACCESSIBLE, "GetState", None)?
        .get::<(Vec<u32>,)>()
        .ok_or("Invalid remote mixer permission state")?;
    let checked = states.first().is_some_and(|bits| bits & CHECKED != 0);
    if checked == enabled {
        return Ok(());
    }
    Err(format!("Expected remote mixer permission enabled={enabled}, observed {checked}").into())
}

fn verify_remote_mixer() -> Result {
    let snapshot = wait_for("committed remote mixer edits", || {
        let snapshot = state("snapshot")?;
        let source = read_id(&snapshot, "sources", "name", REMOTE_CHANNEL)?;
        let mix = read_id(&snapshot, "mixes", "name", REMOTE_MIX)?;
        let received = read_id(&snapshot, "sources", "name", INPUT)?;
        for (observed, level, muted) in [
            (&snapshot["cells"]["music.personal"], 0.5, false),
            (
                &snapshot["cells"][&format!("{received}.personal")],
                0.0,
                false,
            ),
            (&snapshot["cells"][&format!("{source}.{mix}")], 0.625, true),
            (&snapshot["volumes"][&mix], 0.75, true),
        ] {
            if observed["volume"] != level || observed["muted"] != muted {
                return Err(format!(
                    "Expected committed mixer level {level} and mute {muted}, got {observed}"
                )
                .into());
            }
        }
        let sources: Value = serde_json::from_slice(&read_bounded(
            Path::new("/work/config/openwave/sources.json"),
            1_048_576,
        )?)?;
        if sources[&source]["kind"] != "app"
            || sources[&source]["match_app_names"] != serde_json::json!([REMOTE_APPLICATION])
        {
            return Err("The remote channel's exact application binding was not committed".into());
        }
        Ok(snapshot)
    })?;
    let evidence = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open("/work/evidence/wavecast-remote-mixer.json")?;
    serde_json::to_writer_pretty(evidence, &snapshot)?;
    println!("OPENWAVE_SMOKE_WAVECAST_REMOTE_MIXER_COMMITTED");
    Ok(())
}

fn stop(check_remote: bool) -> Result {
    let bus = accessibility_bus()?;
    ui("click", "Disconnect", Some("push button"))?;
    wait_status(&bus, "Disconnected.")?;
    wait_for(
        "hidden Wave Cast connection details after disconnect",
        || {
            assert_hidden(&bus, LINK_DETAILS)?;
            assert_hidden(&bus, NETWORK_RTT)
        },
    )?;
    wait_for("release of the listener's UDP port", || {
        UdpSocket::bind(BIND)?;
        Ok(())
    })?;
    if check_remote {
        let role = wait_for("remote mixer permission switch", || permission_role(&bus))?;
        assert_remote_permission(&bus, role, false)?;
    }
    println!("OPENWAVE_SMOKE_WAVECAST_UI_STOPPED");
    Ok(())
}

fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut buffer)?;
    if buffer.is_empty() || buffer.len() as u64 > max {
        return Err(format!("Missing or oversized fixture at {}", path.display()).into());
    }
    Ok(buffer)
}

fn read_id(snapshot: &Value, collection: &str, field: &str, expected: &str) -> Result<String> {
    let items = snapshot[collection]
        .as_array()
        .ok_or("Missing fixture collection")?;
    let matching: Vec<_> = items
        .iter()
        .filter(|item| item[field] == expected)
        .collect();
    match matching.as_slice() {
        [item] => Ok(item["id"].as_str().ok_or("Missing fixture ID")?.to_owned()),
        _ => Err(format!("Expected one {collection} entry with {field} {expected:?}").into()),
    }
}

fn select_choice(snapshot: &Value, collection: &str, id: &str) -> Result<(String, usize)> {
    let (index, item) = snapshot[collection]
        .as_array()
        .ok_or("Missing route choices")?
        .iter()
        .enumerate()
        .find(|(_, item)| item["id"] == id)
        .ok_or_else(|| format!("Route choice {id:?} missing in {collection}"))?;
    let label = item["name"].as_str().ok_or("Missing route name")?;
    // The placeholder is the first displayed choice.
    Ok((format!("{label} ({id})"), index + 1))
}

fn select_combo(bus: &gio::DBusConnection, row: &str, choice: &str, index: usize) -> Result {
    ui("click", row, Some("combo box"))?;
    // GtkComboRow commits on row activation, so use the native popup keyboard
    // navigation after confirming the intended choice exists in the popup.
    wait_for(choice, || accessible_find(bus, choice, false, None))?;
    let mut args = vec!["key", "--clearmodifiers", "Home"];
    args.extend(std::iter::repeat_n("Down", index));
    args.push("Return");
    command("xdotool", &args)?;
    Ok(())
}

fn set_cell(source: &str, mix: &str, level: f64) -> Result {
    let cell = format!("{source}.{mix}");
    activate(
        APP_PATH,
        "set-cell-level",
        Some(&(source, mix, level).to_variant().print(true)),
    )?;
    wait_for(&cell, || {
        let value = &state("snapshot")?["cells"][&cell];
        if value["volume"] == level && value["muted"] == false {
            Ok(())
        } else {
            Err(format!("Matrix cell {cell} has not committed at {level}: {value}").into())
        }
    })
}

fn wait_status(bus: &gio::DBusConnection, message: &str) -> Result {
    wait_for(message, || accessible_find(bus, message, false, None))?;
    Ok(())
}

fn assert_hidden(bus: &gio::DBusConnection, title: &str) -> Result {
    match accessible_find(bus, title, false, None) {
        Ok(_) => Err(format!("Wave Cast control {title:?} is still visible").into()),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn active_received_blocks(bus: &gio::DBusConnection) -> Result<u64> {
    wait_for(
        "positive received audio block sample in the Wave Cast details",
        || {
            let count = link_metric(bus, RECEIVED_BLOCKS, |value| value.parse::<u64>().ok())?;
            if count == 0 {
                return Err("The latest link sample contains no received audio blocks".into());
            }
            Ok(count)
        },
    )
}

fn link_metric<T>(
    bus: &gio::DBusConnection,
    title: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T> {
    // GTK may expose the ActionRow or the title label inside it. Search
    // the nearest ancestor containing its visible value before climbing.
    let mut row = accessible_find(bus, title, false, None)?;
    for _ in 0..4 {
        let mut values = Vec::new();
        collect_link_values(bus, &row, &parse, 0, &mut values)?;
        match values.len() {
            1 => return Ok(values.remove(0)),
            0 => {
                let parent = property(bus, &row.0, &row.1, ACCESSIBLE, "Parent")?;
                row = target(&parent).ok_or("Wave Cast metric title has no accessible parent")?;
            }
            _ => return Err(format!("Ambiguous Wave Cast metric {title:?}").into()),
        }
    }
    Err(format!("Wave Cast metric {title:?} has no visible value").into())
}

fn collect_link_values<T>(
    bus: &gio::DBusConnection,
    node: &Target,
    parse: &impl Fn(&str) -> Option<T>,
    depth: usize,
    values: &mut Vec<T>,
) -> Result {
    if depth > 5 || values.len() > 1 {
        return Ok(());
    }
    let name = property(bus, &node.0, &node.1, ACCESSIBLE, "Name")?
        .get::<String>()
        .ok_or("Invalid Wave Cast metric name")?;
    if let Some(value) = parse(&name) {
        let (states,) = call(bus, &node.0, &node.1, ACCESSIBLE, "GetState", None)?
            .get::<(Vec<u32>,)>()
            .ok_or("Invalid Wave Cast metric state")?;
        if states.first().is_some_and(|bits| bits & SHOWN == SHOWN) {
            values.push(value);
            return Ok(());
        }
    }
    let children = call(bus, &node.0, &node.1, ACCESSIBLE, "GetChildren", None)?.child_value(0);
    for child in children.iter().filter_map(|value| target(&value)) {
        collect_link_values(bus, &child, parse, depth + 1, values)?;
    }
    Ok(())
}

fn set_entry(bus: &gio::DBusConnection, label: &str, value: &str) -> Result {
    let entry = wait_for(label, || find_entry(bus, label, true))?;
    let (accepted,) = call(
        bus,
        &entry.0,
        &entry.1,
        EDITABLE_TEXT,
        "SetTextContents",
        Some(&(value,).to_variant()),
    )?
    .get::<(bool,)>()
    .ok_or("Invalid entry text edit response")?;
    if !accepted || entry_text(bus, &entry)? != value {
        return Err(format!("Wave Cast entry {label:?} rejected the fixture text").into());
    }
    Ok(())
}

fn entry_text(bus: &gio::DBusConnection, entry: &Target) -> Result<String> {
    let count = property(bus, &entry.0, &entry.1, TEXT, "CharacterCount")?
        .get::<i32>()
        .ok_or("Invalid Wave Cast entry length")?;
    if !(0..=8192).contains(&count) {
        return Err("Wave Cast entry exceeds its smoke bound".into());
    }
    let (text,) = call(
        bus,
        &entry.0,
        &entry.1,
        TEXT,
        "GetText",
        Some(&(0_i32, count).to_variant()),
    )?
    .get::<(String,)>()
    .ok_or("Invalid Wave Cast entry text")?;
    Ok(text)
}

fn find_entry(bus: &gio::DBusConnection, label: &str, editable: bool) -> Result<Target> {
    // The accessible name may belong to both the row and its nested entry.
    // Prefer the entry's role before considering a title-and-control group.
    for role in ["text box", "entry", "text"] {
        if let Ok(entry) = accessible_find(bus, label, false, Some(role)) {
            let mut candidates = Vec::new();
            collect_entries(bus, &entry, editable, 0, &mut candidates)?;
            if let Some(entry) = candidates.into_iter().next() {
                return Ok(entry);
            }
        }
    }
    let mut root = accessible_find(bus, label, false, None)?;
    // An EntryRow may expose its title through a sibling label on older GTK.
    // In that case climb through its own containers to find its single entry.
    for _ in 0..5 {
        let mut entries = Vec::new();
        collect_entries(bus, &root, editable, 0, &mut entries)?;
        match entries.len() {
            1 => return Ok(entries.remove(0)),
            0 => {
                let parent = property(bus, &root.0, &root.1, ACCESSIBLE, "Parent")?;
                root = target(&parent).ok_or("Entry title has no accessible parent")?;
            }
            _ => return Err(format!("Ambiguous Wave Cast entry {label:?}").into()),
        }
    }
    Err(format!("Wave Cast entry {label:?} has no text control").into())
}

fn collect_entries(
    bus: &gio::DBusConnection,
    node: &Target,
    editable: bool,
    depth: usize,
    entries: &mut Vec<Target>,
) -> Result {
    if depth > 5 || entries.len() > 1 {
        return Ok(());
    }
    let (interfaces,) = call(bus, &node.0, &node.1, ACCESSIBLE, "GetInterfaces", None)?
        .get::<(Vec<String>,)>()
        .ok_or("Invalid Wave Cast entry interfaces")?;
    if interfaces.iter().any(|name| name == TEXT) {
        let role = call(bus, &node.0, &node.1, ACCESSIBLE, "GetRoleName", None)?
            .get::<(String,)>()
            .ok_or("Invalid Wave Cast entry role")?
            .0;
        if matches!(role.as_str(), "text box" | "text" | "entry")
            && (!editable || interfaces.iter().any(|name| name == EDITABLE_TEXT))
        {
            let (flags,) = call(bus, &node.0, &node.1, ACCESSIBLE, "GetState", None)?
                .get::<(Vec<u32>,)>()
                .ok_or("Invalid Wave Cast entry state")?;
            if flags.first().is_some_and(|bits| bits & SHOWN == SHOWN) {
                entries.push(node.clone());
                return Ok(());
            }
        }
    }
    let children = call(bus, &node.0, &node.1, ACCESSIBLE, "GetChildren", None)?.child_value(0);
    for child in children.iter().filter_map(|value| target(&value)) {
        collect_entries(bus, &child, editable, depth + 1, entries)?;
    }
    Ok(())
}

fn target(value: &glib::Variant) -> Option<Target> {
    let destination = value.child_value(0).get::<String>()?;
    let path = value.child_value(1);
    let path = path.str()?;
    if path == "/org/a11y/atspi/null" || destination.is_empty() {
        return None;
    }
    Some((destination, path.to_owned()))
}

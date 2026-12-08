//! Device-free acceptance of the live worker and a native X11 VST3 editor.
use super::{Result, command, graph, identity, link_fixture, node, record, state, ui, wait_for};
use openwave_core::plugins::{
    PluginEntry, PluginState,
    live::{Command, REQUEST_LIMIT, RESPONSE_LIMIT, Reply, read_frame, write_frame},
};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command as Process, Stdio},
    thread,
    time::{Duration, Instant},
};
use xcb::{Xid, XidNew, x};

const WORKER: &str = "/installed/libexec/openwave-plugin-live";
const CLASS: &str = "4F50454E574156454741494E00000001";
const ENTRY: &str = "live-gain";
const NODE: &str = "openwave_plugin_editor_fixture";
const RECALL: &str = "openwave_plugin_editor_recalled";
const OWNER: &str = "smoke-live-editor";
const EVIDENCE: &str = "/work/evidence";
const PANEL: &str = "^OpenWave Test Gain Fixture Editor$";
const GAIN: &str = "^OpenWave Fixture Gain$";
const RESIZE: &str = "^OpenWave Fixture Resize$";
const UNITY: f64 = 0.25;
const QUARTER: f64 = UNITY * 0.25;
const APP_WORKER: &str = "openwave_fx_music_vst3";
const APP_CAPTURE: &str = "openwave_capture_personal";
const APP_QUARTER: f64 = 0.0005;
const APP_UNITY: f64 = 0.002;
const SOURCES: &str = "/work/config/openwave/sources.json";

struct Worker {
    child: Child,
    control: UnixStream,
}

impl Worker {
    fn start(request: &str, name: &str, owner: &str, log: &str) -> Result<Self> {
        let (control, child_endpoint) = UnixStream::pair()?;
        control.set_read_timeout(Some(Duration::from_secs(5)))?;
        control.set_write_timeout(Some(Duration::from_secs(5)))?;
        let output = File::create(log)?;
        let child = Process::new(WORKER)
            .args([
                "--request",
                request,
                "--node",
                name,
                "--owner",
                owner,
                "--control-stdin",
            ])
            .env("OPENWAVE_PLUGIN_DIAGNOSTICS", "1")
            .stdin(Stdio::from(OwnedFd::from(child_endpoint)))
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output))
            .spawn()?;
        Ok(Self { child, control })
    }

    fn request(&mut self, request: Command) -> Result<Reply> {
        if let Some(status) = self.child.try_wait()? {
            return Err(format!("Live editor worker exited before {request:?}: {status}").into());
        }
        write_frame(&mut self.control, REQUEST_LIMIT, &request)?;
        read_frame(&mut self.control, RESPONSE_LIMIT)
            .map_err(|error| format!("Live editor worker failed {request:?}: {error}").into())
    }

    fn expect(&mut self, request: Command, expected: Reply) -> Result {
        let reply = self.request(request.clone())?;
        if reply != expected {
            return Err(format!("Live editor worker {request:?} returned {reply:?}").into());
        }
        Ok(())
    }

    fn capture(&mut self) -> Result<PluginState> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match self.request(Command::Capture {
                entry: ENTRY.into(),
            })? {
                Reply::State { state }
                    if state.uid.eq_ignore_ascii_case(CLASS) && !state.state.is_empty() =>
                {
                    return Ok(state);
                }
                Reply::StatePending if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                other => {
                    return Err(format!("Live plugin did not return valid state: {other:?}").into());
                }
            }
        }
    }

    fn disconnect(&self) -> Result {
        self.control.shutdown(Shutdown::Both)?;
        Ok(())
    }

    fn finish(mut self) -> Result {
        if let Some(status) = self.child.try_wait()? {
            return Err(format!("Live editor worker exited unexpectedly: {status}").into());
        }
        let pid = Pid::from_raw(self.child.id() as i32).ok_or("Owned worker has no process ID")?;
        kill_process(pid, Signal::TERM)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("Live editor worker failed to shut down: {status}").into())
                };
            }
            if Instant::now() >= deadline {
                return Err("Live editor worker did not stop after SIGTERM".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn route(name: &str, owner: &str) -> Result<Value> {
    let graph = graph()?;
    let target = node(&graph, name)?;
    let source = node(&graph, "fixture_output")?;
    if target["info"]["props"]["openwave.owner"] != owner {
        return Err("Live editor worker node ownership mismatch".into());
    }
    let mut links = graph
        .iter()
        .filter(|link| {
            link["type"] == "PipeWire:Interface:Link"
                && link["info"]["input-node-id"] == target["id"]
                && link["info"]["output-node-id"] == source["id"]
        })
        .map(|link| {
            let serial = link["info"]["props"]["object.serial"]
                .as_u64()
                .ok_or("Fixture route lacks a link serial")?;
            Ok((serial, link["id"].clone()))
        })
        .collect::<Result<Vec<_>>>()?;
    links.sort_by_key(|link| link.0);
    if links.len() != 2 {
        return Err(format!("Expected two upstream fixture links for {name}: {links:?}").into());
    }
    Ok(json!({
        "owner": owner,
        "node": identity(&graph, name)?,
        "fixture": identity(&graph, "fixture_output")?,
        "links": links,
    }))
}

fn find_window(pattern: &str) -> Result<String> {
    let windows = command("xdotool", &["search", "--onlyvisible", "--name", pattern])?;
    let windows: Vec<_> = windows.split_whitespace().collect();
    if windows.len() != 1 || windows[0].parse::<u32>().is_err() {
        return Err(format!("Expected one visible {pattern} window, got {windows:?}").into());
    }
    Ok(windows[0].into())
}

fn click_window(pattern: &str) -> Result {
    let window = find_window(pattern)?;
    command(
        "xdotool",
        &["mousemove", "--window", &window, "65", "15", "click", "1"],
    )?;
    Ok(())
}

fn panel_size(width: u32, height: u32) -> Result {
    let window = find_window(PANEL)?;
    let geometry = command("xdotool", &["getwindowgeometry", "--shell", &window])?;
    if !geometry
        .lines()
        .any(|line| line == format!("WIDTH={width}"))
        || !geometry
            .lines()
            .any(|line| line == format!("HEIGHT={height}"))
    {
        return Err(format!("Expected editor panel {width}x{height}, got {geometry:?}").into());
    }
    Ok(())
}

fn no_panel() -> Result {
    command("xdotool", &["getdisplaygeometry"])?;
    let result = Process::new("timeout")
        .args(["3", "xdotool", "search", "--onlyvisible", "--name", PANEL])
        .output()?;
    if result.status.code() != Some(1) || !result.stdout.is_empty() || !result.stderr.is_empty() {
        return Err(
            format!("Editor panel remained visible or X11 search failed: {result:?}").into(),
        );
    }
    Ok(())
}

fn screenshot(label: &str) -> Result {
    command(
        "import",
        &["-window", "root", &format!("{EVIDENCE}/{label}.png")],
    )?;
    Ok(())
}

pub fn run(phase: &str) -> Result {
    if std::env::var("OPENWAVE_SMOKE_CASE").as_deref() != Ok("plugin-editor")
        || std::env::var("DISPLAY").as_deref() != Ok(":99")
    {
        return Err("Live editor acceptance requires its private X11 smoke case".into());
    }
    no_panel()?;
    match phase {
        "worker" => worker_editor(),
        "app-edit" => app_edit(),
        "app-recall" => app_recall(),
        _ => Err("Unknown live editor smoke phase".into()),
    }
}

fn worker_editor() -> Result {
    let original = format!("{EVIDENCE}/plugin-editor-request.json");
    let mut request = json!({
        "sample_rate": 48000,
        "channels": 2,
        "block_size": 4096,
        "effects": [{
            "id": ENTRY,
            "module": "/plugin-gain.so",
            "class_id": CLASS,
            "parameters": {"0": 1.0},
        }]
    });
    fs::write(&original, serde_json::to_vec_pretty(&request)?)?;
    let mut worker = Worker::start(
        &original,
        NODE,
        OWNER,
        "/work/logs/plugin-editor-worker.log",
    )?;
    wait_for("live editor fixture links", || {
        link_fixture("fixture_output", NODE)
    })?;
    let initial_route = wait_for("live editor route", || route(NODE, OWNER))?;

    let missing = worker.request(Command::Open {
        entry: "missing".into(),
    })?;
    if !matches!(missing, Reply::Error { .. }) {
        return Err(format!("Opening a missing instance returned {missing:?}").into());
    }
    worker.expect(Command::Status, Reply::Status { entry: None })?;

    let open = || Command::Open {
        entry: ENTRY.into(),
    };
    let opened = || Reply::Status {
        entry: Some(ENTRY.into()),
    };
    worker.expect(open(), Reply::Done)?;
    worker.expect(Command::Status, opened())?;
    wait_for("native editor at original size", || panel_size(320, 138))?;
    screenshot("plugin-editor-open")?;
    click_window(RESIZE)?;
    wait_for("native editor resize", || panel_size(384, 186))?;
    screenshot("plugin-editor-resized")?;
    record(NODE, &format!("{EVIDENCE}/plugin-editor-unity.f32"), UNITY)?;
    click_window(GAIN)?;
    record(
        NODE,
        &format!("{EVIDENCE}/plugin-editor-quarter.f32"),
        QUARTER,
    )?;
    screenshot("plugin-editor-after-gain")?;
    let edited_route = route(NODE, OWNER)?;
    if initial_route != edited_route {
        return Err("Native gain edit changed the live PipeWire route".into());
    }

    worker.expect(
        Command::Close {
            entry: ENTRY.into(),
        },
        Reply::Done,
    )?;
    worker.expect(Command::Status, Reply::Status { entry: None })?;
    wait_for("detached editor window", no_panel)?;
    let state = worker.capture()?;
    worker.expect(open(), Reply::Done)?;
    worker.expect(Command::Status, opened())?;
    wait_for("reopened native editor", || find_window(PANEL))?;
    screenshot("plugin-editor-reopened")?;
    worker.disconnect()?;
    wait_for("editor detach after supervisor disconnect", no_panel)?;
    if route(NODE, OWNER)? != initial_route {
        return Err("Editor disconnect changed the live PipeWire route".into());
    }
    worker.finish()?;

    let recalled = format!("{EVIDENCE}/plugin-editor-recall-request.json");
    request["effects"][0]["parameters"] = json!({});
    request["effects"][0]["state"] = serde_json::to_value(state)?;
    fs::write(&recalled, serde_json::to_vec_pretty(&request)?)?;
    let recalled_owner = "smoke-live-editor-recalled";
    let mut fresh = Worker::start(
        &recalled,
        RECALL,
        recalled_owner,
        "/work/logs/plugin-editor-recalled-worker.log",
    )?;
    wait_for("fresh worker stereo links", || {
        link_fixture("fixture_output", RECALL)
    })?;
    fresh.expect(Command::Status, Reply::Status { entry: None })?;
    record(
        RECALL,
        &format!("{EVIDENCE}/plugin-editor-recalled.f32"),
        QUARTER,
    )?;
    let recalled_route = route(RECALL, recalled_owner)?;
    if initial_route["node"] == recalled_route["node"] {
        return Err("State recall re-used the original worker node".into());
    }
    fresh.finish()?;
    fs::write(
        format!("{EVIDENCE}/plugin-editor-result.json"),
        serde_json::to_vec_pretty(&json!({
            "initial_route": initial_route,
            "edited_route": edited_route,
            "recalled_route": recalled_route,
            "missing_instance_rejected": true,
            "close_and_reopen": true,
            "disconnect_detached_editor": true,
            "resize": [[320, 138], [384, 186]],
            "expected_peaks": [UNITY, QUARTER, QUARTER],
        }))?,
    )?;
    Ok(())
}

/// The script uses Xvfb without a desktop window manager. Deliver the same
/// close ClientMessage the manager would send to the view's top-level window.
fn request_window_close() -> Result {
    let panel = find_window(PANEL)?.parse::<u32>()?;
    let mut window = x::Window::new(panel);
    let (connection, _) = xcb::Connection::connect(None)?;
    for _ in 0..8 {
        let tree = connection.wait_for_reply(connection.send_request(&x::QueryTree { window }))?;
        if tree.parent() == tree.root() && window.resource_id() != panel {
            let atom = |name| -> Result<x::Atom> {
                let reply = connection.wait_for_reply(connection.send_request(&x::InternAtom {
                    only_if_exists: true,
                    name,
                }))?;
                Ok(reply.atom())
            };
            let protocols = atom(b"WM_PROTOCOLS")?;
            let delete = atom(b"WM_DELETE_WINDOW")?;
            let advertised =
                connection.wait_for_reply(connection.send_request(&x::GetProperty {
                    delete: false,
                    window,
                    property: protocols,
                    r#type: x::ATOM_ATOM,
                    long_offset: 0,
                    long_length: 64,
                }))?;
            if advertised.format() != 32 || !advertised.value::<x::Atom>().contains(&delete) {
                return Err("The native VST3 host window did not register WM_DELETE_WINDOW".into());
            }
            let event = x::ClientMessageEvent::new(
                window,
                protocols,
                x::ClientMessageData::Data32([delete.resource_id(), 0, 0, 0, 0]),
            );
            connection.send_and_check_request(&x::SendEvent {
                propagate: false,
                destination: x::SendEventDest::Window(window),
                event_mask: x::EventMask::NO_EVENT,
                event: &event,
            })?;
            return Ok(());
        }
        if tree.parent().is_none() {
            break;
        }
        window = tree.parent();
    }
    Err("Could not locate the native VST3 top-level window".into())
}

fn app_route() -> Result<Value> {
    let graph = graph()?;
    let worker = node(&graph, APP_WORKER)?;
    let input = node(&graph, "openwave_src_music")?;
    let owner = worker["info"]["props"]["openwave.owner"]
        .as_str()
        .filter(|owner| owner.len() == 32 && owner.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("App worker does not have a generation owner")?;

    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for link in &graph {
        if link["type"] != "PipeWire:Interface:Link" {
            continue;
        }
        let info = &link["info"];
        let edges =
            if info["input-node-id"] == worker["id"] && info["output-node-id"] == input["id"] {
                &mut inputs
            } else if info["output-node-id"] == worker["id"] {
                &mut outputs
            } else {
                continue;
            };
        edges.push(
            info["props"]["object.serial"]
                .as_u64()
                .ok_or("App worker link lacks a serial")?,
        );
    }
    if inputs.len() != 2 || outputs.len() < 2 {
        return Err(
            format!("App worker route incomplete: inputs={inputs:?}, outputs={outputs:?}").into(),
        );
    }
    inputs.sort_unstable();
    outputs.sort_unstable();
    Ok(json!({
        "node": identity(&graph, APP_WORKER)?,
        "owner": owner,
        "input": identity(&graph, "openwave_src_music")?,
        "input_links": inputs,
        "output_links": outputs,
    }))
}

fn running_app_entry() -> Result<PluginEntry> {
    let snapshot = state("snapshot")?;
    let source = snapshot["sources"]
        .as_array()
        .and_then(|sources| sources.iter().find(|source| source["id"] == "music"))
        .ok_or("Installed app did not expose its Music source")?;
    let entries = source["plugins"]
        .as_array()
        .filter(|entries| entries.len() == 1)
        .ok_or("Expected one installed Music plugin")?;
    let entry: PluginEntry = serde_json::from_value(entries[0].clone())?;
    if entry.id != "gain"
        || entry.bypassed
        || !entry.class_id.eq_ignore_ascii_case(CLASS)
        || entry.module != std::path::Path::new("/plugin-gain.so")
    {
        return Err("Unexpected installed Music plugin instance".into());
    }
    Ok(entry)
}

fn app_entry_saved() -> Result<PluginEntry> {
    let running = running_app_entry()?;
    if !running.parameters.is_empty()
        || !running.state.as_ref().is_some_and(|snapshot| {
            snapshot.uid.eq_ignore_ascii_case(CLASS) && !snapshot.state.is_empty()
        })
    {
        return Err("The installed controller has not published the editor state".into());
    }
    let saved: Value = serde_json::from_slice(&fs::read(SOURCES)?)?;
    let saved: PluginEntry = serde_json::from_value(saved["music"]["plugins"][0].clone())?;
    if saved != running {
        return Err("Saved Music plugin differed from the running app state".into());
    }
    Ok(saved)
}

fn app_edit() -> Result {
    let entry = running_app_entry()?;
    if entry.parameters.get(&0) != Some(&0.25) || entry.state.is_some() {
        return Err("The installed app did not start with the preseeded quarter gain".into());
    }
    record(
        APP_CAPTURE,
        &format!("{EVIDENCE}/plugin-editor-app-before.f32"),
        APP_QUARTER,
    )?;
    let initial = wait_for("the installed app's live plugin routing", app_route)?;

    // GTK exposes both the MenuButton and its focusable toggle by the same
    // label. Activate the toggle with the normal focused keyboard gesture.
    ui("click", "Effects: Music", Some("toggle button"))?;
    ui("click", "VST3 plugins…", Some("push button"))?;
    ui(
        "click",
        "Open live editor: plugin-gain.so",
        Some("push button"),
    )?;
    wait_for("the native editor opened by GTK", || panel_size(320, 138))?;
    click_window(GAIN)?;
    screenshot("plugin-editor-app-open")?;
    record(
        APP_CAPTURE,
        &format!("{EVIDENCE}/plugin-editor-app-live.f32"),
        APP_UNITY,
    )?;
    if running_app_entry()? != entry || app_route()? != initial {
        return Err(
            "The native gain edit replaced the worker, route or saved state before close".into(),
        );
    }
    request_window_close()?;
    wait_for("WM close of the installed app's native editor", no_panel)?;
    let saved = wait_for(
        "persisted native editor state in the installed app",
        app_entry_saved,
    )?;
    record(
        APP_CAPTURE,
        &format!("{EVIDENCE}/plugin-editor-app-closed.f32"),
        APP_UNITY,
    )?;
    let committed = app_route()?;
    if committed != initial {
        return Err("Saving the edited plugin changed the app worker or its links".into());
    }
    fs::write(
        format!("{EVIDENCE}/plugin-editor-app-commit.json"),
        serde_json::to_vec_pretty(&json!({
            "initial_route": initial,
            "committed_route": committed,
            "saved_entry": saved,
            "native_gtk_and_x11": true,
            "wm_delete_window": true,
            "expected_peaks": [APP_QUARTER, APP_UNITY, APP_UNITY],
        }))?,
    )?;
    Ok(())
}

fn app_recall() -> Result {
    let previous: Value = serde_json::from_slice(&fs::read(format!(
        "{EVIDENCE}/plugin-editor-app-commit.json"
    ))?)?;
    let saved = app_entry_saved()?;
    if serde_json::to_value(saved)? != previous["saved_entry"] {
        return Err("The fresh application loaded different plugin state".into());
    }
    record(
        APP_CAPTURE,
        &format!("{EVIDENCE}/plugin-editor-app-recalled.f32"),
        APP_UNITY,
    )?;
    let recalled = app_route()?;
    if recalled["node"] == previous["committed_route"]["node"]
        || recalled["owner"] == previous["committed_route"]["owner"]
    {
        return Err("The fresh application reused the previous plugin worker".into());
    }
    fs::write(
        format!("{EVIDENCE}/plugin-editor-app-recall.json"),
        serde_json::to_vec_pretty(&json!({
            "route": recalled,
            "recalled_saved_entry": true,
            "expected_peak": APP_UNITY,
        }))?,
    )?;
    Ok(())
}

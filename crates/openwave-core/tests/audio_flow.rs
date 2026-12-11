use std::{collections::HashSet, sync::Arc, time::Instant};

use openwave_core::{
    audio_flow::{
        AudioFlowGraph, FlowIssueKind, FlowSelection, FlowStatus, InputId, InputKind, OutputKind,
    },
    effects::FxSettings,
    model::*,
    profiles::ProfileId,
    protocol::{DeviceInfo, DeviceState, KnobMode},
    routing::source_sink_name,
    soundboard::library::Library,
};
use serde_json::Map;

fn mk2_unit(serial: &str, monitor_mix: u16, hw_muted: bool) -> UnitSnapshot {
    UnitSnapshot {
        id: UnitId {
            profile: ProfileId::WaveXlrMk2,
            bus: 1,
            address: 5,
            incarnation: 1,
        },
        info: DeviceInfo {
            serial: serial.into(),
            firmware: "1.0.15".into(),
            api: "1.0".into(),
        },
        state: Observation::Known(DeviceState {
            hardware_status: None,
            hardware_meters: None,
            hardware_led: None,
            usb_capture_tap: None,
            gain_raw: 30,
            muted: hw_muted,
            hp_volume_db: -12.0,
            headphone_muted: Some(false),
            monitor_linear: Some(false),
            monitor_effects: Some(true),
            phantom: Some(false),
            low_impedance: Some(false),
            low_cut: Some(true),
            expander: Some(false),
            voice_tune: Some(false),
            voice_tune_strength: None,
            hardware_clipguard: Some(true),
            hardware_gain_lock: None,
            hardware_dynamics: None,
            hardware_eq: None,
            compressor: Some(true),
            monitor_mix: Some(monitor_mix),
            knob_mode: KnobMode::Gain,
        }),
        desired_mute: None,
        input_peak: 0.0,
        output_peak: 0.0,
        errors: vec![],
    }
}

fn capture_node(node_name: &str, serial: Option<&str>) -> CaptureSnapshot {
    let mut properties = Map::new();
    if let Some(serial) = serial {
        properties.insert("device.serial".into(), serial.into());
    }
    CaptureSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: node_name.into(),
        },
        node_id: 10,
        node_name: node_name.into(),
        name: node_name.into(),
        muted: Observation::Known(false),
        channels: Some(2),
        properties,
    }
}

fn output_node(node_name: &str, name: &str, serial: Option<&str>, is_wave: bool) -> OutputSnapshot {
    let mut properties = Map::new();
    if let Some(serial) = serial {
        properties.insert("device.serial".into(), serial.into());
    }
    OutputSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: node_name.into(),
        },
        node_id: 20,
        node_name: node_name.into(),
        name: name.into(),
        priority: 1,
        is_wave,
        volume: 1.0,
        muted: false,
        properties,
    }
}

fn app_stream(node_id: u32, app_name: &str, sink: Option<String>) -> StreamSnapshot {
    StreamSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: (node_id + 100).to_string(),
        },
        node_id,
        node_name: format!("fixture-stream-{node_id}"),
        app_name: app_name.into(),
        binary: String::new(),
        sink,
        pulse_index: Some(node_id),
    }
}

fn send_at_unity(desired: &mut DesiredState, source: &SourceId, mix: &MixId) {
    desired.matrix.cells.insert(
        format!("{source}.{mix}"),
        LevelState {
            volume: 1.0,
            muted: false,
            ..Default::default()
        },
    );
}

#[test]
fn traces_sources_mixes_outputs_and_explains_mutes_and_missing_outputs() {
    let mut snapshot = AppSnapshot::default();
    let mic = SourceId::new("mic").unwrap();
    let music = SourceId::new("music").unwrap();
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();

    let mut mic_src = Source::new("Wave Mic".into(), SourceKind::Device);
    mic_src.id = mic.clone();
    mic_src.node_name = "alsa_input.mk2".into();
    mic_src.fx = Some(FxSettings {
        lowcut: 80,
        clipguard: true,
        ..FxSettings::default()
    });

    let mut music_src = Source::new("Music".into(), SourceKind::App);
    music_src.id = music.clone();
    music_src.muted = true;
    music_src.match_app_names = vec!["Player".into()];

    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired.sources.insert(mic.clone(), mic_src);
    desired.sources.insert(music.clone(), music_src);
    desired.matrix.cells.insert(
        format!("{mic}.{personal}"),
        LevelState {
            volume: 0.8,
            muted: false,
            ..LevelState::default()
        },
    );
    desired.matrix.cells.insert(
        format!("{mic}.{record}"),
        LevelState {
            volume: 0.75,
            muted: true,
            ..LevelState::default()
        },
    );
    desired.matrix.cells.insert(
        format!("{music}.{personal}"),
        LevelState {
            volume: 0.5,
            muted: false,
            ..LevelState::default()
        },
    );
    desired
        .matrix
        .outputs
        .insert(personal.clone(), "speakers".into());
    desired
        .matrix
        .outputs
        .insert(record.clone(), "missing-dac".into());

    snapshot.captures = Arc::new(vec![capture_node("alsa_input.mk2", Some("MK2-001"))]);
    snapshot.outputs = Arc::new(vec![output_node(
        "speakers",
        "Studio Speakers",
        None,
        false,
    )]);
    snapshot.units = Arc::new(vec![mk2_unit("MK2-001", 0, false)]);

    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(graph.double_monitoring_warnings.is_empty());

    let mic_flow = graph.sources.iter().find(|s| s.id == mic).unwrap();
    assert_eq!(mic_flow.status, FlowStatus::Active);
    assert!(
        mic_flow
            .processing
            .iter()
            .any(|item| item.contains("Low cut 80 Hz"))
    );
    assert!(
        mic_flow
            .processing
            .iter()
            .any(|item| item.contains("Device DSP: Low cut, Compressor, Hardware Clipguard"))
    );

    let music_flow = graph.sources.iter().find(|s| s.id == music).unwrap();
    assert_eq!(music_flow.status, FlowStatus::Muted);
    assert!(
        music_flow
            .issues
            .iter()
            .any(|issue| issue.contains("No active audio stream"))
    );

    let mic_to_record = graph
        .sends
        .iter()
        .find(|s| s.source == mic && s.mix == record)
        .unwrap();
    assert_eq!(mic_to_record.status, FlowStatus::Muted);
    assert!(!mic_to_record.passing_audio);
    assert!(mic_to_record.explanation.contains("muted"));

    let record_out = graph.outputs.iter().find(|out| out.mix == record).unwrap();
    assert_eq!(record_out.status, FlowStatus::Warning);
    assert!(record_out.explanation.contains("disconnected"));
    let target = FlowSelection::Output(record, "missing-dac".into());
    assert!(
        graph.issues.iter().any(|issue| {
            issue.target == target && issue.kind == FlowIssueKind::OutputUnavailable
        })
    );

    let trace = graph.trace(&FlowSelection::Source(mic.clone()));
    assert!(trace.highlighted_sources.contains(&mic));
    assert!(trace.highlighted_mixes.contains(&personal));
    assert!(
        trace
            .highlighted_outputs
            .contains(&(personal, "speakers".into()))
    );
    assert!(trace.steps.iter().any(|step| step.contains("80%")));
}

#[test]
fn detects_double_monitoring_only_when_hw_direct_and_sw_monitoring_coincide() {
    let mut snapshot = AppSnapshot::default();
    let mic = SourceId::new("mic").unwrap();
    let personal = MixId::new("personal").unwrap();

    let mut mic_src = Source::new("Wave XLR MK.2".into(), SourceKind::Device);
    mic_src.id = mic.clone();
    mic_src.node_name = "alsa_input.mk2".into();

    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired.sources.insert(mic.clone(), mic_src);
    desired.matrix.cells.insert(
        format!("{mic}.{personal}"),
        LevelState {
            volume: 1.0,
            muted: false,
            ..LevelState::default()
        },
    );
    desired
        .matrix
        .outputs
        .insert(personal.clone(), "alsa_output.mk2".into());

    snapshot.captures = Arc::new(vec![capture_node("alsa_input.mk2", Some("MK2-123"))]);
    snapshot.outputs = Arc::new(vec![output_node(
        "alsa_output.mk2",
        "Wave XLR MK.2 Headphones",
        Some("MK2-123"),
        true,
    )]);

    // Hardware monitor_mix > 0 (100 = 50% mic / 50% PC) + active send to MK.2 headphones => warns.
    snapshot.units = Arc::new(vec![mk2_unit("MK2-123", 100, false)]);
    let active = AudioFlowGraph::analyze(&snapshot);
    assert_eq!(active.double_monitoring_warnings.len(), 1);
    assert!(active.double_monitoring_warnings[0].contains("Double monitoring"));
    let trace = active.trace(&FlowSelection::Output(
        personal.clone(),
        "alsa_output.mk2".into(),
    ));
    assert!(
        trace
            .steps
            .iter()
            .any(|step| step.contains("Double monitoring"))
    );
    assert!(active.issues.iter().any(|issue| {
        issue.target == FlowSelection::Output(personal.clone(), "alsa_output.mk2".into())
            && issue.kind == FlowIssueKind::DoubleMonitoring
    }));

    // Turning hardware Monitor Mix to 100% PC (raw 0 on the MK.2) clears the warning.
    snapshot.units = Arc::new(vec![mk2_unit("MK2-123", 0, false)]);
    let pc_only = AudioFlowGraph::analyze(&snapshot);
    assert!(pc_only.double_monitoring_warnings.is_empty());

    // Muting the send also prevents double monitoring even with monitor_mix = 100.
    snapshot.units = Arc::new(vec![mk2_unit("MK2-123", 100, false)]);
    Arc::make_mut(&mut snapshot.desired).matrix.cells.insert(
        format!("{mic}.{personal}"),
        LevelState {
            volume: 1.0,
            muted: true,
            ..LevelState::default()
        },
    );
    let muted_send = AudioFlowGraph::analyze(&snapshot);
    assert!(muted_send.double_monitoring_warnings.is_empty());
}

#[test]
fn diagnoses_unrouted_channels_and_traces_capture_or_master_mutes() {
    let mut snapshot = AppSnapshot::default();
    let device = SourceId::new("mic").unwrap();
    let app = SourceId::new("music").unwrap();
    let mix = MixId::new("personal").unwrap();
    let mut source = Source::new("Wave Mic".into(), SourceKind::Device);
    source.id = device.clone();
    source.node_name = "alsa_input.mk2".into();
    let mut idle = Source::new("Music".into(), SourceKind::App);
    idle.id = app.clone();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired.sources.insert(device.clone(), source);
    desired.sources.insert(app.clone(), idle);
    desired
        .matrix
        .outputs
        .insert(mix.clone(), "speakers".into());
    snapshot.captures = Arc::new(vec![capture_node("alsa_input.mk2", None)]);
    snapshot.outputs = Arc::new(vec![output_node("speakers", "Speakers", None, false)]);
    let device_target = FlowSelection::Source(device.clone());
    let mix_target = FlowSelection::Mix(mix.clone());
    let has_issue = |graph: &AudioFlowGraph, target: &FlowSelection, kind| {
        graph
            .issues
            .iter()
            .any(|issue| &issue.target == target && issue.kind == kind)
    };

    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(has_issue(
        &graph,
        &device_target,
        FlowIssueKind::SourceUnrouted
    ));
    // Like Wave Link, an idle channel in no mix is reported as well.
    assert!(has_issue(
        &graph,
        &FlowSelection::Source(app.clone()),
        FlowIssueKind::SourceUnrouted
    ));
    assert!(
        graph
            .trace(&device_target)
            .steps
            .iter()
            .any(|step| step.contains("in no mix"))
    );

    // Applying a send previews the new routing, even before the committed matrix changes.
    Arc::make_mut(&mut snapshot.pending_cells).insert(
        format!("{device}.{mix}"),
        LevelState {
            volume: 0.6,
            muted: false,
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snapshot.captures)[0].muted = Observation::Known(true);
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(!has_issue(
        &graph,
        &device_target,
        FlowIssueKind::SourceUnrouted
    ));
    assert!(has_issue(&graph, &device_target, FlowIssueKind::InputMuted));
    let send = graph
        .sends
        .iter()
        .find(|send| send.source == device && send.mix == mix)
        .unwrap();
    assert_eq!(send.status, FlowStatus::Muted);
    assert!(!send.passing_audio);

    Arc::make_mut(&mut snapshot.captures)[0].muted = Observation::Known(false);
    Arc::make_mut(&mut snapshot.desired).matrix.volumes.insert(
        mix.clone(),
        LevelState {
            volume: 1.0,
            muted: true,
            ..Default::default()
        },
    );
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(!has_issue(
        &graph,
        &device_target,
        FlowIssueKind::InputMuted
    ));
    assert!(has_issue(&graph, &mix_target, FlowIssueKind::MixMuted));

    // A muted send stays routed and is reported as muted in that mix.
    Arc::make_mut(&mut snapshot.pending_cells).insert(
        format!("{device}.{mix}"),
        LevelState {
            volume: 0.6,
            muted: true,
            ..Default::default()
        },
    );
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(has_issue(&graph, &device_target, FlowIssueKind::SendMuted));
    assert!(!has_issue(
        &graph,
        &device_target,
        FlowIssueKind::SourceUnrouted
    ));
    Arc::make_mut(&mut snapshot.pending_cells).insert(
        format!("{device}.{mix}"),
        LevelState {
            volume: 0.6,
            muted: false,
            ..Default::default()
        },
    );
    let output = graph
        .outputs
        .iter()
        .find(|output| output.mix == mix)
        .unwrap();
    assert_eq!(output.status, FlowStatus::Muted);
    assert!(output.explanation.contains("master is muted"));
}

#[test]
fn application_inputs_trace_only_observed_streams_into_the_winning_channel() {
    let mut snapshot = AppSnapshot::default();
    let music = SourceId::new("music").unwrap();
    let other = SourceId::new("other").unwrap();
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    // Both channels match Player. Insert the loser first to exercise claim precedence.
    for (id, label) in [(&other, "Other channel"), (&music, "Music channel")] {
        let mut source = Source::new(label.into(), SourceKind::App);
        source.id = id.clone();
        source.match_app_names = vec!["Player".into()];
        desired.sources.insert(id.clone(), source);
    }
    send_at_unity(desired, &music, &personal);
    send_at_unity(desired, &other, &record);
    desired.matrix.cells.insert(
        format!("{music}.{record}"),
        LevelState {
            volume: 0.0,
            muted: false,
            ..Default::default()
        },
    );
    desired
        .matrix
        .outputs
        .insert(personal.clone(), "speakers".into());
    snapshot.outputs = Arc::new(vec![output_node("speakers", "Speakers", None, false)]);
    snapshot.streams = Arc::new(vec![
        app_stream(30, "Player", Some(source_sink_name(&music))),
        app_stream(31, "Player", Some(source_sink_name(&music))),
        app_stream(32, "Player", Some(source_sink_name(&other))),
        app_stream(33, "Browser", Some("speakers".into())),
    ]);
    let [first, sibling, pending, unassigned] =
        std::array::from_fn(|index| InputId::Application(snapshot.streams[index].identity.clone()));
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert_eq!(graph.inputs.len(), 4);
    let input = |id: &InputId| graph.inputs.iter().find(|row| row.id == *id).unwrap();
    for (id, observed) in [(&first, true), (&sibling, true), (&pending, false)] {
        let row = input(id);
        assert_eq!(row.name, "Player");
        assert_eq!(row.kind, InputKind::Application);
        assert_eq!(row.channels.len(), 1);
        assert_eq!(row.channels[0].id, music);
        assert_eq!(row.channels[0].name, "Music channel");
        assert_eq!(row.channels[0].observed, observed);
    }

    let speaker_path = FlowSelection::Output(personal.clone(), "speakers".into());
    let trace = graph.trace(&FlowSelection::Input(first.clone()));
    assert_eq!(trace.highlighted_inputs, HashSet::from([first.clone()]));
    assert_eq!(trace.highlighted_sources, HashSet::from([music.clone()]));
    assert_eq!(trace.highlighted_mixes, HashSet::from([personal.clone()]));
    assert_eq!(
        trace.highlighted_outputs,
        HashSet::from([(personal.clone(), "speakers".into())])
    );
    for selection in [
        FlowSelection::Source(music.clone()),
        FlowSelection::Mix(personal),
        speaker_path,
    ] {
        assert_eq!(
            graph.trace(&selection).highlighted_inputs,
            HashSet::from([first.clone(), sibling.clone()])
        );
    }
    assert!(
        graph
            .trace(&FlowSelection::Mix(record))
            .highlighted_inputs
            .is_empty()
    );

    assert!(input(&unassigned).channels.is_empty());
    let pending_trace = graph.trace(&FlowSelection::Input(pending.clone()));
    assert!(
        pending_trace.summary.contains("Music channel")
            || pending_trace
                .steps
                .iter()
                .any(|step| step.contains("Music channel"))
    );
    for id in [pending, unassigned] {
        let trace = graph.trace(&FlowSelection::Input(id.clone()));
        assert_eq!(trace.highlighted_inputs, HashSet::from([id]));
        assert!(trace.highlighted_sources.is_empty());
        assert!(trace.highlighted_sends.is_empty());
        assert!(trace.highlighted_mixes.is_empty());
        assert!(trace.highlighted_outputs.is_empty());
    }

    for stream in Arc::make_mut(&mut snapshot.streams) {
        stream.identity.server_cookie += 1;
    }
    let graph = AudioFlowGraph::analyze(&snapshot);
    let stale = graph.trace(&FlowSelection::Input(first));
    assert!(stale.highlighted_inputs.is_empty());
    assert!(stale.highlighted_sources.is_empty());
    assert!(stale.highlighted_mixes.is_empty());
    assert!(stale.highlighted_outputs.is_empty());
    let current = InputId::Application(snapshot.streams[0].identity.clone());
    let trace = graph.trace(&FlowSelection::Input(current.clone()));
    assert_eq!(trace.highlighted_inputs, HashSet::from([current]));
    assert_eq!(trace.highlighted_sources, HashSet::from([music]));
}

#[test]
fn one_system_muted_capture_can_trace_multiple_configured_channels() {
    let mut snapshot = AppSnapshot::default();
    let voice = SourceId::new("voice").unwrap();
    let backup = SourceId::new("backup").unwrap();
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();
    let mut capture = capture_node("alsa_input.mk2", Some("MK2-001"));
    capture.muted = Observation::Known(true);
    let capture_id = InputId::Capture(capture.identity.clone());
    let mut unused = capture_node("alsa_input.line", None);
    unused.node_id = 11;
    let unused_id = InputId::Capture(unused.identity.clone());
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    for (id, label) in [(&voice, "Voice"), (&backup, "Backup")] {
        let mut source = Source::new(label.into(), SourceKind::Device);
        source.id = id.clone();
        source.node_name = capture.node_name.clone();
        desired.sources.insert(id.clone(), source);
    }
    send_at_unity(desired, &voice, &personal);
    send_at_unity(desired, &backup, &record);
    desired
        .matrix
        .outputs
        .insert(personal.clone(), "speakers".into());
    desired
        .matrix
        .outputs
        .insert(record.clone(), "headphones".into());
    snapshot.captures = Arc::new(vec![capture, unused]);
    snapshot.outputs = Arc::new(vec![
        output_node("speakers", "Speakers", None, false),
        output_node("headphones", "Headphones", None, false),
    ]);

    let graph = AudioFlowGraph::analyze(&snapshot);
    let input = graph
        .inputs
        .iter()
        .find(|row| row.id == capture_id)
        .unwrap();
    assert_eq!(input.kind, InputKind::Capture);
    assert_eq!(input.status, FlowStatus::Muted);
    assert_eq!(
        input
            .channels
            .iter()
            .map(|channel| (channel.id.clone(), channel.observed))
            .collect::<HashSet<_>>(),
        HashSet::from([(voice.clone(), true), (backup.clone(), true)])
    );
    let trace = graph.trace(&FlowSelection::Input(capture_id.clone()));
    assert_eq!(
        trace.highlighted_inputs,
        HashSet::from([capture_id.clone()])
    );
    assert_eq!(
        trace.highlighted_sources,
        HashSet::from([voice.clone(), backup])
    );
    assert_eq!(
        trace.highlighted_mixes,
        HashSet::from([personal.clone(), record.clone()])
    );
    assert_eq!(
        trace.highlighted_outputs,
        HashSet::from([
            (personal.clone(), "speakers".into()),
            (record, "headphones".into()),
        ])
    );
    let voice_selection = FlowSelection::Source(voice);
    assert!(graph.issues.iter().any(|issue| {
        issue.target == voice_selection && issue.kind == FlowIssueKind::InputMuted
    }));
    assert_eq!(
        graph
            .trace(&FlowSelection::Output(personal, "speakers".into()))
            .highlighted_inputs,
        HashSet::from([capture_id])
    );
    let unused = graph.trace(&FlowSelection::Input(unused_id));
    assert!(unused.highlighted_sources.is_empty());
    assert!(unused.highlighted_mixes.is_empty());
}

#[test]
fn duplicate_capture_node_names_never_supply_an_observed_route() {
    let mut snapshot = AppSnapshot::default();
    let mic = SourceId::new("mic").unwrap();
    let personal = MixId::new("personal").unwrap();
    let first = capture_node("shared-mic", Some("MK2-001"));
    let mut second = capture_node("shared-mic", Some("MK2-002"));
    second.node_id = 11;
    second.identity.object_serial = "another-capture".into();
    second.muted = Observation::Known(true);
    snapshot.captures = Arc::new(vec![first, second]);

    let mut source = Source::new("Voice".into(), SourceKind::Device);
    source.id = mic.clone();
    source.node_name = "shared-mic".into();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired.sources.insert(mic.clone(), source);
    send_at_unity(desired, &mic, &personal);

    let graph = AudioFlowGraph::analyze(&snapshot);
    let channel = FlowSelection::Source(mic);
    assert!(
        graph.issues.iter().any(|issue| {
            issue.target == channel && issue.kind == FlowIssueKind::AmbiguousInput
        })
    );
    assert!(graph.trace(&channel).highlighted_inputs.is_empty());
    assert_eq!(graph.inputs.len(), 2);
    for capture in snapshot.captures.iter() {
        let id = InputId::Capture(capture.identity.clone());
        let input = graph.inputs.iter().find(|row| row.id == id).unwrap();
        assert!(input.channels.is_empty());
        let trace = graph.trace(&FlowSelection::Input(id));
        assert!(trace.highlighted_sources.is_empty());
        assert!(trace.highlighted_mixes.is_empty());
    }
    assert!(
        graph
            .trace(&FlowSelection::Mix(personal))
            .highlighted_inputs
            .is_empty()
    );
    assert!(graph.sends.iter().all(|send| !send.passing_audio));
}

#[test]
fn generated_inputs_require_current_soundboard_and_wavecast_routing_witnesses() {
    let mut snapshot = AppSnapshot::default();
    let board_channel = SourceId::new("soundboard").unwrap();
    let receive_channel = SourceId::new("remote").unwrap();
    let personal = MixId::new("personal").unwrap();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    let mut board = Source::new("Soundboard channel".into(), SourceKind::App);
    board.id = board_channel.clone();
    desired.sources.insert(board.id.clone(), board);
    let mut receive = Source::wavecast_input("Receive channel".into());
    receive.id = receive_channel.clone();
    desired.sources.insert(receive.id.clone(), receive);
    send_at_unity(desired, &board_channel, &personal);
    send_at_unity(desired, &receive_channel, &personal);
    let board_witness = NodeIdentity {
        server_cookie: 1,
        object_serial: "200".into(),
    };
    let receive_witness = NodeIdentity {
        server_cookie: 1,
        object_serial: "201".into(),
    };
    snapshot.soundboard = Observation::Known(Arc::new(Library {
        output_source: Some(board_channel.clone()),
        ..Default::default()
    }));
    snapshot.soundboard_output = Some(board_witness.clone());
    snapshot.wavecast_routes = Some(Arc::new(WaveCastRoutes {
        observed_at: Instant::now(),
        publications: Default::default(),
        inputs: [(receive_channel.clone(), receive_witness.clone())]
            .into_iter()
            .collect(),
    }));
    let board_id = InputId::Soundboard(board_witness);
    let wavecast_id = InputId::WaveCast(receive_witness);

    let graph = AudioFlowGraph::analyze(&snapshot);
    for (id, kind, expected) in [
        (&board_id, InputKind::Soundboard, &board_channel),
        (&wavecast_id, InputKind::WaveCast, &receive_channel),
    ] {
        let input = graph.inputs.iter().find(|row| row.id == *id).unwrap();
        assert_eq!(input.kind, kind);
        assert_eq!(input.status, FlowStatus::Idle);
        assert_eq!(input.channels.len(), 1);
        assert_eq!(input.channels[0].id, *expected);
        assert!(input.channels[0].observed);
        let trace = graph.trace(&FlowSelection::Input(id.clone()));
        assert_eq!(trace.highlighted_inputs, HashSet::from([id.clone()]));
        assert_eq!(trace.highlighted_sources, HashSet::from([expected.clone()]));
        assert_eq!(trace.highlighted_mixes, HashSet::from([personal.clone()]));
    }
    let mix = FlowSelection::Mix(personal);
    assert_eq!(
        graph.trace(&mix).highlighted_inputs,
        HashSet::from([board_id, wavecast_id])
    );

    // Both configured channels persist when their backend routing observations expire.
    snapshot.soundboard_output = None;
    snapshot.wavecast_routes = None;
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(graph.trace(&mix).highlighted_inputs.is_empty());
}

#[test]
fn recording_output_traces_the_mix_without_monitoring_and_keeps_its_identity() {
    let mut snapshot = AppSnapshot::default();
    let music = SourceId::new("music").unwrap();
    let record = MixId::new("record").unwrap();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    let mut source = Source::new("Music".into(), SourceKind::App);
    source.id = music.clone();
    source.match_app_names = vec!["Player".into()];
    desired.sources.insert(music.clone(), source);
    desired.matrix.outputs.insert(record.clone(), "none".into());
    send_at_unity(desired, &music, &record);
    snapshot.streams = Arc::new(vec![app_stream(
        30,
        "Player",
        Some(source_sink_name(&music)),
    )]);
    let client = RecordingClient {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: "42".into(),
        },
        name: "Recorder".into(),
    };
    Arc::make_mut(&mut snapshot.recording_clients).insert(record.clone(), vec![client.clone()]);
    let analyze = |snapshot: &AppSnapshot| AudioFlowGraph::analyze(snapshot);
    assert!(
        !analyze(&snapshot)
            .outputs
            .iter()
            .any(|out| matches!(out.kind, OutputKind::Recording { .. }))
    );

    snapshot.wavecast_routes = Some(Arc::new(WaveCastRoutes {
        observed_at: Instant::now(),
        publications: [(
            record.clone(),
            NodeIdentity {
                server_cookie: 1,
                object_serial: "41".into(),
            },
        )]
        .into_iter()
        .collect(),
        inputs: Default::default(),
    }));
    let graph = analyze(&snapshot);
    let outputs = graph
        .outputs
        .iter()
        .filter(|output| output.mix == record)
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 1);
    let recording = outputs[0];
    assert_eq!(
        recording.kind,
        OutputKind::Recording {
            clients: vec![client]
        }
    );
    assert_eq!(recording.status, FlowStatus::Active);
    let selection = FlowSelection::Output(record.clone(), recording.choice.clone());
    let trace = graph.trace(&selection);
    assert_eq!(trace.highlighted_sources, HashSet::from([music]));
    assert_eq!(
        trace.highlighted_inputs,
        HashSet::from([InputId::Application(snapshot.streams[0].identity.clone())])
    );
    assert!(
        trace
            .steps
            .iter()
            .any(|step| step.contains("Connected apps: Recorder"))
    );

    snapshot.recording_clients = Arc::default();
    let graph = analyze(&snapshot);
    let recording = graph
        .outputs
        .iter()
        .find(|output| output.mix == record)
        .unwrap();
    assert_eq!(recording.kind, OutputKind::Recording { clients: vec![] });
    assert!(
        graph
            .trace(&selection)
            .steps
            .iter()
            .any(|step| step.contains("No connected apps"))
    );
    Arc::make_mut(snapshot.wavecast_routes.as_mut().unwrap())
        .publications
        .get_mut(&record)
        .unwrap()
        .server_cookie += 1;
    assert!(
        analyze(&snapshot)
            .trace(&selection)
            .highlighted_outputs
            .is_empty()
    );
}

#[test]
fn a_muted_output_device_is_reported() {
    let mut snapshot = AppSnapshot::default();
    let mix = MixId::new("personal").unwrap();
    let desired = Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired
        .matrix
        .outputs
        .insert(mix.clone(), "speakers".into());
    let mut speakers = output_node("speakers", "Speakers", None, false);
    speakers.muted = true;
    snapshot.outputs = Arc::new(vec![speakers]);
    let graph = AudioFlowGraph::analyze(&snapshot);
    assert!(graph.issues.iter().any(|issue| {
        issue.kind == FlowIssueKind::OutputMuted
            && issue.target == FlowSelection::Output(mix.clone(), "speakers".into())
    }));
}

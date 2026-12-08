use std::sync::Arc;

use openwave_core::{
    audio_flow::{AudioFlowGraph, FlowIssueKind, FlowSelection, FlowStatus},
    effects::FxSettings,
    model::*,
    profiles::ProfileId,
    protocol::{DeviceInfo, DeviceState, KnobMode},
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
        properties,
    }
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
    snapshot.units = Arc::new(vec![mk2_unit("MK2-001", 200, false)]);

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

    // Hardware monitor_mix < 200 (100 = 50% mic / 50% PC) + active send to MK.2 headphones => warns.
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

    // Turning hardware Monitor Mix to 100% PC (200) clears the double-monitoring warning.
    snapshot.units = Arc::new(vec![mk2_unit("MK2-123", 200, false)]);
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
    assert!(
        !graph
            .issues
            .iter()
            .any(|issue| issue.target == FlowSelection::Source(app.clone()))
    );
    assert!(
        graph
            .trace(&device_target)
            .steps
            .iter()
            .any(|step| step.contains("No enabled send"))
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
    let output = graph
        .outputs
        .iter()
        .find(|output| output.mix == mix)
        .unwrap();
    assert_eq!(output.status, FlowStatus::Muted);
    assert!(output.explanation.contains("master is muted"));
}

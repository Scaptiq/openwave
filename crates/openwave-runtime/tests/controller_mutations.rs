use indexmap::IndexMap;
use openwave_core::{
    model::*,
    profiles::ProfileId,
    protocol::{ConfigBuffer, DeviceInfo},
};
use openwave_runtime::{
    controller::*,
    mixer::MixerObservation,
    uninstall::{UninstallPlan, UninstallResult},
    wavecast::remote::{MixerRequest, WaveCastLoopProtection},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

struct FixtureBackend {
    identity: PathBuf,
    commands: mpsc::Sender<BackendCommand>,
    events: mpsc::Receiver<BackendEvent>,
    activation: Option<mpsc::Receiver<Result<()>>>,
    shutdown: Option<mpsc::Receiver<std::result::Result<(), ShutdownError>>>,
}
impl Backend for FixtureBackend {
    fn identity(&self) -> &Path {
        &self.identity
    }
    fn dispatch(&mut self, command: BackendCommand) -> Result<()> {
        let activating = matches!(command, BackendCommand::Activate);
        self.commands
            .send(command)
            .map_err(|_| OperationError::unavailable("fixture closed"))?;
        if activating && let Some(results) = &self.activation {
            return results
                .recv_timeout(Duration::from_secs(5))
                .expect("activation response deadline");
        }
        Ok(())
    }
    fn next_event(&mut self) -> Option<BackendEvent> {
        self.events.try_recv().ok()
    }
    fn shutdown(&mut self) -> std::result::Result<(), ShutdownError> {
        self.shutdown.as_ref().map_or(Ok(()), |results| {
            results
                .recv_timeout(Duration::from_secs(5))
                .expect("shutdown response deadline")
        })
    }
    fn prepare_removal(&mut self, _: &UninstallPlan, _: bool) -> Result<()> {
        Err(OperationError::unavailable("fixture forbids removal"))
    }
    fn remove(&mut self, _: &UninstallPlan, _: bool) -> Result<UninstallResult> {
        Err(OperationError::unavailable("fixture forbids removal"))
    }
}
struct Rig {
    root: tempfile::TempDir,
    handle: RuntimeHandle,
    incoming: mpsc::Sender<BackendEvent>,
    commands: mpsc::Receiver<BackendCommand>,
    completed: mpsc::Receiver<(CommandId, CommandOutcome)>,
    saved: HashMap<CommandId, CommandOutcome>,
    pump: Option<thread::JoinHandle<()>>,
    shutdown_finished: mpsc::Receiver<std::result::Result<(), ShutdownError>>,
}
impl Rig {
    fn new(sources: Value, matrix: Value, corrupt: Option<(&str, &str)>) -> Self {
        Self::controlled(sources, matrix, corrupt, None, None)
    }
    fn controlled(
        sources: Value,
        matrix: Value,
        corrupt: Option<(&str, &str)>,
        activation: Option<mpsc::Receiver<Result<()>>>,
        shutdown: Option<mpsc::Receiver<std::result::Result<(), ShutdownError>>>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        for (file, data) in [("sources.json", sources), ("mixes.json", matrix)] {
            std::fs::write(root.path().join(file), serde_json::to_vec(&data).unwrap()).unwrap();
        }
        if let Some((file, data)) = corrupt {
            std::fs::write(root.path().join(file), data).unwrap();
        }
        let (incoming, events) = mpsc::channel();
        let (send, commands) = mpsc::channel();
        let identity = root.path().to_owned();
        let (handle, notifications) = RuntimeHandle::start_with(identity.clone(), move || {
            Ok(Box::new(FixtureBackend {
                identity,
                commands: send,
                events,
                activation,
                shutdown,
            }))
        })
        .unwrap();
        let (send, completed) = mpsc::channel();
        let (shutdown_events, shutdown_finished) = mpsc::channel();
        let pump = thread::spawn(move || {
            let context = glib::MainContext::new();
            while let Ok(event) = context.block_on(notifications.recv()) {
                match event {
                    RuntimeEvent::CommandFinished { id, result } => {
                        if send.send((id, result)).is_err() {
                            break;
                        }
                    }
                    RuntimeEvent::ShutdownFinished(result) => {
                        let _ = shutdown_events.send(result);
                    }
                    _ => {}
                }
            }
        });
        let rig = Self {
            root,
            handle,
            incoming,
            commands,
            completed,
            saved: HashMap::new(),
            pump: Some(pump),
            shutdown_finished,
        };
        rig.wait(|s| s.revision > 0);
        rig
    }
    fn wait(&self, predicate: impl Fn(&AppSnapshot) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate(&self.handle.snapshot()) {
            assert!(Instant::now() < deadline, "snapshot deadline");
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn submit(&self, command: AppCommand) -> CommandId {
        self.handle.submit(command).unwrap()
    }
    fn result(&mut self, id: CommandId) -> CommandOutcome {
        if let Some(result) = self.saved.remove(&id) {
            return result;
        }
        loop {
            let (next, result) = self
                .completed
                .recv_timeout(Duration::from_secs(5))
                .expect("completion deadline");
            if next == id {
                return result;
            }
            assert!(
                self.saved.insert(next, result).is_none(),
                "duplicate completion"
            );
        }
    }
    fn apply(&mut self, command: AppCommand) {
        let id = self.submit(command);
        assert!(matches!(self.result(id), CommandOutcome::Applied { .. }));
    }
    fn barrier(&self, label: &str) {
        self.incoming
            .send(BackendEvent::Status {
                service: label.into(),
                setup_required: false,
                usb_update: false,
            })
            .unwrap();
        self.wait(|s| s.service_status == label);
    }
    fn graph(&self, captures: Vec<CaptureSnapshot>, mixes: IndexMap<MixId, NodeIdentity>) {
        self.incoming
            .send(BackendEvent::Graph(MixerObservation {
                observation: Observation::Known(()),
                captures,
                streams: vec![],
                outputs: vec![],
                default_sink: None,
                meter_targets: vec![],
                mix_identities: mixes,
                observed_at: std::time::Instant::now(),
                mix_publications: IndexMap::new(),
                recording_clients: IndexMap::new(),
                source_inputs: IndexMap::new(),
                errors: vec![],
                silent_sources: HashMap::new(),
                revision: self.handle.snapshot().revision,
            }))
            .unwrap();
    }
    fn device_job(&self) -> (u64, UnitId, Vec<DeviceSetting>) {
        loop {
            if let BackendCommand::Device {
                job,
                unit,
                settings,
            } = self
                .commands
                .recv_timeout(Duration::from_secs(5))
                .expect("device deadline")
            {
                return (job, unit, settings);
            }
        }
    }
    fn drain(&self) -> Vec<BackendCommand> {
        self.commands.try_iter().collect()
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.handle.submit(AppCommand::Shutdown);
        let _ = self.handle.wait_stopped();
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}
fn sid(value: &str) -> SourceId {
    SourceId::new(value).unwrap()
}
fn mid(value: &str) -> MixId {
    MixId::new(value).unwrap()
}
fn unit(address: u8, serial: &str, muted: bool) -> UnitSnapshot {
    let profile = ProfileId::WaveXlr;
    let mut state = ConfigBuffer::decode(
        profile,
        &vec![0; profile.profile().legacy.unwrap().config_len],
    )
    .unwrap()
    .state();
    state.muted = muted;
    UnitSnapshot {
        id: UnitId {
            profile,
            bus: 1,
            address,
            incarnation: 1,
        },
        info: DeviceInfo {
            api: "1.0".into(),
            firmware: "1.2.3".into(),
            serial: serial.into(),
        },
        state: Observation::Known(state),
        desired_mute: None,
        input_peak: 0.0,
        output_peak: 0.0,
        errors: vec![],
    }
}
fn capture(name: &str, serial: Option<&str>, muted: Option<bool>) -> CaptureSnapshot {
    CaptureSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: name.into(),
        },
        node_id: 10,
        node_name: name.into(),
        name: name.into(),
        muted: muted
            .map(Observation::Known)
            .unwrap_or_else(|| Observation::Unknown(OperationError::unavailable("not observed"))),
        channels: Some(1),
        properties: serial
            .map(|serial| json!({"device.serial":serial}))
            .unwrap_or(json!({}))
            .as_object()
            .unwrap()
            .clone(),
    }
}
fn grouped() -> Value {
    json!({"a":{"kind":"device","node_name":"mic_a","muted":true,"group":"Mics"},"b":{"kind":"device","node_name":"mic_b","muted":false,"group":"Mics"}})
}

#[test]
fn create_wave_cast_input_preserves_exclusive_routing() {
    let mut rig = Rig::new(json!({}), json!({}), None);
    rig.apply(AppCommand::CreateWaveCastInput {
        name: " Remote microphone ".into(),
    });
    let snapshot = rig.handle.snapshot();
    let input = snapshot
        .desired
        .sources
        .values()
        .find(|source| source.is_wavecast_input())
        .unwrap();
    assert_eq!(input.name, "Remote microphone");
    assert!(input.match_app_names.is_empty());
    assert!(!input.catch_all());
    let id = input.id.clone();
    assert!(
        snapshot
            .desired
            .mixes
            .keys()
            .all(|mix| snapshot.desired.matrix.cell(&id, mix).volume == 0.0)
    );

    let rebind = rig.submit(AppCommand::EditSource {
        source: id.clone(),
        changes: SourceEdit {
            match_app_names: Some(vec!["Player".into()]),
            ..Default::default()
        },
    });
    assert!(matches!(rig.result(rebind), CommandOutcome::Rejected(_)));
    rig.apply(AppCommand::EditSource {
        source: id.clone(),
        changes: SourceEdit {
            name: Some("Receiver".into()),
            ..Default::default()
        },
    });
    let snapshot = rig.handle.snapshot();
    assert!(snapshot.desired.sources[&id].is_wavecast_input());
    assert_eq!(snapshot.desired.sources[&id].name, "Receiver");
}

#[test]
fn wavecast_mixer_receipts_observe_commits_and_preserve_feedback_exclusion() {
    let mut rig = Rig::new(
        json!({"music": {}, "peer": {"wavecast_receive": true}}),
        json!({}),
        None,
    );
    let mix = mid("personal");
    let music = sid("music");
    let peer = sid("peer");
    let protection = Arc::new(WaveCastLoopProtection {
        sends: vec![mix.clone()],
        receives: vec![peer.clone()],
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let handle = rig.handle.clone();
    let edit = |request| {
        let receipt = handle
            .submit_wavecast_mixer(request, protection.clone())
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), receipt)
                .await
                .expect("mixer receipt deadline")
                .expect("controller lost the receipt")
        })
    };

    let pending = rig.submit(AppCommand::SetCell {
        source: music.clone(),
        mix: mix.clone(),
        level: 0.4,
        muted: true,
        timing: EditTiming::Debounced,
    });
    let applied = edit(MixerRequest::SetSendLevel {
        source: music.clone(),
        mix: mix.clone(),
        level: 0.625,
    });
    let CommandOutcome::Applied { revision } = applied else {
        panic!("expected a committed send edit: {applied:?}");
    };
    let observed = handle.snapshot();
    assert!(observed.revision >= revision);
    let cell = observed.desired.matrix.cell(&music, &mix);
    assert_eq!(cell.volume, 0.625);
    assert!(cell.muted);
    assert!(matches!(
        rig.result(pending),
        CommandOutcome::Applied { .. } | CommandOutcome::Cancelled
    ));

    for request in [
        MixerRequest::SetSendMute {
            source: music.clone(),
            mix: mix.clone(),
            muted: false,
        },
        MixerRequest::SetMasterLevel {
            mix: mix.clone(),
            level: 0.75,
        },
        MixerRequest::SetMasterMute {
            mix: mix.clone(),
            muted: true,
        },
        MixerRequest::CreateSource {
            name: " Broadcast system ".into(),
            application: Some(" Example player ".into()),
        },
        MixerRequest::CreateMix {
            name: " Broadcast ".into(),
        },
    ] {
        assert!(matches!(edit(request), CommandOutcome::Applied { .. }));
    }
    let snapshot = handle.snapshot();
    let cell = snapshot.desired.matrix.cell(&music, &mix);
    assert_eq!(cell.volume, 0.625);
    assert!(!cell.muted);
    assert_eq!(snapshot.desired.matrix.volumes[&mix].volume, 0.75);
    assert!(snapshot.desired.matrix.volumes[&mix].muted);
    let source = snapshot
        .desired
        .sources
        .values()
        .find(|source| source.name == "Broadcast system")
        .unwrap();
    assert_eq!(source.kind, SourceKind::App);
    assert_eq!(source.match_app_names, ["Example player"]);
    assert!(!source.catch_all());
    assert!(
        snapshot
            .desired
            .mixes
            .values()
            .any(|m| m.name == "Broadcast")
    );

    assert!(matches!(
        edit(MixerRequest::SetSendLevel {
            source: peer.clone(),
            mix: mix.clone(),
            level: 1.0,
        }),
        CommandOutcome::Rejected(error) if error.code == ErrorCode::Invalid
    ));
    assert_eq!(
        handle.snapshot().desired.matrix.cell(&peer, &mix).volume,
        0.0
    );
    rig.apply(AppCommand::SetCell {
        source: peer.clone(),
        mix: mix.clone(),
        level: 0.5,
        muted: true,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(
        edit(MixerRequest::SetSendMute {
            source: peer.clone(),
            mix: mix.clone(),
            muted: false,
        }),
        CommandOutcome::Rejected(error) if error.code == ErrorCode::Invalid
    ));
    assert!(matches!(
        edit(MixerRequest::SetSendLevel {
            source: peer.clone(),
            mix: mix.clone(),
            level: 0.0,
        }),
        CommandOutcome::Applied { .. }
    ));
    let cell = handle.snapshot().desired.matrix.cell(&peer, &mix);
    assert!(cell.muted);
    assert_eq!(cell.volume, 0.0);
}

#[test]
fn relative_source_turns_accumulate_against_latest_accepted_level() {
    let mut rig = Rig::new(grouped(), json!({}), None);
    let source = sid("a");
    let initial = rig.submit(AppCommand::SetSourceLevel {
        source: source.clone(),
        level: 0.25,
    });
    let turn = |delta| AppCommand::AdjustSourceLevel {
        source: source.clone(),
        delta,
    };
    let clockwise = rig.submit(turn(0.5));
    let counterclockwise = rig.submit(turn(-0.125));
    for id in [initial, clockwise, counterclockwise] {
        assert!(matches!(rig.result(id), CommandOutcome::Applied { .. }));
    }
    assert_eq!(rig.handle.snapshot().desired.sources[&source].level, 0.625);
    rig.apply(turn(1.0));
    assert_eq!(rig.handle.snapshot().desired.sources[&source].level, 1.0);
    rig.apply(turn(-1.0));
    let invalid = rig.submit(turn(f64::NAN));
    assert!(matches!(rig.result(invalid), CommandOutcome::Rejected(_)));
    let snapshot = rig.handle.snapshot();
    assert_eq!(snapshot.desired.sources[&source].level, 0.0);
    assert!(snapshot.desired.sources[&source].muted);
}

#[test]
fn deck_mix_controls_apply_ordered_edits_to_the_exact_mix() {
    let mut rig = Rig::new(
        grouped(),
        json!({
            "a.record": {"volume":0.75,"muted":false},
            "outputs":{"personal":"auto","record":"none"},
            "volumes":{
                "personal":{"volume":0.25,"muted":true},
                "record":{"volume":0.5,"muted":true,"future":"keep"}
            }
        }),
        None,
    );
    let record = mid("record");
    let personal = mid("personal");
    let chat = mid("chat");
    let before = rig.handle.snapshot();
    assert_eq!(
        before.desired.matrix.smart_switch().unwrap().listening_mix,
        personal
    );
    rig.apply(AppCommand::AdjustMixLevel {
        mix: chat.clone(),
        delta: 1.0,
    });
    assert!(
        !rig.handle
            .snapshot()
            .desired
            .matrix
            .volumes
            .contains_key(&chat)
    );
    let turn = |delta| AppCommand::AdjustMixLevel {
        mix: record.clone(),
        delta,
    };
    let toggle = || AppCommand::ToggleMixMute {
        mix: record.clone(),
    };
    let requests = [
        rig.submit(turn(0.25)),
        rig.submit(toggle()),
        rig.submit(turn(-0.125)),
    ];
    for id in requests {
        assert!(matches!(rig.result(id), CommandOutcome::Applied { .. }));
    }

    let edited = rig.handle.snapshot();
    let matrix = &edited.desired.matrix;
    assert_eq!(matrix.master(&record), (0.625, false));
    assert_eq!(matrix.volumes[&record].extra["future"], "keep");
    assert_eq!(matrix.master(&personal), (0.25, true));
    assert_eq!(matrix.cells, before.desired.matrix.cells);
    assert_eq!(matrix.outputs, before.desired.matrix.outputs);
    assert_eq!(
        matrix.smart_switch().unwrap(),
        before.desired.matrix.smart_switch().unwrap()
    );
    assert_eq!(edited.desired.sources, before.desired.sources);

    rig.apply(AppCommand::EditMix {
        mix: record.clone(),
        changes: MixEdit {
            name: Some("Renamed Record".into()),
            ..MixEdit::default()
        },
    });
    rig.apply(turn(1.0));
    let json: Value =
        serde_json::from_str(&rig.handle.snapshot().action_control_mixes().unwrap()).unwrap();
    assert!(json["mixes"].as_array().unwrap().contains(&json!({
        "id":"record","name":"Renamed Record","level":1.0,"muted":false
    })));
    rig.apply(toggle());
    rig.apply(turn(-0.875));
    rig.apply(turn(-0.25));
    for invalid in [f64::NAN, f64::INFINITY, -1.01, 1.01] {
        let id = rig.submit(turn(invalid));
        assert!(matches!(rig.result(id), CommandOutcome::Rejected(_)));
    }
    assert_eq!(
        rig.handle.snapshot().desired.matrix.master(&record),
        (0.0, true)
    );
    let persisted = MatrixState::from_value(
        serde_json::from_slice(&std::fs::read(rig.root.path().join("mixes.json")).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(persisted.master(&record), (0.0, true));

    rig.apply(AppCommand::RemoveMix {
        mix: record.clone(),
    });
    let replacement = Mix::new("Renamed Record".into());
    let replacement_id = replacement.id.clone();
    rig.apply(AppCommand::AddMix { mix: replacement });
    for stale in [turn(1.0), toggle()] {
        let id = rig.submit(stale);
        assert!(matches!(rig.result(id), CommandOutcome::Rejected(_)));
    }
    let after = rig.handle.snapshot();
    assert!(!after.desired.matrix.volumes.contains_key(&record));
    assert_eq!(after.desired.matrix.master(&replacement_id), (1.0, false));
    assert_eq!(after.desired.matrix.master(&personal), (0.25, true));
}

#[test]
fn same_hardware_value_reconciles_stale_rows_and_peers_without_origin_echo() {
    let f = Rig::new(grouped(), json!({}), None);
    let a = unit(1, "A", false);
    let b = unit(2, "B", false);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.graph(
        vec![
            capture("mic_a", Some("A"), None),
            capture("mic_b", Some("B"), None),
        ],
        IndexMap::new(),
    );
    f.barrier("bound");
    f.drain();
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.barrier("reconciled");
    let snapshot = f.handle.snapshot();
    assert!(!snapshot.desired.sources["a"].muted);
    assert!(snapshot.desired.sources["b"].muted);
    assert_eq!(
        snapshot
            .units
            .iter()
            .find(|u| u.id == b.id)
            .unwrap()
            .desired_mute,
        Some(true)
    );
    let writes: Vec<_> = f
        .drain()
        .into_iter()
        .filter_map(|command| match command {
            BackendCommand::Device { unit, settings, .. } => Some((unit, settings)),
            _ => None,
        })
        .collect();
    assert_eq!(writes, vec![(b.id, vec![DeviceSetting::Mute(true)])]);
    f.incoming.send(BackendEvent::Unit(a)).unwrap();
    f.barrier("same-again");
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
}

#[test]
fn saved_nonvendor_mute_survives_first_observation_and_follows_later_edges() {
    let f = Rig::new(
        json!({"mic":{"kind":"device","node_name":"external_mic","muted":true}}),
        json!({"mic.personal":{"volume":0.7,"muted":false}}),
        None,
    );
    f.graph(
        vec![capture("external_mic", None, Some(false))],
        IndexMap::new(),
    );
    f.barrier("first");
    assert!(f.handle.snapshot().desired.sources["mic"].muted);
    assert_eq!(
        f.handle
            .snapshot()
            .desired
            .matrix
            .cell(&sid("mic"), &mid("personal"))
            .volume,
        0.7
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("sources.json")).unwrap())
            .unwrap();
    assert_eq!(saved["mic"]["muted"], true);
    for command in f.drain() {
        match command {
            BackendCommand::Routing { desired, .. } => assert!(desired.sources["mic"].muted),
            BackendCommand::CaptureMute { muted, .. } => assert!(muted),
            _ => {}
        }
    }
    f.graph(
        vec![capture("external_mic", None, Some(false))],
        IndexMap::new(),
    );
    f.barrier("same-baseline");
    assert!(f.handle.snapshot().desired.sources["mic"].muted);
    f.graph(
        vec![capture("external_mic", None, Some(true))],
        IndexMap::new(),
    );
    f.barrier("external-muted");
    f.graph(
        vec![capture("external_mic", None, Some(false))],
        IndexMap::new(),
    );
    f.barrier("external-opened");
    assert!(!f.handle.snapshot().desired.sources["mic"].muted);
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::CaptureMute { .. }))
    );
}

#[test]
fn remote_send_supersedes_delayed_drag_and_never_opens_the_old_gain() {
    let mut f = Rig::new(
        json!({"music":{}}),
        json!({"music.personal":{"volume":0.8,"muted":true}}),
        None,
    );
    f.drain();
    let old = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.1,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let new = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.2,
        muted: false,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.result(old), CommandOutcome::Cancelled));
    assert!(matches!(f.result(new), CommandOutcome::Applied { .. }));
    thread::sleep(Duration::from_millis(220));
    f.barrier("after-debounce");
    assert_eq!(
        f.handle.snapshot().desired.matrix.cells["music.personal"].volume,
        0.2
    );
    for command in f.drain() {
        if let BackendCommand::Routing { desired, .. } = command {
            let cell = &desired.matrix.cells["music.personal"];
            assert!(cell.muted || cell.volume == 0.2);
        }
    }
    let persisted: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("mixes.json")).unwrap()).unwrap();
    assert_eq!(persisted["music.personal"]["volume"], 0.2);
}

#[test]
fn selection_cancels_unsent_gain_but_cannot_retarget_admitted_work() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let a = unit(1, "A", false);
    let b = unit(2, "B", false);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("units");
    f.drain();
    let pending = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(1280),
        timing: EditTiming::Debounced,
    });
    f.apply(AppCommand::SelectUnit { unit: Some(b.id) });
    assert!(matches!(f.result(pending), CommandOutcome::Cancelled));
    let admitted = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(2560),
        timing: EditTiming::Immediate,
    });
    let job = f.device_job();
    assert_eq!(job.1, a.id);
    assert_eq!(job.2, vec![DeviceSetting::GainRaw(2560)]);
    f.apply(AppCommand::SelectUnit { unit: Some(b.id) });
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job: job.0,
            unit: a.id,
            result: a
                .state
                .known()
                .cloned()
                .ok_or_else(|| OperationError::unavailable("state")),
        })
        .unwrap();
    assert!(matches!(f.result(admitted), CommandOutcome::Applied { .. }));
    thread::sleep(Duration::from_millis(220));
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::Device { .. }))
    );
}

#[test]
fn remote_headphones_target_an_exact_mk2_incarnation_without_using_selection() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut a = unit(1, "A", false);
    let mut b = unit(2, "B", false);
    for (unit, level) in [(&mut a, -20.0), (&mut b, -12.0)] {
        unit.id.profile = ProfileId::WaveXlrMk2;
        let mut state = unit.state.known().unwrap().clone();
        state.hp_volume_db = level;
        unit.state = Observation::Known(state);
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
    }
    f.barrier("headphone units");
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let target = b.mk2_control_id().unwrap();
    let old_incarnation = b.id.incarnation;
    let adjust = |incarnation, delta_db| AppCommand::AdjustHeadphoneLevel {
        device: target.clone(),
        incarnation,
        delta_db,
    };
    let handle = f.handle.clone();
    let published = || -> Value {
        serde_json::from_str(&handle.snapshot().action_control_devices().unwrap()).unwrap()
    };
    assert_eq!(published()["devices"][1]["id"], target);
    assert_eq!(published()["devices"][1]["incarnation"], old_incarnation);
    assert_eq!(published()["devices"][1]["headphone_db"], -12.0);

    let off_step = f.submit(adjust(old_incarnation, 0.125));
    assert!(matches!(f.result(off_step), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
    let first = f.submit(adjust(old_incarnation, 0.25));
    let job_a = f.device_job();
    assert_eq!(
        (job_a.1, job_a.2),
        (b.id, vec![DeviceSetting::HeadphoneDb(-11.75)])
    );
    let second = f.submit(adjust(old_incarnation, 1.0));
    let job_b = f.device_job();
    assert_eq!(
        (job_b.1, job_b.2),
        (b.id, vec![DeviceSetting::HeadphoneDb(-10.75)])
    );
    assert_eq!(published()["devices"][1]["headphone_db"], -12.0);
    for (command, job, level) in [(first, job_a.0, -11.75), (second, job_b.0, -10.75)] {
        let mut state = b.state.known().unwrap().clone();
        state.hp_volume_db = level;
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(state),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    }
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let readback: Value =
        serde_json::from_str(&f.handle.snapshot().action_control_devices().unwrap()).unwrap();
    assert_eq!(readback["devices"][1]["headphone_db"], -10.75);

    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    b.id.incarnation += 1;
    b.id.address = 3;
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("headphones reconnected");
    let stale = f.submit(adjust(old_incarnation, 1.0));
    assert!(matches!(f.result(stale), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
    let fresh = f.submit(adjust(b.id.incarnation, -60.0));
    let (job, unit, settings) = f.device_job();
    assert_eq!(
        (unit, settings),
        (b.id, vec![DeviceSetting::HeadphoneDb(-60.0)])
    );
    let mut state = b.state.known().unwrap().clone();
    state.hp_volume_db = -60.0;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: b.id,
            result: Ok(state),
        })
        .unwrap();
    assert!(matches!(f.result(fresh), CommandOutcome::Applied { .. }));

    let mut duplicate = b.clone();
    duplicate.id.address += 1;
    duplicate.id.incarnation += 1;
    f.incoming.send(BackendEvent::Unit(duplicate)).unwrap();
    f.barrier("headphones ambiguous");
    let ambiguous = f.submit(adjust(b.id.incarnation, 1.0));
    assert!(matches!(f.result(ambiguous), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
    let publication: Value =
        serde_json::from_str(&f.handle.snapshot().action_control_devices().unwrap()).unwrap();
    assert_eq!(publication["devices"].as_array().unwrap().len(), 1);
}

#[test]
fn remote_mic_mute_targets_the_current_mk2_and_publishes_only_readback() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut a = unit(1, "A", false);
    let mut b = unit(2, "B", false);
    for unit in [&mut a, &mut b] {
        unit.id.profile = ProfileId::WaveXlrMk2;
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
    }
    f.barrier("mic mute units");
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let device = b.mk2_control_id().unwrap();
    let old_incarnation = b.id.incarnation;
    let toggle = |incarnation| AppCommand::ToggleMicMute {
        device: device.clone(),
        incarnation,
    };
    let handle = f.handle.clone();
    let published = || -> Value {
        serde_json::from_str(&handle.snapshot().action_control_devices().unwrap()).unwrap()
    };
    assert_eq!(published()["devices"][1]["mic_muted"], false);

    let first = f.submit(toggle(old_incarnation));
    let first_job = f.device_job();
    assert_eq!(
        (first_job.1, first_job.2),
        (b.id, vec![DeviceSetting::Mute(true)])
    );
    assert_eq!(published()["devices"][1]["mic_muted"], false);
    let second = f.submit(toggle(old_incarnation));
    let second_job = f.device_job();
    assert_eq!(
        (second_job.1, second_job.2),
        (b.id, vec![DeviceSetting::Mute(false)])
    );
    for (command, job, muted) in [(first, first_job.0, true), (second, second_job.0, false)] {
        let mut state = b.state.known().unwrap().clone();
        state.muted = muted;
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(state),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
        assert_eq!(published()["devices"][1]["mic_muted"], muted);
    }
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));

    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    b.id.incarnation += 1;
    b.state = Observation::Unknown(OperationError::unavailable("fixture read failed"));
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("mic mute unavailable after reconnect");
    assert_eq!(published()["devices"].as_array().unwrap().len(), 1);
    for incarnation in [old_incarnation, b.id.incarnation] {
        let rejected = f.submit(toggle(incarnation));
        assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    }
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
}

#[test]
fn remote_clipguard_targets_the_current_supported_mk2_and_publishes_only_readback() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut a = unit(1, "A", false);
    let mut b = unit(2, "B", false);
    let readback = |enabled: bool, firmware: &str| {
        let mut flags = [0; 38];
        if !enabled {
            // Limiter mode 2 (hard clip) in byte 2 bits 0x06.
            flags[2] = 0x04;
        }
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &flags, &[48, 0], &[0; 6])
            .unwrap()
            .with_firmware(firmware)
            .state()
    };
    for (unit, enabled) in [(&mut a, true), (&mut b, false)] {
        unit.id.profile = ProfileId::WaveXlrMk2;
        unit.info.firmware = "1.0.15".into();
        unit.state = Observation::Known(readback(enabled, "1.0.15"));
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
    }
    f.barrier("Clipguard units");
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let device = b.mk2_control_id().unwrap();
    let old_incarnation = b.id.incarnation;
    let toggle = |incarnation| AppCommand::ToggleClipguard {
        device: device.clone(),
        incarnation,
    };
    let handle = f.handle.clone();
    let published = || -> Value {
        serde_json::from_str(&handle.snapshot().action_control_devices().unwrap()).unwrap()
    };
    assert_eq!(published()["devices"][1]["hardware_clipguard"], false);

    let first = f.submit(toggle(old_incarnation));
    let first_job = f.device_job();
    assert_eq!(
        (first_job.1, first_job.2),
        (b.id, vec![DeviceSetting::HardwareClipGuard(true)])
    );
    let second = f.submit(toggle(old_incarnation));
    let second_job = f.device_job();
    assert_eq!(
        (second_job.1, second_job.2),
        (b.id, vec![DeviceSetting::HardwareClipGuard(false)])
    );
    assert_eq!(published()["devices"][1]["hardware_clipguard"], false);
    for (command, job, enabled) in [(first, first_job.0, true), (second, second_job.0, false)] {
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(readback(enabled, "1.0.15")),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
        assert_eq!(published()["devices"][1]["hardware_clipguard"], enabled);
    }
    assert_eq!(published()["devices"][0]["hardware_clipguard"], true);

    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    b.id.incarnation += 1;
    b.info.firmware = "1.0.14".into();
    b.state = Observation::Known(readback(false, "1.0.14"));
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("Clipguard unavailable after reconnect");
    assert!(published()["devices"][1]["hardware_clipguard"].is_null());
    for (incarnation, expected) in [
        (old_incarnation, ErrorCode::Identity),
        (b.id.incarnation, ErrorCode::Unavailable),
    ] {
        let rejected = f.submit(toggle(incarnation));
        assert!(
            matches!(f.result(rejected), CommandOutcome::Rejected(err) if err.code == expected)
        );
    }
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
}

#[test]
fn remote_mic_mute_reverses_readback_when_saved_source_mute_differs() {
    for hardware_muted in [true, false] {
        let mut f = Rig::new(
            json!({"mic":{"kind":"device", "node_name":"wave_mic", "muted":!hardware_muted}}),
            json!({}),
            None,
        );
        let mut b = unit(2, "B", hardware_muted);
        b.id.profile = ProfileId::WaveXlrMk2;
        f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
        f.barrier("mic state before graph bind");
        f.graph(
            vec![capture("wave_mic", Some("B"), Some(hardware_muted))],
            IndexMap::new(),
        );
        f.barrier("graph bound a mismatched saved mute");
        let snapshot = f.handle.snapshot();
        assert_eq!(snapshot.desired.sources["mic"].muted, !hardware_muted);
        assert_eq!(snapshot.units[0].desired_mute, Some(!hardware_muted));
        assert!(
            !f.drain()
                .iter()
                .any(|command| matches!(command, BackendCommand::Device { .. }))
        );
        let handle = f.handle.clone();
        let published = || -> Value {
            serde_json::from_str(&handle.snapshot().action_control_devices().unwrap()).unwrap()
        };
        assert_eq!(published()["devices"][0]["mic_muted"], hardware_muted);
        let command = f.submit(AppCommand::ToggleMicMute {
            device: b.mk2_control_id().unwrap(),
            incarnation: b.id.incarnation,
        });
        let (job, target, settings) = f.device_job();
        assert_eq!(
            (target, settings),
            (b.id, vec![DeviceSetting::Mute(!hardware_muted)])
        );
        assert_eq!(published()["devices"][0]["mic_muted"], hardware_muted);
        let mut state = b.state.known().unwrap().clone();
        state.muted = !hardware_muted;
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(state),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
        assert_eq!(published()["devices"][0]["mic_muted"], !hardware_muted);
    }
}

#[test]
fn remote_monitor_blend_uses_documented_mk2_steps_and_an_exact_incarnation() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut a = unit(1, "A", false);
    let mut b = unit(2, "B", false);
    for (unit, headphone, blend) in [(&mut a, -20.0, 201), (&mut b, -63.75, 150)] {
        unit.id.profile = ProfileId::WaveXlrMk2;
        let mut state = unit.state.known().unwrap().clone();
        state.hp_volume_db = headphone;
        state.monitor_mix = Some(blend);
        unit.state = Observation::Known(state);
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
    }
    f.barrier("monitor blend units");
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let device_a = a.mk2_control_id().unwrap();
    let device_b = b.mk2_control_id().unwrap();
    let old_incarnation = b.id.incarnation;
    let adjust = |device: &str, incarnation, delta_raw| AppCommand::AdjustMonitorMix {
        device: device.into(),
        incarnation,
        delta_raw,
    };
    let state: Value =
        serde_json::from_str(&f.handle.snapshot().action_control_devices().unwrap()).unwrap();
    assert_eq!(state["devices"][0]["headphone_db"], -20.0);
    assert!(state["devices"][0]["monitor_mix_raw"].is_null());
    assert!(state["devices"][1]["headphone_db"].is_null());
    assert_eq!(state["devices"][1]["monitor_mix_raw"], 150);

    let unknown = f.submit(adjust(&device_a, a.id.incarnation, 1));
    let out_of_range = f.submit(adjust(&device_b, old_incarnation, 201));
    for rejected in [unknown, out_of_range] {
        assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    }
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );

    let first = f.submit(adjust(&device_b, old_incarnation, 1));
    let first_job = f.device_job();
    assert_eq!(
        (first_job.1, first_job.2),
        (b.id, vec![DeviceSetting::MonitorMix(151)])
    );
    let second = f.submit(adjust(&device_b, old_incarnation, 49));
    let second_job = f.device_job();
    assert_eq!(
        (second_job.1, second_job.2),
        (b.id, vec![DeviceSetting::MonitorMix(200)])
    );
    let unchanged: Value =
        serde_json::from_str(&f.handle.snapshot().action_control_devices().unwrap()).unwrap();
    assert_eq!(unchanged["devices"][1]["monitor_mix_raw"], 150);
    for (command, job, blend) in [(first, first_job.0, 151), (second, second_job.0, 200)] {
        let mut state = b.state.known().unwrap().clone();
        state.monitor_mix = Some(blend);
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(state),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    }
    let changed: Value =
        serde_json::from_str(&f.handle.snapshot().action_control_devices().unwrap()).unwrap();
    assert_eq!(changed["devices"][1]["monitor_mix_raw"], 200);
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));

    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    b.id.incarnation += 1;
    b.id.address = 3;
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("monitor blend reconnected");
    let stale = f.submit(adjust(&device_b, old_incarnation, -1));
    assert!(matches!(f.result(stale), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
    let fresh = f.submit(adjust(&device_b, b.id.incarnation, -200));
    let (job, unit, settings) = f.device_job();
    assert_eq!((unit, settings), (b.id, vec![DeviceSetting::MonitorMix(0)]));
    let mut state = b.state.known().unwrap().clone();
    state.monitor_mix = Some(0);
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: b.id,
            result: Ok(state),
        })
        .unwrap();
    assert!(matches!(f.result(fresh), CommandOutcome::Applied { .. }));
}

#[test]
fn remote_mk2_gain_accumulates_turns_and_respects_both_gain_locks() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut a = unit(1, "A", false);
    let mut b = unit(2, "B", false);
    for (unit, gain) in [(&mut a, 20), (&mut b, 41)] {
        unit.id.profile = ProfileId::WaveXlrMk2;
        let mut state = unit.state.known().unwrap().clone();
        state.gain_raw = gain;
        state.hardware_gain_lock = Some(false);
        unit.state = Observation::Known(state);
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
    }
    f.barrier("microphone gain units");
    assert_eq!(f.handle.snapshot().selected_unit, Some(a.id));
    let lock = f.submit(AppCommand::SetGainLock { locked: true });
    assert!(matches!(f.result(lock), CommandOutcome::Applied { .. }));
    let handle = f.handle.clone();
    let published = || -> Value {
        serde_json::from_str(&handle.snapshot().action_control_devices().unwrap()).unwrap()
    };
    assert_eq!(published()["devices"][0]["mic_gain_locked"], true);
    assert_eq!(published()["devices"][1]["mic_gain_locked"], false);

    let adjust = |unit: &UnitSnapshot, delta_db| AppCommand::AdjustMicGain {
        device: unit.mk2_control_id().unwrap(),
        incarnation: unit.id.incarnation,
        delta_db,
    };
    for command in [adjust(&a, 1), adjust(&b, 81)] {
        let rejected = f.submit(command);
        assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    }
    let first = f.submit(adjust(&b, 1));
    let job_a = f.device_job();
    assert_eq!(
        (job_a.1, job_a.2),
        (b.id, vec![DeviceSetting::AdjustGainIfUnlocked(1)])
    );
    let second = f.submit(adjust(&b, 39));
    let job_b = f.device_job();
    assert_eq!(
        (job_b.1, job_b.2),
        (b.id, vec![DeviceSetting::AdjustGainIfUnlocked(39)])
    );
    assert_eq!(published()["devices"][1]["mic_gain_db"], 41);
    let mut state = b.state.known().unwrap().clone();
    for (command, job, gain) in [(first, job_a.0, 42), (second, job_b.0, 80)] {
        state.gain_raw = gain;
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: b.id,
                result: Ok(state.clone()),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    }
    assert_eq!(published()["devices"][0]["mic_gain_db"], 20);
    assert_eq!(published()["devices"][1]["mic_gain_db"], 80);

    // A turn at the last observed limit still reaches the owner because a
    // physical control may have moved before the next poll.
    let command = f.submit(adjust(&b, 1));
    let (job, unit, settings) = f.device_job();
    assert_eq!(
        (unit, settings),
        (b.id, vec![DeviceSetting::AdjustGainIfUnlocked(1)])
    );
    state.gain_raw = 71;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit,
            result: Ok(state.clone()),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    assert_eq!(published()["devices"][1]["mic_gain_db"], 71);

    for (label, hardware_lock) in [
        ("microphone gain locked observation", Some(true)),
        ("microphone gain unknown lock observation", None),
    ] {
        state.hardware_gain_lock = hardware_lock;
        b.state = Observation::Known(state.clone());
        f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
        // Each barrier needs a distinct label, or the second wait returns
        // before the controller has observed the new unit state.
        f.barrier(label);
        let rejected = f.submit(adjust(&b, -1));
        assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    }
    assert!(published()["devices"][1]["mic_gain_db"].is_null());
    let stale = adjust(&b, -1);
    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    b.id.incarnation += 1;
    state.hardware_gain_lock = Some(false);
    b.state = Observation::Known(state);
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.barrier("microphone gain reconnect");
    let rejected = f.submit(stale);
    assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
    let command = f.submit(adjust(&b, -1));
    let (job, unit, settings) = f.device_job();
    assert_eq!(
        (unit, settings),
        (b.id, vec![DeviceSetting::AdjustGainIfUnlocked(-1)])
    );
    let mut state = b.state.known().unwrap().clone();
    state.gain_raw = 70;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit,
            result: Ok(state),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
}

#[test]
fn gain_lock_inside_debounce_prevents_the_delayed_write() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let a = unit(1, "A", false);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.barrier("unit");
    f.drain();
    let pending = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(1280),
        timing: EditTiming::Debounced,
    });
    f.apply(AppCommand::SetGainLock { locked: true });
    assert!(matches!(f.result(pending), CommandOutcome::Cancelled));
    thread::sleep(Duration::from_millis(240));
    f.barrier("locked");
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::Device { .. }))
    );
    let rejected = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(2560),
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
}

#[test]
fn corrupt_geometry_is_untouched_and_does_not_block_explicit_hardware_mute() {
    let mut f = Rig::new(json!({}), json!({}), Some(("ui-state.json", "{corrupt")));
    let a = unit(1, "A", false);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.barrier("unit");
    let rejected = f.submit(AppCommand::SetPreferences {
        changes: PreferencesEdit {
            width: Some(900),
            ..PreferencesEdit::default()
        },
    });
    assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    let accepted = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::Mute(true),
        timing: EditTiming::Immediate,
    });
    let job = f.device_job();
    assert_eq!(job.2, vec![DeviceSetting::Mute(true)]);
    let mut state = a.state.known().unwrap().clone();
    state.muted = true;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job: job.0,
            unit: a.id,
            result: Ok(state),
        })
        .unwrap();
    assert!(matches!(f.result(accepted), CommandOutcome::Applied { .. }));
    assert_eq!(
        std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap(),
        "{corrupt"
    );
}

#[test]
fn old_incarnation_cannot_receive_edits_after_replacement() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let old = unit(1, "A", false);
    f.incoming.send(BackendEvent::Unit(old.clone())).unwrap();
    f.barrier("old");
    let pending = f.submit(AppCommand::SetDeviceSetting {
        unit: old.id,
        setting: DeviceSetting::GainRaw(1280),
        timing: EditTiming::Debounced,
    });
    f.incoming.send(BackendEvent::UnitRetired(old.id)).unwrap();
    let mut replacement = old.clone();
    replacement.id.incarnation = 2;
    f.incoming
        .send(BackendEvent::Unit(replacement.clone()))
        .unwrap();
    f.barrier("new");
    assert!(matches!(f.result(pending), CommandOutcome::Cancelled));
    let stale = f.submit(AppCommand::SetDeviceSetting {
        unit: old.id,
        setting: DeviceSetting::GainRaw(2560),
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.result(stale), CommandOutcome::Rejected(_)));
    assert_eq!(f.handle.snapshot().selected_unit, Some(replacement.id));
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::Device { .. }))
    );
}

#[test]
fn stale_master_revision_or_runtime_identity_cannot_overwrite_new_desire() {
    let mut f = Rig::new(
        json!({}),
        json!({"volumes":{"personal":{"volume":0.6,"muted":false}}}),
        None,
    );
    let identity = NodeIdentity {
        server_cookie: 1,
        object_serial: "101".into(),
    };
    f.graph(
        vec![],
        IndexMap::from([(mid("personal"), identity.clone())]),
    );
    f.barrier("sink");
    let previous = f.handle.snapshot().revision;
    f.apply(AppCommand::SetMaster {
        mix: mid("personal"),
        level: 0.3,
        muted: false,
    });
    let current = f.handle.snapshot().revision;
    f.incoming
        .send(BackendEvent::Master {
            mix: mid("personal"),
            level: 0.9,
            muted: false,
            revision: previous,
            identity: identity.clone(),
        })
        .unwrap();
    f.barrier("old-revision");
    assert_eq!(
        f.handle.snapshot().desired.matrix.volumes["personal"].volume,
        0.3
    );
    let replacement = NodeIdentity {
        server_cookie: 2,
        object_serial: "101".into(),
    };
    f.graph(vec![], IndexMap::from([(mid("personal"), replacement)]));
    f.barrier("recreated");
    f.incoming
        .send(BackendEvent::Master {
            mix: mid("personal"),
            level: 1.0,
            muted: false,
            revision: current,
            identity,
        })
        .unwrap();
    f.barrier("old-identity");
    assert_eq!(
        f.handle.snapshot().desired.matrix.volumes["personal"].volume,
        0.3
    );
}

#[test]
fn dock_mk2_capture_is_offered_with_its_own_device_identity() {
    let f = Rig::new(json!({}), json!({}), None);
    let name = "alsa_input.usb-Elgato_Elgato_Wave_XLR_Dock_MK.2_FIXTURE-00.mono-fallback";
    f.graph(vec![capture(name, None, None)], IndexMap::new());
    f.barrier("Dock discovered");
    let snapshot = f.handle.snapshot();
    let source = snapshot
        .desired
        .sources
        .values()
        .find(|source| source.node_name == name)
        .expect("Dock capture source");
    assert_eq!(source.kind, SourceKind::Device);
    assert!(source.protected);
}

#[test]
fn new_wave_mk2_mic_leads_channels_and_feeds_all_but_the_personal_mix() {
    let f = Rig::new(
        json!({"music":{"id":"music","kind":"app","name":"Music","icon_name":"audio-x-generic-symbolic","match_app_names":["player"],"node_name":"","level":1.0,"muted":false,"protected":false,"group":""}}),
        json!({}),
        None,
    );
    let name = "alsa_input.usb-Elgato_Elgato_Wave_XLR_MK.2_FIXTURE-00.analog-stereo";
    f.graph(vec![capture(name, None, None)], IndexMap::new());
    f.barrier("MK.2 discovered");
    let snapshot = f.handle.snapshot();
    let (index, (id, source)) = snapshot
        .desired
        .sources
        .iter()
        .enumerate()
        .find(|(_, (_, source))| source.node_name == name)
        .expect("MK.2 mic channel");
    assert_eq!(index, 0, "the microphone leads application channels");
    assert_eq!(source.name, "Wave XLR MK.2");
    assert!(snapshot.desired.mixes.len() >= 2);
    for mix in snapshot.desired.mixes.keys() {
        let routed = snapshot
            .desired
            .matrix
            .cells
            .get(&format!("{id}.{mix}"))
            .is_some_and(|cell| cell.volume > 0.0);
        assert_eq!(routed, mix.as_str() != "personal", "mix {mix}");
    }
}

#[test]
fn single_wave_legacy_send_migrates_and_removed_connected_row_stays_removed() {
    let mut f = Rig::new(
        json!({}),
        json!({"mic.personal":{"volume":0.375,"muted":true,"note":"preserved"}}),
        None,
    );
    let name = "alsa_input.usb-Elgato_Systems_Elgato_Wave_XLR_fixture.analog-stereo";
    f.graph(vec![capture(name, None, None)], IndexMap::new());
    f.barrier("discovered");
    let source = f
        .handle
        .snapshot()
        .desired
        .sources
        .values()
        .find(|s| s.node_name == name)
        .unwrap()
        .clone();
    assert!(source.protected);
    let key = format!("{}.personal", source.id);
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.desired.matrix.cells[&key].volume, 0.375);
    assert_eq!(
        snapshot.desired.matrix.cells[&key].extra["note"],
        "preserved"
    );
    assert!(!snapshot.desired.matrix.cells.contains_key("mic.personal"));
    f.apply(AppCommand::RemoveSource {
        source: source.id.clone(),
    });
    assert!(!f.handle.snapshot().desired.sources.contains_key(&source.id));
    assert!(!f.handle.snapshot().desired.matrix.cells.contains_key(&key));
    assert!(
        f.handle
            .snapshot()
            .preferences
            .offered_capture_nodes
            .iter()
            .any(|node| node == name)
    );
    let preferences: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("ui-state.json")).unwrap())
            .unwrap();
    assert!(
        preferences["offered_capture_nodes"]
            .as_array()
            .unwrap()
            .contains(&json!(name))
    );
    f.graph(vec![capture(name, None, None)], IndexMap::new());
    f.barrier("still-connected-after-removal");
    f.graph(vec![], IndexMap::new());
    f.barrier("unplugged-after-removal");
    f.graph(vec![capture(name, None, None)], IndexMap::new());
    f.barrier("replugged");
    let snapshot = f.handle.snapshot();
    assert!(
        !snapshot
            .desired
            .sources
            .values()
            .any(|row| row.node_name == name)
    );
    // Load only the persisted files into a fresh controller. Its in-memory
    // offered-node set cannot conceal a missing dismissal on disk.
    let persisted_sources: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("sources.json")).unwrap())
            .unwrap();
    let persisted_matrix: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("mixes.json")).unwrap()).unwrap();
    let persisted_preferences =
        std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    let fresh = Rig::new(
        persisted_sources,
        persisted_matrix,
        Some(("ui-state.json", &persisted_preferences)),
    );
    fresh.graph(vec![capture(name, None, None)], IndexMap::new());
    fresh.barrier("fresh-controller-discovery");
    assert!(
        !fresh
            .handle
            .snapshot()
            .desired
            .sources
            .values()
            .any(|row| row.node_name == name)
    );
    drop(fresh);
    let mut restored = Source::new("Restored input".into(), SourceKind::Device);
    restored.node_name = name.into();
    f.apply(AppCommand::AddSource { source: restored });
    assert!(
        f.handle
            .snapshot()
            .desired
            .sources
            .values()
            .any(|row| row.node_name == name)
    );
}

#[test]
fn removing_mk2_capture_keeps_hardware_controls_available_across_replug_and_restart() {
    let profile = ProfileId::WaveXlrMk2;
    let firmware = "1.0.15";
    let serial = "MK2_FIXTURE";
    let capture_serial = format!("{}{serial}", profile.profile().capture_serial_prefix);
    let node_name = format!("alsa_input.usb-{capture_serial}-00.analog-stereo");
    let mut f = Rig::new(json!({}), json!({}), None);
    let mut state = ConfigBuffer::decode_vendor(profile, &[0; 38], &[0; 2], &[0; 6])
        .unwrap()
        .with_firmware(firmware)
        .state();
    let status = Observation::Known(openwave_core::hardware_status::Status {
        microphone_connected: true,
        headphones_connected: true,
        sample_rate_hz: 48_000,
        storing_settings: false,
        microphone_detection_raw: 12,
    });
    state.hardware_status = Some(status.clone());
    let mut mk2 = unit(3, serial, false);
    mk2.id.profile = profile;
    mk2.id.bus = 2;
    mk2.info.firmware = firmware.into();
    mk2.state = Observation::Known(state.clone());
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    let mut capture = capture(&node_name, Some(&capture_serial), Some(false));
    f.graph(vec![capture.clone()], IndexMap::new());
    f.barrier("mk2-capture-bound");
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.selected_unit, Some(mk2.id));
    assert_eq!(snapshot.units[0].desired_mute, Some(false));
    let input = snapshot
        .desired
        .sources
        .values()
        .find(|row| row.node_name == node_name)
        .expect("MK.2 capture is offered automatically")
        .id
        .clone();
    let personal = MixId::new("personal").unwrap();
    f.apply(AppCommand::SetCell {
        source: input.clone(),
        mix: personal,
        level: 0.5,
        muted: false,
        timing: EditTiming::Immediate,
    });

    f.apply(AppCommand::RemoveSource {
        source: input.clone(),
    });
    f.graph(vec![capture.clone()], IndexMap::new());
    f.barrier("mk2-still-connected");
    let snapshot = f.handle.snapshot();
    assert!(!snapshot.desired.sources.contains_key(&input));
    assert!(
        !snapshot
            .desired
            .matrix
            .cells
            .contains_key(&format!("{input}.personal"))
    );
    assert_eq!(snapshot.captures.as_slice(), [capture.clone()]);
    assert_eq!(snapshot.selected_unit, Some(mk2.id));
    assert_eq!(snapshot.units[0].desired_mute, None);
    assert_eq!(snapshot.units[0].state.known(), Some(&state));

    f.incoming.send(BackendEvent::UnitRetired(mk2.id)).unwrap();
    f.graph(vec![], IndexMap::new());
    f.barrier("mk2-unplugged");
    assert_eq!(f.handle.snapshot().selected_unit, None);
    mk2.id.address += 1;
    mk2.id.incarnation += 1;
    capture.identity.object_serial = "mk2-replugged".into();
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    f.graph(vec![capture.clone()], IndexMap::new());
    f.barrier("mk2-replugged");
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.selected_unit, Some(mk2.id));
    assert!(
        snapshot
            .desired
            .sources
            .values()
            .all(|row| row.node_name != node_name)
    );

    let sources =
        serde_json::from_slice(&std::fs::read(f.root.path().join("sources.json")).unwrap())
            .unwrap();
    let mixes =
        serde_json::from_slice(&std::fs::read(f.root.path().join("mixes.json")).unwrap()).unwrap();
    let preferences = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    drop(f);
    let mut fresh = Rig::new(sources, mixes, Some(("ui-state.json", &preferences)));
    fresh
        .incoming
        .send(BackendEvent::Unit(mk2.clone()))
        .unwrap();
    fresh.graph(vec![capture], IndexMap::new());
    fresh.barrier("mk2-fresh-controller");
    let snapshot = fresh.handle.snapshot();
    let selected = snapshot.selected_unit.unwrap();
    assert_eq!(mk2.id, selected);
    assert!(
        snapshot
            .preferences
            .offered_capture_nodes
            .contains(&node_name)
    );
    assert!(
        snapshot
            .desired
            .sources
            .values()
            .all(|row| row.node_name != node_name)
    );
    assert_eq!(
        snapshot.units[0].state.known().unwrap().hardware_status,
        Some(status)
    );

    let setting = DeviceSetting::HeadphoneDb(-18.25);
    let command = fresh.submit(AppCommand::SetDeviceSetting {
        unit: selected,
        setting,
        timing: EditTiming::Immediate,
    });
    let (job, target, settings) = fresh.device_job();
    assert_eq!(target, selected);
    assert_eq!(settings, [setting]);
    state.hp_volume_db = -18.25;
    fresh
        .incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(state.clone()),
        })
        .unwrap();
    assert!(matches!(
        fresh.result(command),
        CommandOutcome::Applied { .. }
    ));
    assert_eq!(fresh.handle.snapshot().units[0].state.known(), Some(&state));
}

#[test]
fn mk2_control_completions_keep_independently_polled_telemetry() {
    use openwave_core::{
        hardware_led::{BrightnessTarget, Change, LedBlock},
        hardware_meters,
        hardware_status::Status,
    };

    let mut f = Rig::new(json!({}), json!({}), None);
    let mut mk2 = unit(3, "MK2_FIXTURE", false);
    mk2.id.profile = ProfileId::WaveXlrMk2;
    mk2.info.firmware = "1.0.15".into();
    let config_readback = |headphone_level| {
        ConfigBuffer::decode_vendor(
            ProfileId::WaveXlrMk2,
            &[0; 38],
            &[headphone_level, 0],
            &[0; 6],
        )
        .unwrap()
        .with_firmware("1.0.15")
        .state()
    };
    let original_led = LedBlock::decode(&[204; openwave_core::hardware_led::LENGTH]).unwrap();
    let mut observed = config_readback(48);
    observed.hardware_status = Some(Observation::Known(Status {
        microphone_connected: true,
        headphones_connected: true,
        sample_rate_hz: 48_000,
        storing_settings: false,
        microphone_detection_raw: 12,
    }));
    observed.hardware_meters = Some(Observation::Known(
        hardware_meters::decode(&[48; 21]).unwrap(),
    ));
    observed.hardware_led = Some(Observation::Known(original_led.clone()));
    mk2.state = Observation::Known(observed.clone());
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    f.barrier("mk2-initial-telemetry");

    let complete = |f: &mut Rig, unit, setting, state| {
        let command = f.submit(AppCommand::SetDeviceSetting {
            unit,
            setting,
            timing: EditTiming::Immediate,
        });
        let (job, target, settings) = f.device_job();
        assert_eq!(target, unit);
        assert_eq!(settings, [setting]);
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit,
                result: Ok(state),
            })
            .unwrap();
        assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    };

    complete(
        &mut f,
        mk2.id,
        DeviceSetting::HeadphoneDb(-18.25),
        config_readback(73),
    );
    observed.hp_volume_db = -18.25;
    assert_eq!(f.handle.snapshot().units[0].state.known(), Some(&observed));

    let change = Change::Brightness {
        target: BrightnessTarget::Ring,
        percent: 50,
    };
    let mut edited_led = original_led;
    edited_led.apply(&[change]).unwrap();
    let mut led_readback = config_readback(73);
    led_readback.hardware_led = Some(Observation::Known(edited_led));
    observed.hardware_led = led_readback.hardware_led.clone();
    complete(
        &mut f,
        mk2.id,
        DeviceSetting::HardwareLed(change),
        led_readback,
    );
    assert_eq!(f.handle.snapshot().units[0].state.known(), Some(&observed));

    let error = OperationError::unavailable("short MK.2 meter read");
    observed.hardware_meters = Some(Observation::Unknown(error));
    mk2.state = Observation::Known(observed.clone());
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    f.barrier("mk2-failed-meter-read");
    assert_eq!(f.handle.snapshot().units[0].state.known(), Some(&observed));
    complete(
        &mut f,
        mk2.id,
        DeviceSetting::HeadphoneDb(-18.5),
        config_readback(74),
    );
    observed.hp_volume_db = -18.5;
    assert_eq!(f.handle.snapshot().units[0].state.known(), Some(&observed));

    mk2.state = Observation::Unknown(OperationError::unavailable("MK.2 USB read failed"));
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    f.barrier("mk2-failed-config-read");
    assert_eq!(f.handle.snapshot().units[0].state, mk2.state);

    f.incoming.send(BackendEvent::UnitRetired(mk2.id)).unwrap();
    mk2.id.incarnation += 1;
    mk2.state = Observation::Known(config_readback(74));
    f.incoming.send(BackendEvent::Unit(mk2.clone())).unwrap();
    f.barrier("mk2-replacement-incarnation");
    complete(
        &mut f,
        mk2.id,
        DeviceSetting::HeadphoneDb(-18.75),
        config_readback(75),
    );
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(snapshot.units[0].id, mk2.id);
    assert_eq!(snapshot.units[0].state.known(), Some(&config_readback(75)));
}

#[test]
fn corrupt_topology_never_creates_routes_or_replaces_original_bytes() {
    let mut f = Rig::new(json!({}), json!({}), Some(("sources.json", "{corrupt")));
    let rejected = f.submit(AppCommand::AddSource {
        source: Source::new("Music".into(), SourceKind::App),
    });
    assert!(matches!(f.result(rejected), CommandOutcome::Rejected(_)));
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::Routing { .. }))
    );
    assert_eq!(
        std::fs::read_to_string(f.root.path().join("sources.json")).unwrap(),
        "{corrupt"
    );
}

#[test]
fn remote_level_preserves_the_latest_mute_and_cancels_older_drag() {
    let mut f = Rig::new(
        json!({"music":{}}),
        json!({"music.personal":{"volume":0.8,"muted":false}}),
        None,
    );
    let mute = f.submit(AppCommand::ToggleCellMute {
        source: sid("music"),
        mix: mid("personal"),
    });
    let level = f.submit(AppCommand::SetCellLevel {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.3,
    });
    assert!(matches!(f.result(mute), CommandOutcome::Applied { .. }));
    assert!(matches!(f.result(level), CommandOutcome::Applied { .. }));
    let old = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.9,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let remote = f.submit(AppCommand::SetCellLevel {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.2,
    });
    assert!(matches!(f.result(old), CommandOutcome::Cancelled));
    assert!(matches!(f.result(remote), CommandOutcome::Applied { .. }));
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.desired.matrix.cells["music.personal"].volume, 0.2);
    assert!(snapshot.desired.matrix.cells["music.personal"].muted);
    assert!(snapshot.pending_cells.is_empty());
}

#[test]
fn stale_graph_cannot_restart_a_meter_for_a_previous_capture_binding() {
    use openwave_runtime::meter::{MeterEvent, MeterTarget};
    let mut f = Rig::new(
        json!({"mic":{"kind":"device","node_name":"mic_a"}}),
        json!({}),
        None,
    );
    let a = capture("mic_a", None, None);
    let b = capture("mic_b", None, None);
    let revision = f.handle.snapshot().revision;
    let observation = || MixerObservation {
        observation: Observation::Known(()),
        captures: vec![a.clone(), b.clone()],
        streams: vec![],
        outputs: vec![],
        default_sink: None,
        meter_targets: vec![MeterTarget {
            key: "src:mic".into(),
            node_name: a.node_name.clone(),
            identity: a.identity.clone(),
            raw: true,
            channels: 1,
        }],
        errors: vec![],
        mix_identities: IndexMap::new(),
        observed_at: std::time::Instant::now(),
        mix_publications: IndexMap::new(),
        recording_clients: IndexMap::new(),
        source_inputs: IndexMap::new(),
        silent_sources: HashMap::new(),
        revision,
    };
    f.incoming.send(BackendEvent::Graph(observation())).unwrap();
    f.barrier("first-meter");
    f.incoming
        .send(BackendEvent::Meter(MeterEvent {
            key: "src:mic".into(),
            identity: a.identity.clone(),
            generation: 1,
            peak: 0.5,
        }))
        .unwrap();
    f.barrier("first-peak");
    assert_eq!(f.handle.snapshot().meters["src:mic"], 0.5);
    f.apply(AppCommand::EditSource {
        source: sid("mic"),
        changes: SourceEdit {
            node_name: Some("mic_b".into()),
            ..SourceEdit::default()
        },
    });
    assert!(!f.handle.snapshot().meters.contains_key("src:mic"));
    f.incoming.send(BackendEvent::Graph(observation())).unwrap();
    f.incoming
        .send(BackendEvent::Meter(MeterEvent {
            key: "src:mic".into(),
            identity: a.identity.clone(),
            generation: 1,
            peak: 0.9,
        }))
        .unwrap();
    f.barrier("stale-meter");
    assert!(!f.handle.snapshot().meters.contains_key("src:mic"));
}

#[test]
fn mute_during_pending_drag_commits_the_preview_without_reopening_old_gain() {
    let mut f = Rig::new(
        json!({"music":{}}),
        json!({"music.personal":{"volume":0.8,"muted":true,"note":"keep"}}),
        None,
    );
    f.drain();
    let drag = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.1,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let mute = f.submit(AppCommand::ToggleCellMute {
        source: sid("music"),
        mix: mid("personal"),
    });
    assert!(matches!(f.result(drag), CommandOutcome::Cancelled));
    assert!(matches!(f.result(mute), CommandOutcome::Applied { .. }));
    let snapshot = f.handle.snapshot();
    let cell = &snapshot.desired.matrix.cells["music.personal"];
    assert_eq!(cell.volume, 0.1);
    assert!(cell.muted);
    assert_eq!(cell.extra["note"], "keep");
    assert!(snapshot.pending_cells.is_empty());
    thread::sleep(Duration::from_millis(220));
    f.barrier("mute-survives-debounce");
    let routed: Vec<_> = f
        .drain()
        .into_iter()
        .filter_map(|command| match command {
            BackendCommand::Routing { desired, .. } => {
                Some(desired.matrix.cells["music.personal"].clone())
            }
            _ => None,
        })
        .collect();
    assert!(!routed.is_empty());
    assert!(routed.iter().all(|cell| cell.volume == 0.1 && cell.muted));
    let persisted: Value =
        serde_json::from_slice(&std::fs::read(f.root.path().join("mixes.json")).unwrap()).unwrap();
    assert_eq!(persisted["music.personal"]["volume"], 0.1);
    assert_eq!(persisted["music.personal"]["muted"], true);
}

#[test]
fn atomic_displayed_mute_supersedes_a_pending_drag() {
    let mut f = Rig::new(
        json!({"music":{}}),
        json!({"music.personal":{"volume":0.8,"muted":true}}),
        None,
    );
    let drag = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.1,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let mute = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.1,
        muted: true,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.result(drag), CommandOutcome::Cancelled));
    assert!(matches!(f.result(mute), CommandOutcome::Applied { .. }));
    let snapshot = f.handle.snapshot();
    assert_eq!(snapshot.desired.matrix.cells["music.personal"].volume, 0.1);
    assert!(snapshot.desired.matrix.cells["music.personal"].muted);
    assert!(snapshot.pending_cells.is_empty());
}

#[test]
fn removing_a_mix_send_checks_its_displayed_state_and_leaves_other_sends_pending() {
    let mut f = Rig::new(
        json!({"music":{}, "voice":{}}),
        json!({
            "music.personal":{"volume":0.8,"muted":true},
            "music.record":{"volume":0.5,"muted":false},
            "voice.personal":{"volume":0.6,"muted":false},
        }),
        None,
    );
    let sources = std::fs::read(f.root.path().join("sources.json")).unwrap();
    let target_drag = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.3,
        muted: true,
        timing: EditTiming::Debounced,
    });
    let sibling_drag = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("record"),
        level: 0.4,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let stale = f.submit(AppCommand::RemoveMixSend {
        source: sid("music"),
        mix: mid("personal"),
        expected_level: 0.8,
        expected_muted: true,
    });
    let remove = f.submit(AppCommand::RemoveMixSend {
        source: sid("music"),
        mix: mid("personal"),
        expected_level: 0.3,
        expected_muted: true,
    });
    assert!(matches!(f.result(stale), CommandOutcome::Rejected(_)));
    assert!(matches!(f.result(target_drag), CommandOutcome::Cancelled));
    assert!(matches!(f.result(remove), CommandOutcome::Applied { .. }));
    assert!(matches!(
        f.result(sibling_drag),
        CommandOutcome::Applied { .. }
    ));
    let snapshot = f.handle.snapshot();
    assert!(snapshot.pending_cells.is_empty());
    assert!(!snapshot.desired.matrix.cells.contains_key("music.personal"));
    assert_eq!(snapshot.desired.matrix.cells["music.record"].volume, 0.4);
    assert_eq!(snapshot.desired.matrix.cells["voice.personal"].volume, 0.6);
    let persisted = std::fs::read(f.root.path().join("mixes.json")).unwrap();
    let persisted: Value = serde_json::from_slice(&persisted).unwrap();
    assert!(persisted.get("music.personal").is_none());
    assert_eq!(persisted["music.record"]["volume"], 0.4);
    assert_eq!(persisted["voice.personal"]["volume"], 0.6);
    assert_eq!(
        std::fs::read(f.root.path().join("sources.json")).unwrap(),
        sources
    );
}

#[test]
fn offered_capture_marker_survives_removal_of_the_last_source() {
    let node = "alsa_input.usb-Elgato_Systems_Elgato_Wave_XLR_shared.analog-stereo";
    let mut f = Rig::new(
        json!({"a":{"kind":"device","node_name":node},"b":{"kind":"device","node_name":node}}),
        json!({}),
        None,
    );
    f.apply(AppCommand::SetPreferences {
        changes: PreferencesEdit {
            offered_capture_nodes: Some(vec![node.into()]),
            ..PreferencesEdit::default()
        },
    });
    f.apply(AppCommand::RemoveSource { source: sid("a") });
    assert_eq!(
        f.handle.snapshot().preferences.offered_capture_nodes,
        vec![node.to_string()]
    );
    f.apply(AppCommand::RemoveSource { source: sid("b") });
    assert_eq!(
        f.handle.snapshot().preferences.offered_capture_nodes,
        vec![node.to_string()]
    );
    f.graph(vec![capture(node, None, None)], IndexMap::new());
    f.barrier("not-offered-again");
    assert!(
        !f.handle
            .snapshot()
            .desired
            .sources
            .values()
            .any(|row| row.node_name == node && row.protected)
    );
}

#[test]
fn language_preference_persists_without_routing_or_renaming_user_data() {
    let custom_mix = json!({"personal":{
        "name":"Personal Mix / 私の音", "sink":"openwave_personal_mix",
        "description":"My existing output", "custom":{"keep":true}
    }})
    .to_string();
    let mut f = Rig::new(
        json!({"mic":{"kind":"device","node_name":"external_mic","name":"My microphone"}}),
        json!({}),
        Some(("mixdefs.json", &custom_mix)),
    );
    f.graph(
        vec![capture("external_mic", None, Some(false))],
        IndexMap::new(),
    );
    f.barrier("language-ready");
    let before = f.handle.snapshot();
    let source_bytes = std::fs::read(f.root.path().join("sources.json")).unwrap();
    let mix_bytes = std::fs::read(f.root.path().join("mixdefs.json")).unwrap();
    f.drain();

    for language in [LanguagePreference::German, LanguagePreference::English] {
        f.apply(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                language: Some(language),
                ..PreferencesEdit::default()
            },
        });
        f.barrier("language-applied");
        let after = f.handle.snapshot();
        assert_eq!(after.preferences.language, language);
        assert!(std::sync::Arc::ptr_eq(&before.desired, &after.desired));
        assert_eq!(after.captures, before.captures);
        assert_eq!(after.lifecycle, Lifecycle::Running);
        assert!(
            f.drain().is_empty(),
            "language edits must not dispatch backend commands"
        );
        assert_eq!(
            std::fs::read(f.root.path().join("sources.json")).unwrap(),
            source_bytes
        );
        assert_eq!(
            std::fs::read(f.root.path().join("mixdefs.json")).unwrap(),
            mix_bytes
        );
    }
    let raw = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["language"],
        "en"
    );
    let reloaded = Rig::new(json!({}), json!({}), Some(("ui-state.json", &raw)));
    assert_eq!(
        reloaded.handle.snapshot().preferences.language,
        LanguagePreference::English
    );
}

#[test]
fn compact_window_preferences_persist_independently_of_the_main_layout() {
    let mut f = Rig::new(json!({}), json!({}), None);
    f.barrier("compact-windows-ready");
    let before = f.handle.snapshot();
    assert!(!before.preferences.compact_vertical_window.open);
    assert!(!before.preferences.compact_horizontal_window.open);
    f.drain();
    let horizontal = CompactWindowPreferences {
        width: 900,
        height: 410,
        open: true,
    };
    for (vertical, horizontal) in [
        (
            Some(CompactWindowPreferences {
                width: 420,
                height: 700,
                open: true,
            }),
            None,
        ),
        (None, Some(horizontal)),
        (
            Some(CompactWindowPreferences {
                width: 420,
                height: 700,
                open: false,
            }),
            None,
        ),
    ] {
        f.apply(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                compact_vertical_window: vertical,
                compact_horizontal_window: horizontal,
                ..Default::default()
            },
        });
    }
    f.barrier("compact-windows-saved");
    let after = f.handle.snapshot();
    assert_eq!(after.preferences.layout, before.preferences.layout);
    assert_eq!(
        after.preferences.compact_view,
        before.preferences.compact_view
    );
    assert!(std::sync::Arc::ptr_eq(&before.desired, &after.desired));
    assert!(f.drain().is_empty());
    let raw = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    let reloaded = Rig::new(json!({}), json!({}), Some(("ui-state.json", &raw)));
    let saved = reloaded.handle.snapshot();
    assert_eq!(saved.preferences.compact_horizontal_window, horizontal);
    assert_eq!(
        saved.preferences.compact_vertical_window,
        CompactWindowPreferences {
            width: 420,
            height: 700,
            open: false,
        }
    );
}

#[test]
fn obs_preferences_persist_without_dispatching_audio_or_usb_commands() {
    let mut f = Rig::new(json!({}), json!({}), None);
    f.barrier("obs-ready");
    let before = f.handle.snapshot();
    f.drain();
    let obs = ObsPreferences {
        port: 14455,
        auto_connect: true,
        automatic_backups: false,
    };
    f.apply(AppCommand::SetPreferences {
        changes: PreferencesEdit {
            obs: Some(obs),
            ..Default::default()
        },
    });
    f.barrier("obs-saved");
    let after = f.handle.snapshot();
    assert_eq!(after.preferences.obs, obs);
    assert!(std::sync::Arc::ptr_eq(&before.desired, &after.desired));
    assert_eq!(after.captures, before.captures);
    assert!(
        f.drain().is_empty(),
        "OBS preferences must not dispatch audio/USB work"
    );
    let raw = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    let persisted: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        persisted["obs"],
        json!({"port":14455,"auto_connect":true,"automatic_backups":false})
    );
    let reloaded = Rig::new(json!({}), json!({}), Some(("ui-state.json", &raw)));
    assert_eq!(reloaded.handle.snapshot().preferences.obs, obs);
}

#[test]
fn mixer_layout_preference_persists_across_reload() {
    let mut f = Rig::new(json!({}), json!({}), None);
    assert_eq!(
        f.handle.snapshot().preferences.layout,
        openwave_core::model::MixerLayout::Matrix
    );
    f.apply(AppCommand::SetPreferences {
        changes: PreferencesEdit {
            layout: Some(openwave_core::model::MixerLayout::CompactHorizontal),
            ..PreferencesEdit::default()
        },
    });
    assert_eq!(
        f.handle.snapshot().preferences.layout,
        openwave_core::model::MixerLayout::CompactHorizontal
    );
    let persisted_raw = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    let persisted: Value = serde_json::from_str(&persisted_raw).unwrap();
    assert_eq!(persisted["layout"], "compact_horizontal");
    let reloaded = Rig::new(
        json!({}),
        json!({}),
        Some(("ui-state.json", &persisted_raw)),
    );
    assert_eq!(
        reloaded.handle.snapshot().preferences.layout,
        openwave_core::model::MixerLayout::CompactHorizontal
    );
}

#[test]
fn matrix_fader_visibility_persists_per_mix_without_changing_routing() {
    let mut f = Rig::new(json!({}), json!({}), None);
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();
    f.barrier("matrix-faders-ready");
    let before = f.handle.snapshot();
    assert!(before.preferences.matrix_hidden_faders.is_empty());
    f.drain();
    for (mix, hidden) in [(&personal, true), (&record, true), (&personal, false)] {
        f.apply(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                matrix_hide_faders: Some((mix.clone(), hidden)),
                ..Default::default()
            },
        });
    }
    f.barrier("matrix-faders-saved");
    let after = f.handle.snapshot();
    assert_eq!(
        after
            .preferences
            .matrix_hidden_faders
            .iter()
            .collect::<Vec<_>>(),
        [&record]
    );
    assert!(std::sync::Arc::ptr_eq(&before.desired, &after.desired));
    assert!(f.drain().is_empty());

    let raw = std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap();
    let reloaded = Rig::new(json!({}), json!({}), Some(("ui-state.json", &raw)));
    assert_eq!(
        reloaded.handle.snapshot().preferences.matrix_hidden_faders,
        after.preferences.matrix_hidden_faders
    );
}

#[test]
fn capture_removal_does_not_publish_topology_when_preferences_are_corrupt() {
    let mut f = Rig::new(json!({}), json!({}), Some(("ui-state.json", "{corrupt")));
    let node = "alsa_input.usb-Elgato_Systems_Elgato_Wave_XLR_corrupt.analog-stereo";
    f.graph(vec![capture(node, None, None)], IndexMap::new());
    f.barrier("offered");
    let source = f
        .handle
        .snapshot()
        .desired
        .sources
        .values()
        .find(|row| row.node_name == node)
        .unwrap()
        .id
        .clone();
    f.graph(vec![], IndexMap::new());
    f.barrier("unplugged");
    let before = std::fs::read(f.root.path().join("sources.json")).unwrap();
    let removal = f.submit(AppCommand::RemoveSource {
        source: source.clone(),
    });
    assert!(
        matches!(f.result(removal), CommandOutcome::Rejected(error) if error.code == ErrorCode::CorruptStore)
    );
    assert!(f.handle.snapshot().desired.sources.contains_key(&source));
    assert_eq!(
        std::fs::read(f.root.path().join("sources.json")).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read_to_string(f.root.path().join("ui-state.json")).unwrap(),
        "{corrupt"
    );
}

#[test]
fn outdated_usb_rule_asks_for_a_usb_update_through_the_same_setup() {
    let f = Rig::controlled(json!({}), json!({}), None, None, None);
    f.incoming
        .send(BackendEvent::Status {
            service: String::new(),
            setup_required: true,
            usb_update: true,
        })
        .unwrap();
    f.wait(|snapshot| snapshot.setup_phase == SetupPhase::UsbUpdate);
    assert!(f.handle.snapshot().setup_required);
    f.submit(AppCommand::RunSetup);
    f.wait(|snapshot| snapshot.setup_phase == SetupPhase::Running);
}

#[test]
fn repeated_activation_failures_remain_retryable_without_running_host_setup() {
    let (release, activation) = mpsc::channel();
    let mut f = Rig::controlled(json!({}), json!({}), None, Some(activation), None);
    f.incoming
        .send(BackendEvent::Status {
            service: "setup-required".into(),
            setup_required: true,
            usb_update: false,
        })
        .unwrap();
    f.wait(|snapshot| snapshot.setup_phase == SetupPhase::Required);
    let setup = f.submit(AppCommand::RunSetup);
    f.wait(|snapshot| snapshot.setup_phase == SetupPhase::Running);
    f.incoming
        .send(BackendEvent::Setup {
            job: setup.0,
            result: Ok(openwave_runtime::setup::SetupOutcome {
                needs_replug: true,
                message: "replug".into(),
            }),
        })
        .unwrap();
    assert!(matches!(f.result(setup), CommandOutcome::Applied { .. }));
    assert!(matches!(
        f.handle.snapshot().setup_phase,
        SetupPhase::Replug(_)
    ));
    f.drain();
    for succeeds in [false, false, true] {
        let command = f.submit(AppCommand::ContinueSetup);
        loop {
            match f.commands.recv_timeout(Duration::from_secs(5)).unwrap() {
                BackendCommand::Activate => break,
                BackendCommand::Setup { .. } => panic!("activation must not rerun host setup"),
                _ => {}
            }
        }
        assert_eq!(f.handle.snapshot().setup_phase, SetupPhase::Starting);
        release
            .send(if succeeds {
                Ok(())
            } else {
                Err(OperationError::unavailable("vendor control busy"))
            })
            .unwrap();
        let outcome = f.result(command);
        if succeeds {
            assert!(matches!(outcome, CommandOutcome::Applied { .. }));
            assert_eq!(f.handle.snapshot().setup_phase, SetupPhase::Ready);
            assert!(!f.handle.snapshot().setup_required);
        } else {
            assert!(matches!(outcome, CommandOutcome::Rejected(_)));
            assert!(matches!(
                f.handle.snapshot().setup_phase,
                SetupPhase::ActivationFailed(_)
            ));
        }
        assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Running);
    }
}

#[test]
fn failed_quit_keeps_mutations_frozen_and_allows_drain_retry() {
    let (release, shutdown) = mpsc::channel();
    let mut f = Rig::controlled(json!({"music":{}}), json!({}), None, None, Some(shutdown));
    let a = unit(1, "A", false);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.barrier("unit");
    let admitted = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(2560),
        timing: EditTiming::Immediate,
    });
    let (job, target, _) = f.device_job();
    let pending = f.submit(AppCommand::SetCell {
        source: sid("music"),
        mix: mid("personal"),
        level: 0.1,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let quit = f.submit(AppCommand::Shutdown);
    f.wait(|snapshot| snapshot.lifecycle == Lifecycle::Draining);
    assert!(f.handle.snapshot().pending_cells.is_empty());
    assert!(
        f.handle
            .submit(AppCommand::SetSourceMute {
                source: sid("music"),
                muted: true
            })
            .is_err()
    );
    let mut state = a.state.known().unwrap().clone();
    state.gain_raw = 2560;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(state),
        })
        .unwrap();
    let failure = ShutdownError {
        message: "owned graph cleanup is incomplete".into(),
        issues: vec![OperationIssue {
            target: "mixer".into(),
            message: "discovery changed".into(),
        }],
    };
    release.send(Err(failure.clone())).unwrap();
    assert!(matches!(f.result(admitted), CommandOutcome::Applied { .. }));
    assert!(matches!(f.result(pending), CommandOutcome::Cancelled));
    assert!(matches!(f.result(quit), CommandOutcome::Rejected(_)));
    assert_eq!(
        f.shutdown_finished
            .recv_timeout(Duration::from_secs(5))
            .unwrap(),
        Err(failure)
    );
    f.wait(|snapshot| snapshot.lifecycle == Lifecycle::Frozen);
    assert_eq!(
        f.handle
            .snapshot()
            .units
            .iter()
            .find(|unit| unit.id == a.id)
            .unwrap()
            .state
            .known()
            .unwrap()
            .gain_raw,
        2560
    );
    assert!(
        f.handle
            .submit(AppCommand::SetSourceMute {
                source: sid("music"),
                muted: true
            })
            .is_err()
    );
    let retry = f.submit(AppCommand::Shutdown);
    f.wait(|snapshot| snapshot.lifecycle == Lifecycle::Draining);
    release.send(Ok(())).unwrap();
    assert!(matches!(f.result(retry), CommandOutcome::Applied { .. }));
    f.wait(|snapshot| snapshot.lifecycle == Lifecycle::Stopped);
    assert_eq!(
        f.shutdown_finished
            .recv_timeout(Duration::from_secs(5))
            .unwrap(),
        Ok(())
    );
    f.handle.wait_stopped().unwrap();
    f.pump.take().unwrap().join().unwrap();
    assert!(matches!(
        f.completed.try_recv(),
        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn protected_source_can_be_removed_while_graph_is_unknown() {
    let mut f = Rig::new(
        json!({"mic":{"kind":"device","node_name":"mic_a","protected":true}}),
        json!({}),
        None,
    );
    f.incoming
        .send(BackendEvent::Graph(MixerObservation::default()))
        .unwrap();
    f.barrier("discovery-unavailable");
    f.apply(AppCommand::RemoveSource { source: sid("mic") });
    assert!(!f.handle.snapshot().desired.sources.contains_key("mic"));
    assert!(
        f.handle
            .snapshot()
            .preferences
            .offered_capture_nodes
            .contains(&"mic_a".into())
    );
}

fn mixed_group_fixture() -> (Rig, UnitSnapshot) {
    mixed_group_fixture_for(ProfileId::WaveXlr)
}

fn mixed_group_fixture_for(profile: ProfileId) -> (Rig, UnitSnapshot) {
    let f = Rig::new(
        json!({
            "a":{"kind":"device","node_name":"external_mic","muted":false,"group":"Mics"},
            "b":{"kind":"device","node_name":"wave_mic","muted":true,"group":"Mics"},
            "other":{"kind":"app","name":"Other","muted":true,"group":"Other"}
        }),
        json!({"a.personal":{"volume":0.7,"muted":false},"b.personal":{"volume":0.7,"muted":false}}),
        None,
    );
    let mut b = unit(2, "B", true);
    b.id.profile = profile;
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.graph(
        vec![
            capture("external_mic", None, Some(false)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("mixed-bound");
    f.drain();
    (f, b)
}

fn request_wave_open(f: &Rig) -> CommandId {
    let command = f.submit(AppCommand::SetSourceMute {
        source: sid("b"),
        muted: false,
    });
    f.wait(|s| !s.desired.sources["b"].muted);
    f.barrier("wave-requested");
    let commands = f.drain();
    assert!(commands.iter().any(|c| matches!(c, BackendCommand::CaptureMute { node_name, muted: true, .. } if node_name == "external_mic")));
    assert_no_wave_open(commands);
    command
}

fn assert_no_wave_open(commands: Vec<BackendCommand>) {
    for command in commands {
        match command {
            BackendCommand::Device { settings, .. } => {
                assert!(!settings.contains(&DeviceSetting::Mute(false)))
            }
            BackendCommand::Routing { desired, .. } => assert!(desired.sources["b"].muted),
            _ => {}
        }
    }
}

#[test]
fn remote_mic_unmute_waits_for_the_other_group_source_to_be_silent() {
    let (mut f, b) = mixed_group_fixture_for(ProfileId::WaveXlrMk2);
    let command = f.submit(AppCommand::ToggleMicMute {
        device: b.mk2_control_id().unwrap(),
        incarnation: b.id.incarnation,
    });
    f.wait(|snapshot| !snapshot.desired.sources["b"].muted);
    f.barrier("remote mic unmute held");
    let commands = f.drain();
    assert!(commands.iter().any(|c| matches!(c, BackendCommand::CaptureMute { node_name, muted: true, .. } if node_name == "external_mic")));
    assert_no_wave_open(commands);
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("remote mic unmute peer silenced");
    let (job, target, settings) = f.device_job();
    assert_eq!((target, settings), (b.id, vec![DeviceSetting::Mute(false)]));
    let mut state = b.state.known().unwrap().clone();
    state.muted = false;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(state),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    assert!(f.handle.snapshot().desired.sources["a"].muted);
}

#[test]
fn mixed_group_requests_silence_for_unchanged_saved_muted_peer() {
    let mut f = Rig::new(
        json!({
            "a":{"kind":"device","node_name":"external_mic","muted":true,"group":"Mics"},
            "b":{"kind":"device","node_name":"wave_mic","muted":true,"group":"Mics"}
        }),
        json!({"a.personal":{"volume":0.7},"b.personal":{"volume":0.7}}),
        None,
    );
    let b = unit(2, "B", true);
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.graph(
        vec![
            capture("external_mic", None, Some(false)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("saved-mute-baseline");
    assert!(f.handle.snapshot().desired.sources["a"].muted);
    f.drain();
    let command = request_wave_open(&f);
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("saved-peer-silenced");
    let (job, target, settings) = f.device_job();
    assert_eq!(target, b.id);
    assert_eq!(settings, vec![DeviceSetting::Mute(false)]);
    let mut opened = b.state.known().unwrap().clone();
    opened.muted = false;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(opened),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    assert!(f.handle.snapshot().desired.sources["a"].muted);
    assert!(!f.handle.snapshot().desired.sources["b"].muted);
}

#[test]
fn mixed_group_proven_absent_peer_releases_only_after_current_observation() {
    let mut f = Rig::new(
        json!({
            "a":{"kind":"device","node_name":"external_mic","muted":true,"group":"Mics"},
            "b":{"kind":"device","node_name":"wave_mic","muted":true,"group":"Mics"},
            "music":{"kind":"app","muted":false}
        }),
        json!({"a.personal":{"volume":0.7},"b.personal":{"volume":0.7}}),
        None,
    );
    let b = unit(2, "B", true);
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    let observed = vec![capture("wave_mic", Some("B"), Some(true))];
    f.graph(observed.clone(), IndexMap::new());
    f.barrier("peer-initially-absent");
    f.drain();
    let request = f.submit(AppCommand::SetSourceMute {
        source: sid("b"),
        muted: false,
    });
    f.wait(|s| !s.desired.sources["b"].muted);
    f.barrier("absent-peer-open-requested");
    assert_no_wave_open(f.drain());
    f.incoming
        .send(BackendEvent::Graph(MixerObservation::default()))
        .unwrap();
    f.barrier("absence-not-inferred-from-unknown");
    assert_no_wave_open(f.drain());
    f.graph(observed, IndexMap::new());
    f.barrier("current-peer-absence-proven");
    let (job, target, settings) = f.device_job();
    assert_eq!(target, b.id);
    assert_eq!(settings, vec![DeviceSetting::Mute(false)]);
    let mut opened = b.state.known().unwrap().clone();
    opened.muted = false;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(opened),
        })
        .unwrap();
    assert!(matches!(f.result(request), CommandOutcome::Applied { .. }));
    assert!(f.handle.snapshot().desired.sources["a"].muted);
    assert!(!f.handle.snapshot().desired.sources["music"].muted);
}

#[test]
fn mixed_group_ambiguous_peer_is_not_proven_absent() {
    let mut f = Rig::new(
        json!({
            "a":{"kind":"device","node_name":"external_mic","muted":true,"group":"Mics"},
            "b":{"kind":"device","node_name":"wave_mic","muted":true,"group":"Mics"}
        }),
        json!({"b.personal":{"volume":0.7}}),
        None,
    );
    let b = unit(2, "B", true);
    f.incoming.send(BackendEvent::Unit(b)).unwrap();
    let first = capture("external_mic", None, Some(true));
    let mut duplicate = first.clone();
    duplicate.identity.object_serial = "different-capture".into();
    duplicate.node_id = 11;
    let observed = vec![first, duplicate, capture("wave_mic", Some("B"), Some(true))];
    f.graph(observed.clone(), IndexMap::new());
    f.barrier("ambiguous-peer-bound");
    f.drain();
    let request = f.submit(AppCommand::SetSourceMute {
        source: sid("b"),
        muted: false,
    });
    f.wait(|s| !s.desired.sources["b"].muted);
    f.barrier("ambiguous-peer-requested");
    assert_no_wave_open(f.drain());
    f.graph(observed, IndexMap::new());
    f.barrier("ambiguous-peer-still-not-silence");
    assert_no_wave_open(f.drain());
    f.apply(AppCommand::Shutdown);
    assert!(matches!(f.result(request), CommandOutcome::Cancelled));
}

#[test]
fn shared_wave_handover_requires_row_silence_without_muting_other_group() {
    let mut f = Rig::new(
        json!({
            "a":{"kind":"device","node_name":"wave_a","muted":false,"group":"Mics"},
            "b":{"kind":"device","node_name":"wave_b","muted":true,"group":"Mics"},
            "c":{"kind":"device","node_name":"wave_a","muted":false,"group":"Other"}
        }),
        json!({"a.personal":{"volume":0.7},"b.personal":{"volume":0.7},"c.personal":{"volume":0.5}}),
        None,
    );
    let a = unit(1, "A", false);
    let b = unit(2, "B", true);
    f.incoming.send(BackendEvent::Unit(a.clone())).unwrap();
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    let captures = vec![
        capture("wave_a", Some("A"), Some(false)),
        capture("wave_b", Some("B"), Some(true)),
    ];
    f.graph(captures.clone(), IndexMap::new());
    f.barrier("shared-input-bound");
    let stale_revision = f.handle.snapshot().revision;
    f.drain();
    let command = f.submit(AppCommand::SetSourceMute {
        source: sid("b"),
        muted: false,
    });
    f.wait(|s| !s.desired.sources["b"].muted);
    f.barrier("shared-opening-requested");
    let mut shared_job = None;
    for command in f.drain() {
        match command {
            BackendCommand::Device {
                job,
                unit,
                settings,
            } => {
                assert_eq!(unit, a.id, "B must wait for A's row silence");
                assert_eq!(settings, vec![DeviceSetting::Mute(false)]);
                assert!(shared_job.replace(job).is_none());
            }
            BackendCommand::CaptureMute { .. } => panic!("shared capture must stay open"),
            BackendCommand::Routing { desired, .. } => {
                assert!(desired.sources["a"].muted);
                assert!(desired.sources["b"].muted);
                assert!(!desired.sources["c"].muted);
            }
            _ => {}
        }
    }
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job: shared_job.expect("shared unit remains open for C"),
            unit: a.id,
            result: Ok(a.state.known().unwrap().clone()),
        })
        .unwrap();
    f.barrier("shared-device-open-is-not-row-silence");
    assert_no_wave_open(f.drain());
    assert!(f.handle.snapshot().desired.sources["a"].muted);
    assert!(!f.handle.snapshot().desired.sources["c"].muted);
    // Neither stale routing proof nor another node generation may release B.
    for (label, revision, identity) in [
        (
            "stale-row-silence",
            stale_revision,
            captures[0].identity.clone(),
        ),
        (
            "wrong-row-generation",
            f.handle.snapshot().revision,
            NodeIdentity {
                server_cookie: 99,
                object_serial: "replacement".into(),
            },
        ),
    ] {
        f.incoming
            .send(BackendEvent::Graph(MixerObservation {
                observation: Observation::Known(()),
                captures: captures.clone(),
                silent_sources: HashMap::from([(sid("a"), identity)]),
                revision,
                ..Default::default()
            }))
            .unwrap();
        f.barrier(label);
        assert_no_wave_open(f.drain());
    }
    f.incoming
        .send(BackendEvent::Graph(MixerObservation {
            observation: Observation::Known(()),
            captures: captures.clone(),
            silent_sources: HashMap::from([(sid("a"), captures[0].identity.clone())]),
            revision: f.handle.snapshot().revision,
            ..Default::default()
        }))
        .unwrap();
    f.barrier("exact-row-silence");
    let (job, target, settings) = f.device_job();
    assert_eq!(target, b.id);
    assert_eq!(settings, vec![DeviceSetting::Mute(false)]);
    let mut opened = b.state.known().unwrap().clone();
    opened.muted = false;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(opened),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
    f.incoming.send(BackendEvent::Unit(a)).unwrap();
    f.barrier("same-value-shared-unit-poll");
    let snapshot = f.handle.snapshot();
    assert!(snapshot.desired.sources["a"].muted);
    assert!(!snapshot.desired.sources["b"].muted);
    assert!(!snapshot.desired.sources["c"].muted);
    for command in f.drain() {
        if let BackendCommand::Device { unit, settings, .. } = command {
            assert!(
                unit != target || !settings.contains(&DeviceSetting::Mute(true)),
                "unrelated group reconciliation must not close B"
            );
        }
    }
}

#[test]
fn mixed_group_waits_for_exact_capture_silence_without_blocking_other_groups() {
    let (mut f, b) = mixed_group_fixture();
    let command = request_wave_open(&f);
    f.incoming
        .send(BackendEvent::Graph(MixerObservation::default()))
        .unwrap();
    f.barrier("graph-unknown");
    assert_no_wave_open(f.drain());
    f.graph(
        vec![
            capture("external_mic", None, None),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("silence-unknown");
    assert_no_wave_open(f.drain());
    f.incoming
        .send(BackendEvent::Error(OperationIssue {
            target: "capture external_mic".into(),
            message: "mute failed".into(),
        }))
        .unwrap();
    f.graph(
        vec![
            capture("external_mic", None, Some(false)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("silence-failed");
    assert_no_wave_open(f.drain());
    f.apply(AppCommand::SetSourceMute {
        source: sid("other"),
        muted: false,
    });
    assert!(!f.handle.snapshot().desired.sources["other"].muted);
    assert_no_wave_open(f.drain());
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("silence-confirmed");
    let (job, target, settings) = f.device_job();
    assert_eq!(target, b.id);
    assert_eq!(settings, vec![DeviceSetting::Mute(false)]);
    let mut opened = b.state.known().unwrap().clone();
    opened.muted = false;
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(opened),
        })
        .unwrap();
    assert!(matches!(f.result(command), CommandOutcome::Applied { .. }));
}

#[test]
fn mixed_group_rejects_stale_revision_and_replacement_silence_acknowledgements() {
    let (mut f, _) = mixed_group_fixture();
    let stale_revision = f.handle.snapshot().revision;
    let command = request_wave_open(&f);
    f.incoming
        .send(BackendEvent::Graph(MixerObservation {
            observation: Observation::Known(()),
            captures: vec![
                capture("external_mic", None, Some(true)),
                capture("wave_mic", Some("B"), Some(true)),
            ],
            streams: vec![],
            outputs: vec![],
            default_sink: None,
            meter_targets: vec![],
            mix_identities: IndexMap::new(),
            observed_at: std::time::Instant::now(),
            mix_publications: IndexMap::new(),
            recording_clients: IndexMap::new(),
            source_inputs: IndexMap::new(),
            errors: vec![],
            silent_sources: HashMap::new(),
            revision: stale_revision,
        }))
        .unwrap();
    f.barrier("stale-silence");
    assert_no_wave_open(f.drain());
    let mut replacement = capture("external_mic", None, Some(true));
    replacement.identity.server_cookie += 1;
    f.graph(
        vec![replacement, capture("wave_mic", Some("B"), Some(true))],
        IndexMap::new(),
    );
    f.barrier("replacement-silence");
    assert!(matches!(f.result(command), CommandOutcome::Cancelled));
    assert_no_wave_open(f.drain());
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("old-identity-returned");
    assert_no_wave_open(f.drain());
}

#[test]
fn mixed_group_cancels_superseded_open_before_late_silence() {
    let (mut f, b) = mixed_group_fixture();
    let command = request_wave_open(&f);
    let superseding = f.submit(AppCommand::SetSourceMute {
        source: sid("b"),
        muted: true,
    });
    let (job, target, settings) = f.device_job();
    assert_eq!(settings, vec![DeviceSetting::Mute(true)]);
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Ok(b.state.known().unwrap().clone()),
        })
        .unwrap();
    assert!(matches!(
        f.result(superseding),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(f.result(command), CommandOutcome::Cancelled));
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("late-silence");
    assert_no_wave_open(f.drain());
}

#[test]
fn mixed_group_newer_device_mute_wins_across_unknown_graph_and_late_silence() {
    for toggle in [false, true] {
        let (mut f, b) = mixed_group_fixture();
        let opening = request_wave_open(&f);
        f.incoming
            .send(BackendEvent::Graph(MixerObservation::default()))
            .unwrap();
        f.barrier("mute-graph-unknown");
        let superseding = f.submit(if toggle {
            AppCommand::ToggleDeviceMute { unit: b.id }
        } else {
            AppCommand::SetDeviceSetting {
                unit: b.id,
                setting: DeviceSetting::Mute(true),
                timing: EditTiming::Immediate,
            }
        });
        f.wait(|s| s.desired.sources["b"].muted);
        f.barrier("newer-device-mute");
        let commands = f.drain();
        let (job, target) = commands
            .iter()
            .find_map(|command| match command {
                BackendCommand::Device {
                    job,
                    unit,
                    settings,
                } if *unit == b.id && settings == &vec![DeviceSetting::Mute(true)] => {
                    Some((*job, *unit))
                }
                _ => None,
            })
            .expect("newer captured B mute dispatched");
        assert_no_wave_open(commands);
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: target,
                result: Ok(b.state.known().unwrap().clone()),
            })
            .unwrap();
        f.graph(
            vec![
                capture("external_mic", None, Some(true)),
                capture("wave_mic", Some("B"), Some(true)),
            ],
            IndexMap::new(),
        );
        f.barrier("late-exact-silence-after-device-mute");
        assert!(matches!(f.result(opening), CommandOutcome::Cancelled));
        assert!(matches!(
            f.result(superseding),
            CommandOutcome::Applied { .. }
        ));
        assert_no_wave_open(f.drain());
        let snapshot = f.handle.snapshot();
        assert!(snapshot.desired.sources["a"].muted);
        assert!(snapshot.desired.sources["b"].muted);
        assert!(snapshot.desired.sources["other"].muted);
        assert_eq!(
            snapshot
                .units
                .iter()
                .find(|unit| unit.id == b.id)
                .unwrap()
                .desired_mute,
            Some(true)
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(f.root.path().join("sources.json")).unwrap())
                .unwrap();
        assert_eq!(saved["b"]["muted"], true);
    }
}

#[test]
fn mixed_group_retirement_cancels_the_captured_open_incarnation() {
    let (mut f, b) = mixed_group_fixture();
    let command = request_wave_open(&f);
    f.incoming.send(BackendEvent::UnitRetired(b.id)).unwrap();
    f.barrier("opening-retired");
    assert!(matches!(f.result(command), CommandOutcome::Cancelled));
    let mut replacement = b;
    replacement.id.incarnation += 1;
    f.incoming.send(BackendEvent::Unit(replacement)).unwrap();
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("new-incarnation");
    assert_no_wave_open(f.drain());
}

#[test]
fn mixed_group_shutdown_cancels_held_open() {
    let (mut f, _) = mixed_group_fixture();
    let command = request_wave_open(&f);
    f.apply(AppCommand::Shutdown);
    assert!(matches!(f.result(command), CommandOutcome::Cancelled));
    assert_no_wave_open(f.drain());
}

#[test]
fn capture_open_waits_for_completed_vendor_silence_and_survives_failure() {
    let mut f = Rig::new(grouped(), json!({}), None);
    let b = unit(2, "B", false);
    f.incoming.send(BackendEvent::Unit(b.clone())).unwrap();
    f.graph(
        vec![
            capture("mic_a", None, Some(true)),
            capture("mic_b", Some("B"), Some(false)),
        ],
        IndexMap::new(),
    );
    f.barrier("reverse-bound");
    f.drain();
    let command = f.submit(AppCommand::SetSourceMute {
        source: sid("a"),
        muted: false,
    });
    let (job, target, settings) = f.device_job();
    assert_eq!(target, b.id);
    assert_eq!(settings, vec![DeviceSetting::Mute(true)]);
    let mut muted = b.clone();
    let mut state = muted.state.known().unwrap().clone();
    state.muted = true;
    muted.state = Observation::Known(state);
    f.incoming.send(BackendEvent::Unit(muted.clone())).unwrap();
    f.barrier("poll-is-not-completion");
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::CaptureMute { muted: false, .. }))
    );
    f.incoming
        .send(BackendEvent::DeviceFinished {
            job,
            unit: target,
            result: Err(OperationError::unavailable("silence failed")),
        })
        .unwrap();
    f.barrier("vendor-silence-failed");
    assert!(
        !f.drain()
            .iter()
            .any(|c| matches!(c, BackendCommand::CaptureMute { muted: false, .. }))
    );
    f.incoming.send(BackendEvent::Unit(muted)).unwrap();
    f.barrier("vendor-silence-reobserved");
    assert!(f.drain().iter().any(|c| matches!(c, BackendCommand::CaptureMute { node_name, muted: false, .. } if node_name == "mic_a")));
    assert!(matches!(f.result(command), CommandOutcome::Rejected(_)));
}

#[test]
fn mixed_group_rebinding_cancels_the_old_capture_binding_open() {
    let (mut f, _) = mixed_group_fixture();
    let command = request_wave_open(&f);
    f.apply(AppCommand::EditSource {
        source: sid("b"),
        changes: SourceEdit {
            node_name: Some("new_wave_mic".into()),
            ..SourceEdit::default()
        },
    });
    assert!(matches!(f.result(command), CommandOutcome::Cancelled));
    f.graph(
        vec![
            capture("external_mic", None, Some(true)),
            capture("new_wave_mic", Some("B"), Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("rebound-silence");
    assert_no_wave_open(f.drain());
}

#[test]
fn later_nonvendor_edge_uses_group_handover_without_origin_echo() {
    let f = Rig::new(grouped(), json!({}), None);
    f.graph(
        vec![
            capture("mic_a", None, Some(false)),
            capture("mic_b", None, Some(false)),
        ],
        IndexMap::new(),
    );
    f.barrier("group-baseline");
    assert!(f.handle.snapshot().desired.sources["a"].muted);
    f.drain();
    f.graph(
        vec![
            capture("mic_a", None, Some(true)),
            capture("mic_b", None, Some(false)),
        ],
        IndexMap::new(),
    );
    f.barrier("group-external-muted");
    f.graph(
        vec![
            capture("mic_a", None, Some(false)),
            capture("mic_b", None, Some(false)),
        ],
        IndexMap::new(),
    );
    f.barrier("group-external-open");
    assert!(!f.handle.snapshot().desired.sources["a"].muted);
    assert!(f.handle.snapshot().desired.sources["b"].muted);
    let writes: Vec<_> = f
        .drain()
        .into_iter()
        .filter_map(|command| match command {
            BackendCommand::CaptureMute {
                node_name, muted, ..
            } => Some((node_name, muted)),
            BackendCommand::Routing { desired, .. } => {
                assert!(desired.sources["a"].muted);
                None
            }
            _ => None,
        })
        .collect();
    assert_eq!(writes, vec![("mic_b".into(), true)]);
    f.graph(
        vec![
            capture("mic_a", None, Some(false)),
            capture("mic_b", None, Some(true)),
        ],
        IndexMap::new(),
    );
    f.barrier("group-silenced");
    let commands = f.drain();
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, BackendCommand::CaptureMute { .. }))
    );
    assert!(commands.iter().any(|command| matches!(command, BackendCommand::Routing { desired, .. } if !desired.sources["a"].muted && desired.sources["b"].muted)));
}

#[test]
fn adding_a_mix_send_keeps_newer_positive_levels_and_preserves_other_edits() {
    let mut f = Rig::new(
        json!({"music":{}, "voice":{}, "alerts":{}}),
        json!({
            "music.personal":{"volume":0.8,"muted":true},
            "music.record":{"volume":0.0,"muted":true},
            "voice.personal":{"volume":0.6,"muted":false},
            "voice.record":{"volume":0.0,"muted":true,"annotation":"keep"},
        }),
        None,
    );
    let pending = |source, mix, level, muted| AppCommand::SetCell {
        source: sid(source),
        mix: mid(mix),
        level,
        muted,
        timing: EditTiming::Debounced,
    };
    let add = |source, mix| AppCommand::AddMixSend {
        source: sid(source),
        mix: mid(mix),
    };
    let positive_drag = f.submit(pending("music", "record", 0.3, true));
    let zero_drag = f.submit(pending("voice", "record", 0.0, false));
    let sibling_drag = f.submit(pending("voice", "personal", 0.4, false));
    let stale = f.submit(add("music", "record"));
    let already_added = f.submit(add("music", "personal"));
    let add_at_zero = f.submit(add("voice", "record"));
    assert!(matches!(f.result(stale), CommandOutcome::Applied { .. }));
    assert!(matches!(
        f.result(already_added),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        f.result(add_at_zero),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(f.result(zero_drag), CommandOutcome::Cancelled));
    for edit in [positive_drag, sibling_drag] {
        assert!(matches!(f.result(edit), CommandOutcome::Applied { .. }));
    }
    f.apply(add("alerts", "record"));

    let snapshot = f.handle.snapshot();
    assert!(snapshot.pending_cells.is_empty());
    for (key, volume, muted) in [
        ("music.personal", 0.8, true),
        ("music.record", 0.3, true),
        ("voice.personal", 0.4, false),
        ("voice.record", 1.0, false),
        ("alerts.record", 1.0, false),
    ] {
        let cell = &snapshot.desired.matrix.cells[key];
        assert_eq!((cell.volume, cell.muted), (volume, muted), "{key}");
    }
    let persisted = std::fs::read(f.root.path().join("mixes.json")).unwrap();
    let persisted: Value = serde_json::from_slice(&persisted).unwrap();
    assert_eq!(
        persisted["voice.record"],
        json!({"volume":1.0,"muted":false,"annotation":"keep"})
    );
}

#[test]
fn zero_sends_can_be_removed_and_re_adding_restores_the_previous_level() {
    let mut f = Rig::new(
        json!({"music":{}}),
        json!({
            "music.personal":{"volume":0.0,"muted":false},
            "music.record":{"volume":0.35,"muted":true},
        }),
        None,
    );
    f.apply(AppCommand::RemoveMixSend {
        source: sid("music"),
        mix: mid("personal"),
        expected_level: 0.0,
        expected_muted: false,
    });
    f.apply(AppCommand::RemoveMixSend {
        source: sid("music"),
        mix: mid("record"),
        expected_level: 0.35,
        expected_muted: true,
    });
    // Muting a send that is not in the mix must not create one.
    f.apply(AppCommand::ToggleCellMute {
        source: sid("music"),
        mix: mid("record"),
    });
    let cells = f.handle.snapshot().desired.matrix.cells.clone();
    assert!(!cells.contains_key("music.personal"));
    assert!(!cells.contains_key("music.record"));
    f.apply(AppCommand::AddMixSend {
        source: sid("music"),
        mix: mid("record"),
    });
    f.apply(AppCommand::AddMixSend {
        source: sid("music"),
        mix: mid("personal"),
    });
    let cells = f.handle.snapshot().desired.matrix.cells.clone();
    assert_eq!(
        (cells["music.record"].volume, cells["music.record"].muted),
        (0.35, true)
    );
    assert_eq!(
        (
            cells["music.personal"].volume,
            cells["music.personal"].muted
        ),
        (1.0, false)
    );
}

#[test]
fn a_running_wavecast_session_blocks_routing_its_receive_channel_back() {
    use openwave_runtime::wavecast::remote::WaveCastLoopProtection;
    let mut f = Rig::new(json!({"peer":{}, "music":{}}), json!({}), None);
    let guard = std::sync::Arc::new(WaveCastLoopProtection {
        sends: vec![mid("record")],
        receives: vec![sid("peer")],
    });
    f.handle.guard_wavecast_loop(&guard);
    let blocked = f.submit(AppCommand::AddMixSend {
        source: sid("peer"),
        mix: mid("record"),
    });
    assert!(matches!(f.result(blocked), CommandOutcome::Rejected(_)));
    f.apply(AppCommand::AddMixSend {
        source: sid("peer"),
        mix: mid("personal"),
    });
    f.apply(AppCommand::AddMixSend {
        source: sid("music"),
        mix: mid("record"),
    });
    drop(guard);
    f.apply(AppCommand::AddMixSend {
        source: sid("peer"),
        mix: mid("record"),
    });
}

#[test]
fn picking_a_different_channel_icon_marks_it_as_chosen() {
    let mut f = Rig::new(
        json!({"chat":{"icon_name":"system-users-symbolic","match_app_names":["discord"]}}),
        json!({}),
        None,
    );
    f.apply(AppCommand::EditSource {
        source: sid("chat"),
        changes: SourceEdit {
            icon_name: Some("system-users-symbolic".into()),
            ..Default::default()
        },
    });
    assert!(!f.handle.snapshot().desired.sources[&sid("chat")].icon_chosen());
    f.apply(AppCommand::EditSource {
        source: sid("chat"),
        changes: SourceEdit {
            icon_name: Some("input-gaming-symbolic".into()),
            ..Default::default()
        },
    });
    assert!(f.handle.snapshot().desired.sources[&sid("chat")].icon_chosen());
}

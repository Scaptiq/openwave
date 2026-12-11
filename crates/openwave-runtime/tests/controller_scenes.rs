use indexmap::IndexMap;
use openwave_core::{
    model::*,
    profiles::ProfileId,
    protocol::{ConfigBuffer, DeviceInfo, DeviceState},
    scenes::SceneId,
};
use openwave_runtime::{
    controller::{
        AppCommand, Backend, BackendCommand, BackendEvent, EditTiming, RuntimeEvent, RuntimeHandle,
        ShutdownError,
    },
    mixer::MixerObservation,
    uninstall::{UninstallPlan, UninstallResult},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

// This backend belongs only to the fixture; controller ownership and all stores
// are real, and no production audio, device, service or setup worker is started.
struct FixtureBackend {
    fail_shutdown: Arc<std::sync::atomic::AtomicBool>,
    edit_during_shutdown: Arc<std::sync::atomic::AtomicBool>,
    root: PathBuf,
    incoming: mpsc::Receiver<BackendEvent>,
    outgoing: mpsc::Sender<BackendCommand>,
}
impl Backend for FixtureBackend {
    fn identity(&self) -> &Path {
        &self.root
    }
    fn dispatch(&mut self, command: BackendCommand) -> Result<()> {
        self.outgoing
            .send(command)
            .map_err(|_| OperationError::unavailable("fixture receiver closed"))
    }
    fn next_event(&mut self) -> Option<BackendEvent> {
        self.incoming.try_recv().ok()
    }
    fn shutdown(&mut self) -> std::result::Result<(), ShutdownError> {
        if self.fail_shutdown.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ShutdownError {
                message: "fixture drain failed".into(),
                issues: vec![],
            });
        }
        if self
            .edit_during_shutdown
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            std::fs::write(
                self.root.join("sources.json"),
                br#"{"external":{"kind":"app","name":"Changed during drain"}}"#,
            )
            .map_err(|error| ShutdownError {
                message: error.to_string(),
                issues: vec![],
            })?;
        }
        Ok(())
    }
    fn prepare_removal(&mut self, _: &UninstallPlan, _: bool) -> Result<()> {
        Err(OperationError::unavailable("fixture forbids removal"))
    }
    fn remove(&mut self, _: &UninstallPlan, _: bool) -> Result<UninstallResult> {
        Err(OperationError::unavailable("fixture forbids removal"))
    }
}
struct ThreadWake(thread::Thread);
impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}
fn block_on<T>(future: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}
struct Fixture {
    fail_shutdown: Arc<std::sync::atomic::AtomicBool>,
    edit_during_shutdown: Arc<std::sync::atomic::AtomicBool>,
    root: tempfile::TempDir,
    handle: RuntimeHandle,
    incoming: mpsc::Sender<BackendEvent>,
    outgoing: mpsc::Receiver<BackendCommand>,
    completed: mpsc::Receiver<(CommandId, CommandOutcome)>,
    inspections: mpsc::Receiver<(CommandId, Arc<openwave_runtime::backup::RestoreInspection>)>,
    outcomes: HashMap<CommandId, CommandOutcome>,
    pump: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(scene: Value, corrupt: Option<(&str, &str)>) -> Self {
        Self::with_version(scene, corrupt, None)
    }
    fn with_version(scene: Value, corrupt: Option<(&str, &str)>, version: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let sources = json!({
            "a":{"kind":"device","name":"Mic A","node_name":"mic_a","level":0.7,"muted":true,"group":"Mics","channels":1,"custom":"retain"},
            "b":{"kind":"device","name":"Mic B","node_name":"mic_b","level":0.8,"muted":false,"group":"Mics"}
        });
        std::fs::write(
            root.path().join("sources.json"),
            serde_json::to_vec(&sources).unwrap(),
        )
        .unwrap();
        std::fs::write(root.path().join("mixes.json"), serde_json::to_vec(&json!({
            "a.personal":{"volume":0.8,"muted":true,"custom":42},"marker":"retain",
            "outputs":{"personal":"none"},"volumes":{"personal":{"volume":0.6,"muted":false,"custom":43}}
        })).unwrap()).unwrap();
        std::fs::write(
            root.path().join("scenes.json"),
            serde_json::to_vec(&json!({"scenes":{"recall":scene}})).unwrap(),
        )
        .unwrap();
        if let Some((file, contents)) = corrupt {
            std::fs::write(root.path().join(file), contents).unwrap();
        }
        let (incoming, receiver) = mpsc::channel();
        let (sender, outgoing) = mpsc::channel();
        let path = root.path().to_owned();
        let fail_shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let backend_failure = fail_shutdown.clone();
        let edit_during_shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let backend_edit = edit_during_shutdown.clone();
        let factory = move || {
            Ok(Box::new(FixtureBackend {
                fail_shutdown: backend_failure,
                edit_during_shutdown: backend_edit,
                root: path,
                incoming: receiver,
                outgoing: sender,
            }) as Box<dyn Backend>)
        };
        let (handle, events) = match version {
            Some(version) => {
                RuntimeHandle::start_with_version(root.path().into(), version, factory)
            }
            None => RuntimeHandle::start_with(root.path().into(), factory),
        }
        .unwrap();
        let (completion_send, completed) = mpsc::channel();
        let (inspection_send, inspections) = mpsc::channel();
        let pump = thread::spawn(move || {
            while let Ok(event) = block_on(events.recv()) {
                if let RuntimeEvent::BackupInspected { id, inspection } = &event {
                    let _ = inspection_send.send((*id, inspection.clone()));
                }
                if let RuntimeEvent::CommandFinished { id, result } = event {
                    if completion_send.send((id, result)).is_err() {
                        break;
                    }
                }
            }
        });
        let fixture = Self {
            fail_shutdown,
            edit_during_shutdown,
            root,
            handle,
            incoming,
            outgoing,
            completed,
            inspections,
            outcomes: HashMap::new(),
            pump: Some(pump),
        };
        fixture.wait_snapshot(|snapshot| snapshot.revision >= 1);
        fixture
    }
    fn wait_snapshot(&self, predicate: impl Fn(&AppSnapshot) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate(&self.handle.snapshot()) {
            assert!(Instant::now() < deadline, "snapshot deadline");
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn connect(&self, units: &[UnitSnapshot], captures: bool) {
        for unit in units {
            self.incoming
                .send(BackendEvent::Unit(unit.clone()))
                .unwrap();
        }
        if captures {
            let captures = units
                .iter()
                .enumerate()
                .map(|(index, unit)| CaptureSnapshot {
                    identity: NodeIdentity {
                        server_cookie: 1,
                        object_serial: format!("capture-{index}"),
                    },
                    node_id: 10 + index as u32,
                    node_name: format!("mic_{}", if index == 0 { "a" } else { "b" }),
                    name: format!("Microphone {index}"),
                    muted: Observation::Unknown(OperationError::unavailable(
                        "fixture mute not observed",
                    )),
                    channels: Some(1),
                    properties: json!({"device.serial":unit.info.serial})
                        .as_object()
                        .unwrap()
                        .clone(),
                })
                .collect();
            self.incoming
                .send(BackendEvent::Graph(MixerObservation {
                    observation: Observation::Known(()),
                    captures,
                    streams: vec![],
                    source_inputs: Default::default(),
                    outputs: vec![],
                    default_sink: None,
                    meter_targets: vec![],
                    mix_identities: IndexMap::new(),
                    observed_at: std::time::Instant::now(),
                    mix_publications: IndexMap::new(),
                    recording_clients: IndexMap::new(),
                    silent_sources: Default::default(),
                    errors: vec![],
                    revision: self.handle.snapshot().revision,
                }))
                .unwrap();
        }
        self.incoming
            .send(BackendEvent::Status {
                service: "connected".into(),
                setup_required: false,
                usb_update: false,
            })
            .unwrap();
        self.wait_snapshot(|snapshot| {
            snapshot.service_status == "connected" && snapshot.units.len() == units.len()
        });
    }
    fn submit(&self, command: AppCommand) -> CommandId {
        self.handle.submit(command).unwrap()
    }
    fn outcome(&mut self, id: CommandId) -> CommandOutcome {
        if let Some(outcome) = self.outcomes.remove(&id) {
            return outcome;
        }
        loop {
            let (received, outcome) = self
                .completed
                .recv_timeout(Duration::from_secs(5))
                .expect("command completion deadline");
            if received == id {
                return outcome;
            }
            assert!(
                self.outcomes.insert(received, outcome).is_none(),
                "duplicate completion"
            );
        }
    }
    fn apply(&self) -> CommandId {
        self.submit(AppCommand::ApplyScene {
            scene: SceneId::new("recall").unwrap(),
        })
    }
    fn job(&self) -> (u64, UnitId, Vec<DeviceSetting>) {
        loop {
            if let BackendCommand::Device {
                job,
                unit,
                settings,
            } = self
                .outgoing
                .recv_timeout(Duration::from_secs(5))
                .expect("device admission deadline")
            {
                return (job, unit, settings);
            }
        }
    }
    fn finish_job(&self, job: &(u64, UnitId, Vec<DeviceSetting>), failed: bool) {
        let result = if failed {
            Err(OperationError::unavailable("fixture USB failure"))
        } else {
            let mut state = device_state(job.1.profile);
            for setting in &job.2 {
                match setting {
                    DeviceSetting::CalibrationGain { .. }
                    | DeviceSetting::CalibrationDynamics { .. }
                    | DeviceSetting::CalibrationEq { .. } => {
                        panic!("scenes must not submit calibration gain")
                    }
                    DeviceSetting::AdjustGainIfUnlocked(_) => {
                        panic!("scenes must not submit Stream Deck gain edits")
                    }
                    DeviceSetting::GainRaw(value) => state.gain_raw = *value,
                    DeviceSetting::Mute(value) => state.muted = *value,
                    DeviceSetting::HeadphoneDb(value) => state.hp_volume_db = *value,
                    DeviceSetting::LowImpedance(value) => state.low_impedance = Some(*value),
                    DeviceSetting::HeadphoneMute(value) => state.headphone_muted = Some(*value),
                    DeviceSetting::MonitorLinear(value) => state.monitor_linear = Some(*value),
                    DeviceSetting::MonitorEffects(value) => state.monitor_effects = Some(*value),
                    DeviceSetting::LowCut(value) => state.low_cut = Some(*value),
                    DeviceSetting::Expander(value) => state.expander = Some(*value),
                    DeviceSetting::VoiceTune(value) => state.voice_tune = Some(*value),
                    DeviceSetting::HardwareEqEnabled(value) => {
                        if let Some(eq) = state.hardware_eq.as_mut() {
                            eq.enabled = *value;
                        }
                    }
                    DeviceSetting::HardwareEqBand(index, band) => {
                        if let Some(eq) = state.hardware_eq.as_mut() {
                            eq.bands[usize::from(*index)] = *band;
                        }
                    }
                    DeviceSetting::HardwareDsp(parameter, value) => {
                        state
                            .hardware_dynamics
                            .get_or_insert_with(Default::default)
                            .insert(*parameter, *value);
                    }
                    DeviceSetting::HardwareClipGuard(value) => {
                        state.hardware_clipguard = Some(*value)
                    }
                    DeviceSetting::HardwareGainLock(value) => {
                        state.hardware_gain_lock = Some(*value)
                    }
                    DeviceSetting::VoiceTuneStrength(value) => {
                        state.voice_tune_strength = Some(*value)
                    }
                    DeviceSetting::Compressor(value) => state.compressor = Some(*value),
                    DeviceSetting::MonitorMix(value) => state.monitor_mix = Some(*value),
                    DeviceSetting::Phantom(_) => panic!("scene submitted phantom"),
                    DeviceSetting::HardwareLed(change) => {
                        let mut led =
                            openwave_core::hardware_led::LedBlock::decode(&[0; 61]).unwrap();
                        led.apply(&[*change]).unwrap();
                        state.hardware_led = Some(Observation::Known(led));
                    }
                }
            }
            Ok(state)
        };
        self.incoming
            .send(BackendEvent::DeviceFinished {
                job: job.0,
                unit: job.1,
                result,
            })
            .unwrap();
    }
    fn read(&self, file: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.root.path().join(file)).unwrap()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.handle.submit(AppCommand::Shutdown);
        let _ = self.handle.wait_stopped();
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}
fn device_state(profile: ProfileId) -> DeviceState {
    match profile.profile().legacy {
        Some(legacy) => ConfigBuffer::decode(profile, &vec![0; legacy.config_len]),
        None => ConfigBuffer::decode_vendor(profile, &[0; 38], &[0; 2], &[0; 6]),
    }
    .unwrap()
    .state()
}
fn unit(profile: ProfileId, address: u8, serial: &str, muted: bool) -> UnitSnapshot {
    let mut state = device_state(profile);
    state.muted = muted;
    state.gain_raw = 5 * profile.profile().gain_scale;
    state.hp_volume_db = -12.0;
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
fn scene_result(outcome: CommandOutcome) -> (Vec<OperationIssue>, Vec<OperationIssue>) {
    match outcome {
        CommandOutcome::SceneFinished {
            skipped, failed, ..
        } => (skipped, failed),
        other => panic!("expected scene result, got {other:?}"),
    }
}

#[test]
fn scene_waits_for_every_unit_and_reports_eventual_failure_without_early_mute_batches() {
    let mut f = Fixture::new(
        json!({"name":"Recall","sources":{"a":{"muted":false},"b":{"muted":false}},"hardware":{
            "wave_xlr:A":{"gain_raw":2560,"mute":false,"hp_volume_db":-20.0,"low_impedance":true},
            "wave3:B":{"gain_raw":1280,"mute":true,"hp_volume_db":-10.0,"monitor_mix":6400}
        }}),
        None,
    );
    let a = unit(ProfileId::WaveXlr, 1, "A", true);
    let b = unit(ProfileId::Wave3, 2, "B", false);
    f.connect(&[a.clone(), b.clone()], true);
    let id = f.apply();
    let first = f.job();
    let second = f.job();
    assert_eq!(first.1, a.id);
    assert_eq!(second.1, b.id);
    assert_eq!(
        first.2,
        vec![
            DeviceSetting::GainRaw(2560),
            DeviceSetting::Mute(true),
            DeviceSetting::HeadphoneDb(-20.0),
            DeviceSetting::LowImpedance(true)
        ]
    );
    assert_eq!(
        second.2,
        vec![
            DeviceSetting::GainRaw(1280),
            DeviceSetting::Mute(false),
            DeviceSetting::HeadphoneDb(-10.0),
            DeviceSetting::MonitorMix(6400)
        ]
    );
    f.finish_job(&second, true);
    // A status publication is a barrier after the failed completion; the other
    // admitted job is deliberately still running.
    f.incoming
        .send(BackendEvent::Status {
            service: "one-result".into(),
            setup_required: false,
            usb_update: false,
        })
        .unwrap();
    f.wait_snapshot(|s| s.service_status == "one-result");
    assert!(f.handle.snapshot().scene_outcome.is_none());
    assert!(f.completed.try_recv().is_err());
    f.finish_job(&first, false);
    let (skipped, failed) = scene_result(f.outcome(id));
    assert!(skipped.iter().any(|issue| issue.target == "source a"));
    assert_eq!(failed.len(), 1);
    assert!(failed[0].message.contains("fixture USB failure"));
    let snapshot = f.handle.snapshot();
    assert!(snapshot.desired.sources[&SourceId::new("a").unwrap()].muted);
    assert!(!snapshot.desired.sources[&SourceId::new("b").unwrap()].muted);
    assert!(
        !f.outgoing
            .try_iter()
            .any(|command| matches!(command, BackendCommand::Device { .. })),
        "one ordered batch per explicit unit"
    );
}

#[test]
fn explicit_source_mute_overrides_hardware_and_hardware_only_open_mutes_group_peer() {
    let mut f = Fixture::new(
        json!({"name":"Recall","sources":{"b":{"muted":true}},"hardware":{
            "wave_xlr:A":{"mute":false},"wave3:B":{"mute":false}
        }}),
        None,
    );
    let a = unit(ProfileId::WaveXlr, 1, "A", true);
    let b = unit(ProfileId::Wave3, 2, "B", false);
    f.connect(&[a.clone(), b.clone()], true);
    let id = f.apply();
    let first = f.job();
    assert_eq!(first.1, b.id);
    assert_eq!(first.2, vec![DeviceSetting::Mute(true)]);
    f.finish_job(&first, false);
    let second = f.job();
    assert_eq!(second.1, a.id);
    assert_eq!(second.2, vec![DeviceSetting::Mute(false)]);
    f.finish_job(&second, false);
    let (_, failed) = scene_result(f.outcome(id));
    assert!(failed.is_empty());
    let persisted = f.read("sources.json");
    assert_eq!(persisted["a"]["muted"], false);
    assert_eq!(persisted["b"]["muted"], true);
    assert_eq!(persisted["a"]["custom"], "retain");
}

#[test]
fn exact_matching_selected_gain_lock_and_profile_limits_do_not_substitute_or_write_phantom() {
    let mut f = Fixture::new(
        json!({"name":"Recall","hardware":{
            "wave_xlr":{"gain_raw":256},"wave_xlr:A":{"gain_raw":512,"low_impedance":true},
            "wave_xlr:B":{"gain_raw":768},"wave_xlr:missing":{"mute":true},
            "wave3:C":{"gain_raw":65535,"low_impedance":true,"monitor_mix":65535,"hp_volume_db":-15.0},
            "xlr_dock_mk2:D":{"gain_raw":81,"low_impedance":true,"monitor_mix":201,"hp_volume_db":-100.0}
        }}),
        None,
    );
    let a = unit(ProfileId::WaveXlr, 1, "A", true);
    let b = unit(ProfileId::WaveXlr, 2, "B", false);
    let c = unit(ProfileId::Wave3, 3, "C", false);
    let d = unit(ProfileId::XlrDockMk2, 4, "D", false);
    f.connect(&[a.clone(), b.clone(), c.clone(), d.clone()], false);
    let lock = f.submit(AppCommand::SetGainLock { locked: true });
    assert!(matches!(f.outcome(lock), CommandOutcome::Applied { .. }));
    let id = f.apply();
    let jobs = [f.job(), f.job(), f.job(), f.job()];
    assert_eq!(jobs[0].1, a.id);
    assert_eq!(jobs[0].2, vec![DeviceSetting::LowImpedance(true)]);
    assert_eq!(jobs[1].1, b.id);
    assert_eq!(jobs[1].2, vec![DeviceSetting::GainRaw(768)]);
    assert_eq!(jobs[2].1, c.id);
    assert_eq!(jobs[2].2, vec![DeviceSetting::HeadphoneDb(-15.0)]);
    assert_eq!(jobs[3].1, d.id);
    assert_eq!(jobs[3].2, vec![DeviceSetting::LowImpedance(true)]);
    for job in &jobs {
        f.finish_job(job, false);
    }
    let (skipped, failed) = scene_result(f.outcome(id));
    assert!(failed.is_empty());
    assert!(
        skipped
            .iter()
            .any(|issue| issue.target == "hardware wave_xlr")
    );
    assert!(
        skipped
            .iter()
            .any(|issue| issue.target == "hardware wave_xlr:missing")
    );
    assert_eq!(skipped.len(), 9);
}

#[test]
fn failed_source_save_preserves_old_mute_and_matrix_recall_preserves_extras_and_topology() {
    let mut f = Fixture::new(
        json!({"name":"Recall","sources":{"a":{"level":0.2,"muted":false}},
        "cells":{"a.personal":{"volume":0.1,"muted":false},"missing.personal":{"volume":0.9}},
        "outputs":{"personal":"openwave_chat_mix","chat":"missing_output"},"volumes":{"personal":{"volume":0.4}},
        "hardware":{"wave_xlr:A":{"gain_raw":2304,"mute":false}}}),
        None,
    );
    let a = unit(ProfileId::WaveXlr, 1, "A", true);
    f.connect(&[a], true);
    let original = std::fs::read(f.root.path().join("sources.json")).unwrap();
    std::fs::rename(
        f.root.path().join("sources.json"),
        f.root.path().join("sources.saved"),
    )
    .unwrap();
    std::os::unix::fs::symlink("sources.saved", f.root.path().join("sources.json")).unwrap();
    let id = f.apply();
    let job = f.job();
    assert_eq!(
        job.2,
        vec![DeviceSetting::GainRaw(2304), DeviceSetting::Mute(true)]
    );
    f.finish_job(&job, false);
    let (skipped, failed) = scene_result(f.outcome(id));
    assert!(
        failed
            .iter()
            .any(|issue| issue.target == "source persistence")
    );
    assert!(
        skipped
            .iter()
            .any(|issue| issue.target == "cell missing.personal")
    );
    assert!(
        skipped
            .iter()
            .any(|issue| issue.target == "output personal")
    );
    assert_eq!(
        std::fs::read(f.root.path().join("sources.saved")).unwrap(),
        original
    );
    let matrix = f.read("mixes.json");
    assert_eq!(
        matrix["a.personal"],
        json!({"volume":0.1,"muted":false,"custom":42})
    );
    assert_eq!(matrix["marker"], "retain");
    assert_eq!(matrix["outputs"]["personal"], "none");
    assert_eq!(matrix["outputs"]["chat"], "missing_output");
    assert_eq!(matrix["volumes"]["personal"]["custom"], 43);
    assert_eq!(f.handle.snapshot().desired.sources.len(), 2);
    assert_eq!(f.handle.snapshot().desired.mixes.len(), 3);
}

#[test]
fn corrupt_matrix_is_untouched_but_source_recall_is_reported_as_partial() {
    let corrupt = "{broken matrix";
    let mut f = Fixture::new(
        json!({"name":"Recall","sources":{"a":{"level":0.25}},"cells":{"a.personal":{"volume":0.4}}}),
        Some(("mixes.json", corrupt)),
    );
    let save = f.submit(AppCommand::SaveScene {
        name: "Must not save".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Rejected(_)));
    let id = f.apply();
    let (_, failed) = scene_result(f.outcome(id));
    assert!(
        failed
            .iter()
            .any(|issue| issue.target == "matrix persistence")
    );
    assert_eq!(f.read("sources.json")["a"]["level"], 0.25);
    assert_eq!(
        std::fs::read_to_string(f.root.path().join("mixes.json")).unwrap(),
        corrupt
    );
    assert!(
        f.read("scenes.json")["scenes"]
            .get("must-not-save")
            .is_none()
    );
}

#[test]
fn save_uses_committed_levels_poll_cache_and_replaces_slug_without_private_fields() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let a = unit(ProfileId::WaveXlr, 1, "DUPLICATE", true);
    let b = unit(ProfileId::WaveXlr, 2, "DUPLICATE", false);
    let c = unit(ProfileId::Wave3, 3, "C", false);
    f.connect(&[a, b, c.clone()], false);
    let save = f.submit(AppCommand::SaveScene {
        name: "  Saved Mix!  ".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    let saved = f.read("scenes.json")["scenes"]["saved-mix"].clone();
    assert_eq!(saved["name"], "Saved Mix!");
    assert_eq!(
        saved["sources"]["a"],
        json!({"level":0.7,"muted":true,"fx":null,"plugins":[]})
    );
    assert_eq!(
        saved["cells"]["a.personal"],
        json!({"volume":0.8,"muted":true})
    );
    assert_eq!(
        saved["volumes"]["personal"],
        json!({"volume":0.6,"muted":false})
    );
    assert_eq!(
        saved["hardware"],
        json!({"wave3:C":{"gain_raw":1280,"mute":false,"hp_volume_db":-12.0,"monitor_mix":0}})
    );
    assert!(saved.get("fx").is_none());
    assert!(saved["hardware"]["wave3:C"].get("phantom").is_none());
    // Replace the same slug after a committed edit; saved levels follow desired
    // state, without carrying unknown source/cell fields into the strict scene.
    let edit = f.submit(AppCommand::SetCell {
        source: SourceId::new("a").unwrap(),
        mix: MixId::new("personal").unwrap(),
        level: 0.1,
        muted: false,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let save = f.submit(AppCommand::SaveScene {
        name: "Saved Mix?".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    let saved = f.read("scenes.json");
    assert_eq!(saved["scenes"].as_object().unwrap().len(), 2);
    assert_eq!(
        saved["scenes"]["saved-mix"]["cells"]["a.personal"]["volume"],
        0.1
    );
    let delete = f.submit(AppCommand::DeleteScene {
        scene: SceneId::new("saved-mix").unwrap(),
    });
    assert!(matches!(f.outcome(delete), CommandOutcome::Applied { .. }));
    assert!(f.read("scenes.json")["scenes"].get("saved-mix").is_none());
}

#[test]
fn plugin_chain_saves_recalls_and_legacy_scene_preserves_it() {
    let mut f = Fixture::new(json!({"name":"Legacy","sources":{"a":{"level":0.6}}}), None);
    let chain = json!([{"id":"gain", "module":"/fixture.vst3",
        "class_id":"4F50454E574156454741494E00000001", "bypassed":true,
        "state":{"uid":"4F50454E574156454741494E00000001", "plugin_name":"Gain", "state":[0,1,255]}}]);
    let edit = f.submit(AppCommand::SetPlugins {
        source: SourceId::new("a").unwrap(),
        plugins: serde_json::from_value(chain).unwrap(),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let stored = f.read("sources.json")["a"]["plugins"].clone();
    let legacy = f.apply();
    assert!(scene_result(f.outcome(legacy)).1.is_empty());
    assert_eq!(f.read("sources.json")["a"]["plugins"], stored);
    let stale = f.submit(AppCommand::EditPlugins {
        source: SourceId::new("a").unwrap(),
        expected: vec![],
        plugins: vec![],
    });
    assert!(matches!(f.outcome(stale), CommandOutcome::Rejected(_)));
    assert_eq!(f.read("sources.json")["a"]["plugins"], stored);
    let save = f.submit(AppCommand::SaveScene {
        name: "Plugins".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("scenes.json")["scenes"]["plugins"]["sources"]["a"]["plugins"],
        stored
    );
    let clear = f.submit(AppCommand::SetPlugins {
        source: SourceId::new("a").unwrap(),
        plugins: vec![],
    });
    assert!(matches!(f.outcome(clear), CommandOutcome::Applied { .. }));
    assert!(f.read("sources.json")["a"].get("plugins").is_none());
    let recall = f.submit(AppCommand::ApplyScene {
        scene: SceneId::new("plugins").unwrap(),
    });
    assert!(scene_result(f.outcome(recall)).1.is_empty());
    assert_eq!(f.read("sources.json")["a"]["plugins"], stored);
}

#[test]
fn scene_effects_restore_saved_settings_and_clear_without_overwriting_legacy_state() {
    use openwave_core::effects::FxSettings;
    let mut f = Fixture::new(json!({"name":"Legacy","sources":{"a":{"level":0.6}}}), None);
    let settings =
        FxSettings::from_value(json!({"clipguard":true,"comp":true,"comp_attack_ms":42})).unwrap();
    let edit = f.submit(AppCommand::SetFx {
        source: SourceId::new("a").unwrap(),
        settings: settings.clone(),
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let legacy = f.apply();
    let (_, failed) = scene_result(f.outcome(legacy));
    assert!(failed.is_empty());
    assert_eq!(f.read("sources.json")["a"]["fx"]["comp_attack_ms"], 42.0);
    let save = f.submit(AppCommand::SaveScene {
        name: "Effects".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    let saved = f.read("scenes.json")["scenes"]["effects"].clone();
    assert_eq!(
        saved["sources"]["a"]["fx"],
        serde_json::to_value(&settings).unwrap()
    );
    assert_eq!(saved["sources"]["b"]["fx"], Value::Null);

    let pending = f.submit(AppCommand::SetFx {
        source: SourceId::new("a").unwrap(),
        settings: FxSettings::default(),
        timing: EditTiming::Debounced,
    });
    let edit = f.submit(AppCommand::SetFx {
        source: SourceId::new("b").unwrap(),
        settings,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let recall = f.submit(AppCommand::ApplyScene {
        scene: SceneId::new("effects").unwrap(),
    });
    let (_, failed) = scene_result(f.outcome(recall));
    assert!(failed.is_empty());
    assert!(matches!(f.outcome(pending), CommandOutcome::Cancelled));
    let sources = f.read("sources.json");
    assert_eq!(sources["a"]["fx"]["comp_attack_ms"], 42.0);
    assert!(sources["b"].get("fx").is_none_or(Value::is_null));
    assert_eq!(sources["a"]["custom"], "retain");
}

#[test]
fn app_effects_save_and_recall_through_the_same_source_pipeline() {
    use openwave_core::effects::FxSettings;
    let sources = r#"{"music":{"kind":"app","name":"Music","match_app_names":["Player"]}}"#;
    let mut f = Fixture::new(
        json!({"name":"Recall","sources":{"music":{"fx":null}}}),
        Some(("sources.json", sources)),
    );
    let edit = f.submit(AppCommand::SetFx {
        source: SourceId::new("music").unwrap(),
        settings: FxSettings {
            eq_mid: -6.0,
            ..Default::default()
        },
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let save = f.submit(AppCommand::SaveScene {
        name: "App effects".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("scenes.json")["scenes"]["app-effects"]["sources"]["music"]["fx"]["eq_mid"],
        -6.0
    );
    let clear = f.apply();
    let (skipped, failed) = scene_result(f.outcome(clear));
    assert!(skipped.is_empty() && failed.is_empty());
    let recall = f.submit(AppCommand::ApplyScene {
        scene: SceneId::new("app-effects").unwrap(),
    });
    let (skipped, failed) = scene_result(f.outcome(recall));
    assert!(skipped.is_empty() && failed.is_empty());
    assert_eq!(f.read("sources.json")["music"]["fx"]["eq_mid"], -6.0);
}

#[test]
fn fanout_output_choices_survive_save_clear_and_recall() {
    let mut f = Fixture::new(json!({"name":"Recall","outputs":{"personal":"none"}}), None);
    let edit = f.submit(AppCommand::SetOutputs {
        mix: MixId::new("personal").unwrap(),
        choices: vec!["headphones".into(), "speakers".into()],
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let save = f.submit(AppCommand::SaveScene {
        name: "Two outputs".into(),
    });
    assert!(matches!(f.outcome(save), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("scenes.json")["scenes"]["two-outputs"]["outputs"]["personal"],
        json!(["headphones", "speakers"])
    );
    let clear = f.apply();
    let (_, failed) = scene_result(f.outcome(clear));
    assert!(failed.is_empty());
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "none");
    let recall = f.submit(AppCommand::ApplyScene {
        scene: SceneId::new("two-outputs").unwrap(),
    });
    let (skipped, failed) = scene_result(f.outcome(recall));
    assert!(skipped.is_empty() && failed.is_empty());
    assert_eq!(
        f.read("mixes.json")["outputs"]["personal"],
        json!(["headphones", "speakers"])
    );
    let invalid = f.submit(AppCommand::SetOutputs {
        mix: MixId::new("personal").unwrap(),
        choices: vec!["auto".into(), "speakers".into()],
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    assert_eq!(
        f.read("mixes.json")["outputs"]["personal"],
        json!(["headphones", "speakers"])
    );
}

#[test]
fn duplicate_serial_and_ambiguous_legacy_entries_are_skipped_without_device_admission() {
    let mut f = Fixture::new(
        json!({"name":"Recall","hardware":{
            "wave_xlr":{"mute":true},"wave_xlr:DUPLICATE":{"gain_raw":512},"wave3:absent":{"mute":false}
        }}),
        None,
    );
    f.connect(
        &[
            unit(ProfileId::WaveXlr, 1, "DUPLICATE", true),
            unit(ProfileId::WaveXlr, 2, "DUPLICATE", false),
        ],
        false,
    );
    let id = f.apply();
    let (skipped, failed) = scene_result(f.outcome(id));
    assert!(failed.is_empty());
    assert_eq!(
        skipped
            .iter()
            .map(|issue| issue.target.as_str())
            .collect::<Vec<_>>(),
        vec![
            "hardware wave_xlr",
            "hardware wave_xlr:DUPLICATE",
            "hardware wave3:absent"
        ]
    );
    assert!(
        !f.outgoing
            .try_iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
}

#[test]
fn corrupt_scene_payload_is_rejected_before_any_partial_recall() {
    let invalid = r#"{"scenes":{"recall":{"name":"Invalid","sources":{"a":{"level":0.2}},"hardware":{"wave_xlr:A":{"phantom":true}}}}}"#;
    let mut f = Fixture::new(json!({"name":"unused"}), Some(("scenes.json", invalid)));
    f.connect(&[unit(ProfileId::WaveXlr, 1, "A", true)], false);
    let original = std::fs::read(f.root.path().join("sources.json")).unwrap();
    let id = f.apply();
    assert!(matches!(f.outcome(id), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("sources.json")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_to_string(f.root.path().join("scenes.json")).unwrap(),
        invalid
    );
    assert!(
        !f.outgoing
            .try_iter()
            .any(|command| matches!(command, BackendCommand::Device { .. }))
    );
}

#[test]
fn recall_supersedes_only_its_pending_cell_and_device_fields() {
    let mut f = Fixture::new(
        json!({"name":"Recall","cells":{"a.personal":{"volume":0.2,"muted":false}},"hardware":{"wave_xlr:A":{"gain_raw":4096}}}),
        None,
    );
    let a = unit(ProfileId::WaveXlr, 1, "A", true);
    let b = unit(ProfileId::Wave3, 2, "B", false);
    f.connect(&[a.clone(), b.clone()], false);
    let source_a = SourceId::new("a").unwrap();
    let source_b = SourceId::new("b").unwrap();
    let mix = MixId::new("personal").unwrap();
    let old_cell = f.submit(AppCommand::SetCell {
        source: source_a.clone(),
        mix: mix.clone(),
        level: 0.9,
        muted: false,
        timing: EditTiming::Debounced,
    });
    let other_cell = f.submit(AppCommand::SetCell {
        source: source_b.clone(),
        mix: mix.clone(),
        level: 0.3,
        muted: true,
        timing: EditTiming::Debounced,
    });
    let old_gain = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::GainRaw(512),
        timing: EditTiming::Debounced,
    });
    let other_hp = f.submit(AppCommand::SetDeviceSetting {
        unit: b.id,
        setting: DeviceSetting::HeadphoneDb(-18.0),
        timing: EditTiming::Debounced,
    });
    let scene = f.apply();
    assert!(matches!(f.outcome(old_cell), CommandOutcome::Cancelled));
    assert!(matches!(f.outcome(old_gain), CommandOutcome::Cancelled));
    let recalled = f.job();
    assert_eq!(recalled.1, a.id);
    assert_eq!(recalled.2, vec![DeviceSetting::GainRaw(4096)]);
    f.finish_job(&recalled, false);
    let (_, failed) = scene_result(f.outcome(scene));
    assert!(failed.is_empty());
    let unrelated = f.job();
    assert_eq!(unrelated.1, b.id);
    assert_eq!(unrelated.2, vec![DeviceSetting::HeadphoneDb(-18.0)]);
    f.finish_job(&unrelated, false);
    assert!(matches!(
        f.outcome(other_hp),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        f.outcome(other_cell),
        CommandOutcome::Applied { .. }
    ));
    let matrix = f.read("mixes.json");
    assert_eq!(matrix["a.personal"]["volume"], 0.2);
    assert_eq!(matrix["a.personal"]["muted"], false);
    assert_eq!(matrix["b.personal"]["volume"], 0.3);
    assert_eq!(matrix["b.personal"]["muted"], true);
}

#[test]
fn device_gain_lock_scene_saves_and_recalls_after_an_in_flight_toggle() {
    let mut f = Fixture::new(
        json!({"name":"Recall","hardware":{"wave_xlr_mk2:A":{"hardware_gain_lock":true}}}),
        None,
    );
    let mut a = unit(ProfileId::WaveXlrMk2, 1, "A", false);
    if let Observation::Known(state) = &mut a.state {
        state.hardware_gain_lock = Some(true);
    }
    f.connect(&[a.clone()], false);
    let saved = f.submit(AppCommand::SaveScene {
        name: "Locked".into(),
    });
    assert!(matches!(f.outcome(saved), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("scenes.json")["scenes"]["locked"]["hardware"]["wave_xlr_mk2:A"]["hardware_gain_lock"],
        json!(true)
    );
    let toggle = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareGainLock(false),
        timing: EditTiming::Immediate,
    });
    let first = f.job();
    assert_eq!(first.2, vec![DeviceSetting::HardwareGainLock(false)]);
    let recalled = f.apply();
    // A dispatched USB write cannot be cancelled. Recall must follow it with
    // the saved value, retaining completion ownership for both requests.
    f.finish_job(&first, false);
    assert!(matches!(f.outcome(toggle), CommandOutcome::Applied { .. }));
    let job = f.job();
    assert_eq!(job.1, a.id);
    assert_eq!(job.2, vec![DeviceSetting::HardwareGainLock(true)]);
    f.finish_job(&job, false);
    let (skipped, failed) = scene_result(f.outcome(recalled));
    assert!(skipped.is_empty() && failed.is_empty());
}

#[test]
fn device_gain_lock_scene_skips_unknown_support_and_legacy_scene_leaves_lock_alone() {
    for (patch, known, expect_skip) in [
        (json!({"hardware_gain_lock":true}), false, true),
        (json!({}), true, false),
    ] {
        let mut f = Fixture::new(
            json!({"name":"Recall","hardware":{"wave_xlr_mk2:A":patch}}),
            None,
        );
        let mut a = unit(ProfileId::WaveXlrMk2, 1, "A", false);
        if let Observation::Known(state) = &mut a.state {
            state.hardware_gain_lock = known.then_some(true);
        }
        f.connect(&[a], false);
        let recalled = f.apply();
        let (skipped, failed) = scene_result(f.outcome(recalled));
        assert!(failed.is_empty());
        assert_eq!(skipped.len(), usize::from(expect_skip));
        assert!(
            !f.outgoing
                .try_iter()
                .any(|command| matches!(command, BackendCommand::Device { .. }))
        );
    }
}

#[test]
fn eq_scene_recalls_four_bands_and_enable_and_cancels_pending_eq_edits() {
    use openwave_core::hardware_eq::{Band, Equalizer, Filter};
    let band = Band {
        enabled: true,
        filter: Filter::Bell,
        gain_db: -3.0,
        frequency_hz: 703.0,
        q: 1.0,
    };
    let eq = Equalizer {
        enabled: true,
        bands: [band; 4],
    };
    let mut f = Fixture::new(
        json!({"name":"Recall","hardware":{"wave_xlr_mk2:A":{"hardware_eq":eq}}}),
        None,
    );
    let mut a = unit(ProfileId::WaveXlrMk2, 1, "A", false);
    if let Observation::Known(state) = &mut a.state {
        state.hardware_eq = Some(eq);
    }
    f.connect(&[a.clone()], false);
    let saved = f.submit(AppCommand::SaveScene {
        name: "EQ snapshot".into(),
    });
    assert!(matches!(f.outcome(saved), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("scenes.json")["scenes"]["eq-snapshot"]["hardware"]["wave_xlr_mk2:A"]["hardware_eq"],
        json!(eq)
    );
    let pending = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareEqBand(
            2,
            Band {
                gain_db: 12.0,
                ..band
            },
        ),
        timing: EditTiming::Debounced,
    });
    let scene = f.apply();
    assert!(matches!(f.outcome(pending), CommandOutcome::Cancelled));
    let job = f.job();
    let mut expected: Vec<_> = (0..4)
        .map(|index| DeviceSetting::HardwareEqBand(index, band))
        .collect();
    expected.push(DeviceSetting::HardwareEqEnabled(true));
    assert_eq!(job.2, expected);
    f.finish_job(&job, false);
    let (skipped, failed) = scene_result(f.outcome(scene));
    assert!(skipped.is_empty());
    assert!(failed.is_empty());
}

#[test]
fn mk2_parameter_debounce_coalesces_only_the_same_field() {
    use openwave_core::hardware_dsp::DspParameter as P;
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let a = unit(ProfileId::WaveXlrMk2, 1, "A", false);
    f.connect(&[a.clone()], false);
    let old = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareDsp(P::CompressorThreshold, -20.0),
        timing: EditTiming::Debounced,
    });
    let makeup = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareDsp(P::CompressorMakeup, 3.0),
        timing: EditTiming::Debounced,
    });
    let latest = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareDsp(P::CompressorThreshold, -12.0),
        timing: EditTiming::Debounced,
    });
    let strength = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::VoiceTuneStrength(25),
        timing: EditTiming::Debounced,
    });
    assert!(matches!(f.outcome(old), CommandOutcome::Cancelled));
    let mut observed = Vec::new();
    for _ in 0..3 {
        let job = f.job();
        assert_eq!(job.1, a.id);
        observed.extend(job.2.iter().copied());
        f.finish_job(&job, false);
    }
    for command in [makeup, latest, strength] {
        assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    }
    assert_eq!(observed.len(), 3);
    for expected in [
        DeviceSetting::HardwareDsp(P::CompressorMakeup, 3.0),
        DeviceSetting::HardwareDsp(P::CompressorThreshold, -12.0),
        DeviceSetting::VoiceTuneStrength(25),
    ] {
        assert!(observed.contains(&expected));
    }
}

#[test]
fn mk2_led_debounce_preserves_distinct_brightness_and_mode_targets() {
    use openwave_core::hardware_led::{BrightnessTarget as B, Change as C, Mode, Rgb};
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let a = unit(ProfileId::WaveXlrMk2, 1, "A", false);
    f.connect(&[a.clone()], false);
    let old = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareLed(C::Brightness {
            target: B::Ring,
            percent: 20,
        }),
        timing: EditTiming::Debounced,
    });
    let meter = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareLed(C::Brightness {
            target: B::Meter,
            percent: 40,
        }),
        timing: EditTiming::Debounced,
    });
    let latest = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareLed(C::Brightness {
            target: B::Ring,
            percent: 70,
        }),
        timing: EditTiming::Debounced,
    });
    let headphones = f.submit(AppCommand::SetDeviceSetting {
        unit: a.id,
        setting: DeviceSetting::HardwareLed(C::Color {
            mode: Mode::Headphones,
            rgb: Rgb {
                red: 1,
                green: 2,
                blue: 3,
            },
        }),
        timing: EditTiming::Debounced,
    });
    let mut additional = Vec::new();
    let mut additional_settings = Vec::new();
    for mode in [Mode::Gain, Mode::Monitor] {
        let setting = DeviceSetting::HardwareLed(C::Color {
            mode,
            rgb: Rgb {
                red: 4,
                green: 5,
                blue: 6,
            },
        });
        additional_settings.push(setting);
        additional.push(f.submit(AppCommand::SetDeviceSetting {
            unit: a.id,
            setting,
            timing: EditTiming::Debounced,
        }));
    }
    assert!(matches!(f.outcome(old), CommandOutcome::Cancelled));
    let mut observed = Vec::new();
    for _ in 0..5 {
        let job = f.job();
        assert_eq!(job.1, a.id);
        observed.extend(job.2.iter().copied());
        f.finish_job(&job, false);
    }
    for command in [meter, latest, headphones].into_iter().chain(additional) {
        assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    }
    assert_eq!(observed.len(), 5);
    for setting in additional_settings {
        assert!(observed.contains(&setting));
    }
    for expected in [
        DeviceSetting::HardwareLed(C::Brightness {
            target: B::Meter,
            percent: 40,
        }),
        DeviceSetting::HardwareLed(C::Brightness {
            target: B::Ring,
            percent: 70,
        }),
        DeviceSetting::HardwareLed(C::Color {
            mode: Mode::Headphones,
            rgb: Rgb {
                red: 1,
                green: 2,
                blue: 3,
            },
        }),
    ] {
        assert!(observed.contains(&expected));
    }
}

#[test]
fn smart_switch_hotplug_uses_current_graph_and_manual_scene_recall_stops_it() {
    use openwave_core::smart_switch::SmartSwitch;
    let mut f = Fixture::new(
        json!({"name":"Recall","outputs":{"personal":"manual"}}),
        None,
    );
    let personal = MixId::new("personal").unwrap();
    let policy = SmartSwitch {
        enabled: true,
        listening_mix: personal.clone(),
        priority: vec!["headset".into(), "speakers".into()],
    };
    let command = f.submit(AppCommand::SetSmartSwitch {
        policy: policy.clone(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    // No graph has arrived: enabling must preserve the previous route.
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "none");
    let latest_route = |f: &Fixture| {
        f.outgoing
            .try_iter()
            .filter_map(|command| match command {
                BackendCommand::Routing { revision, .. } => Some(revision),
                _ => None,
            })
            .last()
            .expect("routing command")
    };
    let observe = |f: &Fixture, revision: u64, names: &[&str], known: bool, marker: &str| {
        f.incoming
            .send(BackendEvent::Graph(MixerObservation {
                observation: if known {
                    Observation::Known(())
                } else {
                    Observation::Unknown(OperationError::unavailable("fixture graph unavailable"))
                },
                revision,
                outputs: names
                    .iter()
                    .enumerate()
                    .map(|(index, name)| OutputSnapshot {
                        identity: NodeIdentity {
                            server_cookie: 1,
                            object_serial: index.to_string(),
                        },
                        node_id: index as u32 + 10,
                        node_name: (*name).into(),
                        name: (*name).into(),
                        priority: 1,
                        is_wave: false,
                        volume: 1.0,
                        muted: false,
                        properties: Default::default(),
                    })
                    .collect(),
                ..Default::default()
            }))
            .unwrap();
        // Backend FIFO barrier: the graph event has finished before this status.
        f.incoming
            .send(BackendEvent::Status {
                service: marker.into(),
                setup_required: false,
                usb_update: false,
            })
            .unwrap();
        f.wait_snapshot(|snapshot| snapshot.service_status == marker);
    };
    let first = latest_route(&f);
    observe(&f, first, &["speakers"], true, "speakers-only");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "speakers");
    let second = latest_route(&f);
    observe(&f, first, &["headset"], true, "stale-headset");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "speakers");
    observe(&f, second, &[], false, "unknown");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "speakers");
    observe(
        &f,
        second,
        &["speakers", "headset"],
        true,
        "headset-plugged",
    );
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "headset");
    let third = latest_route(&f);
    observe(&f, third, &[], true, "all-unplugged");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "auto");
    assert_eq!(
        f.read("mixes.json")["smart_switch"]["priority"],
        json!(["headset", "speakers"])
    );
    let fourth = latest_route(&f);
    observe(&f, fourth, &["headset"], true, "replugged");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "headset");
    let scene = f.apply();
    let (_, failed) = scene_result(f.outcome(scene));
    assert!(failed.is_empty());
    assert_eq!(f.read("mixes.json")["smart_switch"]["enabled"], false);
    let fifth = latest_route(&f);
    observe(&f, fifth, &["headset"], true, "manual-retained");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "manual");
    let command = f.submit(AppCommand::SetSmartSwitch { policy });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    let command = f.submit(AppCommand::SetOutput {
        mix: personal.clone(),
        choice: "speakers".into(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    assert_eq!(f.read("mixes.json")["smart_switch"]["enabled"], false);
    let first = f.submit(AppCommand::EditSmartSwitch {
        edit: openwave_core::smart_switch::SmartSwitchEdit::Add("dac".into()),
    });
    let second = f.submit(AppCommand::EditSmartSwitch {
        edit: openwave_core::smart_switch::SmartSwitchEdit::Add("spdif".into()),
    });
    assert!(matches!(f.outcome(first), CommandOutcome::Applied { .. }));
    assert!(matches!(f.outcome(second), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("mixes.json")["smart_switch"]["priority"],
        json!(["headset", "speakers", "dac", "spdif"])
    );
    // Duplicate UI actions and stale drags must not resubmit audio routing.
    let before = std::fs::read(f.root.path().join("mixes.json")).unwrap();
    for _ in f.outgoing.try_iter() {}
    for edit in [
        openwave_core::smart_switch::SmartSwitchEdit::Add("dac".into()),
        openwave_core::smart_switch::SmartSwitchEdit::Place {
            device: "headset".into(),
            target: "already-removed".into(),
            after: true,
        },
    ] {
        let command = f.submit(AppCommand::EditSmartSwitch { edit });
        assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    }
    assert!(
        !f.outgoing
            .try_iter()
            .any(|command| matches!(command, BackendCommand::Routing { .. }))
    );
    assert_eq!(
        std::fs::read(f.root.path().join("mixes.json")).unwrap(),
        before
    );
    let command = f.submit(AppCommand::RemoveMix { mix: personal });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    assert_ne!(
        f.read("mixes.json")["smart_switch"]["listening_mix"],
        "personal"
    );
}

#[test]
fn listening_mix_and_output_selection_tracks_smart_switch_and_persists() {
    check_smart_switch_listening_selection(|mix| AppCommand::SetListeningMix { mix });
}

#[test]
fn direct_listening_tracks_the_smart_switch_selected_device() {
    check_smart_switch_listening_selection(|mix| AppCommand::ListenToMix { mix });
}

fn check_smart_switch_listening_selection(select: impl FnOnce(MixId) -> AppCommand) {
    use openwave_core::smart_switch::SmartSwitch;
    let mut f = Fixture::new(json!({"name":"Recall","outputs":{"personal":"none"}}), None);
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();
    let missing = MixId::new("missing").unwrap();

    // Reject unknown mixes and invalid outputs atomically before touching state.
    let bad_mix = f.submit(AppCommand::SetListeningMix { mix: missing });
    assert!(matches!(f.outcome(bad_mix), CommandOutcome::Rejected(_)));
    let bad_out = f.submit(AppCommand::SetListeningOutput {
        choice: "openwave_personal_mix".into(),
    });
    assert!(matches!(f.outcome(bad_out), CommandOutcome::Rejected(_)));

    // Enable Smart Switch on Personal Mix with an observed headset output.
    let policy = SmartSwitch {
        enabled: true,
        listening_mix: personal.clone(),
        priority: vec!["headset".into(), "speakers".into()],
    };
    let set = f.submit(AppCommand::SetSmartSwitch { policy });
    assert!(matches!(f.outcome(set), CommandOutcome::Applied { .. }));
    let route_rev = f
        .outgoing
        .try_iter()
        .filter_map(|command| match command {
            BackendCommand::Routing { revision, .. } => Some(revision),
            _ => None,
        })
        .last()
        .expect("routing revision");
    let mut observation = MixerObservation {
        observation: Observation::Known(()),
        revision: route_rev,
        outputs: ["headset", "speakers"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| OutputSnapshot {
                identity: NodeIdentity {
                    server_cookie: 1,
                    object_serial: index.to_string(),
                },
                node_id: index as u32 + 1,
                node_name: name.into(),
                name: name.into(),
                priority: 1,
                is_wave: false,
                volume: 1.0,
                muted: false,
                properties: Default::default(),
            })
            .collect(),
        ..Default::default()
    };
    f.incoming
        .send(BackendEvent::Graph(observation.clone()))
        .unwrap();
    f.wait_snapshot(|snapshot| snapshot.desired.matrix.output(&personal) == "headset");
    // Applying Smart Switch's selected device schedules a new graph. Acknowledge
    // that graph before issuing another command that relies on output discovery.
    observation.revision = f
        .outgoing
        .try_iter()
        .filter_map(|command| match command {
            BackendCommand::Routing { revision, .. } => Some(revision),
            _ => None,
        })
        .last()
        .expect("selected output routing revision");
    observation.default_sink = Some("headset".into());
    f.incoming.send(BackendEvent::Graph(observation)).unwrap();
    f.wait_snapshot(|snapshot| snapshot.default_output.as_deref() == Some("headset"));

    // Switching the listening mix moves Smart Switch's active target to Record Mix.
    let switch = f.submit(select(record));
    assert!(matches!(f.outcome(switch), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.read("mixes.json")["smart_switch"]["listening_mix"],
        "record"
    );
    assert_eq!(f.read("mixes.json")["outputs"]["record"], "headset");
    assert_eq!(f.read("mixes.json")["outputs"]["personal"], "none");

    // Setting the listening output manually updates the listening mix and turns Smart Switch off.
    let manual = f.submit(AppCommand::SetListeningOutput {
        choice: "speakers".into(),
    });
    assert!(matches!(f.outcome(manual), CommandOutcome::Applied { .. }));
    assert_eq!(f.read("mixes.json")["smart_switch"]["enabled"], false);
    assert_eq!(
        f.read("mixes.json")["smart_switch"]["listening_mix"],
        "record"
    );
    assert_eq!(f.read("mixes.json")["outputs"]["record"], "speakers");
}

#[test]
fn direct_listening_transfers_only_the_needed_manual_output_in_one_commit() {
    let personal = MixId::new("personal").unwrap();
    let record = MixId::new("record").unwrap();
    for (name, initial, expected) in [
        (
            "fanout",
            json!({"personal":["headset","speakers"],"chat":"chat_dac","record":"none"}),
            json!({"personal":"speakers","chat":"chat_dac","record":"headset"}),
        ),
        (
            "configured target",
            json!({"personal":["headset","speakers"],"record":["rec_dac","meter_dac"]}),
            json!({"personal":"speakers","record":["headset","rec_dac","meter_dac"]}),
        ),
        (
            "explicit automatic output",
            json!({"personal":"auto","record":"none"}),
            json!({"personal":"none","record":"auto"}),
        ),
        (
            "legacy automatic output",
            json!({"record":"none"}),
            json!({"personal":"none","record":"auto"}),
        ),
        (
            "no monitored outputs",
            json!({"personal":"none"}),
            json!({"personal":"none"}),
        ),
    ] {
        let send = json!({"volume":0.4,"muted":true});
        let settings = json!({"outputs":initial,"a.record":send}).to_string();
        let mut f = Fixture::new(json!({"name":"Recall"}), Some(("mixes.json", &settings)));

        if name == "fanout" {
            let toolbar = f.submit(AppCommand::SetListeningMix {
                mix: record.clone(),
            });
            assert!(matches!(f.outcome(toolbar), CommandOutcome::Applied { .. }));
            assert_eq!(f.read("mixes.json")["outputs"], initial);
            let back = f.submit(AppCommand::SetListeningMix {
                mix: personal.clone(),
            });
            assert!(matches!(f.outcome(back), CommandOutcome::Applied { .. }));
        }
        f.outgoing.try_iter().for_each(drop);
        let listen = f.submit(AppCommand::ListenToMix {
            mix: record.clone(),
        });
        assert!(
            matches!(f.outcome(listen), CommandOutcome::Applied { .. }),
            "{name}"
        );
        let persisted = f.read("mixes.json");
        assert_eq!(persisted["smart_switch"]["enabled"], false, "{name}");
        assert_eq!(
            persisted["smart_switch"]["listening_mix"], "record",
            "{name}"
        );
        assert_eq!(persisted["outputs"], expected, "{name}");
        assert_eq!(persisted["a.record"], send, "{name}");

        let published: Vec<_> = f
            .outgoing
            .try_iter()
            .filter_map(|command| match command {
                BackendCommand::Routing { desired, .. } => Some(desired),
                _ => None,
            })
            .collect();
        assert_eq!(published.len(), 1, "{name}");
        assert_eq!(
            published[0].matrix.smart_switch().unwrap().listening_mix,
            record,
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(&published[0].matrix.outputs).unwrap(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn backup_export_uses_persisted_stores_and_never_overwrites_existing_files() {
    use openwave_core::backup::ConfigurationBackup;
    let mut f = Fixture::new(json!({"name":"Recall","outputs":{"personal":"none"}}), None);
    let destination = f.root.path().join("manual-backup.json");
    let command = f.submit(AppCommand::ExportBackup {
        destination: destination.clone(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    let bytes = std::fs::read(&destination).unwrap();
    let backup = ConfigurationBackup::decode(&bytes).unwrap();
    for name in openwave_core::backup::CONFIG_FILES {
        let expected = match std::fs::read(f.root.path().join(name)) {
            Ok(bytes) => Some(serde_json::from_slice::<Value>(&bytes).unwrap()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("configuration read: {error}"),
        };
        assert_eq!(backup.files[name], expected);
    }
    let again = f.submit(AppCommand::ExportBackup {
        destination: destination.clone(),
    });
    assert!(matches!(f.outcome(again), CommandOutcome::Rejected(_)));
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    let config_destination = f.root.path().join("ui-state.json");
    let command = f.submit(AppCommand::ExportBackup {
        destination: config_destination,
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Rejected(_)));

    let mut corrupt = Fixture::new(json!({"name":"Recall"}), Some(("sources.json", "{broken")));
    let destination = corrupt.root.path().join("must-not-exist.json");
    let command = corrupt.submit(AppCommand::ExportBackup {
        destination: destination.clone(),
    });
    assert!(matches!(
        corrupt.outcome(command),
        CommandOutcome::Rejected(_)
    ));
    assert!(!destination.exists());
}

#[test]
fn sound_categories_preserve_current_state_and_reject_stale_edits() {
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Category, Library, Sound},
    };
    let category = Category {
        id: "first".into(),
        name: "First".into(),
    };
    let sound = Sound {
        id: "sound".into(),
        name: "Original".into(),
        category: Some(category.id.clone()),
        asset: "a".repeat(64),
        image: None,
        frames: 48000,
        playback: Playback {
            mode: PlaybackMode::PlayStop,
            start: 0,
            end: 48000,
            fade_in: 0,
            fade_out: 0,
            gain: 1.0,
        },
        shortcut: None,
    };
    let library = Library {
        categories: vec![category.clone()],
        sounds: vec![sound.clone()],
        ..Library::default()
    };
    let encoded = String::from_utf8(library.encode().unwrap()).unwrap();
    let mut f = Fixture::new(
        json!({"name":"Recall"}),
        Some(("soundboard.json", &encoded)),
    );
    let create = f.submit(AppCommand::CreateSoundCategory {
        name: " Second ".into(),
    });
    let gain = f.submit(AppCommand::SetSoundboardGain {
        gain: 0.4,
        timing: openwave_runtime::controller::EditTiming::Immediate,
    });
    let rename = f.submit(AppCommand::RenameSoundCategory {
        expected: category.clone(),
        name: "Renamed".into(),
    });
    for id in [create, gain, rename] {
        assert!(matches!(f.outcome(id), CommandOutcome::Applied { .. }));
    }
    let snapshot = f.handle.snapshot();
    let current = snapshot.soundboard.known().unwrap();
    assert_eq!(current.gain, 0.4);
    assert_eq!(current.sounds, vec![sound.clone()]);
    assert_eq!(current.categories[0].name, "Renamed");
    assert_eq!(current.categories[1].name, "Second");
    let renamed = current.categories[0].clone();
    let second = current.categories[1].clone();
    let saved = std::fs::read(f.root.path().join("soundboard.json")).unwrap();
    for command in [
        AppCommand::RenameSoundCategory {
            expected: category.clone(),
            name: "Stale".into(),
        },
        AppCommand::RemoveSoundCategory { expected: category },
        AppCommand::CreateSoundCategory { name: " ".into() },
        AppCommand::PlaceSoundCategory {
            category: second.id.clone(),
            before: Some("missing".into()),
        },
    ] {
        let id = f.submit(command);
        assert!(matches!(f.outcome(id), CommandOutcome::Rejected(_)));
        assert_eq!(
            std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
            saved
        );
    }
    let moved = f.submit(AppCommand::PlaceSoundCategory {
        category: second.id.clone(),
        before: Some(renamed.id.clone()),
    });
    assert!(matches!(f.outcome(moved), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.handle.snapshot().soundboard.known().unwrap().categories,
        vec![second.clone(), renamed.clone()]
    );
    let append = f.submit(AppCommand::PlaceSoundCategory {
        category: second.id.clone(),
        before: None,
    });
    assert!(matches!(f.outcome(append), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.handle.snapshot().soundboard.known().unwrap().categories,
        vec![renamed.clone(), second.clone()]
    );
    let removed = f.submit(AppCommand::RemoveSoundCategory { expected: renamed });
    assert!(matches!(f.outcome(removed), CommandOutcome::Applied { .. }));
    let persisted =
        Library::decode(&std::fs::read(f.root.path().join("soundboard.json")).unwrap()).unwrap();
    let mut uncategorized = sound;
    uncategorized.category = None;
    assert_eq!(persisted.sounds, vec![uncategorized]);
    assert_eq!(persisted.categories, vec![second]);
    assert_eq!(persisted.gain, 0.4);
}

#[test]
fn sound_edit_preserves_library_settings_and_rejects_stale_or_forged_media() {
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Library, Sound},
    };
    use openwave_runtime::controller::EditTiming;
    let original = Sound {
        id: "sound".into(),
        name: "Original".into(),
        category: None,
        asset: "a".repeat(64),
        image: None,
        frames: 48000,
        playback: Playback {
            mode: PlaybackMode::PlayStop,
            start: 0,
            end: 48000,
            fade_in: 0,
            fade_out: 0,
            gain: 1.0,
        },
        shortcut: None,
    };
    let mut library = Library::default();
    library.sounds.push(original.clone());
    let encoded = String::from_utf8(library.encode().unwrap()).unwrap();
    let mut f = Fixture::new(
        json!({"name":"Recall"}),
        Some(("soundboard.json", &encoded)),
    );
    let level = f.submit(AppCommand::SetSoundboardGain {
        gain: 0.4,
        timing: EditTiming::Immediate,
    });
    assert!(matches!(f.outcome(level), CommandOutcome::Applied { .. }));
    let mut changed = original.clone();
    changed.name = "Edited".into();
    changed.playback.start = 480;
    changed.playback.end = 24000;
    let edit = f.submit(AppCommand::EditSound {
        expected: original.clone(),
        sound: changed.clone(),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    assert_eq!(f.handle.snapshot().soundboard.known().unwrap().gain, 0.4);
    assert_eq!(
        f.handle.snapshot().soundboard.known().unwrap().sounds[0],
        changed
    );
    let saved = std::fs::read(f.root.path().join("soundboard.json")).unwrap();
    let stale = f.submit(AppCommand::EditSound {
        expected: original,
        sound: changed.clone(),
    });
    assert!(matches!(f.outcome(stale), CommandOutcome::Rejected(_)));
    let mut forged = changed.clone();
    forged.asset = "b".repeat(64);
    let invalid = f.submit(AppCommand::EditSound {
        expected: changed.clone(),
        sound: forged,
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    let mut invalid_trim = changed.clone();
    invalid_trim.playback.end = 0;
    let invalid = f.submit(AppCommand::EditSound {
        expected: changed,
        sound: invalid_trim,
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        saved
    );
    let current = f.handle.snapshot().soundboard.known().unwrap().sounds[0].clone();
    let mut stale = current.clone();
    stale.name = "Old name".into();
    let remove = f.submit(AppCommand::RemoveSound { expected: stale });
    assert!(matches!(f.outcome(remove), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        saved
    );
    let assets = f.root.path().join("soundboard-assets");
    std::fs::create_dir_all(&assets).unwrap();
    let asset = assets.join(&current.asset);
    std::fs::write(&asset, b"retained managed asset").unwrap();
    let remove = f.submit(AppCommand::RemoveSound {
        expected: current.clone(),
    });
    assert!(matches!(f.outcome(remove), CommandOutcome::Applied { .. }));
    let snapshot = f.handle.snapshot();
    assert!(snapshot.soundboard.known().unwrap().sounds.is_empty());
    assert_eq!(snapshot.soundboard.known().unwrap().gain, 0.4);
    assert_eq!(std::fs::read(asset).unwrap(), b"retained managed asset");
    let persisted =
        Library::decode(&std::fs::read(f.root.path().join("soundboard.json")).unwrap()).unwrap();
    assert!(persisted.sounds.is_empty());
    let removed_again = f.submit(AppCommand::RemoveSound { expected: current });
    assert!(matches!(
        f.outcome(removed_again),
        CommandOutcome::Rejected(_)
    ));
}

#[test]
fn soundboard_history_rejects_stale_requests_and_restores_persisted_state() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let original = f.handle.snapshot().soundboard.known().unwrap().clone();
    let policy = f.submit(AppCommand::SetSoundboardMultiple { enabled: true });
    assert!(matches!(f.outcome(policy), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| snapshot.soundboard_can_undo);
    let edited = f.handle.snapshot().soundboard.known().unwrap().clone();
    let stale = f.submit(AppCommand::RestoreSoundboardHistory {
        expected: original.clone(),
        redo: false,
    });
    assert!(matches!(f.outcome(stale), CommandOutcome::Rejected(_)));
    assert_eq!(f.handle.snapshot().soundboard.known(), Some(&edited));
    let pending_gain = f.submit(AppCommand::SetSoundboardGain {
        gain: 0.25,
        timing: openwave_runtime::controller::EditTiming::Debounced,
    });
    let undo = f.submit(AppCommand::RestoreSoundboardHistory {
        expected: edited.clone(),
        redo: false,
    });
    assert!(matches!(f.outcome(undo), CommandOutcome::Applied { .. }));
    assert!(matches!(f.outcome(pending_gain), CommandOutcome::Cancelled));
    f.wait_snapshot(|snapshot| {
        snapshot.soundboard_can_redo
            && snapshot.pending_soundboard_gain.is_none()
            && snapshot.soundboard.known() == Some(&original)
    });
    let persisted = openwave_core::soundboard::library::Library::decode(
        &std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted, *original);
    let redo = f.submit(AppCommand::RestoreSoundboardHistory {
        expected: original.clone(),
        redo: true,
    });
    assert!(matches!(f.outcome(redo), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| {
        !snapshot.soundboard_can_redo && snapshot.soundboard.known() == Some(&edited)
    });
    let reload = f.submit(AppCommand::ReloadSoundboard);
    assert!(matches!(f.outcome(reload), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| !snapshot.soundboard_can_undo && !snapshot.soundboard_can_redo);
}

#[test]
fn soundboard_artwork_worker_publishes_and_reports_failures_without_starting_audio() {
    use image::{DynamicImage, ImageFormat, RgbaImage};
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Library, Sound},
    };
    let sound = Sound {
        id: "picture".into(),
        name: "Reaction".into(),
        category: None,
        asset: "a".repeat(64),
        image: None,
        frames: 48000,
        shortcut: None,
        playback: Playback {
            mode: PlaybackMode::PlayStop,
            start: 0,
            end: 48000,
            fade_in: 0,
            fade_out: 0,
            gain: 1.0,
        },
    };
    let library = Library {
        sounds: vec![sound.clone()],
        ..Library::default()
    };
    let encoded = String::from_utf8(library.encode().unwrap()).unwrap();
    let mut f = Fixture::new(
        json!({"name":"Recall"}),
        Some(("soundboard.json", &encoded)),
    );
    let source = f.root.path().join("selected.png");
    let mut png = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(RgbaImage::new(4, 3))
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    std::fs::write(&source, png.get_ref()).unwrap();
    let import = f.submit(AppCommand::SetSoundArtwork {
        expected: sound.clone(),
        source: source.clone(),
    });
    assert!(matches!(f.outcome(import), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| {
        snapshot.soundboard.known().unwrap().sounds[0]
            .image
            .is_some()
            && snapshot.soundboard_artwork_import.is_none()
    });
    let pictured = f.handle.snapshot().soundboard.known().unwrap().sounds[0].clone();
    let token = uuid::Uuid::new_v4().to_string();
    let request = f.submit(AppCommand::RequestSoundArtwork {
        request: token.clone(),
        sound: pictured.id.clone(),
        image: pictured.image.clone().unwrap(),
    });
    assert!(matches!(f.outcome(request), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| {
        snapshot.soundboard_artwork.as_ref().is_some_and(|preview| {
            preview.request == token && preview.result.as_ref().is_some_and(Result::is_ok)
        })
    });
    let preview = f
        .handle
        .snapshot()
        .soundboard_artwork
        .as_ref()
        .unwrap()
        .clone();
    assert_eq!(preview.sound, pictured.id);
    assert_eq!(Some(&preview.image), pictured.image.as_ref());
    assert!(
        preview
            .result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
    let stale_cancel = f.submit(AppCommand::CancelSoundArtworkPreview {
        request: uuid::Uuid::new_v4().to_string(),
    });
    assert!(matches!(
        f.outcome(stale_cancel),
        CommandOutcome::Applied { .. }
    ));
    assert!(f.handle.snapshot().soundboard_artwork.is_some());
    let cancel = f.submit(AppCommand::CancelSoundArtworkPreview { request: token });
    assert!(matches!(f.outcome(cancel), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| snapshot.soundboard_artwork.is_none());
    assert!(
        f.root
            .path()
            .join("soundboard-images")
            .join(pictured.image.as_ref().unwrap())
            .is_file()
    );
    assert_eq!(std::fs::read(&source).unwrap(), *png.get_ref());
    assert_eq!(f.handle.snapshot().soundboard_voices, 0);
    let stale = f.submit(AppCommand::ClearSoundArtwork { expected: sound });
    assert!(matches!(f.outcome(stale), CommandOutcome::Rejected(_)));
    let clear = f.submit(AppCommand::ClearSoundArtwork {
        expected: pictured.clone(),
    });
    assert!(matches!(f.outcome(clear), CommandOutcome::Applied { .. }));
    let current = f.handle.snapshot().soundboard.known().unwrap().clone();
    assert!(current.sounds[0].image.is_none());
    let undo = f.submit(AppCommand::RestoreSoundboardHistory {
        expected: current,
        redo: false,
    });
    assert!(matches!(f.outcome(undo), CommandOutcome::Applied { .. }));
    std::fs::write(&source, b"invalid image").unwrap();
    let failed = f.submit(AppCommand::SetSoundArtwork {
        expected: pictured.clone(),
        source,
    });
    assert!(matches!(f.outcome(failed), CommandOutcome::Rejected(_)));
    f.wait_snapshot(|snapshot| {
        snapshot.soundboard_artwork_import.is_none()
            && snapshot.soundboard_issues().next().is_some()
    });
    assert_eq!(
        f.handle.snapshot().soundboard.known().unwrap().sounds[0],
        pictured
    );
    assert_eq!(f.handle.snapshot().soundboard_voices, 0);
}

#[test]
fn soundboard_volume_coalesces_without_overwriting_other_settings() {
    use openwave_runtime::controller::EditTiming;
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let first = f.submit(AppCommand::SetSoundboardGain {
        gain: 0.2,
        timing: EditTiming::Debounced,
    });
    let policy = f.submit(AppCommand::SetSoundboardMultiple { enabled: true });
    let last = f.submit(AppCommand::SetSoundboardGain {
        gain: 0.7,
        timing: EditTiming::Debounced,
    });
    assert!(matches!(f.outcome(first), CommandOutcome::Cancelled));
    assert!(matches!(f.outcome(policy), CommandOutcome::Applied { .. }));
    assert!(matches!(f.outcome(last), CommandOutcome::Applied { .. }));
    let snapshot = f.handle.snapshot();
    let library = snapshot.soundboard.known().unwrap();
    assert_eq!(library.gain, 0.7);
    assert!(library.multiple);
    assert!(snapshot.pending_soundboard_gain.is_none());
    let saved = std::fs::read(f.root.path().join("soundboard.json")).unwrap();
    let invalid = f.submit(AppCommand::SetSoundboardGain {
        gain: f32::NAN,
        timing: EditTiming::Debounced,
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        saved
    );
}

#[test]
fn soundboard_edits_publish_persisted_state_and_reject_stale_views() {
    use openwave_core::soundboard::library::{Category, Library};
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let before = f.handle.snapshot().soundboard.known().unwrap().clone();
    let mut candidate = (*before).clone();
    candidate.gain = 0.4;
    candidate.categories.push(Category {
        id: "effects".into(),
        name: "Effects".into(),
    });
    let candidate = Arc::new(candidate);
    let command = f.submit(AppCommand::UpdateSoundboard {
        expected: before.clone(),
        library: candidate.clone(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| snapshot.soundboard.known() == Some(&candidate));
    let saved = std::fs::read(f.root.path().join("soundboard.json")).unwrap();
    assert_eq!(Library::decode(&saved).unwrap(), *candidate);
    let stale = f.submit(AppCommand::UpdateSoundboard {
        expected: before.clone(),
        library: before,
    });
    assert!(matches!(f.outcome(stale), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        saved
    );
    let mut external = (*candidate).clone();
    external.gain = 0.8;
    std::fs::write(
        f.root.path().join("soundboard.json"),
        external.encode().unwrap(),
    )
    .unwrap();
    let edit = f.submit(AppCommand::UpdateSoundboard {
        expected: candidate.clone(),
        library: candidate,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Rejected(_)));
    let reload = f.submit(AppCommand::ReloadSoundboard);
    assert!(matches!(f.outcome(reload), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| {
        snapshot
            .soundboard
            .known()
            .is_some_and(|library| **library == external)
    });
}

#[test]
fn soundboard_destination_requires_current_graph_revision_and_disappears_on_unknown_graph() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let mut source = Source::new("Soundboard".into(), SourceKind::App);
    source.id = SourceId::new("soundboard").unwrap();
    let add = f.submit(AppCommand::AddSource { source });
    assert!(matches!(f.outcome(add), CommandOutcome::Applied { .. }));
    let routing_revision = f.handle.snapshot().revision;
    let missing = f.submit(AppCommand::SetSoundboardOutput {
        source: Some(SourceId::new("missing").unwrap()),
    });
    assert!(matches!(f.outcome(missing), CommandOutcome::Rejected(_)));
    let edit = f.submit(AppCommand::SetSoundboardOutput {
        source: Some(SourceId::new("soundboard").unwrap()),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let target = NodeIdentity {
        server_cookie: 7,
        object_serial: "901".into(),
    };
    let observation = |revision, marker: &str| MixerObservation {
        observation: Observation::Known(()),
        revision,
        default_sink: Some(marker.into()),
        source_inputs: IndexMap::from([(SourceId::new("soundboard").unwrap(), target.clone())]),
        ..Default::default()
    };
    f.incoming
        .send(BackendEvent::Graph(observation(
            routing_revision - 1,
            "stale",
        )))
        .unwrap();
    f.wait_snapshot(|snapshot| snapshot.default_output.as_deref() == Some("stale"));
    assert!(f.handle.snapshot().soundboard_output.is_none());
    f.incoming
        .send(BackendEvent::Graph(observation(routing_revision, "fresh")))
        .unwrap();
    f.wait_snapshot(|snapshot| snapshot.soundboard_output.as_ref() == Some(&target));
    let same = f.submit(AppCommand::SetSoundboardOutput {
        source: Some(SourceId::new("soundboard").unwrap()),
    });
    assert!(matches!(f.outcome(same), CommandOutcome::Applied { .. }));
    assert_eq!(
        f.handle.snapshot().soundboard_output.as_ref(),
        Some(&target)
    );
    f.incoming
        .send(BackendEvent::Graph(MixerObservation::default()))
        .unwrap();
    f.wait_snapshot(|snapshot| snapshot.soundboard_output.is_none());
}

#[test]
fn controller_import_publishes_only_after_decode_and_keeps_saved_settings() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let source = f.root.path().join("selected.wav");
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&19236u32.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&192000u32.to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&19200u32.to_le_bytes());
    for _ in 0..4800 {
        wav.extend_from_slice(&8192i16.to_le_bytes());
        wav.extend_from_slice(&(-8192i16).to_le_bytes());
    }
    std::fs::write(&source, wav).unwrap();
    let expected = f.handle.snapshot().soundboard.known().unwrap().clone();
    let mut settings = (*expected).clone();
    settings.gain = 0.6;
    let edit = f.submit(AppCommand::UpdateSoundboard {
        expected,
        library: Arc::new(settings),
    });
    let import = f.submit(AppCommand::ImportSound {
        source: source.clone(),
        name: "Imported".into(),
        category: None,
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    assert!(matches!(f.outcome(import), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| {
        snapshot.soundboard_import.is_none()
            && snapshot
                .soundboard
                .known()
                .is_some_and(|library| library.sounds.len() == 1)
    });
    let snapshot = f.handle.snapshot();
    let library = snapshot.soundboard.known().unwrap();
    assert_eq!(library.gain, 0.6);
    assert_eq!(library.sounds[0].frames, 4800);
    assert_eq!(library.sounds[0].name, "Imported");
    let request = uuid::Uuid::new_v4().to_string();
    let analyse = f.submit(AppCommand::RequestSoundWaveform {
        request: request.clone(),
        sound: library.sounds[0].id.clone(),
    });
    assert!(matches!(f.outcome(analyse), CommandOutcome::Applied { .. }));
    let preview = f.handle.snapshot().soundboard_waveform.clone().unwrap();
    assert_eq!(preview.request, request);
    let waveform = preview.result.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(waveform.frames, 4800);
    assert_eq!(waveform.peaks.len(), 1024);
    assert!(
        waveform
            .peaks
            .iter()
            .all(|peak| peak.min == -0.25 && peak.max == 0.25)
    );
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".soundboard-waveform-")
    }));
    let old_close = f.submit(AppCommand::CancelSoundWaveform {
        request: uuid::Uuid::new_v4().to_string(),
    });
    assert!(matches!(
        f.outcome(old_close),
        CommandOutcome::Applied { .. }
    ));
    assert_eq!(
        f.handle
            .snapshot()
            .soundboard_waveform
            .as_ref()
            .unwrap()
            .request,
        request
    );
    let invalid = f.submit(AppCommand::StopSound {
        sound: String::new(),
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    let close = f.submit(AppCommand::CancelSoundWaveform { request });
    assert!(matches!(f.outcome(close), CommandOutcome::Applied { .. }));
    assert!(f.handle.snapshot().soundboard_waveform.is_none());
    assert!(
        f.handle
            .snapshot()
            .soundboard_issues()
            .any(|issue| issue.target == "soundboard-command"),
        "closing an analysis preview must not hide an unrelated rejected Soundboard edit"
    );
    let missing = f.submit(AppCommand::RequestSoundWaveform {
        request: uuid::Uuid::new_v4().to_string(),
        sound: "removed".into(),
    });
    assert!(matches!(f.outcome(missing), CommandOutcome::Rejected(_)));
    assert!(
        f.handle
            .snapshot()
            .soundboard_waveform
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .is_err()
    );
    let play = f.submit(AppCommand::PlaySound {
        sound: library.sounds[0].id.clone(),
    });
    assert!(
        matches!(f.outcome(play), CommandOutcome::Rejected(_)),
        "playing without an owned app input must fail before spawning a decoder"
    );
    let stop_one = f.submit(AppCommand::StopSound {
        sound: library.sounds[0].id.clone(),
    });
    for _ in 0..2 {
        let shuffle = f.submit(AppCommand::ShuffleSoundCategory { category: None });
        assert!(
            matches!(f.outcome(shuffle), CommandOutcome::Rejected(error) if error.code == ErrorCode::Unavailable),
            "failed target admission must release the shuffle reservation, not leave Busy"
        );
        let snapshot = f.handle.snapshot();
        let visible: Value = serde_json::from_str(&snapshot.action_soundboard().unwrap()).unwrap();
        assert!(
            visible["errors"].as_array().unwrap().iter().any(|issue| {
                issue["target"] == "soundboard-command"
                    && issue["message"]
                        .as_str()
                        .unwrap()
                        .contains("available soundboard app channel")
            }),
            "rejected playback must be visible to Soundboard clients"
        );
    }
    assert!(matches!(
        f.outcome(stop_one),
        CommandOutcome::Applied { .. }
    ));
    let invalid_stop = f.submit(AppCommand::StopSound {
        sound: String::new(),
    });
    assert!(matches!(
        f.outcome(invalid_stop),
        CommandOutcome::Rejected(_)
    ));
    let stop = f.submit(AppCommand::StopSoundboard);
    assert!(matches!(f.outcome(stop), CommandOutcome::Applied { .. }));
    assert!(
        !f.handle
            .snapshot()
            .soundboard_issues()
            .any(|issue| issue.target == "soundboard-command")
    );
    assert!(f.handle.snapshot().soundboard_loading.is_none());
    assert_eq!(f.handle.snapshot().soundboard_voices, 0);
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".soundboard-playback-")
    }));
    let saved = std::fs::read(f.root.path().join("soundboard.json")).unwrap();
    std::fs::write(&source, b"invalid audio").unwrap();
    let invalid = f.submit(AppCommand::ImportSound {
        source,
        name: "Invalid".into(),
        category: None,
    });
    assert!(matches!(f.outcome(invalid), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        saved
    );
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".soundboard-cache-")
    }));
}

#[test]
fn corrupt_soundboard_is_reported_without_replacement_and_version_guard_blocks_edits() {
    use openwave_core::soundboard::library::Library;
    let mut f = Fixture::new(
        json!({"name":"Recall"}),
        Some(("soundboard.json", "{broken")),
    );
    assert!(f.handle.snapshot().soundboard.known().is_none());
    assert!(
        f.handle
            .snapshot()
            .errors
            .iter()
            .any(|issue| issue.target == "soundboard")
    );
    let empty = Arc::new(Library::default());
    let edit = f.submit(AppCommand::UpdateSoundboard {
        expected: empty.clone(),
        library: empty.clone(),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("soundboard.json")).unwrap(),
        b"{broken"
    );
    std::fs::write(
        f.root.path().join("soundboard.json"),
        empty.encode().unwrap(),
    )
    .unwrap();
    let reload = f.submit(AppCommand::ReloadSoundboard);
    assert!(matches!(f.outcome(reload), CommandOutcome::Applied { .. }));
    f.wait_snapshot(|snapshot| snapshot.soundboard.known() == Some(&empty));

    let mut guarded = Fixture::with_version(
        json!({"name":"Recall"}),
        Some(("sources.json", "{broken")),
        Some("test-version"),
    );
    let command = guarded.submit(AppCommand::UpdateSoundboard {
        expected: empty.clone(),
        library: empty,
    });
    assert!(matches!(
        guarded.outcome(command),
        CommandOutcome::Rejected(_)
    ));
    assert!(!guarded.root.path().join("soundboard.json").exists());
}

#[test]
fn backup_inspection_returns_matching_preview_without_routing_or_writes() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let archive = tempfile::NamedTempFile::new().unwrap();
    let current = openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap();
    let mut target = current.clone();
    target
        .files
        .get_mut("mixes.json")
        .unwrap()
        .as_mut()
        .unwrap()["outputs"]["personal"] = json!("headphones");
    std::fs::write(archive.path(), target.encode().unwrap()).unwrap();
    for _ in f.outgoing.try_iter() {}
    let command = f.submit(AppCommand::InspectBackup {
        archive: archive.path().into(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    let (id, inspection) = f.inspections.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(id, command);
    assert_eq!(inspection.target, target);
    assert_eq!(inspection.current_configuration(), Some(&current));
    assert_eq!(
        inspection.preview,
        openwave_runtime::backup::InspectionPreview::Compare(
            target.preview_against(&current).unwrap()
        )
    );
    assert_eq!(
        openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap(),
        current
    );
    assert!(!f.outgoing.try_iter().any(|command| matches!(
        command,
        BackendCommand::Routing { .. } | BackendCommand::Device { .. }
    )));
    std::fs::write(archive.path(), b"{broken").unwrap();
    let command = f.submit(AppCommand::InspectBackup {
        archive: archive.path().into(),
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Rejected(_)));
    assert!(matches!(
        f.inspections.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
}

#[test]
fn controller_recovers_restore_before_loading_stores_and_excludes_second_owner() {
    use openwave_core::backup::{CONFIG_FILES, ConfigurationBackup};
    let mut target = ConfigurationBackup {
        schema: 1,
        soundboard: None,
        application_version: "test".into(),
        created_unix_seconds: 42,
        files: CONFIG_FILES
            .into_iter()
            .map(|name| (name.into(), None))
            .collect(),
    };
    target.files.insert(
        "sources.json".into(),
        Some(json!({"restored":{"kind":"app","name":"Restored"}})),
    );
    let journal = String::from_utf8(target.encode().unwrap()).unwrap();
    let f = Fixture::new(
        json!({"name":"Old scene"}),
        Some((".openwave-restore-pending.json", &journal)),
    );
    assert!(f.handle.snapshot().desired.sources.contains_key("restored"));
    assert!(!f.handle.snapshot().desired.sources.contains_key("a"));
    assert!(f.handle.snapshot().desired.scenes.is_empty());
    assert!(
        !f.root
            .path()
            .join(".openwave-restore-pending.json")
            .exists()
    );
    assert_eq!(
        f.read("sources.json"),
        target.files["sources.json"].clone().unwrap()
    );
    let second = RuntimeHandle::start_with(f.root.path().into(), || {
        panic!("second backend must not start")
    });
    assert!(second.is_err());
}

#[test]
fn soundboard_edits_since_restore_preview_are_rejected_before_freezing() {
    let mut f = Fixture::new(json!({"name":"Recall"}), None);
    let inspection = restore_candidate(&f);
    let expected = f.handle.snapshot().soundboard.known().unwrap().clone();
    let mut changed = (*expected).clone();
    changed.gain = 0.4;
    let edit = f.submit(AppCommand::UpdateSoundboard {
        expected,
        library: Arc::new(changed),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let before = openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap();
    let restore = f.submit(AppCommand::RestoreBackup { inspection });
    assert!(matches!(f.outcome(restore), CommandOutcome::Rejected(_)));
    assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Running);
    assert_eq!(
        openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap(),
        before
    );
    assert!(
        !f.root
            .path()
            .join(".openwave-restore-pending.json")
            .exists()
    );
}

#[test]
fn corrupt_restore_journal_blocks_startup_without_seeding_or_starting_backend() {
    let root = tempfile::tempdir().unwrap();
    let journal = root.path().join(".openwave-restore-pending.json");
    std::fs::write(&journal, b"{broken").unwrap();
    let result = RuntimeHandle::start_with(root.path().into(), || {
        panic!("backend must not start before recovery")
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&journal).unwrap(), b"{broken");
    for name in openwave_core::backup::CONFIG_FILES {
        assert!(!root.path().join(name).exists());
    }
}

fn restore_candidate(f: &Fixture) -> Arc<openwave_runtime::backup::RestoreInspection> {
    let current = openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap();
    let mut target = current.clone();
    target.files.insert(
        "sources.json".into(),
        Some(json!({"restored":{"kind":"app","name":"Restored"}})),
    );
    target.files.insert("scenes.json".into(), None);
    Arc::new(openwave_runtime::backup::RestoreInspection::compare(current, target).unwrap())
}

#[test]
fn confirmed_backup_restore_stops_controller_and_retains_previous_configuration() {
    let mut f = Fixture::new(json!({"name":"Old scene"}), None);
    let inspection = restore_candidate(&f);
    let id = f.submit(AppCommand::RestoreBackup {
        inspection: inspection.clone(),
    });
    assert!(matches!(f.outcome(id), CommandOutcome::Applied { .. }));
    f.handle.wait_stopped().unwrap();
    assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Stopped);
    assert_eq!(
        openwave_runtime::backup::capture_configuration(f.root.path(), 0)
            .unwrap()
            .files,
        inspection.target.files
    );
    let backup = std::fs::read_dir(f.root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("openwave-before-restore-")
        })
        .unwrap();
    assert_eq!(
        openwave_runtime::backup::read_archive(&backup)
            .unwrap()
            .files,
        inspection.current_configuration().unwrap().files
    );
    assert!(f.handle.submit(AppCommand::Reconnect).is_err());
}

#[test]
fn stale_preview_and_failed_worker_drain_never_publish_restore() {
    let mut f = Fixture::new(json!({"name":"Old scene"}), None);
    let inspection = restore_candidate(&f);
    let edit = f.submit(AppCommand::SetOutput {
        mix: MixId::new("personal").unwrap(),
        choice: "speakers".into(),
    });
    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
    let before = openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap();
    let id = f.submit(AppCommand::RestoreBackup { inspection });
    assert!(matches!(f.outcome(id), CommandOutcome::Rejected(_)));
    assert_ne!(f.handle.snapshot().lifecycle, Lifecycle::Frozen);
    assert_eq!(
        openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap(),
        before
    );

    let inspection = restore_candidate(&f);
    f.fail_shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let id = f.submit(AppCommand::RestoreBackup { inspection });
    let outcome = f.outcome(id);
    f.fail_shutdown
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(outcome, CommandOutcome::Rejected(_)));
    assert_eq!(
        openwave_runtime::backup::capture_configuration(f.root.path(), 0).unwrap(),
        before
    );
    assert!(
        !f.root
            .path()
            .join(".openwave-restore-pending.json")
            .exists()
    );
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("openwave-before-restore-")
    }));
    f.fail_shutdown
        .store(false, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn versioned_start_backs_up_configuration_before_seeding_mix_definitions() {
    let f = Fixture::with_version(json!({"name":"Existing scene"}), None, Some("2.0.0"));
    let backup = std::fs::read_dir(f.root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("openwave-before-version-")
        })
        .unwrap();
    let saved = openwave_runtime::backup::read_archive(&backup).unwrap();
    assert!(saved.files["mixdefs.json"].is_none());
    assert_eq!(saved.files["sources.json"], Some(f.read("sources.json")));
    assert!(f.root.path().join("mixdefs.json").exists());
    assert_eq!(f.read(".openwave-config-version.json")["version"], "2.0.0");
}

#[test]
fn failed_version_backup_exposes_read_only_diagnostics_without_seeding_or_routing() {
    let mut f = Fixture::with_version(
        json!({"name":"Existing scene"}),
        Some(("sources.json", "{broken")),
        Some("2.0.0"),
    );
    assert!(
        f.handle
            .snapshot()
            .errors
            .iter()
            .any(|issue| issue.message.contains("required version backup failed"))
    );
    assert!(!f.root.path().join("mixdefs.json").exists());
    assert!(!f.root.path().join(".openwave-config-version.json").exists());
    let matrix = std::fs::read(f.root.path().join("mixes.json")).unwrap();
    let id = f.submit(AppCommand::SetOutput {
        mix: MixId::new("personal").unwrap(),
        choice: "speakers".into(),
    });
    assert!(matches!(f.outcome(id), CommandOutcome::Rejected(_)));
    assert_eq!(
        std::fs::read(f.root.path().join("mixes.json")).unwrap(),
        matrix
    );
    assert_eq!(
        std::fs::read(f.root.path().join("sources.json")).unwrap(),
        b"{broken"
    );
    assert!(
        !f.outgoing
            .try_iter()
            .any(|command| matches!(command, BackendCommand::Routing { .. }))
    );
}

#[test]
fn restore_rechecks_configuration_after_workers_finish_draining() {
    let mut f = Fixture::new(json!({"name":"Old scene"}), None);
    let inspection = restore_candidate(&f);
    f.edit_during_shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let id = f.submit(AppCommand::RestoreBackup { inspection });
    assert!(matches!(f.outcome(id), CommandOutcome::Rejected(_)));
    assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Frozen);
    assert_eq!(
        f.read("sources.json"),
        json!({"external":{"kind":"app","name":"Changed during drain"}})
    );
    assert!(
        !f.root
            .path()
            .join(".openwave-restore-pending.json")
            .exists()
    );
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("openwave-before-restore-")
    }));
}

#[test]
fn enabling_smart_switch_with_an_empty_list_adds_the_current_device() {
    let settings = json!({"outputs":{"personal":"headset"}}).to_string();
    let mut f = Fixture::new(json!({"name":"Recall"}), Some(("mixes.json", &settings)));
    let command = f.submit(AppCommand::EditSmartSwitch {
        edit: openwave_core::smart_switch::SmartSwitchEdit::SetEnabled {
            mix: MixId::new("personal").unwrap(),
            enabled: true,
        },
    });
    assert!(matches!(f.outcome(command), CommandOutcome::Applied { .. }));
    let saved = f.read("mixes.json");
    assert_eq!(saved["smart_switch"]["enabled"], true);
    assert_eq!(saved["smart_switch"]["priority"], json!(["headset"]));
}

use openwave_core::{calibration::Metrics, effects::FxSettings, model::*};
use openwave_runtime::{
    calibration::CalibrationEvent,
    controller::{
        AppCommand, Backend, BackendCommand, BackendEvent, EditTiming, RuntimeEvent, RuntimeEvents,
        RuntimeHandle, ShutdownError,
    },
    mixer::MixerObservation,
    uninstall::{UninstallPlan, UninstallResult},
};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, mpsc},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

struct FixtureBackend {
    root: PathBuf,
    commands: mpsc::Sender<BackendCommand>,
    events: mpsc::Receiver<BackendEvent>,
}
impl Backend for FixtureBackend {
    fn identity(&self) -> &Path {
        &self.root
    }
    fn dispatch(&mut self, command: BackendCommand) -> Result<()> {
        self.commands
            .send(command)
            .map_err(|_| OperationError::unavailable("fixture receiver closed"))
    }
    fn next_event(&mut self) -> Option<BackendEvent> {
        self.events.try_recv().ok()
    }
    fn shutdown(&mut self) -> std::result::Result<(), ShutdownError> {
        Ok(())
    }
    fn prepare_removal(&mut self, _: &UninstallPlan, _: bool) -> Result<()> {
        panic!("calibration cannot prepare removal")
    }
    fn remove(&mut self, _: &UninstallPlan, _: bool) -> Result<UninstallResult> {
        panic!("calibration cannot remove an installation")
    }
}
struct ThreadWake(thread::Thread);
impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

struct Fixture {
    root: tempfile::TempDir,
    handle: RuntimeHandle,
    events: RuntimeEvents,
    incoming: mpsc::Sender<BackendEvent>,
    commands: mpsc::Receiver<BackendCommand>,
    outcomes: HashMap<CommandId, CommandOutcome>,
    completed: HashSet<CommandId>,
    source: SourceId,
    capture: CaptureSnapshot,
}
impl Fixture {
    fn new(channels: Option<u32>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut row = Source::new("Fixture microphone".into(), SourceKind::Device);
        row.id = SourceId::new("mic").unwrap();
        row.node_name = "fixture_raw".into();
        row.extra.insert("channels".into(), serde_json::json!(8)); // Persisted metadata must not determine capture format.
        row.fx = Some(FxSettings {
            eq_low: 2.0,
            eq_mid: -1.0,
            delay_ms: 42.0,
            ..FxSettings::default()
        });
        let sources: Sources = [(row.id.clone(), row.clone())].into_iter().collect();
        std::fs::write(
            root.path().join("sources.json"),
            serde_json::to_vec(&sources).unwrap(),
        )
        .unwrap();
        let capture = CaptureSnapshot {
            identity: NodeIdentity {
                server_cookie: 71,
                object_serial: "1234".into(),
            },
            node_id: 9,
            node_name: row.node_name.clone(),
            name: row.name,
            muted: Observation::Known(false),
            channels,
            properties: serde_json::json!({"object.serial":1234, "media.class":"Audio/Source"})
                .as_object()
                .unwrap()
                .clone(),
        };
        let (send_commands, commands) = mpsc::channel();
        let (incoming, receive_events) = mpsc::channel();
        let identity = root.path().to_owned();
        let (handle, events) = RuntimeHandle::start_with(root.path().to_owned(), move || {
            Ok(Box::new(FixtureBackend {
                root: identity,
                commands: send_commands,
                events: receive_events,
            }))
        })
        .unwrap();
        let fixture = Self {
            root,
            handle,
            events,
            incoming,
            commands,
            outcomes: HashMap::new(),
            completed: HashSet::new(),
            source: row.id,
            capture,
        };
        fixture.graph(fixture.capture.clone());
        fixture.until(|snapshot| snapshot.captures.len() == 1);
        fixture
    }
    fn graph(&self, capture: CaptureSnapshot) {
        self.incoming
            .send(BackendEvent::Graph(MixerObservation {
                observation: Observation::Known(()),
                captures: vec![capture],
                streams: Vec::new(),
                source_inputs: Default::default(),
                outputs: Vec::new(),
                default_sink: None,
                meter_targets: Vec::new(),
                errors: Vec::new(),
                mix_identities: Default::default(),
                observed_at: std::time::Instant::now(),
                mix_publications: Default::default(),
                recording_clients: Default::default(),
                silent_sources: Default::default(),
                revision: self.handle.snapshot().revision,
            }))
            .unwrap();
    }
    fn until(&self, predicate: impl Fn(&AppSnapshot) -> bool) -> Arc<AppSnapshot> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = self.handle.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "controller snapshot did not reach expected state"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn outcome(&mut self, id: CommandId) -> CommandOutcome {
        if let Some(outcome) = self.outcomes.remove(&id) {
            return outcome;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let event = {
                let future = self.events.recv();
                let mut future = pin!(future);
                let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
                let mut context = Context::from_waker(&waker);
                loop {
                    if let Poll::Ready(event) = future.as_mut().poll(&mut context) {
                        break event.unwrap();
                    }
                    assert!(Instant::now() < deadline, "command {id:?} did not complete");
                    thread::park_timeout(Duration::from_millis(5));
                }
            };
            if let RuntimeEvent::CommandFinished {
                id: completed,
                result,
            } = event
            {
                assert!(
                    self.completed.insert(completed),
                    "command completed more than once"
                );
                if completed == id {
                    return result;
                }
                self.outcomes.insert(completed, result);
            }
        }
    }
    fn assert_awaiting_device(&mut self, id: CommandId, token: &CalibrationToken) {
        // Acceptance consumes the session. A subsequent command is a FIFO
        // barrier: drain its outcome before delivering any device completion.
        // A premature success/error for the device request would be retained by
        // outcome(), so this assertion does not depend on sleeps or scheduling.
        assert!(matches!(
            self.submit(AppCommand::ReviewCalibrationDynamics {
                token: token.clone()
            }),
            CommandOutcome::Rejected(_)
        ));
        assert!(
            !self.completed.contains(&id),
            "calibration completed before device readback"
        );
        assert!(!self.outcomes.contains_key(&id));
    }

    fn submit(&mut self, command: AppCommand) -> CommandOutcome {
        let id = self.handle.submit(command).unwrap();
        self.outcome(id)
    }
    fn start(&mut self) -> CalibrationToken {
        assert!(matches!(
            self.submit(AppCommand::StartCalibration {
                source: self.source.clone()
            }),
            CommandOutcome::Applied { .. }
        ));
        self.until(|snapshot| {
            matches!(
                snapshot.calibration.as_ref().map(|s| &s.phase),
                Some(CalibrationPhase::NoiseReady)
            )
        })
        .calibration
        .as_ref()
        .unwrap()
        .token
        .clone()
    }
    fn recording(&self, token: &CalibrationToken, speech: bool) -> CommandId {
        self.recording_for_unit(token, speech, None)
    }
    fn recording_for_unit(
        &self,
        token: &CalibrationToken,
        speech: bool,
        expected_unit: Option<UnitId>,
    ) -> CommandId {
        let id = self
            .handle
            .submit(if speech {
                AppCommand::RecordSpeech {
                    token: token.clone(),
                }
            } else {
                AppCommand::RecordNoise {
                    token: token.clone(),
                }
            })
            .unwrap();
        loop {
            match self.commands.recv_timeout(Duration::from_secs(3)).unwrap() {
                BackendCommand::RecordCalibration {
                    token: actual,
                    seconds,
                    unit,
                } => {
                    assert_eq!(&actual, token);
                    assert_eq!(unit.map(|(unit, _)| unit), expected_unit);
                    assert_eq!(seconds, if speech { 5 } else { 3 });
                    return id;
                }
                BackendCommand::Device { .. } => panic!("calibration submitted hardware settings"),
                _ => {}
            }
        }
    }
    fn complete(&self, token: &CalibrationToken, metrics: Metrics) {
        self.incoming
            .send(BackendEvent::Calibration(CalibrationEvent {
                token: token.clone(),
                result: Ok(metrics),
            }))
            .unwrap();
    }
    fn noise(&mut self, token: &CalibrationToken) {
        let id = self.recording(token, false);
        self.complete(token, metrics(-60.0));
        assert!(matches!(self.outcome(id), CommandOutcome::Applied { .. }));
        self.until(|snapshot| {
            matches!(
                snapshot.calibration.as_ref().map(|s| &s.phase),
                Some(CalibrationPhase::SpeechReady)
            )
        });
    }
    fn review(&mut self, token: &CalibrationToken) -> FxSettings {
        self.noise(token);
        let id = self.recording(token, true);
        self.complete(token, metrics(-20.0));
        assert!(matches!(self.outcome(id), CommandOutcome::Applied { .. }));
        let snapshot = self.until(|snapshot| {
            matches!(
                snapshot.calibration.as_ref().map(|s| &s.phase),
                Some(CalibrationPhase::Review { .. })
            )
        });
        match &snapshot.calibration.as_ref().unwrap().phase {
            CalibrationPhase::Review { proposal, .. } => proposal.clone(),
            _ => unreachable!(),
        }
    }
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.root.path().join("sources.json")).unwrap()
    }
    fn expired(&self) {
        let snapshot = self.until(|snapshot| {
            matches!(
                snapshot.calibration.as_ref().map(|s| &s.phase),
                Some(CalibrationPhase::Expired(_))
            )
        });
        assert!(
            snapshot
                .errors
                .iter()
                .any(|issue| issue.target == "calibration")
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.handle.submit(AppCommand::Shutdown);
        self.handle.wait_stopped().unwrap();
    }
}
fn metrics(peak: f64) -> Metrics {
    Metrics {
        peaks_db: vec![peak; 60],
        balance: 0.01,
        sub_db: -2.0,
        voice_low_db: -20.0,
        tilt_db: -30.0,
    }
}

#[test]
fn staged_review_applies_only_proposed_controls_to_latest_fx() {
    let mut fixture = Fixture::new(Some(1));
    let before = fixture.bytes();
    let token = fixture.start();
    assert_eq!(token.channels, 1);
    let proposal = fixture.review(&token);
    assert_eq!(
        fixture.bytes(),
        before,
        "recording and review must not persist settings"
    );
    assert_eq!(proposal.gate_thresh, -52.0);
    assert_eq!(proposal.comp_thresh, -26.0);
    assert_eq!(proposal.comp_ratio, 3.0);
    assert_eq!(proposal.lowcut, 120);
    assert_eq!(proposal.eq_high, 4.0);
    assert!(proposal.gate && proposal.comp && proposal.mono);
    let mut current = fixture.handle.snapshot().desired.sources[&fixture.source]
        .fx
        .clone()
        .unwrap();
    current.delay_ms = 123.0;
    current.eq_low = -3.0;
    assert!(matches!(
        fixture.submit(AppCommand::SetFx {
            source: fixture.source.clone(),
            settings: current,
            timing: EditTiming::Immediate
        }),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        fixture.submit(AppCommand::AcceptCalibration { token }),
        CommandOutcome::Applied { .. }
    ));
    let snapshot = fixture.until(|snapshot| snapshot.calibration.is_none());
    let actual = snapshot.desired.sources[&fixture.source]
        .fx
        .as_ref()
        .unwrap();
    let mut expected = proposal;
    expected.delay_ms = 123.0;
    expected.eq_low = -3.0;
    assert_eq!(actual, &expected);
    let saved: serde_json::Value = serde_json::from_slice(&fixture.bytes()).unwrap();
    assert_eq!(saved["mic"]["fx"], serde_json::to_value(actual).unwrap());
}

#[test]
fn phases_refuse_out_of_order_requests_without_starting_extra_recordings() {
    let mut fixture = Fixture::new(None);
    let before = fixture.bytes();
    let token = fixture.start();
    assert_eq!(
        token.channels, 2,
        "unknown current channels use stereo, not persisted channels"
    );
    assert!(matches!(
        fixture.submit(AppCommand::RecordSpeech {
            token: token.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    assert!(matches!(
        fixture.submit(AppCommand::AcceptCalibration {
            token: token.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    let recording = fixture.recording(&token, false);
    assert!(matches!(
        fixture.submit(AppCommand::RecordNoise {
            token: token.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    assert!(
        !fixture.outcomes.contains_key(&recording),
        "record command completed before worker result"
    );
    fixture.complete(&token, metrics(-60.0));
    assert!(matches!(
        fixture.outcome(recording),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        fixture.submit(AppCommand::RecordNoise {
            token: token.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    assert!(matches!(
        fixture.submit(AppCommand::AcceptCalibration { token }),
        CommandOutcome::Rejected(_)
    ));
    assert!(!fixture.commands.try_iter().any(|command| matches!(
        command,
        BackendCommand::RecordCalibration { .. } | BackendCommand::Device { .. }
    )));
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn cancellation_and_stale_callbacks_cannot_affect_replacement_session() {
    let mut fixture = Fixture::new(Some(2));
    let before = fixture.bytes();
    let old = fixture.start();
    let old_recording = fixture.recording(&old, false);
    let new = fixture.start();
    assert_ne!(old.session, new.session);
    assert_eq!(fixture.outcome(old_recording), CommandOutcome::Cancelled);
    let new_recording = fixture.recording(&new, false);
    fixture.complete(&old, metrics(-60.0));
    assert!(matches!(
        fixture.submit(AppCommand::CancelCalibration { token: old }),
        CommandOutcome::Rejected(_)
    ));
    assert!(!fixture.outcomes.contains_key(&new_recording));
    assert!(matches!(
        fixture.submit(AppCommand::CancelCalibration { token: new.clone() }),
        CommandOutcome::Applied { .. }
    ));
    assert_eq!(fixture.outcome(new_recording), CommandOutcome::Cancelled);
    fixture.complete(&new, metrics(-60.0));
    let third = fixture.start(); // Completion barrier also detects duplicate completions from late callbacks.
    assert_ne!(third.session, new.session);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn server_generation_change_rejects_inflight_recording_and_late_result() {
    let mut fixture = Fixture::new(Some(2));
    let before = fixture.bytes();
    let token = fixture.start();
    let command = fixture.recording(&token, false);
    let mut changed = fixture.capture.clone();
    changed.identity.server_cookie += 1;
    fixture.graph(changed);
    fixture.expired();
    assert!(matches!(
        fixture.outcome(command),
        CommandOutcome::Rejected(OperationError {
            code: ErrorCode::Identity,
            ..
        })
    ));
    fixture.complete(&token, metrics(-60.0));
    assert!(matches!(
        fixture.submit(AppCommand::RecordSpeech { token }),
        CommandOutcome::Rejected(_)
    ));
    fixture.expired();
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn current_channels_change_expires_between_recording_phases() {
    let mut fixture = Fixture::new(Some(1));
    let before = fixture.bytes();
    let token = fixture.start();
    fixture.noise(&token);
    let mut changed = fixture.capture.clone();
    changed.channels = Some(2);
    fixture.graph(changed);
    fixture.expired();
    assert!(matches!(
        fixture.submit(AppCommand::RecordSpeech { token }),
        CommandOutcome::Rejected(_)
    ));
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn recreated_raw_node_cannot_accept_review_from_previous_serial() {
    let mut fixture = Fixture::new(Some(2));
    let before = fixture.bytes();
    let token = fixture.start();
    fixture.review(&token);
    let mut changed = fixture.capture.clone();
    changed.identity.object_serial = "5678".into();
    changed
        .properties
        .insert("object.serial".into(), serde_json::json!(5678));
    fixture.graph(changed);
    fixture.expired();
    assert!(matches!(
        fixture.submit(AppCommand::AcceptCalibration { token }),
        CommandOutcome::Rejected(_)
    ));
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn rebinding_and_restoring_source_does_not_revive_review() {
    let mut fixture = Fixture::new(Some(2));
    let token = fixture.start();
    fixture.review(&token);
    for node in ["other_raw", "fixture_raw"] {
        assert!(matches!(
            fixture.submit(AppCommand::EditSource {
                source: fixture.source.clone(),
                changes: SourceEdit {
                    node_name: Some(node.into()),
                    ..SourceEdit::default()
                }
            }),
            CommandOutcome::Applied { .. }
        ));
    }
    let before = fixture.bytes();
    fixture.expired();
    assert!(matches!(
        fixture.submit(AppCommand::AcceptCalibration { token }),
        CommandOutcome::Rejected(_)
    ));
    assert_eq!(fixture.bytes(), before);
    assert_eq!(
        fixture.handle.snapshot().desired.sources[&fixture.source]
            .fx
            .as_ref()
            .unwrap()
            .gate,
        false
    );
}

#[test]
fn missing_real_serial_and_unsupported_current_channels_refuse_start() {
    let mut fixture = Fixture::new(Some(2));
    let before = fixture.bytes();
    let mut fallback = fixture.capture.clone();
    fallback.properties.remove("object.serial");
    fallback.identity.object_serial = fallback.node_id.to_string();
    fixture.graph(fallback);
    fixture.until(|snapshot| {
        !snapshot.captures[0]
            .properties
            .contains_key("object.serial")
    });
    assert!(matches!(
        fixture.submit(AppCommand::StartCalibration {
            source: fixture.source.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    let mut unsupported = fixture.capture.clone();
    unsupported.channels = Some(8);
    fixture.graph(unsupported);
    fixture.until(|snapshot| snapshot.captures[0].channels == Some(8));
    assert!(matches!(
        fixture.submit(AppCommand::StartCalibration {
            source: fixture.source.clone()
        }),
        CommandOutcome::Rejected(_)
    ));
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn unsafe_measurements_reject_without_applying_and_shutdown_cancels_recording() {
    let mut fixture = Fixture::new(Some(2));
    let before = fixture.bytes();
    let token = fixture.start();
    fixture.noise(&token);
    let speech = fixture.recording(&token, true);
    fixture.complete(&token, metrics(0.0));
    assert!(matches!(
        fixture.outcome(speech),
        CommandOutcome::Rejected(_)
    ));
    fixture.expired();
    assert_eq!(fixture.bytes(), before);
    let next = fixture.start();
    let recording = fixture.recording(&next, false);
    let shutdown = fixture.handle.submit(AppCommand::Shutdown).unwrap();
    assert_eq!(fixture.outcome(recording), CommandOutcome::Cancelled);
    assert!(matches!(
        fixture.outcome(shutdown),
        CommandOutcome::Applied { .. }
    ));
    fixture.handle.wait_stopped().unwrap();
    assert_eq!(fixture.bytes(), before);
}

fn connect_mk2(f: &mut Fixture) -> UnitSnapshot {
    use openwave_core::{
        profiles::ProfileId,
        protocol::{ConfigBuffer, DeviceInfo},
    };
    let unit = UnitId {
        profile: ProfileId::WaveXlrMk2,
        bus: 1,
        address: 2,
        incarnation: 50,
    };
    let snapshot = UnitSnapshot {
        id: unit,
        info: DeviceInfo {
            api: "fixture".into(),
            firmware: "1.0.15".into(),
            serial: "MK2-FIXTURE".into(),
        },
        state: Observation::Known(
            ConfigBuffer::decode_vendor(unit.profile, &[0; 38], &[0; 2], &[0; 6])
                .unwrap()
                .state(),
        ),
        desired_mute: None,
        input_peak: 0.0,
        output_peak: 0.0,
        errors: vec![],
    };
    f.incoming
        .send(BackendEvent::Unit(snapshot.clone()))
        .unwrap();
    f.until(|s| s.units.iter().any(|u| u.id == unit));
    f.capture
        .properties
        .insert("device.serial".into(), serde_json::json!("MK2-FIXTURE"));
    f.graph(f.capture.clone());
    f.until(|s| s.captures[0].properties.get("device.serial").is_some());
    snapshot
}

#[test]
fn mk2_sidebar_start_rejects_stale_selection_and_capture_identity() {
    let mut f = Fixture::new(Some(1));
    let connected = connect_mk2(&mut f);
    let unit = connected.id;
    let source = f.source.clone();
    let start = |capture| AppCommand::StartDeviceCalibration {
        source: source.clone(),
        unit,
        capture,
    };
    let previous = f.capture.identity.clone();
    let mut replacement = f.capture.clone();
    replacement.identity.object_serial = "2345".into();
    replacement
        .properties
        .insert("object.serial".into(), 2345.into());
    f.graph(replacement.clone());
    f.until(|snapshot| snapshot.captures[0].identity == replacement.identity);
    assert!(matches!(
        f.submit(start(previous.clone())),
        CommandOutcome::Rejected(error) if error.code == ErrorCode::Identity
    ));
    assert!(f.handle.snapshot().calibration.is_none());

    let mut other = connected;
    other.id.address += 1;
    other.id.incarnation += 1;
    other.info.serial = "MK2-OTHER".into();
    let other_id = other.id;
    f.incoming.send(BackendEvent::Unit(other)).unwrap();
    f.until(|snapshot| snapshot.units.iter().any(|entry| entry.id == other_id));
    assert!(matches!(
        f.submit(AppCommand::SelectUnit {
            unit: Some(other_id)
        }),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        f.submit(start(replacement.identity.clone())),
        CommandOutcome::Rejected(error) if error.code == ErrorCode::Identity
    ));
    assert!(f.handle.snapshot().calibration.is_none());

    assert!(matches!(
        f.submit(AppCommand::SelectUnit { unit: Some(unit) }),
        CommandOutcome::Applied { .. }
    ));
    assert!(matches!(
        f.submit(start(replacement.identity.clone())),
        CommandOutcome::Applied { .. }
    ));
    let active = f.until(|snapshot| snapshot.calibration.is_some());
    let token = &active.calibration.as_ref().unwrap().token;
    assert_eq!(token.identity, replacement.identity);
    assert!(matches!(
        f.submit(start(previous)),
        CommandOutcome::Rejected(error) if error.code == ErrorCode::Identity
    ));
    assert!(!f.commands.try_iter().any(|command| {
        matches!(command, BackendCommand::CancelCalibration(cancelled) if &cancelled == token)
    }));
}

#[test]
fn mk2_calibration_captures_exact_unit_and_expires_on_replacement() {
    let mut f = Fixture::new(Some(1));
    let snapshot = connect_mk2(&mut f);
    let unit = snapshot.id;
    let token = f.start();
    let request = f
        .handle
        .submit(AppCommand::RecordNoise {
            token: token.clone(),
        })
        .unwrap();
    loop {
        if let BackendCommand::RecordCalibration {
            token: actual,
            seconds,
            unit: actual_unit,
        } = f.commands.recv_timeout(Duration::from_secs(3)).unwrap()
        {
            assert_eq!(actual, token);
            assert_eq!(seconds, 3);
            assert_eq!(
                actual_unit,
                Some((
                    unit,
                    openwave_core::calibration::InputReference::from_state(
                        snapshot.state.known().unwrap()
                    )
                ))
            );
            break;
        }
    }
    f.complete(&token, metrics(-60.0));
    assert!(matches!(f.outcome(request), CommandOutcome::Applied { .. }));
    f.incoming.send(BackendEvent::UnitRetired(unit)).unwrap();
    let mut replacement = snapshot;
    replacement.id.incarnation += 1;
    let replacement_id = replacement.id;
    f.incoming.send(BackendEvent::Unit(replacement)).unwrap();
    f.until(|s| {
        s.units.iter().any(|u| u.id == replacement_id) && !s.units.iter().any(|u| u.id == unit)
    });
    assert!(matches!(
        f.submit(AppCommand::RecordSpeech { token }),
        CommandOutcome::Rejected(_)
    ));
    assert!(
        !f.commands
            .try_iter()
            .any(|c| matches!(c, BackendCommand::RecordCalibration { .. }))
    );
}

#[test]
fn mk2_calibration_expires_on_observed_input_changes_and_does_not_revive() {
    for change in 0..4 {
        let mut f = Fixture::new(Some(1));
        let original = connect_mk2(&mut f);
        let token = f.start();
        let mut changed = original.clone();
        if let Observation::Known(state) = &mut changed.state {
            match change {
                0 => state.gain_raw += 1,
                1 => state.muted = true,
                2 => state.phantom = Some(true),
                _ => {}
            }
        }
        if change == 3 {
            changed.state =
                Observation::Unknown(OperationError::unavailable("fixture read failed"));
        }
        f.incoming.send(BackendEvent::Unit(changed)).unwrap();
        f.expired();
        f.incoming.send(BackendEvent::Unit(original)).unwrap();
        assert!(matches!(
            f.submit(AppCommand::RecordNoise { token }),
            CommandOutcome::Rejected(_)
        ));
        assert!(
            !f.commands
                .try_iter()
                .any(|c| matches!(c, BackendCommand::RecordCalibration { .. }))
        );
    }
}

#[test]
fn identified_mk2_never_falls_back_to_host_capture_without_exact_usb_binding() {
    for (vendor, product) in [
        (serde_json::json!(4057), serde_json::json!(182)),
        (serde_json::json!("0x0fd9"), serde_json::json!("0X00B6")),
        (serde_json::json!("4057"), serde_json::json!("182")),
    ] {
        let mut f = Fixture::new(Some(1));
        f.capture
            .properties
            .insert("device.vendor.id".into(), vendor);
        f.capture
            .properties
            .insert("device.product.id".into(), product);
        f.graph(f.capture.clone());
        f.until(|s| s.captures[0].properties.contains_key("device.product.id"));
        assert!(matches!(
            f.submit(AppCommand::StartCalibration {
                source: f.source.clone()
            }),
            CommandOutcome::Rejected(_)
        ));
        let snapshot = connect_mk2(&mut f);
        let token = f.start();
        let mut duplicate = snapshot;
        duplicate.id.address += 1;
        duplicate.id.incarnation += 1;
        f.incoming.send(BackendEvent::Unit(duplicate)).unwrap();
        f.expired();
        assert!(matches!(
            f.submit(AppCommand::RecordNoise { token }),
            CommandOutcome::Rejected(_)
        ));
        assert!(
            !f.commands
                .try_iter()
                .any(|c| matches!(c, BackendCommand::RecordCalibration { .. }))
        );
    }
}

#[test]
fn mk2_gain_needs_explicit_acceptance_and_completes_only_after_device_result() {
    for fail_write in [false, true] {
        let mut f = Fixture::new(Some(1));
        let unit = connect_mk2(&mut f);
        let original = f.bytes();
        let token = f.start();
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationGain {
                token: token.clone()
            }),
            CommandOutcome::Rejected(_)
        ));
        let noise = f.recording_for_unit(&token, false, Some(unit.id));
        f.complete(&token, metrics(-85.0));
        assert!(matches!(f.outcome(noise), CommandOutcome::Applied { .. }));
        let speech = f.recording_for_unit(&token, true, Some(unit.id));
        f.complete(&token, metrics(-55.0));
        assert!(matches!(f.outcome(speech), CommandOutcome::Applied { .. }));
        let review = f.until(|s| {
            matches!(
                s.calibration.as_ref().map(|s| &s.phase),
                Some(CalibrationPhase::GainReview)
            )
        });
        assert_eq!(
            review
                .calibration
                .as_ref()
                .unwrap()
                .gain_proposal
                .as_ref()
                .unwrap()
                .proposed_db,
            43
        );
        assert!(
            !f.commands
                .try_iter()
                .any(|c| matches!(c, BackendCommand::Device { .. }))
        );
        assert_eq!(f.bytes(), original);
        let apply = f
            .handle
            .submit(AppCommand::AcceptCalibrationGain {
                token: token.clone(),
            })
            .unwrap();
        let job = loop {
            if let BackendCommand::Device {
                job,
                unit: actual,
                settings,
            } = f.commands.recv_timeout(Duration::from_secs(3)).unwrap()
            {
                assert_eq!(actual, unit.id);
                assert_eq!(
                    settings,
                    vec![DeviceSetting::CalibrationGain {
                        reference: openwave_core::calibration::InputReference::from_state(
                            unit.state.known().unwrap()
                        ),
                        gain_db: 43
                    }]
                );
                break job;
            }
        };
        f.assert_awaiting_device(apply, &token);
        let result = if fail_write {
            Err(OperationError::unavailable("fixture readback mismatch"))
        } else {
            let mut state = unit.state.known().unwrap().clone();
            state.gain_raw = 43;
            Ok(state)
        };
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: unit.id,
                result,
            })
            .unwrap();
        let outcome = f.outcome(apply);
        assert_eq!(
            matches!(outcome, CommandOutcome::Applied { .. }),
            !fail_write
        );
        if fail_write {
            assert!(matches!(outcome, CommandOutcome::Rejected(_)));
        }
        assert_eq!(
            f.bytes(),
            original,
            "gain acceptance must not change host effects"
        );
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationGain { token }),
            CommandOutcome::Rejected(_)
        ));
    }
}

#[test]
fn mk2_dynamics_requires_review_and_verified_completion_and_expires_on_change() {
    use openwave_core::calibration::{
        Mk2DynamicsReference, Mk2DynamicsSettings, propose_mk2_dynamics,
    };
    for failure in 0..3 {
        let mut f = Fixture::new(Some(1));
        let mut unit = connect_mk2(&mut f);
        let mut state = unit.state.known().unwrap().clone();
        state.hardware_dynamics = Some(
            propose_mk2_dynamics(&[-70.0; 180], &[-25.0; 300])
                .unwrap()
                .parameters,
        );
        state.expander = Some(false);
        state.compressor = Some(false);
        unit.state = Observation::Known(state.clone());
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
        f.until(|s| {
            s.units
                .iter()
                .any(|u| u.id == unit.id && u.state == unit.state)
        });
        let original = f.bytes();
        let token = f.start();
        let noise = f.recording_for_unit(&token, false, Some(unit.id));
        f.complete(&token, metrics(-65.0));
        assert!(matches!(f.outcome(noise), CommandOutcome::Applied { .. }));
        let speech = f.recording_for_unit(&token, true, Some(unit.id));
        f.complete(&token, metrics(-20.0));
        assert!(matches!(f.outcome(speech), CommandOutcome::Applied { .. }));
        let review = f.until(|s| {
            s.calibration
                .as_ref()
                .is_some_and(|c| c.dynamics_proposal.is_some())
        });
        let proposal = review
            .calibration
            .as_ref()
            .unwrap()
            .dynamics_proposal
            .as_ref()
            .unwrap()
            .clone();
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationDynamics {
                token: token.clone()
            }),
            CommandOutcome::Rejected(_)
        ));
        assert!(matches!(
            f.submit(AppCommand::ReviewCalibrationDynamics {
                token: token.clone()
            }),
            CommandOutcome::Applied { .. }
        ));
        f.until(|s| {
            matches!(
                s.calibration.as_ref().map(|c| &c.phase),
                Some(CalibrationPhase::DynamicsReview)
            )
        });
        assert!(
            !f.commands
                .try_iter()
                .any(|c| matches!(c, BackendCommand::Device { .. }))
        );
        if failure == 2 {
            let mut changed = state.clone();
            changed.expander = Some(true);
            let mut changed_unit = unit.clone();
            changed_unit.state = Observation::Known(changed);
            f.incoming.send(BackendEvent::Unit(changed_unit)).unwrap();
            f.expired();
            assert!(matches!(
                f.submit(AppCommand::AcceptCalibrationDynamics { token }),
                CommandOutcome::Rejected(_)
            ));
            assert!(
                !f.commands
                    .try_iter()
                    .any(|c| matches!(c, BackendCommand::Device { .. }))
            );
            assert_eq!(f.bytes(), original);
            continue;
        }
        let apply = f
            .handle
            .submit(AppCommand::AcceptCalibrationDynamics {
                token: token.clone(),
            })
            .unwrap();
        let job = loop {
            if let BackendCommand::Device {
                job,
                unit: actual,
                settings,
            } = f.commands.recv_timeout(Duration::from_secs(3)).unwrap()
            {
                assert_eq!(actual, unit.id);
                assert_eq!(
                    settings,
                    vec![DeviceSetting::CalibrationDynamics {
                        reference: Mk2DynamicsReference::from_state(&state).unwrap(),
                        settings: Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap(),
                    }]
                );
                break job;
            }
        };
        f.assert_awaiting_device(apply, &token);
        let result = if failure == 1 {
            Err(OperationError::unavailable("fixture readback mismatch"))
        } else {
            state.hardware_dynamics = Some(proposal.parameters);
            state.expander = Some(true);
            state.compressor = Some(true);
            Ok(state)
        };
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: unit.id,
                result,
            })
            .unwrap();
        assert_eq!(
            matches!(f.outcome(apply), CommandOutcome::Applied { .. }),
            failure == 0
        );
        assert_eq!(
            f.bytes(),
            original,
            "device dynamics must not silently enable host processing"
        );
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationDynamics { token }),
            CommandOutcome::Rejected(_)
        ));
    }
}

#[test]
fn mk2_eq_requires_review_and_verified_completion_and_expires_on_change() {
    use openwave_core::{
        calibration::Mk2EqReference,
        hardware_eq::{Band, Equalizer, Filter},
    };
    for failure in 0..3 {
        let mut f = Fixture::new(Some(1));
        let mut unit = connect_mk2(&mut f);
        let mut state = unit.state.known().unwrap().clone();
        let band = Band {
            enabled: false,
            filter: Filter::Bell,
            gain_db: 0.0,
            frequency_hz: 1000.0,
            q: 1.0,
        };
        state.hardware_eq = Some(Equalizer {
            enabled: false,
            bands: [band; 4],
        });
        state.low_cut = Some(true);
        unit.state = Observation::Known(state.clone());
        f.incoming.send(BackendEvent::Unit(unit.clone())).unwrap();
        f.until(|s| {
            s.units
                .iter()
                .any(|u| u.id == unit.id && u.state == unit.state)
        });
        let original = f.bytes();
        let token = f.start();
        let noise = f.recording_for_unit(&token, false, Some(unit.id));
        f.complete(&token, metrics(-65.0));
        assert!(matches!(f.outcome(noise), CommandOutcome::Applied { .. }));
        let speech = f.recording_for_unit(&token, true, Some(unit.id));
        f.complete(&token, metrics(-20.0));
        assert!(matches!(f.outcome(speech), CommandOutcome::Applied { .. }));
        let review = f.until(|s| {
            s.calibration
                .as_ref()
                .is_some_and(|c| c.eq_proposal.is_some())
        });
        let proposal = review
            .calibration
            .as_ref()
            .unwrap()
            .eq_proposal
            .as_ref()
            .unwrap()
            .clone();
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationEq {
                token: token.clone()
            }),
            CommandOutcome::Rejected(_)
        ));
        assert!(matches!(
            f.submit(AppCommand::ReviewCalibrationEq {
                token: token.clone()
            }),
            CommandOutcome::Applied { .. }
        ));
        f.until(|s| {
            matches!(
                s.calibration.as_ref().map(|c| &c.phase),
                Some(CalibrationPhase::EqReview)
            )
        });
        assert!(
            !f.commands
                .try_iter()
                .any(|c| matches!(c, BackendCommand::Device { .. }))
        );
        if failure == 2 {
            let mut changed = state.clone();
            changed.low_cut = Some(false);
            let mut changed_unit = unit.clone();
            changed_unit.state = Observation::Known(changed);
            f.incoming.send(BackendEvent::Unit(changed_unit)).unwrap();
            f.expired();
            assert!(matches!(
                f.submit(AppCommand::AcceptCalibrationEq { token }),
                CommandOutcome::Rejected(_)
            ));
            assert!(
                !f.commands
                    .try_iter()
                    .any(|c| matches!(c, BackendCommand::Device { .. }))
            );
            assert_eq!(f.bytes(), original);
            continue;
        }
        let apply = f
            .handle
            .submit(AppCommand::AcceptCalibrationEq {
                token: token.clone(),
            })
            .unwrap();
        let job = loop {
            if let BackendCommand::Device {
                job,
                unit: actual,
                settings,
            } = f.commands.recv_timeout(Duration::from_secs(3)).unwrap()
            {
                assert_eq!(actual, unit.id);
                assert_eq!(
                    settings,
                    vec![DeviceSetting::CalibrationEq {
                        reference: Mk2EqReference::from_state(&state).unwrap(),
                        equalizer: proposal.equalizer,
                        low_cut: proposal.low_cut,
                    }]
                );
                break job;
            }
        };
        f.assert_awaiting_device(apply, &token);
        let result = if failure == 1 {
            Err(OperationError::unavailable("fixture readback mismatch"))
        } else {
            state.hardware_eq = Some(proposal.equalizer);
            state.low_cut = Some(proposal.low_cut);
            Ok(state)
        };
        f.incoming
            .send(BackendEvent::DeviceFinished {
                job,
                unit: unit.id,
                result,
            })
            .unwrap();
        assert_eq!(
            matches!(f.outcome(apply), CommandOutcome::Applied { .. }),
            failure == 0
        );
        assert_eq!(
            f.bytes(),
            original,
            "device EQ must not silently enable host processing"
        );
        assert!(matches!(
            f.submit(AppCommand::AcceptCalibrationEq { token }),
            CommandOutcome::Rejected(_)
        ));
    }
}

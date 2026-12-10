use crate::uninstall::UninstallPlan;
use crate::{
    calibration::CalibrationEvent,
    meter::{MeterEvent, MeterTarget},
    mixer::{CaptureBinding, MixerObservation},
    uninstall::UninstallResult,
    wavecast::remote::{MixerRequest, WaveCastLoopProtection},
};
use async_channel::{Receiver, Sender};
use indexmap::IndexMap;
use openwave_core::{effects::FxSettings, model::*, scenes::SceneId};
use std::{
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, Mutex, RwLock, mpsc},
    task::Poll,
    thread::JoinHandle,
};
use tokio::sync::oneshot;

mod native;
mod state;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditTiming {
    Immediate,
    Debounced,
}
#[derive(Debug, Clone)]
pub enum AppCommand {
    RequestSoundWaveform {
        request: String,
        sound: String,
    },
    CancelSoundWaveform {
        request: String,
    },
    RemoveSound {
        expected: openwave_core::soundboard::library::Sound,
    },
    ShuffleSoundCategory {
        category: Option<String>,
    },
    PlaceSound {
        sound: String,
        category: Option<String>,
        before: Option<String>,
    },
    CreateSoundCategory {
        name: String,
    },
    RenameSoundCategory {
        expected: openwave_core::soundboard::library::Category,
        name: String,
    },
    RemoveSoundCategory {
        expected: openwave_core::soundboard::library::Category,
    },
    PlaceSoundCategory {
        category: String,
        before: Option<String>,
    },
    SetSoundboardOutput {
        source: Option<SourceId>,
    },
    EditSound {
        expected: openwave_core::soundboard::library::Sound,
        sound: openwave_core::soundboard::library::Sound,
    },
    SetSoundboardGain {
        gain: f32,
        timing: EditTiming,
    },
    SetSoundboardMultiple {
        enabled: bool,
    },
    PlaySound {
        sound: String,
    },
    StopSound {
        sound: String,
    },
    StopSoundboard,
    ImportSound {
        source: PathBuf,
        name: String,
        category: Option<String>,
    },
    CancelSoundImport {
        import: CommandId,
    },
    ReloadSoundboard,
    RequestSoundArtwork {
        request: String,
        sound: String,
        image: String,
    },
    CancelSoundArtworkPreview {
        request: String,
    },
    SetSoundArtwork {
        expected: openwave_core::soundboard::library::Sound,
        source: PathBuf,
    },
    ClearSoundArtwork {
        expected: openwave_core::soundboard::library::Sound,
    },
    CancelSoundArtwork {
        import: CommandId,
    },
    RestoreSoundboardHistory {
        expected: Arc<openwave_core::soundboard::library::Library>,
        redo: bool,
    },
    UpdateSoundboard {
        expected: Arc<openwave_core::soundboard::library::Library>,
        library: Arc<openwave_core::soundboard::library::Library>,
    },
    RestoreBackup {
        inspection: Arc<crate::backup::RestoreInspection>,
    },
    InspectBackup {
        archive: PathBuf,
    },
    ExportBackup {
        destination: PathBuf,
    },
    AddSource {
        source: Source,
    },
    CreateWaveCastInput {
        name: String,
    },
    EditSource {
        source: SourceId,
        changes: SourceEdit,
    },
    RemoveSource {
        source: SourceId,
    },
    OrderSources {
        order: Vec<SourceId>,
    },
    AddMix {
        mix: Mix,
    },
    EditMix {
        mix: MixId,
        changes: MixEdit,
    },
    RemoveMix {
        mix: MixId,
    },
    OrderMixes {
        order: Vec<MixId>,
    },
    SetSourceLevel {
        source: SourceId,
        level: f64,
    },
    AdjustSourceLevel {
        source: SourceId,
        delta: f64,
    },
    SetSourceMute {
        source: SourceId,
        muted: bool,
    },
    ToggleSourceMute {
        source: SourceId,
    },
    SetCell {
        source: SourceId,
        mix: MixId,
        level: f64,
        muted: bool,
        timing: EditTiming,
    },
    AddMixSend {
        source: SourceId,
        mix: MixId,
    },
    RemoveMixSend {
        source: SourceId,
        mix: MixId,
        expected_level: f64,
        expected_muted: bool,
    },
    SetCellLevel {
        source: SourceId,
        mix: MixId,
        level: f64,
    },
    SetCellMute {
        source: SourceId,
        mix: MixId,
        muted: bool,
    },
    ToggleCellMute {
        source: SourceId,
        mix: MixId,
    },
    SetOutput {
        mix: MixId,
        choice: String,
    },
    SetOutputs {
        mix: MixId,
        choices: Vec<String>,
    },
    SetListeningMix {
        mix: MixId,
    },
    ListenToMix {
        mix: MixId,
    },
    SetListeningOutput {
        choice: String,
    },
    SetSmartSwitch {
        policy: openwave_core::smart_switch::SmartSwitch,
    },
    EditSmartSwitch {
        edit: openwave_core::smart_switch::SmartSwitchEdit,
    },
    SetMaster {
        mix: MixId,
        level: f64,
        muted: bool,
    },
    AdjustMixLevel {
        mix: MixId,
        delta: f64,
    },
    ToggleMixMute {
        mix: MixId,
    },
    SetFx {
        source: SourceId,
        settings: FxSettings,
        timing: EditTiming,
    },
    ToggleFx {
        source: SourceId,
        effect: String,
    },
    SetPlugins {
        source: SourceId,
        plugins: Vec<openwave_core::plugins::PluginEntry>,
    },
    EditPlugins {
        source: SourceId,
        expected: Vec<openwave_core::plugins::PluginEntry>,
        plugins: Vec<openwave_core::plugins::PluginEntry>,
    },
    OpenPluginEditor {
        source: SourceId,
        expected: Vec<openwave_core::plugins::PluginEntry>,
        entry: String,
    },
    JoinGroup {
        source: SourceId,
        target: SourceId,
    },
    LeaveGroup {
        source: SourceId,
    },
    SwitchGroup {
        group: String,
    },
    SelectUnit {
        unit: Option<UnitId>,
    },
    SetDeviceSetting {
        unit: UnitId,
        setting: DeviceSetting,
        timing: EditTiming,
    },
    AdjustHeadphoneLevel {
        device: String,
        incarnation: u64,
        delta_db: f64,
    },
    AdjustMonitorMix {
        device: String,
        incarnation: u64,
        delta_raw: i32,
    },
    AdjustMicGain {
        device: String,
        incarnation: u64,
        delta_db: i32,
    },
    ToggleMicMute {
        device: String,
        incarnation: u64,
    },
    ToggleClipguard {
        device: String,
        incarnation: u64,
    },
    ToggleDeviceMute {
        unit: UnitId,
    },
    SetGainLock {
        locked: bool,
    },
    SetPreferences {
        changes: PreferencesEdit,
    },
    SetAutostart {
        enabled: bool,
        hidden: bool,
    },
    SaveScene {
        name: String,
    },
    ApplyScene {
        scene: SceneId,
    },
    DeleteScene {
        scene: SceneId,
    },
    StartCalibration {
        source: SourceId,
    },
    StartDeviceCalibration {
        source: SourceId,
        unit: UnitId,
        capture: NodeIdentity,
    },
    RecordNoise {
        token: CalibrationToken,
    },
    RecordSpeech {
        token: CalibrationToken,
    },
    ReviewCalibrationEq {
        token: CalibrationToken,
    },
    AcceptCalibrationEq {
        token: CalibrationToken,
    },
    ReviewCalibrationDynamics {
        token: CalibrationToken,
    },
    AcceptCalibrationDynamics {
        token: CalibrationToken,
    },
    AcceptCalibrationGain {
        token: CalibrationToken,
    },
    AcceptCalibration {
        token: CalibrationToken,
    },
    CancelCalibration {
        token: CalibrationToken,
    },
    Shutdown,
    PrepareUninstall {
        canonical_identity: String,
    },
    ConfirmUninstall {
        plan: Arc<UninstallPlan>,
        delete_settings: bool,
    },
    Reconnect,
    RunSetup,
    ContinueSetup,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Shutdown incomplete: {message}")]
pub struct ShutdownError {
    pub message: String,
    pub issues: Vec<OperationIssue>,
}
#[derive(Debug, Clone)]
pub enum RuntimeEvent {
    SnapshotChanged,
    BackupInspected {
        id: CommandId,
        inspection: Arc<crate::backup::RestoreInspection>,
    },
    CommandFinished {
        id: CommandId,
        result: CommandOutcome,
    },
    ShutdownFinished(std::result::Result<(), ShutdownError>),
    UninstallFinished(UninstallResult),
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    #[error("OpenWave is shutting down; mutations are frozen")]
    Frozen,
    #[error("OpenWave controller is unavailable")]
    Unavailable,
    #[error("Command identifier space exhausted")]
    Exhausted,
}

#[derive(Clone)]
pub struct RuntimeHandle {
    inner: Arc<HandleState>,
}
struct HandleState {
    commands: mpsc::Sender<CommandEnvelope>,
    snapshot: RwLock<Arc<AppSnapshot>>,
    admission: Mutex<Admission>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// Running Wave Cast sessions; a received channel must never feed a sent mix.
    loop_guards: Mutex<Vec<std::sync::Weak<WaveCastLoopProtection>>>,
}
struct Admission {
    next_command: u64,
    accepting: bool,
    stopped: bool,
}
struct CommandEnvelope {
    id: CommandId,
    action: CommandAction,
}
enum CommandAction {
    Local(AppCommand),
    WaveCast {
        request: MixerRequest,
        protected: Arc<WaveCastLoopProtection>,
        receipt: oneshot::Sender<CommandOutcome>,
    },
}
impl CommandEnvelope {
    fn finish_unstarted(self, events: &EventPublisher, outcome: CommandOutcome) {
        let receipt = match self.action {
            CommandAction::Local(_) => None,
            CommandAction::WaveCast { receipt, .. } => Some(receipt),
        };
        events.complete(self.id, outcome, receipt);
    }
}
pub struct RuntimeEvents {
    snapshots: Receiver<RuntimeEvent>,
    completions: Receiver<RuntimeEvent>,
}
impl RuntimeEvents {
    pub async fn recv(&self) -> std::result::Result<RuntimeEvent, async_channel::RecvError> {
        let mut completed = pin!(self.completions.recv());
        let mut changed = pin!(self.snapshots.recv());
        let mut completions_closed = false;
        let mut snapshots_closed = None;
        poll_fn(|cx| {
            if !completions_closed {
                match completed.as_mut().poll(cx) {
                    Poll::Ready(Ok(event)) => return Poll::Ready(Ok(event)),
                    Poll::Ready(Err(_)) => completions_closed = true,
                    Poll::Pending => {}
                }
            }
            if snapshots_closed.is_none() {
                match changed.as_mut().poll(cx) {
                    Poll::Ready(Ok(event)) => return Poll::Ready(Ok(event)),
                    Poll::Ready(Err(error)) => snapshots_closed = Some(error),
                    Poll::Pending => {}
                }
            }
            if completions_closed {
                if let Some(error) = snapshots_closed {
                    return Poll::Ready(Err(error));
                }
            }
            Poll::Pending
        })
        .await
    }
}
impl RuntimeHandle {
    pub fn submit(&self, command: AppCommand) -> std::result::Result<CommandId, SubmitError> {
        self.enqueue(CommandAction::Local(command))
    }

    /// Submit a paired peer's mixer mutation. The receipt is resolved after the
    /// controller publishes the accepted state. Dropping it cancels work still
    /// in the command queue.
    pub fn submit_wavecast_mixer(
        &self,
        request: MixerRequest,
        protected: Arc<WaveCastLoopProtection>,
    ) -> Result<oneshot::Receiver<CommandOutcome>> {
        let (receipt, result) = oneshot::channel();
        self.enqueue(CommandAction::WaveCast {
            request,
            protected,
            receipt,
        })
        .map_err(|error| {
            let code = match error {
                SubmitError::Frozen => ErrorCode::Frozen,
                SubmitError::Unavailable | SubmitError::Exhausted => ErrorCode::Unavailable,
            };
            OperationError::new(code, error.to_string())
        })?;
        Ok(result)
    }

    /// Keep local edits from routing a received Wave Cast channel back to the
    /// peer while `protection` stays alive.
    pub fn guard_wavecast_loop(&self, protection: &Arc<WaveCastLoopProtection>) {
        let mut guards = self
            .inner
            .loop_guards
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guards.retain(|guard| guard.strong_count() > 0);
        guards.push(Arc::downgrade(protection));
    }

    fn enqueue(&self, action: CommandAction) -> std::result::Result<CommandId, SubmitError> {
        let mut admission = self
            .inner
            .admission
            .lock()
            .map_err(|_| SubmitError::Unavailable)?;
        if admission.stopped {
            return Err(SubmitError::Unavailable);
        }
        if !admission.accepting
            && !matches!(
                action,
                CommandAction::Local(
                    AppCommand::Shutdown
                        | AppCommand::PrepareUninstall { .. }
                        | AppCommand::ConfirmUninstall { .. }
                )
            )
        {
            return Err(SubmitError::Frozen);
        }
        let id = CommandId(admission.next_command);
        admission.next_command = admission
            .next_command
            .checked_add(1)
            .ok_or(SubmitError::Exhausted)?;
        self.inner
            .commands
            .send(CommandEnvelope { id, action })
            .map_err(|_| SubmitError::Unavailable)?;
        Ok(id)
    }
    pub fn snapshot(&self) -> Arc<AppSnapshot> {
        Arc::clone(
            &self
                .inner
                .snapshot
                .read()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }
    pub fn start_with(
        root: PathBuf,
        factory: impl FnOnce() -> Result<Box<dyn Backend>> + Send + 'static,
    ) -> Result<(Self, RuntimeEvents)> {
        state::start(root, None, factory)
    }
    /// Inject a backend while exercising the same version-transition policy as
    /// production launch. `start_with` isolates runtime behavior without a release transition.
    pub fn start_with_version(
        root: PathBuf,
        version: &str,
        factory: impl FnOnce() -> Result<Box<dyn Backend>> + Send + 'static,
    ) -> Result<(Self, RuntimeEvents)> {
        state::start(root, Some(version.into()), factory)
    }
    pub fn wait_stopped(&self) -> std::result::Result<(), ShutdownError> {
        let worker = self
            .inner
            .worker
            .lock()
            .map_err(|_| ShutdownError {
                message: "Controller join ownership failed".into(),
                issues: Vec::new(),
            })?
            .take();
        if let Some(worker) = worker {
            worker.join().map_err(|_| ShutdownError {
                message: "Controller worker panicked".into(),
                issues: Vec::new(),
            })?;
        }
        Ok(())
    }
}

struct EventPublisher {
    snapshots: Sender<RuntimeEvent>,
    completions: Sender<RuntimeEvent>,
}
impl EventPublisher {
    fn snapshot_changed(&self) {
        let _ = self.snapshots.try_send(RuntimeEvent::SnapshotChanged);
    }
    fn complete(
        &self,
        id: CommandId,
        result: CommandOutcome,
        receipt: Option<oneshot::Sender<CommandOutcome>>,
    ) {
        if let Some(receipt) = receipt {
            let _ = receipt.send(result.clone());
        }
        let _ = self
            .completions
            .try_send(RuntimeEvent::CommandFinished { id, result });
    }
    fn shutdown(&self, result: std::result::Result<(), ShutdownError>) {
        let _ = self
            .completions
            .try_send(RuntimeEvent::ShutdownFinished(result));
    }
}

pub enum BackendCommand {
    Routing {
        revision: u64,
        desired: Arc<DesiredState>,
        bindings: IndexMap<String, CaptureBinding>,
    },
    Device {
        job: u64,
        unit: UnitId,
        settings: Vec<DeviceSetting>,
    },
    CaptureMute {
        node_name: String,
        binding: CaptureBinding,
        muted: bool,
    },
    MeterTargets(Vec<MeterTarget>),
    RecordCalibration {
        token: CalibrationToken,
        seconds: u32,
        unit: Option<(UnitId, openwave_core::calibration::InputReference)>,
    },
    CancelCalibration(CalibrationToken),
    Autostart {
        job: u64,
        enabled: bool,
        hidden: bool,
    },
    Setup {
        job: u64,
        mixes: Mixes,
    },
    Rescan,
    Activate,
    /// Keep the system default output/input on these devices.
    DefaultLocks(crate::default_lock::DefaultLocks),
}

pub enum BackendEvent {
    Unit(UnitSnapshot),
    UnitRetired(UnitId),
    DeviceFinished {
        job: u64,
        unit: UnitId,
        result: Result<openwave_core::protocol::DeviceState>,
    },
    Graph(MixerObservation),
    Master {
        mix: MixId,
        level: f64,
        muted: bool,
        revision: u64,
        identity: NodeIdentity,
    },
    Meter(MeterEvent),
    Calibration(CalibrationEvent),
    Autostart {
        job: Option<u64>,
        actual: Result<(bool, bool)>,
        error: Option<OperationError>,
    },
    Setup {
        job: u64,
        result: Result<crate::setup::SetupOutcome>,
    },
    Status {
        service: String,
        setup_required: bool,
        usb_update: bool,
    },
    Error(OperationIssue),
}

pub trait Backend: Send {
    fn identity(&self) -> &Path;
    fn dispatch(&mut self, command: BackendCommand) -> Result<()>;
    fn next_event(&mut self) -> Option<BackendEvent>;
    fn live_plugin_session(
        &mut self,
        _source: &SourceId,
        _expected: &[openwave_core::plugins::PluginEntry],
    ) -> Result<crate::mixer::LivePluginSession> {
        Err(OperationError::unavailable(
            "Live plugin editors are unavailable",
        ))
    }
    fn shutdown(&mut self) -> std::result::Result<(), ShutdownError>;
    fn prepare_removal(&mut self, plan: &UninstallPlan, delete_settings: bool) -> Result<()>;
    fn remove(&mut self, plan: &UninstallPlan, delete_settings: bool) -> Result<UninstallResult>;
}

impl RuntimeHandle {
    pub fn launch(
        paths: crate::paths::RuntimePaths,
        allowed_bus_owner: Option<String>,
    ) -> Result<(Self, RuntimeEvents)> {
        crate::process::require_user()?;
        let root = crate::paths::config_dir()?;
        Self::start_with_version(root, openwave_core::VERSION, move || {
            Ok(Box::new(native::NativeBackend::new(
                paths,
                allowed_bus_owner,
            )?))
        })
    }
}

impl EventPublisher {
    fn uninstall(&self, result: UninstallResult) {
        let _ = self
            .completions
            .try_send(RuntimeEvent::UninstallFinished(result));
    }
}

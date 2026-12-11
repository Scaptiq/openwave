use crate::{
    effects::FxSettings,
    profiles::ProfileId,
    protocol::{DeviceInfo, DeviceState},
    scenes::{Scene, SceneId},
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Invalid,
    Unsupported,
    Unavailable,
    Busy,
    Io,
    CorruptStore,
    Cancelled,
    Identity,
    Frozen,
    DeviceGainLocked,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct OperationError {
    pub code: ErrorCode,
    pub message: String,
}
impl OperationError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Invalid, message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unavailable, message)
    }
}
impl From<std::io::Error> for OperationError {
    fn from(value: std::io::Error) -> Self {
        Self::new(ErrorCode::Io, value.to_string())
    }
}
impl From<serde_json::Error> for OperationError {
    fn from(value: serde_json::Error) -> Self {
        Self::invalid(value.to_string())
    }
}
pub type Result<T, E = OperationError> = std::result::Result<T, E>;

macro_rules! stable_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);
        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self> {
                let value = value.into();
                if value.is_empty()
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    return Err(OperationError::invalid(format!(
                        "Invalid stable id: {value:?}"
                    )));
                }
                Ok(Self(value))
            }
            pub fn generate() -> Self {
                let mut buffer = [0; 32];
                let uuid = uuid::Uuid::new_v4();
                Self(uuid.simple().encode_lower(&mut buffer)[..12].to_owned())
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl TryFrom<String> for $name {
            type Error = OperationError;
            fn try_from(v: String) -> Result<Self> {
                Self::new(v)
            }
        }
        impl From<$name> for String {
            fn from(v: $name) -> Self {
                v.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }
        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                self.as_str()
            }
        }
    };
}
stable_id!(SourceId);
stable_id!(MixId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UnitId {
    pub profile: ProfileId,
    pub bus: u8,
    pub address: u8,
    pub incarnation: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeIdentity {
    pub server_cookie: u32,
    pub object_serial: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingClient {
    pub identity: NodeIdentity,
    pub name: String,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Observation<T> {
    Known(T),
    Unknown(OperationError),
}
impl<T> Observation<T> {
    pub fn known(&self) -> Option<&T> {
        match self {
            Self::Known(v) => Some(v),
            Self::Unknown(_) => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    User,
    Hardware(UnitId),
    Capture(NodeIdentity),
    Scene(SceneId),
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeviceSetting {
    GainRaw(u16),
    /// External MK.2 gain delta, applied to the latest unlocked settings block.
    AdjustGainIfUnlocked(i32),
    CalibrationGain {
        reference: crate::calibration::InputReference,
        gain_db: u16,
    },
    CalibrationEq {
        reference: crate::calibration::Mk2EqReference,
        equalizer: crate::hardware_eq::Equalizer,
        low_cut: bool,
    },
    CalibrationDynamics {
        reference: crate::calibration::Mk2DynamicsReference,
        settings: crate::calibration::Mk2DynamicsSettings,
    },
    Mute(bool),
    HeadphoneDb(f64),
    /// Headphone output mute, vendor-block profiles only (block 5 byte 1 bit 0).
    HeadphoneMute(bool),
    /// Wave Link's "linear" self-monitoring curve, vendor-block profiles only
    /// (routing block byte 1 `mixer/mode`; linear is mode 0).
    MonitorLinear(bool),
    /// Include the effects in direct monitoring, vendor-block profiles only
    /// (routing block byte 2 `mixer_inputs/source_select`: 2 post-VST, 1 post-DSP).
    MonitorEffects(bool),
    Phantom(bool),
    LowImpedance(bool),
    LowCut(bool),
    Expander(bool),
    VoiceTune(bool),
    VoiceTuneStrength(u16),
    HardwareClipGuard(bool),
    HardwareGainLock(bool),
    HardwareDsp(crate::hardware_dsp::DspParameter, f64),
    HardwareEqEnabled(bool),
    HardwareEqBand(u8, crate::hardware_eq::Band),
    HardwareLed(crate::hardware_led::Change),
    Compressor(bool),
    MonitorMix(u16),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommandId(pub u64);
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperationIssue {
    pub target: String,
    pub message: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Applied {
        revision: u64,
    },
    SceneFinished {
        revision: u64,
        skipped: Vec<OperationIssue>,
        failed: Vec<OperationIssue>,
    },
    Rejected(OperationError),
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    App,
    Device,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub id: SourceId,
    pub kind: SourceKind,
    pub name: String,
    pub icon_name: String,
    pub match_app_names: Vec<String>,
    pub node_name: String,
    pub level: f64,
    pub muted: bool,
    pub protected: bool,
    pub group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fx: Option<FxSettings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<crate::plugins::PluginEntry>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
pub type Sources = IndexMap<SourceId, Source>;
impl Source {
    /// Wave Cast receive channels use owned application intakes with no
    /// ordinary application claiming, even if a stale matcher is persisted.
    pub fn is_wavecast_input(&self) -> bool {
        self.kind == SourceKind::App
            && self.extra.get("wavecast_receive").and_then(Value::as_bool) == Some(true)
    }

    /// True once the user picked the channel icon. Like Wave Link, an app
    /// channel otherwise shows the icons of its apps.
    pub fn icon_chosen(&self) -> bool {
        self.extra.get("icon_chosen").and_then(Value::as_bool) == Some(true)
    }

    pub fn accepts_soundboard(&self) -> bool {
        self.kind == SourceKind::App && !self.is_wavecast_input()
    }

    pub fn wavecast_input(name: String) -> Self {
        let mut source = Self::new(name, SourceKind::App);
        source.icon_name = "network-workgroup-symbolic".into();
        source
            .extra
            .insert("wavecast_receive".into(), Value::Bool(true));
        source
    }

    pub fn new(name: String, kind: SourceKind) -> Self {
        Self {
            id: SourceId::generate(),
            kind,
            name,
            icon_name: if kind == SourceKind::Device {
                "audio-input-microphone-symbolic"
            } else {
                "applications-multimedia-symbolic"
            }
            .into(),
            match_app_names: Vec::new(),
            node_name: String::new(),
            level: 1.0,
            muted: false,
            protected: false,
            group: String::new(),
            fx: None,
            plugins: Vec::new(),
            extra: Map::new(),
        }
    }
    pub fn catch_all(&self) -> bool {
        self.extra
            .get("catch_all")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}
#[derive(Debug, Clone, Default)]
pub struct SourceEdit {
    pub name: Option<String>,
    pub icon_name: Option<String>,
    pub match_app_names: Option<Vec<String>>,
    pub node_name: Option<String>,
    pub catch_all: Option<bool>,
    pub group: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mix {
    pub id: MixId,
    pub name: String,
    pub description: String,
    pub subtitle: String,
    pub icon_name: String,
    pub sink: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
pub type Mixes = IndexMap<MixId, Mix>;
impl Mix {
    pub fn new(name: String) -> Self {
        let id = MixId::generate();
        Self {
            sink: format!("openwave_mix_{id}"),
            id,
            description: format!("OpenWave {name}"),
            name,
            subtitle: String::new(),
            icon_name: "audio-speakers-symbolic".into(),
            extra: Map::new(),
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct MixEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub subtitle: Option<String>,
    pub icon_name: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelState {
    pub volume: f64,
    pub muted: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Default for LevelState {
    fn default() -> Self {
        Self {
            volume: 0.0,
            muted: false,
            extra: Map::new(),
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatrixState {
    pub cells: IndexMap<String, LevelState>,
    pub outputs: IndexMap<MixId, crate::outputs::OutputSelection>,
    pub volumes: IndexMap<MixId, LevelState>,
    pub extra: Map<String, Value>,
}
impl MatrixState {
    pub fn cell(&self, source: &SourceId, mix: &MixId) -> LevelState {
        self.cells
            .get(&format!("{source}.{mix}"))
            .cloned()
            .unwrap_or_default()
    }
    pub fn master(&self, mix: &MixId) -> (f64, bool) {
        self.volumes
            .get(mix)
            .map_or((1.0, false), |master| (master.volume, master.muted))
    }
    pub fn output(&self, mix: &MixId) -> &str {
        self.outputs
            .get(mix)
            .map(crate::outputs::OutputSelection::primary)
            .unwrap_or(if mix.as_str() == "personal" {
                "auto"
            } else {
                "none"
            })
    }
    pub fn from_value(value: Value) -> Result<Self> {
        let mut object = object(value, "matrix")?;
        let mut outputs = crate::model::object(
            object
                .remove("outputs")
                .unwrap_or_else(|| Value::Object(Map::new())),
            "outputs",
        )?;
        if let Some(Value::String(legacy)) = object.remove("output") {
            outputs.entry("personal").or_insert(Value::String(legacy));
        }
        let volumes = object
            .remove("volumes")
            .unwrap_or_else(|| Value::Object(Map::new()));
        let mut state = Self::default();
        for (id, value) in outputs {
            let id = MixId::new(id)?;
            state.outputs.insert(id, serde_json::from_value(value)?);
        }
        for (id, value) in crate::model::object(volumes, "volumes")? {
            state
                .volumes
                .insert(MixId::new(id)?, decode_level(value, 1.0, true)?);
        }
        for (key, value) in object {
            if key.contains('.') {
                parse_cell_key(&key)?;
                state.cells.insert(key, decode_level(value, 0.0, false)?);
            } else {
                state.extra.insert(key, value);
            }
        }
        state.smart_switch()?;
        Ok(state)
    }
    pub fn to_value(&self) -> Result<Value> {
        self.smart_switch()?;
        for selection in self.outputs.values() {
            selection.validate()?;
        }
        let mut value = self.extra.clone();
        for (key, cell) in &self.cells {
            value.insert(key.clone(), serde_json::to_value(cell)?);
        }
        value.insert("outputs".into(), serde_json::to_value(&self.outputs)?);
        value.insert("volumes".into(), serde_json::to_value(&self.volumes)?);
        Ok(Value::Object(value))
    }
}
pub fn parse_cell_key(key: &str) -> Result<(SourceId, MixId)> {
    let (source, mix) = key
        .split_once('.')
        .ok_or_else(|| OperationError::invalid("Cell requires source.mix identity"))?;
    Ok((SourceId::new(source)?, MixId::new(mix)?))
}
pub fn level(value: f64) -> Result<f64> {
    if !value.is_finite() {
        return Err(OperationError::invalid("Level must be finite"));
    }
    Ok(value.clamp(0.0, 1.0))
}
pub fn command_level(value: f64) -> Result<f64> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(OperationError::invalid("Level must be finite and in 0..1"));
    }
    Ok(value)
}
pub fn send_level(value: f64) -> Result<f64> {
    let v = command_level(value)?;
    Ok(if v < 0.01 { 0.0 } else { v })
}
fn legacy_number(value: Value) -> Result<f64> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| OperationError::invalid("Invalid numeric level"))
            .and_then(level),
        Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .map_err(|_| OperationError::invalid("Invalid numeric level"))
            .and_then(level),
        _ => Err(OperationError::invalid("Invalid numeric level")),
    }
}
fn decode_level(value: Value, default: f64, required: bool) -> Result<LevelState> {
    let mut extra = object(value, "level")?;
    let volume = match extra.remove("volume") {
        Some(v) => legacy_number(v)?,
        None if required => return Err(OperationError::invalid("Master requires volume")),
        None => default,
    };
    let muted = take_bool(&mut extra, "muted", false)?;
    Ok(LevelState {
        volume,
        muted,
        extra,
    })
}
pub fn object(value: Value, label: &str) -> Result<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(OperationError::invalid(format!(
            "{label} must be an object"
        ))),
    }
}
fn take_string(map: &mut Map<String, Value>, key: &str, default: &str) -> Result<String> {
    match map.remove(key) {
        None => Ok(default.into()),
        Some(Value::String(v)) => Ok(v),
        _ => Err(OperationError::invalid(format!("{key} must be a string"))),
    }
}
fn take_bool(map: &mut Map<String, Value>, key: &str, default: bool) -> Result<bool> {
    match map.remove(key) {
        None => Ok(default),
        Some(Value::Bool(v)) => Ok(v),
        _ => Err(OperationError::invalid(format!("{key} must be boolean"))),
    }
}
pub fn normalize_bindings(names: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .into_iter()
        .filter_map(|v| {
            let v = v.trim().to_owned();
            if v.is_empty() || !seen.insert(v.clone()) {
                None
            } else {
                Some(v)
            }
        })
        .collect()
}
pub fn normalize_sources(value: Value) -> Result<Sources> {
    let mut sources = Sources::new();
    let mut open_groups = HashSet::new();
    for (key, value) in object(value, "sources")? {
        let id = SourceId::new(key)?;
        let mut extra = object(value, "source")?;
        if take_string(&mut extra, "id", id.as_str())? != id.as_str() {
            return Err(OperationError::invalid("Source identity mismatch"));
        }
        let kind = match take_string(&mut extra, "kind", "app")?.as_str() {
            "app" => SourceKind::App,
            "device" => SourceKind::Device,
            _ => return Err(OperationError::invalid("Unknown source kind")),
        };
        let legacy = extra.remove("match_app_name");
        let bindings = match extra.remove("match_app_names") {
            None | Some(Value::Null) => vec![match legacy {
                None => String::new(),
                Some(Value::String(v)) => v,
                _ => return Err(OperationError::invalid("Legacy binding must be a string")),
            }],
            Some(value) => serde_json::from_value::<Vec<String>>(value)?,
        };
        let name = take_string(&mut extra, "name", id.as_str())?;
        let icon_name = take_string(
            &mut extra,
            "icon_name",
            if kind == SourceKind::Device {
                "audio-input-microphone-symbolic"
            } else {
                "applications-multimedia-symbolic"
            },
        )?;
        let node_name = take_string(&mut extra, "node_name", "")?;
        let group = take_string(&mut extra, "group", "")?.trim().to_owned();
        let level = extra
            .remove("level")
            .map(legacy_number)
            .transpose()?
            .unwrap_or(1.0);
        let mut muted = take_bool(&mut extra, "muted", false)?;
        let protected = take_bool(&mut extra, "protected", false)?;
        let fx = extra.remove("fx").map(FxSettings::from_value).transpose()?;
        let plugins = extra
            .remove("plugins")
            .map(serde_json::from_value::<Vec<crate::plugins::PluginEntry>>)
            .transpose()?
            .unwrap_or_default();
        crate::plugins::validate_chain(&plugins)?;
        if !muted && !group.is_empty() && !open_groups.insert(group.clone()) {
            muted = true;
        }
        sources.insert(
            id.clone(),
            Source {
                id,
                kind,
                name,
                icon_name,
                match_app_names: normalize_bindings(bindings),
                node_name,
                level,
                muted,
                protected,
                group,
                fx,
                plugins,
                extra,
            },
        );
    }
    Ok(sources)
}
pub fn normalize_mixes(value: Value) -> Result<Mixes> {
    let mut mixes = Mixes::new();
    let mut sinks = HashSet::new();
    for (key, value) in object(value, "mix definitions")? {
        let id = MixId::new(key)?;
        let mut extra = object(value, "mix")?;
        if take_string(&mut extra, "id", id.as_str())? != id.as_str() {
            return Err(OperationError::invalid("Mix identity mismatch"));
        }
        let name = take_string(&mut extra, "name", id.as_str())?;
        let description = take_string(&mut extra, "description", &format!("OpenWave {name}"))?;
        let subtitle = take_string(&mut extra, "subtitle", "")?;
        let icon_name = take_string(&mut extra, "icon_name", "audio-speakers-symbolic")?;
        let sink = take_string(&mut extra, "sink", &format!("openwave_mix_{id}"))?;
        let suffix = sink
            .strip_prefix("openwave_")
            .ok_or_else(|| OperationError::invalid("Invalid mix sink"))?;
        SourceId::new(suffix)?;
        if ["openwave_src_", "openwave_loop_", "openwave_capture_"]
            .iter()
            .any(|p| sink.starts_with(p))
            || !sinks.insert(sink.clone())
        {
            return Err(OperationError::invalid("Reserved or duplicate mix sink"));
        }
        mixes.insert(
            id.clone(),
            Mix {
                id,
                name,
                description,
                subtitle,
                icon_name,
                sink,
                extra,
            },
        );
    }
    Ok(mixes)
}
pub fn default_mixes() -> Mixes {
    [
        (
            "personal",
            "Personal Mix",
            "What you hear",
            "audio-headphones-symbolic",
        ),
        (
            "chat",
            "Chat Mix",
            "Send to voice apps",
            "system-users-symbolic",
        ),
        (
            "record",
            "Record Mix",
            "Send to OBS or a recorder",
            "media-record-symbolic",
        ),
    ]
    .into_iter()
    .map(|(key, name, subtitle, icon)| {
        let id = MixId::new(key).expect("static mix id");
        (
            id.clone(),
            Mix {
                id,
                name: name.into(),
                subtitle: subtitle.into(),
                description: format!("OpenWave {name}"),
                sink: format!("openwave_{key}_mix"),
                icon_name: icon.into(),
                extra: Map::new(),
            },
        )
    })
    .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MixerLayout {
    #[default]
    Matrix,
    CompactVertical,
    CompactHorizontal,
}

impl MixerLayout {
    pub const fn is_compact(self) -> bool {
        matches!(self, Self::CompactVertical | Self::CompactHorizontal)
    }
}

/// Selects which faders the compact mixer displays independently of monitoring.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactMixerView {
    #[default]
    FollowListening,
    AllChannels,
    Mix(MixId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactWindowPreferences {
    pub width: i32,
    pub height: i32,
    pub open: bool,
}

impl CompactWindowPreferences {
    pub const fn vertical() -> Self {
        Self {
            width: 440,
            height: 560,
            open: false,
        }
    }

    pub const fn horizontal() -> Self {
        Self {
            width: 840,
            height: 380,
            open: false,
        }
    }

    pub fn normalized(mut self) -> Self {
        self.width = self.width.clamp(240, 16_384);
        self.height = self.height.clamp(160, 16_384);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    pub offered_capture_nodes: Vec<String>,
    pub gain_locked: bool,
    pub tray_icon_color: String,
    #[serde(default)]
    pub layout: MixerLayout,
    #[serde(default)]
    pub compact_view: CompactMixerView,
    /// Like Wave Link, the horizontal compact mixer keeps its own mix choice.
    /// Without one it follows `compact_view`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_view_horizontal: Option<CompactMixerView>,
    #[serde(default)]
    pub matrix_hidden_faders: BTreeSet<MixId>,
    #[serde(default)]
    pub compact_horizontal: bool,
    #[serde(default = "CompactWindowPreferences::vertical")]
    pub compact_vertical_window: CompactWindowPreferences,
    #[serde(default = "CompactWindowPreferences::horizontal")]
    pub compact_horizontal_window: CompactWindowPreferences,
    #[serde(default)]
    pub appearance: AppearancePreference,
    #[serde(default)]
    pub language: LanguagePreference,
    #[serde(default)]
    pub obs: ObsPreferences,
    /// Wave Link's "lock default output device": the node name the system
    /// default output is kept on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_default_output: Option<String>,
    /// Wave Link's "lock default input device".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_default_input: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Preferences {
    /// The channel scope a compact mixer of this orientation shows.
    pub fn compact_view_for(&self, layout: MixerLayout) -> &CompactMixerView {
        match (&self.compact_view_horizontal, layout) {
            (Some(view), MixerLayout::CompactHorizontal) => view,
            _ => &self.compact_view,
        }
    }
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            maximized: false,
            offered_capture_nodes: Vec::new(),
            gain_locked: false,
            tray_icon_color: "white".into(),
            layout: MixerLayout::Matrix,
            compact_view: CompactMixerView::FollowListening,
            compact_view_horizontal: None,
            matrix_hidden_faders: BTreeSet::new(),
            compact_horizontal: false,
            compact_vertical_window: CompactWindowPreferences::vertical(),
            compact_horizontal_window: CompactWindowPreferences::horizontal(),
            appearance: AppearancePreference::Dark,
            language: LanguagePreference::System,
            obs: ObsPreferences::default(),
            locked_default_output: None,
            locked_default_input: None,
            extra: Map::new(),
        }
    }
}
impl Preferences {
    pub fn from_value(value: Value) -> Result<Self> {
        let mut map = object(value, "preferences")?;
        let mut prefs = Self::default();
        for (key, default, minimum) in [
            ("width", &mut prefs.width, 820),
            ("height", &mut prefs.height, 480),
        ] {
            if let Some(value) = map.remove(key) {
                *default =
                    i32::try_from(value.as_i64().ok_or_else(|| {
                        OperationError::invalid(format!("{key} must be an integer"))
                    })?)
                    .map_err(|_| OperationError::invalid("Geometry is out of range"))?
                    .max(minimum);
            }
        }
        prefs.maximized = take_bool(&mut map, "maximized", false)?;
        prefs.gain_locked = take_bool(&mut map, "gain_locked", false)?;
        prefs.tray_icon_color = take_string(&mut map, "tray_icon_color", "white")?;
        if !["white", "black"].contains(&prefs.tray_icon_color.as_str()) {
            return Err(OperationError::invalid(
                "Tray icon color must be white or black",
            ));
        }
        if let Some(value) = map.remove("offered_capture_nodes") {
            prefs.offered_capture_nodes = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("layout") {
            prefs.layout = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("compact_view") {
            prefs.compact_view = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("compact_view_horizontal") {
            prefs.compact_view_horizontal = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("matrix_hidden_faders") {
            prefs.matrix_hidden_faders = serde_json::from_value(value)?;
        }
        prefs.compact_horizontal = take_bool(
            &mut map,
            "compact_horizontal",
            prefs.layout == MixerLayout::CompactHorizontal,
        )?;
        if let Some(value) = map.remove("compact_vertical_window") {
            prefs.compact_vertical_window =
                serde_json::from_value::<CompactWindowPreferences>(value)?.normalized();
        }
        if let Some(value) = map.remove("compact_horizontal_window") {
            prefs.compact_horizontal_window =
                serde_json::from_value::<CompactWindowPreferences>(value)?.normalized();
        }
        if let Some(value) = map.remove("appearance") {
            prefs.appearance = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("language") {
            prefs.language = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("obs") {
            prefs.obs = serde_json::from_value(value)?;
            prefs.obs.validate()?;
        }
        if let Some(value) = map.remove("locked_default_output") {
            prefs.locked_default_output = serde_json::from_value(value)?;
        }
        if let Some(value) = map.remove("locked_default_input") {
            prefs.locked_default_input = serde_json::from_value(value)?;
        }
        prefs.extra = map;
        Ok(prefs)
    }
}
#[derive(Debug, Clone, Default)]
pub struct PreferencesEdit {
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub maximized: Option<bool>,
    pub offered_capture_nodes: Option<Vec<String>>,
    pub tray_icon_color: Option<String>,
    pub layout: Option<MixerLayout>,
    pub compact_view: Option<CompactMixerView>,
    pub compact_view_horizontal: Option<CompactMixerView>,
    pub matrix_hide_faders: Option<(MixId, bool)>,
    pub compact_vertical_window: Option<CompactWindowPreferences>,
    pub compact_horizontal_window: Option<CompactWindowPreferences>,
    pub appearance: Option<AppearancePreference>,
    pub language: Option<LanguagePreference>,
    pub obs: Option<ObsPreferences>,
    /// `Some(None)` unlocks the default output.
    pub locked_default_output: Option<Option<String>>,
    /// `Some(None)` unlocks the default input.
    pub locked_default_input: Option<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearancePreference {
    #[default]
    Dark,
    System,
    Light,
}

/// Connection preferences contain no credentials. Passwords belong to the
/// desktop keyring and are loaded only by the separately owned OBS worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObsPreferences {
    pub port: u16,
    pub auto_connect: bool,
    pub automatic_backups: bool,
}
impl Default for ObsPreferences {
    fn default() -> Self {
        Self {
            port: 4455,
            auto_connect: false,
            automatic_backups: true,
        }
    }
}
impl ObsPreferences {
    pub fn validate(self) -> Result<()> {
        if self.port == 0 {
            return Err(OperationError::invalid(
                "OBS port must be between 1 and 65535",
            ));
        }
        Ok(())
    }
}

/// Application UI language only; protocol identifiers and saved user names are never localized.
/// More of Wave Link's fourteen languages can be added when their catalogs are complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LanguagePreference {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "de")]
    German,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLanguage {
    English,
    German,
}

impl UiLanguage {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
        }
    }
}

impl LanguagePreference {
    /// Resolve GLib's ordered POSIX language names without consulting or changing global locale.
    pub fn resolve<'a>(self, languages: impl IntoIterator<Item = &'a str>) -> UiLanguage {
        match self {
            Self::English => UiLanguage::English,
            Self::German => UiLanguage::German,
            Self::System => languages
                .into_iter()
                .find_map(|name| match name.split(['_', '-', '.', '@']).next() {
                    Some(base) if base.eq_ignore_ascii_case("de") => Some(UiLanguage::German),
                    Some(base) if base.eq_ignore_ascii_case("en") => Some(UiLanguage::English),
                    _ => None,
                })
                .unwrap_or(UiLanguage::English),
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesiredState {
    pub sources: Sources,
    pub mixes: Mixes,
    pub matrix: MatrixState,
    pub scenes: IndexMap<SceneId, Scene>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct UnitSnapshot {
    pub id: UnitId,
    pub info: DeviceInfo,
    pub state: Observation<DeviceState>,
    pub desired_mute: Option<bool>,
    pub input_peak: f64,
    pub output_peak: f64,
    pub errors: Vec<OperationIssue>,
}

impl UnitSnapshot {
    /// Persistent local control key for a serial-identified Wave XLR MK.2.
    pub fn mk2_control_id(&self) -> Option<String> {
        (self.id.profile == ProfileId::WaveXlrMk2 && !self.info.serial.is_empty())
            .then(|| crate::scenes::hardware_key(self.id.profile, &self.info.serial))
    }

    /// Shared device-control projection: desired mute precedes observed hardware.
    /// Without either value, the device's mute remains unavailable.
    pub fn effective_mute(&self) -> Option<bool> {
        self.desired_mute
            .or_else(|| self.state.known().map(|state| state.muted))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureSnapshot {
    pub identity: NodeIdentity,
    pub node_id: u32,
    pub node_name: String,
    pub name: String,
    pub muted: Observation<bool>,
    pub channels: Option<u32>,
    pub properties: Map<String, Value>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSnapshot {
    pub identity: NodeIdentity,
    pub node_id: u32,
    pub node_name: String,
    pub app_name: String,
    pub binary: String,
    pub sink: Option<String>,
    pub pulse_index: Option<u32>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct OutputSnapshot {
    pub identity: NodeIdentity,
    pub node_id: u32,
    pub node_name: String,
    pub name: String,
    pub priority: i64,
    pub is_wave: bool,
    /// Device volume on wpctl's normalized scale and its mute, as observed.
    pub volume: f64,
    pub muted: bool,
    pub properties: Map<String, Value>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lifecycle {
    #[default]
    Starting,
    Running,
    Frozen,
    Draining,
    Stopped,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibrationToken {
    pub session: u64,
    pub source: SourceId,
    pub node_name: String,
    pub identity: NodeIdentity,
    pub channels: u32,
}
#[derive(Debug, Clone, PartialEq)]
pub enum CalibrationPhase {
    NoiseReady,
    RecordingNoise,
    SpeechReady,
    RecordingSpeech,
    GainReview,
    DynamicsReview,
    EqReview,
    Review {
        proposal: FxSettings,
        summary: String,
    },
    Expired(String),
}
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationSnapshot {
    pub token: CalibrationToken,
    pub phase: CalibrationPhase,
    pub gain_proposal: Option<crate::calibration::GainProposal>,
    pub dynamics_proposal: Option<crate::calibration::Mk2DynamicsProposal>,
    pub eq_proposal: Option<crate::calibration::Mk2EqProposal>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SetupPhase {
    #[default]
    Checking,
    Required,
    /// Only an OpenWave-owned USB rule predating newly supported devices needs refreshing.
    UsbUpdate,
    Running,
    Replug(String),
    Failed(String),
    Starting,
    ActivationFailed(String),
    Ready,
}
#[derive(Debug, Clone)]
pub struct SoundWaveformPreview {
    pub request: String,
    pub sound: String,
    /// None while analysis is running; failed analyses never expose partial peaks.
    pub result: Option<Result<Arc<crate::soundboard::Waveform>>>,
}
#[derive(Debug, Clone)]
pub struct SoundArtworkPreview {
    pub request: String,
    pub sound: String,
    pub image: String,
    pub result: Option<Result<Arc<Vec<u8>>>>,
}
#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub soundboard: Observation<Arc<crate::soundboard::library::Library>>,
    pub soundboard_import: Option<CommandId>,
    pub soundboard_artwork_import: Option<CommandId>,
    pub soundboard_artwork: Option<Arc<SoundArtworkPreview>>,
    pub soundboard_loading: Option<String>,
    pub soundboard_voices: usize,
    pub soundboard_progress: Arc<Vec<crate::soundboard::VoiceProgress>>,
    pub soundboard_waveform: Option<Arc<SoundWaveformPreview>>,
    pub soundboard_can_undo: bool,
    pub soundboard_can_redo: bool,
    pub pending_soundboard_gain: Option<f32>,
    pub soundboard_output: Option<NodeIdentity>,
    /// Internal local-device witnesses; omitted from remote action snapshots.
    pub wavecast_routes: Option<Arc<WaveCastRoutes>>,
    /// Recording applications linked to verified local mix publications.
    pub recording_clients: Arc<IndexMap<MixId, Vec<RecordingClient>>>,
    pub revision: u64,
    pub desired: Arc<DesiredState>,
    pub units: Arc<Vec<UnitSnapshot>>,
    pub captures: Arc<Vec<CaptureSnapshot>>,
    pub streams: Arc<Vec<StreamSnapshot>>,
    pub outputs: Arc<Vec<OutputSnapshot>>,
    pub meters: Arc<IndexMap<String, f64>>,
    pub errors: Arc<Vec<OperationIssue>>,
    pub selected_unit: Option<UnitId>,
    pub preferences: Arc<Preferences>,
    pub lifecycle: Lifecycle,
    pub calibration: Option<CalibrationSnapshot>,
    pub autostart: bool,
    pub hidden_autostart: bool,
    pub service_status: String,
    pub setup_required: bool,
    pub scene_outcome: Option<CommandOutcome>,
    pub unit_intents: Arc<IndexMap<UnitId, Vec<DeviceSetting>>>,
    pub default_output: Option<String>,
    pub pending_cells: Arc<IndexMap<String, LevelState>>,
    pub pending_fx: Arc<IndexMap<SourceId, FxSettings>>,
    pub setup_phase: SetupPhase,
    pub scene_pending: bool,
}
#[derive(Debug, Clone)]
pub struct WaveCastRoutes {
    pub observed_at: std::time::Instant,
    pub publications: IndexMap<MixId, NodeIdentity>,
    pub inputs: IndexMap<SourceId, NodeIdentity>,
}

impl Default for AppSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            soundboard_import: None,
            soundboard_loading: None,
            soundboard_voices: 0,
            soundboard_progress: Arc::default(),
            soundboard_waveform: None,
            pending_soundboard_gain: None,
            soundboard_artwork_import: None,
            soundboard_artwork: None,
            soundboard_can_undo: false,
            soundboard_can_redo: false,
            soundboard_output: None,
            wavecast_routes: None,
            recording_clients: Arc::default(),
            soundboard: Observation::Unknown(OperationError::unavailable(
                "Soundboard library has not been loaded",
            )),
            desired: Arc::new(DesiredState::default()),
            units: Arc::default(),
            captures: Arc::default(),
            streams: Arc::default(),
            outputs: Arc::default(),
            meters: Arc::default(),
            errors: Arc::default(),
            selected_unit: None,
            preferences: Arc::new(Preferences::default()),
            lifecycle: Lifecycle::Starting,
            calibration: None,
            autostart: false,
            hidden_autostart: false,
            service_status: String::new(),
            setup_required: false,
            scene_outcome: None,
            unit_intents: Arc::default(),
            default_output: None,
            pending_cells: Arc::default(),
            pending_fx: Arc::default(),
            setup_phase: SetupPhase::Checking,
            scene_pending: false,
        }
    }
}

impl AppSnapshot {
    /// Shared error projection for the Soundboard UI and remote clients.
    pub fn soundboard_issues(&self) -> impl DoubleEndedIterator<Item = &OperationIssue> {
        self.errors.iter().filter(|issue| {
            matches!(
                issue.target.as_str(),
                "soundboard" | "soundboard-playback" | "soundboard-command"
            )
        })
    }

    /// Remote playback metadata deliberately omits asset hashes and filesystem paths.
    pub fn action_soundboard(&self) -> Result<String> {
        let library = self.soundboard.known();
        let sounds: Vec<_> = library
            .into_iter()
            .flat_map(|library| library.sounds.iter())
            .map(|sound| {
                serde_json::json!({
                    "id": sound.id, "name": sound.name, "category": sound.category,
                    "frames": sound.frames, "playback": sound.playback,
                })
            })
            .collect();
        let error = match &self.soundboard {
            Observation::Unknown(error) => Some(error.message.as_str()),
            Observation::Known(_) => None,
        };
        Ok(serde_json::to_string(&serde_json::json!({
            "available": library.is_some(), "error": error,
            "sounds": sounds, "categories": library.map(|library| &library.categories),
            "output_source": library.and_then(|library| library.output_source.as_ref()),
            "output_available": self.soundboard_output.is_some(),
            "gain": library.map(|library| library.gain),
            "multiple": library.map(|library| library.multiple),
            "pending_gain": self.pending_soundboard_gain,
            "importing": self.soundboard_import.is_some(),
            "loading_sound": self.soundboard_loading, "active_voices": self.soundboard_voices,
            "progress": self.soundboard_progress,
            "can_undo": self.soundboard_can_undo,
            "can_redo": self.soundboard_can_redo,
            "errors": self.soundboard_issues().collect::<Vec<_>>(),
        }))?)
    }
    pub fn action_snapshot(&self) -> Result<String> {
        let mut cells = Map::new();
        let mut outputs = Map::new();
        for source in self.desired.sources.keys() {
            for mix in self.desired.mixes.keys() {
                let key = format!("{source}.{mix}");
                let value = self.desired.matrix.cells.get(&key);
                cells.insert(
                    key,
                    serde_json::json!({
                        "volume": value.map_or(0.0, |cell| cell.volume),
                        "muted": value.is_some_and(|cell| cell.muted),
                    }),
                );
            }
        }
        for mix in self.desired.mixes.keys() {
            outputs.insert(
                mix.to_string(),
                self.desired
                    .matrix
                    .outputs
                    .get(mix)
                    .map(|selection| {
                        serde_json::to_value(selection).expect("output selection serialization")
                    })
                    .unwrap_or_else(|| Value::String(self.desired.matrix.output(mix).into())),
            );
        }
        let sources: Vec<_> = self.desired.sources.values().map(|source| serde_json::json!({
            "id": source.id, "name": source.name, "kind": source.kind, "group": source.group,
            "fx": source.fx.clone().unwrap_or_default(), "level": source.level, "muted": source.muted,
            "plugins": source.plugins,
        })).collect();
        let mixes: Vec<_> = self
            .desired
            .mixes
            .values()
            .map(|mix| {
                serde_json::json!({
                    "id": mix.id, "name": mix.name, "sink": mix.sink,
                })
            })
            .collect();
        let volumes: Map<String, Value> = self
            .desired
            .matrix
            .volumes
            .iter()
            .map(|(mix, state)| {
                (
                    mix.to_string(),
                    serde_json::json!({"volume": state.volume, "muted": state.muted}),
                )
            })
            .collect();
        Ok(serde_json::to_string(&serde_json::json!({
            "sources": sources, "mixes": mixes, "cells": cells, "outputs": outputs,
            "smart_switch": self.desired.matrix.smart_switch()?,
            "volumes": volumes, "groups": crate::routing::source_groups(&self.desired.sources),
        }))?)
    }
    pub fn action_control_sources(&self) -> Result<String> {
        let sources: Vec<_> = self.desired.sources.values().map(|source| {
            serde_json::json!({
                "id": source.id, "name": source.name, "level": source.level, "muted": source.muted,
            })
        }).collect();
        Ok(serde_json::to_string(
            &serde_json::json!({"sources": sources}),
        )?)
    }

    pub fn action_control_mixes(&self) -> Result<String> {
        let mixes: Vec<_> = self
            .desired
            .mixes
            .values()
            .map(|mix| {
                let (level, muted) = self.desired.matrix.master(&mix.id);
                serde_json::json!({
                    "id": mix.id, "name": mix.name, "level": level, "muted": muted,
                })
            })
            .collect();
        Ok(serde_json::to_string(
            &serde_json::json!({ "mixes": mixes }),
        )?)
    }

    pub fn action_control_devices(&self) -> Result<String> {
        let devices: Vec<_> = self
            .units
            .iter()
            .filter_map(|unit| {
                let id = unit.mk2_control_id()?;
                let state = unit.state.known()?;
                let profile = unit.id.profile.profile();
                let headphone_db = (profile.hp_min_db()..=0.0)
                    .contains(&state.hp_volume_db)
                    .then_some(state.hp_volume_db);
                let monitor_mix_raw = state.monitor_mix.filter(|level| *level <= profile.mix_max);
                let mic_gain_db = state
                    .hardware_gain_lock
                    .filter(|_| state.gain_raw <= profile.gain_max)
                    .map(|_| state.gain_raw);
                let mic_gain_locked = state.hardware_gain_lock.map(|locked| {
                    locked || (self.preferences.gain_locked && self.selected_unit == Some(unit.id))
                });
                let matches = self.units.iter().filter(|candidate| {
                    candidate.id.profile == unit.id.profile
                        && candidate.info.serial == unit.info.serial
                });
                if matches.count() != 1 {
                    return None;
                }
                Some(serde_json::json!({
                    "id": id,
                    "name": format!("{} — {}", profile.display_name, unit.info.serial),
                    "incarnation": unit.id.incarnation,
                    "headphone_db": headphone_db,
                    "monitor_mix_raw": monitor_mix_raw,
                    "mic_gain_db": mic_gain_db,
                    "mic_gain_locked": mic_gain_locked,
                    "mic_muted": state.muted,
                    "hardware_clipguard": state.hardware_clipguard,
                }))
            })
            .collect();
        Ok(serde_json::to_string(
            &serde_json::json!({"devices": devices}),
        )?)
    }

    pub fn action_scenes(&self) -> Result<String> {
        let names: IndexMap<_, _> = self
            .desired
            .scenes
            .iter()
            .map(|(id, scene)| (id, &scene.name))
            .collect();
        Ok(serde_json::to_string(&names)?)
    }
    pub fn action_levels(&self) -> Result<String> {
        let levels: IndexMap<_, _> = self
            .meters
            .iter()
            .map(|(id, peak)| (id, (peak * 10_000.0).round_ties_even() / 10_000.0))
            .collect();
        Ok(serde_json::to_string(&levels)?)
    }
}

#[cfg(test)]
mod preferences_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_layout_sets_the_initial_compact_orientation() {
        for (layout, horizontal) in [
            ("matrix", false),
            ("compact_vertical", false),
            ("compact_horizontal", true),
        ] {
            let preferences = Preferences::from_value(json!({"layout":layout})).unwrap();
            assert_eq!(preferences.compact_horizontal, horizontal);
            assert_eq!(preferences.compact_view, CompactMixerView::FollowListening);
            assert!(preferences.matrix_hidden_faders.is_empty());
            assert_eq!(
                preferences.compact_vertical_window,
                CompactWindowPreferences::vertical()
            );
            assert_eq!(
                preferences.compact_horizontal_window,
                CompactWindowPreferences::horizontal()
            );
        }
    }

    #[test]
    fn compact_preferences_and_unknown_fields_round_trip() {
        for (view, encoded) in [
            (CompactMixerView::FollowListening, json!("follow_listening")),
            (CompactMixerView::AllChannels, json!("all_channels")),
            (
                CompactMixerView::Mix(MixId::new("chat").unwrap()),
                json!({"mix":"chat"}),
            ),
        ] {
            let preferences = Preferences::from_value(json!({
                "layout": "matrix",
                "compact_view": encoded,
                "matrix_hidden_faders": ["personal"],
                "compact_horizontal": true,
                "compact_horizontal_window": {"width": 980, "height": 420, "open": true},
                "future_preference": {"enabled": true}
            }))
            .unwrap();
            assert_eq!(preferences.compact_view, view);
            assert!(preferences.compact_horizontal);
            let saved = serde_json::to_value(&preferences).unwrap();
            assert_eq!(saved["compact_view"], encoded);
            assert_eq!(saved["matrix_hidden_faders"], json!(["personal"]));
            assert_eq!(
                saved["compact_horizontal_window"],
                json!({"width": 980, "height": 420, "open": true})
            );
            assert_eq!(saved["future_preference"], json!({"enabled":true}));
            assert_eq!(Preferences::from_value(saved).unwrap(), preferences);
        }
    }
}

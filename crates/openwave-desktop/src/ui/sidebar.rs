use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use openwave_core::{
    hardware_dsp::DspParameter,
    model::{AppSnapshot, DeviceSetting, Lifecycle, PreferencesEdit, UnitId, UnitSnapshot},
    protocol::KnobMode,
};
use openwave_runtime::controller::{AppCommand, EditTiming};

use crate::{Submit, icons::Icons};

use super::components::{device_slider::DeviceSlider, value_row};

mod hardware_eq;
use hardware_eq::HardwareEq;
mod hardware_meters;
use hardware_meters::HardwareMeters;
mod hardware_led;
use hardware_led::HardwareLed;

/// The sidebar renders controller state; it never owns device or preference state.
pub struct Sidebar {
    pub widget: gtk::ScrolledWindow,
    interaction: Rc<Interaction>,
    icons: Rc<Icons>,
    selector_group: adw::PreferencesGroup,
    selector: adw::ComboRow,
    selector_entries: RefCell<Vec<(UnitId, String)>>,
    microphone: adw::PreferencesGroup,
    headphones: adw::PreferencesGroup,
    mute: adw::SwitchRow,
    gain: DeviceSlider,
    gain_lock: gtk::ToggleButton,
    phantom: adw::SwitchRow,
    low_cut: adw::SwitchRow,
    expander: adw::SwitchRow,
    voice_tune: adw::SwitchRow,
    voice_tune_strength: DeviceSlider,
    hardware_clipguard: adw::SwitchRow,
    hardware_gain_lock: adw::SwitchRow,
    hardware_dynamics: Vec<(DspParameter, DeviceSlider)>,
    hardware_eq: HardwareEq,
    compressor: adw::SwitchRow,
    knob: gtk::Label,
    knob_row: adw::ActionRow,
    headphone: DeviceSlider,
    low_z: adw::SwitchRow,
    monitor: DeviceSlider,
    autostart: adw::SwitchRow,
    hidden_autostart: adw::SwitchRow,
    tray_color: adw::ComboRow,
    info: adw::ExpanderRow,
    hardware_status: adw::ExpanderRow,
    hardware_meters: HardwareMeters,
    hardware_led: HardwareLed,
    status_microphone: gtk::Label,
    status_headphones: gtk::Label,
    status_rate: gtk::Label,
    status_storage: gtk::Label,
    firmware: gtk::Label,
    api: gtk::Label,
    serial: gtk::Label,
}

struct Interaction {
    updating: Cell<bool>,
    snapshot: RefCell<Arc<AppSnapshot>>,
    pending_selection: Cell<Option<UnitId>>,
}

impl Interaction {
    fn accepting(&self) -> bool {
        !self.updating.get()
            && matches!(
                self.snapshot.borrow().lifecycle,
                Lifecycle::Starting | Lifecycle::Running
            )
    }

    /// Copy the incarnation-scoped identity at the signal, never at a later timeout.
    fn selected(&self) -> Option<UnitId> {
        if !self.accepting() {
            return None;
        }
        if self.pending_selection.get().is_some() {
            return None;
        }
        let snapshot = self.snapshot.borrow();
        let id = snapshot.selected_unit?;
        snapshot
            .units
            .iter()
            .any(|unit| unit.id == id)
            .then_some(id)
    }
}

/// Wave XLR MK.2 exposes its High Power Mode with inverse polarity to the
/// shared low-impedance state used by the hardware protocol model.
fn map_headphone_mode(profile: openwave_core::profiles::ProfileId, value: bool) -> bool {
    if profile == openwave_core::profiles::ProfileId::WaveXlrMk2 {
        !value
    } else {
        value
    }
}

#[derive(Clone, Copy)]
enum Slider {
    VoiceTuneStrength,
    Gain,
    Headphone,
    Monitor,
}

impl Sidebar {
    pub fn new(icons: Rc<Icons>, submit: Submit) -> Self {
        let interaction = Rc::new(Interaction {
            updating: Cell::new(false),
            snapshot: RefCell::new(Arc::new(AppSnapshot::default())),
            pending_selection: Cell::new(None),
        });
        let widget = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(380)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        clamp.set_child(Some(&content));
        widget.set_child(Some(&clamp));

        let selector_group = adw::PreferencesGroup::new();
        selector_group.set_visible(false);
        let selector = adw::ComboRow::builder().title("Device").build();
        selector_group.add(&selector);
        content.append(&selector_group);

        let microphone = adw::PreferencesGroup::builder().title("Microphone").build();
        content.append(&microphone);
        let mute = adw::SwitchRow::builder()
            .title("Mute")
            .subtitle("Toggle microphone mute")
            .build();
        microphone.add(&mute);
        let gain = DeviceSlider::new(
            "Gain",
            8,
            "Microphone gain",
            &gtk::Adjustment::new(0.0, 0.0, 0x5000 as f64, 0x40 as f64, 0x200 as f64, 0.0),
            |unit, value| format_gain(value as u16, unit.profile.profile().gain_scale),
        );
        let gain_lock = gtk::ToggleButton::builder()
            .valign(gtk::Align::Center)
            .tooltip_text("Lock gain in OpenWave")
            .build();
        gain_lock.set_child(Some(&icons.image("changes-allow-symbolic", 16)));
        gain_lock.add_css_class("flat");
        gain.value_row.add_suffix(&gain_lock);
        gain.add_to(&microphone);
        let phantom = adw::SwitchRow::builder()
            .title("48V Phantom Power")
            .subtitle("For condenser microphones. Leave off for dynamic mics.")
            .build();
        microphone.add(&phantom);
        let low_cut = adw::SwitchRow::builder()
            .title("Low Cut")
            .subtitle("Hardware high-pass filter")
            .build();
        microphone.add(&low_cut);
        let expander = adw::SwitchRow::builder()
            .title("Expander")
            .subtitle("Hardware background-noise reduction")
            .build();
        microphone.add(&expander);
        let voice_tune = adw::SwitchRow::builder()
            .title("Voice Tune")
            .subtitle("Hardware voice enhancement")
            .build();
        microphone.add(&voice_tune);
        let hardware_clipguard = adw::SwitchRow::builder()
            .title("Hardware Clipguard")
            .subtitle("On-device protection; requires MK.2 firmware 1.0.15 or newer")
            .build();
        microphone.add(&hardware_clipguard);
        let hardware_gain_lock = adw::SwitchRow::builder()
            .title("Device gain lock")
            .subtitle("Block gain changes from USB volume controls on the MK.2")
            .build();
        microphone.add(&hardware_gain_lock);
        let hardware_dynamics: Vec<_> = DspParameter::ALL
            .into_iter()
            .map(|parameter| {
                let (low, high, step) = parameter.bounds();
                let slider = DeviceSlider::new(
                    parameter.title(),
                    8,
                    parameter.title(),
                    &gtk::Adjustment::new(low, low, high, step, step * 10.0, 0.0),
                    |_, value| format!("{value}"),
                );
                slider.value_row.set_subtitle(parameter.suffix());
                slider.add_to(&microphone);
                (parameter, slider)
            })
            .collect();
        let voice_tune_strength = DeviceSlider::new(
            "Voice Tune Strength",
            8,
            "Voice Tune strength",
            &gtk::Adjustment::new(0.0, 0.0, 100.0, 1.0, 10.0, 0.0),
            |_, value| format!("{value:.0}%"),
        );
        voice_tune_strength.add_to(&microphone);
        let compressor = adw::SwitchRow::builder()
            .title("Compressor")
            .subtitle("Hardware dynamic-range compression")
            .build();
        microphone.add(&compressor);
        let (knob_row, knob) = value_row("Knob Controls", 0);
        knob_row.set_subtitle("What the physical knob adjusts");
        knob.remove_css_class("monospace");
        knob.add_css_class("dim-label");
        microphone.add(&knob_row);

        let headphones = adw::PreferencesGroup::builder().title("Headphones").build();
        let hardware_eq = HardwareEq::new(interaction.clone(), submit.clone());
        content.append(&hardware_eq.group);
        content.append(&headphones);
        let hardware_led = HardwareLed::new(interaction.clone(), submit.clone());
        content.append(&hardware_led.group);
        let headphone = DeviceSlider::new(
            "Volume",
            10,
            "Headphone volume",
            &gtk::Adjustment::new(-60.0, -60.0, 0.0, 0.5, 2.0, 0.0),
            |unit, value| {
                if unit.profile.profile().legacy.is_none() {
                    format!("{value:.2} dB")
                } else {
                    format!("{value:.1} dB")
                }
            },
        );
        headphone.add_to(&headphones);
        let low_z = adw::SwitchRow::builder()
            .title("Headphone Mode")
            .subtitle("Headphone output mode")
            .build();
        headphones.add(&low_z);
        let monitor = DeviceSlider::new(
            "Monitor Mix",
            8,
            "Microphone / PC monitor mix",
            &gtk::Adjustment::new(0.0, 0.0, 0x6400 as f64, 0x100 as f64, 0x800 as f64, 0.0),
            |unit, value| {
                format!(
                    "{:.0}%",
                    value * 100.0 / f64::from(unit.profile.profile().mix_max)
                )
            },
        );
        monitor
            .value_row
            .set_subtitle("Mic / PC monitoring balance");
        monitor.add_to(&headphones);
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            let microphone = microphone.downgrade();
            let headphones = headphones.downgrade();
            selector.connect_selected_notify(move |row| {
                if !interaction.accepting() {
                    return;
                }
                let unit = interaction
                    .snapshot
                    .borrow()
                    .units
                    .get(row.selected() as usize)
                    .map(|unit| unit.id);
                if let Some(unit) = unit {
                    // Do not expose A's rendered controls as gestures for B.
                    interaction.pending_selection.set(Some(unit));
                    if let Some(group) = microphone.upgrade() {
                        group.set_sensitive(false);
                    }
                    if let Some(group) = headphones.upgrade() {
                        group.set_sensitive(false);
                    }
                    submit(AppCommand::SelectUnit { unit: Some(unit) });
                }
            });
        }

        let settings = adw::PreferencesGroup::builder()
            .title("Application settings")
            .build();
        content.append(&settings);
        let autostart = adw::SwitchRow::builder()
            .title("Start at login")
            .subtitle("Keeps mixes routed before you open anything")
            .build();
        settings.add(&autostart);
        let hidden_autostart = adw::SwitchRow::builder()
            .title("Start in the tray")
            .subtitle("No window on login; open it from the tray icon")
            .build();
        settings.add(&hidden_autostart);
        let colors = gtk::StringList::new(&["White", "Black"]);
        let tray_color = adw::ComboRow::builder()
            .title("Tray icon color")
            .subtitle("White for dark panels, black for light panels. Red when muted.")
            .model(&colors)
            .build();
        settings.add(&tray_color);

        let info_group = adw::PreferencesGroup::new();
        content.append(&info_group);
        let info = adw::ExpanderRow::builder().title("Device Info").build();
        info_group.add(&info);
        let hardware_status = adw::ExpanderRow::builder().title("Device status").build();
        info_group.add(&hardware_status);
        let hardware_meters = HardwareMeters::new();
        info_group.add(&hardware_meters.row);
        let status_microphone = info_row(&hardware_status, "Microphone");
        let status_headphones = info_row(&hardware_status, "Headphones");
        let status_rate = info_row(&hardware_status, "Sample rate");
        let status_storage = info_row(&hardware_status, "Settings storage");
        for label in [
            &status_microphone,
            &status_headphones,
            &status_rate,
            &status_storage,
        ] {
            // These are current device readings, not secondary explanatory text.
            label.remove_css_class("dim-label");
            label.set_width_chars(14);
        }
        let firmware = info_row(&info, "Firmware");
        let api = info_row(&info, "API");
        let serial = info_row(&info, "Serial");

        for (row, setting) in [
            (&mute, DeviceSetting::Mute as fn(bool) -> DeviceSetting),
            (&phantom, DeviceSetting::Phantom),
            (&low_cut, DeviceSetting::LowCut),
            (&expander, DeviceSetting::Expander),
            (&voice_tune, DeviceSetting::VoiceTune),
            (&hardware_clipguard, DeviceSetting::HardwareClipGuard),
            (&hardware_gain_lock, DeviceSetting::HardwareGainLock),
            (&compressor, DeviceSetting::Compressor),
        ] {
            let interaction = interaction.clone();
            let submit = submit.clone();
            row.connect_active_notify(move |row| {
                if !row.is_sensitive() {
                    return;
                }
                if let Some(unit) = interaction.selected() {
                    submit(AppCommand::SetDeviceSetting {
                        unit,
                        setting: setting(row.is_active()),
                        timing: EditTiming::Immediate,
                    });
                }
            });
        }
        for (parameter, slider) in &hardware_dynamics {
            let parameter = *parameter;
            let interaction = interaction.clone();
            let submit = submit.clone();
            slider.connect_changed(move |value| {
                let unit = interaction.selected()?;
                if !unit.profile.profile().has_wave_fx() {
                    return None;
                }
                let value = parameter.normalize(value).ok()?;
                submit(AppCommand::SetDeviceSetting {
                    unit,
                    setting: DeviceSetting::HardwareDsp(parameter, value),
                    timing: EditTiming::Debounced,
                });
                Some((unit, value))
            });
        }
        for (slider, kind) in [
            (&gain, Slider::Gain),
            (&headphone, Slider::Headphone),
            (&monitor, Slider::Monitor),
            (&voice_tune_strength, Slider::VoiceTuneStrength),
        ] {
            let interaction = interaction.clone();
            let submit = submit.clone();
            slider.connect_changed(move |value| {
                let unit = interaction.selected()?;
                let profile = unit.profile.profile();
                let (setting, value) = match kind {
                    Slider::VoiceTuneStrength => {
                        if !profile.has_wave_fx() {
                            return None;
                        }
                        let strength = value.round().clamp(0.0, 100.0) as u16;
                        (
                            DeviceSetting::VoiceTuneStrength(strength),
                            f64::from(strength),
                        )
                    }
                    Slider::Gain => {
                        if interaction.snapshot.borrow().preferences.gain_locked {
                            return None;
                        }
                        let raw = value.clamp(0.0, f64::from(profile.gain_max)) as u16;
                        (DeviceSetting::GainRaw(raw), f64::from(raw))
                    }
                    Slider::Headphone => {
                        let db = value.clamp(profile.hp_min_db(), 0.0);
                        (DeviceSetting::HeadphoneDb(db), db)
                    }
                    Slider::Monitor => {
                        if !profile.has_monitor_mix() {
                            return None;
                        }
                        let raw = value.clamp(0.0, f64::from(profile.mix_max)) as u16;
                        (DeviceSetting::MonitorMix(raw), f64::from(raw))
                    }
                };
                submit(AppCommand::SetDeviceSetting {
                    unit,
                    setting,
                    timing: EditTiming::Debounced,
                });
                Some((unit, value))
            });
        }
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            gain_lock.connect_toggled(move |button| {
                if interaction.selected().is_some() {
                    submit(AppCommand::SetGainLock {
                        locked: button.is_active(),
                    });
                }
            });
        }
        // These switches describe the actual launcher, not an optimistic local file write.
        // Until the worker publishes success they remain at the observed state; errors
        // therefore cannot leave a checked switch claiming a nonexistent login entry.
        for (row, hidden_control) in [(&autostart, false), (&hidden_autostart, true)] {
            let interaction = interaction.clone();
            let submit = submit.clone();
            row.connect_active_notify(move |row| {
                if !interaction.accepting() || !row.is_sensitive() {
                    return;
                }
                let (enabled, hidden, actual) = {
                    let snapshot = interaction.snapshot.borrow();
                    if hidden_control {
                        (
                            snapshot.autostart,
                            row.is_active(),
                            snapshot.hidden_autostart,
                        )
                    } else {
                        (
                            row.is_active(),
                            snapshot.hidden_autostart,
                            snapshot.autostart,
                        )
                    }
                };
                // Snapping the row back below makes the switch notify once
                // more, after the guard is down, with the observed state. That
                // echo is no request: submitting it re-applied the old value
                // right behind the user's, so "off" deleted the login entry
                // and rewrote it ~100 ms later.
                if row.is_active() == actual {
                    return;
                }
                interaction.updating.set(true);
                row.set_active(actual);
                interaction.updating.set(false);
                submit(AppCommand::SetAutostart { enabled, hidden });
            });
        }
        {
            let interaction = interaction.clone();
            tray_color.connect_selected_notify(move |row| {
                if !interaction.accepting() {
                    return;
                }
                let color = match row.selected() {
                    0 => "white",
                    1 => "black",
                    _ => return,
                };
                submit(AppCommand::SetPreferences {
                    changes: PreferencesEdit {
                        tray_icon_color: Some(color.into()),
                        ..PreferencesEdit::default()
                    },
                });
            });
        }
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            low_z.connect_active_notify(move |row| {
                if !row.is_sensitive() {
                    return;
                }
                if let Some(unit) = interaction.selected() {
                    let profile = unit.id.profile;
                    submit(AppCommand::SetDeviceSetting {
                        unit,
                        setting: DeviceSetting::LowImpedance(map_headphone_mode(
                            profile,
                            row.is_active(),
                        )),
                        timing: EditTiming::Immediate,
                    });
                }
            });
        }

        let sidebar = Self {
            widget,
            interaction,
            icons,
            selector_group,
            selector,
            selector_entries: RefCell::new(Vec::new()),
            microphone,
            headphones,
            mute,
            gain,
            gain_lock,
            phantom,
            low_cut,
            expander,
            voice_tune,
            voice_tune_strength,
            hardware_clipguard,
            hardware_gain_lock,
            hardware_dynamics,
            hardware_eq,
            compressor,
            knob,
            knob_row,
            headphone,
            low_z,
            monitor,
            autostart,
            hidden_autostart,
            tray_color,
            info,
            hardware_status,
            hardware_meters,
            hardware_led,
            status_microphone,
            status_headphones,
            status_rate,
            status_storage,
            firmware,
            api,
            serial,
        };
        sidebar.render(Arc::new(AppSnapshot::default()));
        sidebar
    }

    pub fn render(&self, snapshot: Arc<AppSnapshot>) {
        self.interaction.updating.set(true);
        let accepting = matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        if self.interaction.pending_selection.get().is_some_and(|id| {
            snapshot.selected_unit == Some(id) || !snapshot.units.iter().any(|unit| unit.id == id)
        }) {
            self.interaction.pending_selection.set(None);
        }
        let controls_ready = accepting && self.interaction.pending_selection.get().is_none();
        let selected = snapshot
            .selected_unit
            .and_then(|id| snapshot.units.iter().find(|unit| unit.id == id));
        {
            let mut entries = self.selector_entries.borrow_mut();
            let changed = entries.len() != snapshot.units.len()
                || entries
                    .iter()
                    .zip(snapshot.units.iter())
                    .any(|((id, serial), unit)| *id != unit.id || *serial != unit.info.serial);
            if changed {
                let labels: Vec<_> = snapshot
                    .units
                    .iter()
                    .map(|unit| {
                        let identity = if unit.info.serial.is_empty() {
                            format!("{:03}/{:03}", unit.id.bus, unit.id.address)
                        } else {
                            unit.info.serial.clone()
                        };
                        format!("{} — {identity}", unit.id.profile.profile().display_name)
                    })
                    .collect();
                let labels: Vec<_> = labels.iter().map(String::as_str).collect();
                self.selector
                    .set_model(Some(&gtk::StringList::new(&labels)));
                *entries = snapshot
                    .units
                    .iter()
                    .map(|unit| (unit.id, unit.info.serial.clone()))
                    .collect();
            }
        }
        self.selector.set_selected(
            snapshot
                .units
                .iter()
                .position(|unit| {
                    Some(unit.id)
                        == self
                            .interaction
                            .pending_selection
                            .get()
                            .or(snapshot.selected_unit)
                })
                .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32),
        );
        self.selector_group.set_visible(snapshot.units.len() > 1);
        self.selector.set_sensitive(accepting);
        self.microphone
            .set_sensitive(controls_ready && selected.is_some());
        self.headphones
            .set_sensitive(controls_ready && selected.is_some());
        self.info.set_sensitive(selected.is_some());
        self.phantom
            .set_visible(selected.is_some_and(|unit| unit.id.profile.profile().has_phantom()));
        self.low_cut
            .set_visible(selected.is_some_and(|unit| unit.id.profile.profile().has_low_cut()));
        let has_wave_fx = selected.is_some_and(|unit| unit.id.profile.profile().has_wave_fx());
        self.hardware_eq.group.set_visible(has_wave_fx);
        self.hardware_eq
            .group
            .set_sensitive(controls_ready && selected.is_some());
        self.expander.set_visible(has_wave_fx);
        self.voice_tune.set_visible(has_wave_fx);
        self.hardware_clipguard.set_visible(has_wave_fx);
        self.hardware_gain_lock.set_visible(has_wave_fx);
        for (_, slider) in &self.hardware_dynamics {
            slider.set_visible(has_wave_fx);
        }
        self.voice_tune_strength.set_visible(has_wave_fx);
        self.compressor.set_visible(has_wave_fx);
        self.low_z
            .set_visible(selected.is_some_and(|unit| unit.id.profile.profile().has_low_z()));
        if high_power_mode {
            self.low_z.set_title("High Power Mode");
            self.low_z
                .set_subtitle("For high-impedance or less sensitive headphones");
        } else {
            self.low_z.set_title("Low Impedance");
            self.low_z.set_subtitle("For low impedance headphones");
        }
        let has_monitor = selected.is_some_and(|unit| unit.id.profile.profile().has_monitor_mix());
        self.monitor.set_visible(has_monitor);

        self.gain_lock.set_active(snapshot.preferences.gain_locked);
        if self.interaction.snapshot.borrow().preferences.gain_locked
            != snapshot.preferences.gain_locked
        {
            let name = if snapshot.preferences.gain_locked {
                "changes-prevent-symbolic"
            } else {
                "changes-allow-symbolic"
            };
            self.gain_lock.set_child(Some(&self.icons.image(name, 16)));
        }
        self.gain_lock
            .set_tooltip_text(Some(if snapshot.preferences.gain_locked {
                "Gain locked — click to unlock"
            } else {
                "Lock gain"
            }));
        self.gain_lock
            .set_sensitive(accepting && selected.is_some());
        self.render_unit(selected, &snapshot);

        self.autostart.set_active(snapshot.autostart);
        self.autostart.set_sensitive(accepting);
        self.hidden_autostart.set_active(snapshot.hidden_autostart);
        self.hidden_autostart
            .set_sensitive(accepting && snapshot.autostart);
        self.tray_color.set_sensitive(accepting);
        // Artwork availability must never select or persist a different preference.
        self.tray_color
            .set_selected(match snapshot.preferences.tray_icon_color.as_str() {
                "white" => 0,
                "black" => 1,
                _ => gtk::INVALID_LIST_POSITION,
            });
        *self.interaction.snapshot.borrow_mut() = snapshot;
        self.interaction.updating.set(false);
    }

    fn render_unit(&self, unit: Option<&UnitSnapshot>, snapshot: &AppSnapshot) {
        let state = unit.and_then(|unit| unit.state.known());
        let profile = unit.map(|unit| unit.id.profile.profile());
        let profile_id = unit.map(|unit| unit.id.profile);
        let high_power_mode = profile
            .is_some_and(|profile| profile.id == openwave_core::profiles::ProfileId::WaveXlrMk2);
        let mut gain = state.map(|state| state.gain_raw);
        let mut headphone = state.map(|state| state.hp_volume_db);
        let mut phantom = state.and_then(|state| state.phantom);
        let mut low_z = state
            .and_then(|state| state.low_impedance)
            .zip(profile_id)
            .map(|(enabled, profile)| map_headphone_mode(profile, enabled));
        let mut low_cut = state.and_then(|state| state.low_cut);
        let mut expander = state.and_then(|state| state.expander);
        let mut voice_tune = state.and_then(|state| state.voice_tune);
        let mut voice_tune_strength = state.and_then(|state| state.voice_tune_strength);
        let mut hardware_clipguard = state.and_then(|state| state.hardware_clipguard);
        let mut hardware_gain_lock = state.and_then(|state| state.hardware_gain_lock);
        let mut hardware_dynamics = state.and_then(|state| state.hardware_dynamics.clone());
        let mut hardware_eq = state.and_then(|state| state.hardware_eq);
        let mut hardware_led = state
            .and_then(|state| state.hardware_led.as_ref())
            .and_then(|observation| observation.known())
            .cloned();
        let mut compressor = state.and_then(|state| state.compressor);
        let mut monitor = state.and_then(|state| state.monitor_mix);
        if let Some(intents) = unit.and_then(|unit| snapshot.unit_intents.get(&unit.id)) {
            for intent in intents {
                match *intent {
                    DeviceSetting::GainRaw(value)
                    | DeviceSetting::CalibrationGain { gain_db: value, .. } => gain = Some(value),
                    DeviceSetting::HeadphoneDb(value) => headphone = Some(value),
                    DeviceSetting::Phantom(value) => phantom = Some(value),
                    DeviceSetting::LowImpedance(value) => {
                        low_z = profile_id.map(|profile| map_headphone_mode(profile, value))
                    }
                    DeviceSetting::LowCut(value) => low_cut = Some(value),
                    DeviceSetting::Expander(value) => expander = Some(value),
                    DeviceSetting::VoiceTune(value) => voice_tune = Some(value),
                    DeviceSetting::CalibrationEq {
                        equalizer,
                        low_cut: value,
                        ..
                    } => {
                        if hardware_eq.is_some() {
                            hardware_eq = Some(equalizer);
                            low_cut = low_cut.map(|_| value);
                        }
                    }
                    DeviceSetting::CalibrationDynamics { settings, .. } => {
                        if hardware_dynamics.is_some() {
                            hardware_dynamics = Some(settings.dynamics());
                            expander = expander.map(|_| true);
                            compressor = compressor.map(|_| true);
                        }
                    }
                    DeviceSetting::HardwareDsp(parameter, value) => {
                        if let Some(dynamics) = hardware_dynamics.as_mut() {
                            dynamics.insert(parameter, value);
                        }
                    }
                    DeviceSetting::VoiceTuneStrength(value) => voice_tune_strength = Some(value),
                    DeviceSetting::HardwareClipGuard(value) => hardware_clipguard = Some(value),
                    DeviceSetting::HardwareGainLock(value) => hardware_gain_lock = Some(value),
                    DeviceSetting::Compressor(value) => compressor = Some(value),
                    DeviceSetting::MonitorMix(value) => monitor = Some(value),
                    DeviceSetting::Mute(_) => {}
                    DeviceSetting::HardwareLed(change) => {
                        if let Some(led) = hardware_led.as_mut() {
                            let _ = led.apply(&[change]);
                        }
                    }
                    DeviceSetting::HardwareEqEnabled(enabled) => {
                        if let Some(eq) = hardware_eq.as_mut() {
                            eq.enabled = enabled;
                        }
                    }
                    DeviceSetting::HardwareEqBand(index, band) => {
                        if let Some(eq) = hardware_eq.as_mut() {
                            if let Some(target) = eq.bands.get_mut(usize::from(index)) {
                                *target = band;
                            }
                        }
                    }
                }
            }
        }
        let muted = unit.and_then(UnitSnapshot::effective_mute);
        self.hardware_eq
            .render(unit.and_then(|unit| hardware_eq.map(|eq| (unit.id, eq))));
        self.hardware_led.render(
            unit.is_some_and(|u| {
                openwave_core::hardware_status::supported(u.id.profile, &u.info.firmware)
            }),
            unit.and_then(|u| hardware_led.map(|led| (u.id, led))),
        );
        self.mute.set_sensitive(muted.is_some());
        self.mute.set_active(muted.unwrap_or(false));
        if let Some(profile) = profile {
            let gain = self.gain.widget().adjustment();
            gain.set_upper(f64::from(profile.gain_max));
            gain.set_step_increment((f64::from(profile.gain_scale) / 4.0).max(1.0));
            gain.set_page_increment(f64::from(profile.gain_scale) * 2.0);
            let headphone = self.headphone.widget().adjustment();
            headphone.set_lower(profile.hp_min_db());
            headphone.set_step_increment(if profile.legacy.is_none() { 0.25 } else { 0.5 });
            if profile.has_monitor_mix() {
                let monitor = self.monitor.widget().adjustment();
                monitor.set_upper(f64::from(profile.mix_max));
                monitor.set_step_increment((f64::from(profile.mix_max) / 100.0).max(1.0));
                monitor.set_page_increment(f64::from(profile.mix_max) * 0.08);
            }
        }
        self.gain.render(
            unit.and_then(|unit| gain.map(|raw| (unit.id, f64::from(raw)))),
            !snapshot.preferences.gain_locked,
        );
        self.headphone.render(
            unit.and_then(|unit| headphone.map(|db| (unit.id, db))),
            true,
        );
        self.phantom.set_sensitive(phantom.is_some());
        self.phantom.set_active(phantom.unwrap_or(false));
        self.low_z.set_sensitive(low_z.is_some());
        self.low_z.set_active(low_z.unwrap_or(false));
        self.low_cut.set_sensitive(low_cut.is_some());
        self.low_cut.set_active(low_cut.unwrap_or(false));
        self.expander.set_sensitive(expander.is_some());
        self.expander.set_active(expander.unwrap_or(false));
        self.voice_tune.set_sensitive(voice_tune.is_some());
        self.voice_tune.set_active(voice_tune.unwrap_or(false));
        self.hardware_clipguard
            .set_sensitive(hardware_clipguard.is_some());
        self.hardware_clipguard
            .set_active(hardware_clipguard.unwrap_or(false));
        self.hardware_gain_lock
            .set_sensitive(hardware_gain_lock.is_some());
        self.hardware_gain_lock
            .set_active(hardware_gain_lock.unwrap_or(false));
        self.voice_tune_strength.render(
            unit.and_then(|unit| voice_tune_strength.map(|value| (unit.id, f64::from(value)))),
            voice_tune == Some(true),
        );
        self.compressor.set_sensitive(compressor.is_some());
        for (parameter, slider) in &self.hardware_dynamics {
            slider.render(
                unit.and_then(|unit| {
                    hardware_dynamics
                        .as_ref()?
                        .get(parameter)
                        .map(|value| (unit.id, *value))
                }),
                true,
            );
        }
        self.compressor.set_active(compressor.unwrap_or(false));
        self.monitor.render(
            unit.and_then(|unit| monitor.map(|raw| (unit.id, f64::from(raw)))),
            true,
        );
        self.knob_row.set_visible(profile.is_some_and(|profile| {
            profile.legacy.is_some() || profile.id == openwave_core::profiles::ProfileId::WaveXlrMk2
        }));
        self.knob
            .set_label(match state.map(|state| state.knob_mode) {
                Some(KnobMode::Gain) => "Gain",
                Some(KnobMode::Headphones) => "Headphones",
                Some(KnobMode::MonitorMix) => "Monitor Mix",
                Some(KnobMode::None)
                    if profile.is_some_and(|p| {
                        p.id == openwave_core::profiles::ProfileId::WaveXlrMk2
                    }) =>
                {
                    "Mode set on device"
                }
                Some(KnobMode::None) | None => "—",
            });
        self.firmware
            .set_label(unit.map_or("—", |unit| nonempty(&unit.info.firmware)));
        self.hardware_status.set_visible(unit.is_some_and(|unit| {
            openwave_core::hardware_status::supported(unit.id.profile, &unit.info.firmware)
        }));
        self.hardware_meters
            .render(self.hardware_status.is_visible(), state);
        let observation = state.and_then(|state| state.hardware_status.as_ref());
        let missing = if state.is_some() && observation.is_none() {
            "Reading…"
        } else {
            "Unavailable"
        };
        let reading = observation.and_then(|value| value.known());
        let connected = |value| if value { "Connected" } else { "Not connected" };
        self.status_microphone
            .set_label(reading.map_or(missing, |s| connected(s.microphone_connected)));
        self.status_headphones
            .set_label(reading.map_or(missing, |s| connected(s.headphones_connected)));
        self.status_rate.set_label(&reading.map_or_else(
            || missing.to_owned(),
            |s| format!("{} Hz", s.sample_rate_hz),
        ));
        self.status_storage.set_label(reading.map_or(missing, |s| {
            if s.storing_settings {
                "Saving…"
            } else {
                "Idle"
            }
        }));
        self.hardware_status.set_subtitle(match observation {
            Some(openwave_core::model::Observation::Unknown(_)) => {
                "Status unavailable; controls remain available"
            }
            _ => "",
        });
        self.hardware_status.set_tooltip_text(match observation {
            Some(openwave_core::model::Observation::Unknown(error)) => Some(error.message.as_str()),
            _ => None,
        });
        self.api
            .set_label(unit.map_or("—", |unit| nonempty(&unit.info.api)));
        self.serial
            .set_label(unit.map_or("—", |unit| nonempty(&unit.info.serial)));
    }

    pub fn focus_settings(&self) {
        // The application reveals its existing split sidebar before this idle runs.
        let row = self.tray_color.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(row) = row.upgrade() {
                row.grab_focus();
            }
        });
    }
}

fn nonempty(value: &str) -> &str {
    if value.is_empty() { "—" } else { value }
}

fn format_gain(raw: u16, scale: u16) -> String {
    if scale == 0 {
        return format!("0x{raw:04X}");
    }
    let value = format!("{:.2}", f64::from(raw) / f64::from(scale));
    format!("{} dB", value.trim_end_matches('0').trim_end_matches('.'))
}

fn info_row(expander: &adw::ExpanderRow, title: &str) -> gtk::Label {
    let (row, label) = value_row(title, 0);
    label.remove_css_class("monospace");
    label.add_css_class("dim-label");
    label.set_selectable(true);
    label.set_wrap(true);
    label.set_max_width_chars(22);
    expander.add_row(&row);
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants, icons, unit};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn calibration_dynamics_intent_projects_and_clears_without_emitting_edits() {
        use openwave_core::{
            calibration::{Mk2DynamicsReference, Mk2DynamicsSettings, propose_mk2_dynamics},
            model::Observation,
            profiles::ProfileId,
            protocol::ConfigBuffer,
        };
        adw::init().unwrap();
        let mut mk2 = unit("MK2", 1, 0.0);
        mk2.id.profile = ProfileId::WaveXlrMk2;
        mk2.info.firmware = "1.0.15".into();
        let mut state =
            ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6])
                .unwrap()
                .with_firmware("1.0.15")
                .state();
        let original = propose_mk2_dynamics(&[-70.0; 180], &[-25.0; 300]).unwrap();
        state.hardware_dynamics = Some(original.parameters.clone());
        state.expander = Some(false);
        state.compressor = Some(false);
        let reference = Mk2DynamicsReference::from_state(&state).unwrap();
        mk2.state = Observation::Known(state);
        let proposed = propose_mk2_dynamics(&[-60.0; 180], &[-15.0; 300]).unwrap();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        let sidebar = Sidebar::new(
            icons(),
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let mut snapshot = AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(mk2.id),
            units: vec![mk2.clone()].into(),
            ..Default::default()
        };
        sidebar.render(Arc::new(snapshot.clone()));
        Arc::make_mut(&mut snapshot.unit_intents).insert(
            mk2.id,
            vec![DeviceSetting::CalibrationDynamics {
                reference,
                settings: Mk2DynamicsSettings::from_dynamics(&proposed.parameters).unwrap(),
            }],
        );
        sidebar.render(Arc::new(snapshot.clone()));
        assert!(sidebar.expander.is_active() && sidebar.compressor.is_active());
        for (parameter, slider) in &sidebar.hardware_dynamics {
            assert_eq!(slider.widget().value(), proposed.parameters[parameter]);
        }
        Arc::make_mut(&mut snapshot.unit_intents).clear();
        sidebar.render(Arc::new(snapshot));
        assert!(!sidebar.expander.is_active() && !sidebar.compressor.is_active());
        for (parameter, slider) in &sidebar.hardware_dynamics {
            assert_eq!(slider.widget().value(), original.parameters[parameter]);
        }
        assert!(
            commands.borrow().is_empty(),
            "rendering must not issue device writes"
        );
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn mk2_status_renders_errors_and_disconnect_without_writes() {
        use openwave_core::{
            hardware_status::Status,
            model::{Observation, OperationError},
            profiles::ProfileId,
            protocol::ConfigBuffer,
        };
        adw::init().unwrap();
        let mut mk2 = unit("MK2", 1, 0.0);
        mk2.id.profile = ProfileId::WaveXlrMk2;
        mk2.info.firmware = "1.0.15".into();
        let mut state =
            ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6])
                .unwrap()
                .with_firmware("1.0.15")
                .state();
        state.hardware_status = Some(Observation::Known(Status {
            microphone_connected: true,
            headphones_connected: false,
            sample_rate_hz: 48000,
            storing_settings: true,
            microphone_detection_raw: 60,
        }));
        mk2.state = Observation::Known(state.clone());
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        let sidebar = Sidebar::new(
            icons(),
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let render = |unit: UnitSnapshot| {
            sidebar.render(Arc::new(AppSnapshot {
                lifecycle: Lifecycle::Running,
                selected_unit: Some(unit.id),
                units: vec![unit].into(),
                ..Default::default()
            }))
        };
        render(mk2.clone());
        assert!(sidebar.hardware_status.is_visible());
        assert!(sidebar.hardware_meters.row.is_visible());
        assert_eq!(sidebar.status_microphone.label(), "Connected");
        assert_eq!(sidebar.status_headphones.label(), "Not connected");
        assert_eq!(sidebar.status_rate.label(), "48000 Hz");
        assert_eq!(sidebar.status_storage.label(), "Saving…");
        let window = adw::Window::builder()
            .default_width(460)
            .default_height(900)
            .content(&sidebar.widget)
            .build();
        sidebar.hardware_status.set_expanded(true);
        window.present();
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                let adjustment = sidebar.widget.vadjustment();
                adjustment.set_value(adjustment.upper());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/mk2-status.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        state.hardware_status = Some(Observation::Unknown(OperationError::unavailable(
            "status read failed",
        )));
        mk2.state = Observation::Known(state);
        render(mk2.clone());
        assert_eq!(sidebar.status_microphone.label(), "Unavailable");
        assert_eq!(sidebar.status_rate.label(), "Unavailable");
        assert!(sidebar.mute.is_sensitive());
        mk2.info.firmware = "1.0.14".into();
        render(mk2);
        assert!(!sidebar.hardware_status.is_visible());
        assert!(!sidebar.hardware_meters.row.is_visible());
        sidebar.render(Arc::new(AppSnapshot::default()));
        assert!(!sidebar.hardware_status.is_visible());
        assert!(!sidebar.hardware_meters.row.is_visible());
        assert_eq!(sidebar.status_microphone.label(), "Unavailable");
        assert!(commands.borrow().is_empty());
        window.close();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn mk2_device_gain_lock_renders_without_writes_and_targets_the_selected_unit() {
        use openwave_core::{model::Observation, profiles::ProfileId, protocol::ConfigBuffer};
        adw::init().unwrap();
        let mut mk2 = unit("MK2", 1, 0.0);
        mk2.id.profile = ProfileId::WaveXlrMk2;
        let config =
            ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6]).unwrap();
        mk2.state = Observation::Known(config.clone().with_firmware("1.0.15").state());
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        let sidebar = Sidebar::new(
            icons(),
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        sidebar.render(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(mk2.id),
            units: vec![mk2.clone()].into(),
            ..Default::default()
        }));
        assert!(commands.borrow().is_empty());
        assert!(sidebar.hardware_gain_lock.is_sensitive());
        sidebar.hardware_gain_lock.set_active(true);
        assert!(
            matches!(&commands.borrow()[0], AppCommand::SetDeviceSetting {
            unit, setting: DeviceSetting::HardwareGainLock(true), ..
        } if *unit == mk2.id)
        );
        assert_eq!(commands.borrow().len(), 1);
        mk2.state = Observation::Known(config.with_firmware("1.0.14").state());
        sidebar.render(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(mk2.id),
            units: vec![mk2].into(),
            ..Default::default()
        }));
        assert!(!sidebar.hardware_gain_lock.is_sensitive());
        assert_eq!(
            commands.borrow().len(),
            1,
            "refresh must not clear an unknown device bit"
        );
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn new_gestures_never_target_previous_unit() {
        adw::init().expect("private GTK display");
        let a = unit("A", 1, -24.0);
        let b = unit("B", 2, -12.0);
        let rig = Rig::new(serde_json::json!({}), vec![a.clone(), b.clone()]);
        let sidebar = Sidebar::new(icons(), rig.submitter());
        let initial = rig.snapshot();
        assert_eq!(initial.selected_unit, Some(a.id));
        sidebar.render(initial.clone());
        assert!(sidebar.headphone.widget().is_sensitive() && sidebar.mute.is_sensitive());
        sidebar.selector.set_selected(1);
        // A stale render cannot re-enable controls with A's values while B is pending.
        sidebar.render(initial);
        assert_eq!(sidebar.selector.selected(), 1);
        assert!(!sidebar.headphone.widget().is_sensitive() && !sidebar.mute.is_sensitive());
        rig.finish_submissions();
        let selected = rig.snapshot();
        sidebar.render(selected.clone());
        assert!(sidebar.headphone.widget().is_sensitive() && sidebar.mute.is_sensitive());
        assert_eq!(sidebar.headphone.widget().value(), -12.0);
        sidebar.headphone.widget().set_value(-18.0);
        sidebar.render(selected);
        assert_eq!(sidebar.headphone.widget().value(), -18.0);
        assert!(
            descendants::<gtk::Label>(&sidebar.headphone.value_row)
                .iter()
                .any(|label| label.text() == "-18.0 dB")
        );
        sidebar.mute.set_active(true);
        rig.finish_submissions();
        let units = rig.device_states();
        let state = |id| {
            units
                .iter()
                .find(|unit| unit.id == id)
                .unwrap()
                .state
                .known()
                .unwrap()
        };
        assert_eq!(state(a.id).hp_volume_db, -24.0);
        assert!(!state(a.id).muted);
        assert_eq!(state(b.id).hp_volume_db, -18.0);
        assert!(state(b.id).muted);
        assert_eq!(rig.submitted_targets(), vec![b.id, b.id]);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn dock_controls_use_native_ranges_and_hide_the_absent_knob() {
        use openwave_core::{model::Observation, profiles::ProfileId, protocol::ConfigBuffer};
        adw::init().expect("private GTK display");
        let mut dock = unit("DOCK", 1, 0.0);
        dock.id.profile = ProfileId::XlrDockMk2;
        dock.state = Observation::Known(
            ConfigBuffer::decode_dock(&[0; 38], &[240, 0], &[100, 0, 0, 0, 0, 0])
                .unwrap()
                .state(),
        );
        let sidebar = Sidebar::new(icons(), Rc::new(|_| {}));
        sidebar.render(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(dock.id),
            units: vec![dock].into(),
            ..Default::default()
        }));
        assert_eq!(sidebar.gain.widget().adjustment().upper(), 80.0);
        assert_eq!(sidebar.gain.widget().adjustment().step_increment(), 1.0);
        assert_eq!(sidebar.headphone.widget().adjustment().lower(), -60.0);
        assert_eq!(sidebar.headphone.widget().value(), -60.0);
        sidebar.headphone.widget().set_value(-12.25);
        assert!(
            descendants::<gtk::Label>(&sidebar.headphone.value_row)
                .iter()
                .any(|label| label.text() == "-12.25 dB")
        );
        assert_eq!(sidebar.monitor.widget().adjustment().upper(), 200.0);
        assert!(
            descendants::<gtk::Label>(&sidebar.monitor.value_row)
                .iter()
                .any(|label| label.text() == "50%")
        );
        assert!(!sidebar.knob_row.is_visible());
        let legacy = unit("LEGACY", 2, -90.0);
        sidebar.render(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(legacy.id),
            units: vec![legacy].into(),
            ..Default::default()
        }));
        assert_eq!(sidebar.gain.widget().adjustment().step_increment(), 64.0);
        assert_eq!(sidebar.headphone.widget().adjustment().lower(), -128.0);
        assert_eq!(sidebar.headphone.widget().value(), -90.0);
        assert!(sidebar.knob_row.is_visible());
    }
}

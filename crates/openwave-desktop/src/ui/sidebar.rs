use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::{
    effects::{capture_channels, validate_raw_node},
    hardware_dsp::DspParameter,
    model::{
        AppSnapshot, AppearancePreference, DeviceSetting, LanguagePreference, Lifecycle,
        NodeIdentity, PreferencesEdit, Source, SourceKind, UnitId, UnitSnapshot,
    },
    protocol::{ConnectedIdentity, KnobMode, device_for_capture},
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
    /// Wave Link's hardware effects section (expander, compressor, Voice Tune).
    effects: adw::PreferencesGroup,
    headphones: adw::PreferencesGroup,
    /// Wave Link's self-monitoring section (Mic/PC mix and its options).
    monitoring: adw::PreferencesGroup,
    /// Wave Link's general section (dial function).
    general: adw::PreferencesGroup,
    mute: adw::SwitchRow,
    gain: DeviceSlider,
    gain_lock: gtk::ToggleButton,
    calibration_row: adw::ActionRow,
    calibrate: gtk::Button,
    phantom: adw::SwitchRow,
    low_cut: adw::SwitchRow,
    expander: adw::SwitchRow,
    voice_tune: adw::SwitchRow,
    voice_tune_strength: DeviceSlider,
    hardware_clipguard: adw::SwitchRow,
    hardware_gain_lock: adw::SwitchRow,
    hardware_dynamics: Vec<(DspParameter, DeviceSlider)>,
    /// Collapsible parameter rows under the expander and compressor switches.
    dynamics_details: [adw::ExpanderRow; 2],
    hardware_eq: HardwareEq,
    compressor: adw::SwitchRow,
    knob: gtk::Label,
    knob_row: adw::ActionRow,
    headphone: DeviceSlider,
    low_z: adw::SwitchRow,
    headphone_mute: adw::SwitchRow,
    monitor: DeviceSlider,
    monitor_linear: adw::SwitchRow,
    monitor_effects: adw::SwitchRow,
    autostart: adw::SwitchRow,
    hidden_autostart: adw::SwitchRow,
    tray_color: adw::ComboRow,
    lock_output: Rc<DefaultLockRow>,
    lock_input: Rc<DefaultLockRow>,
    language: adw::ComboRow,
    appearance: adw::ComboRow,
    info: adw::ExpanderRow,
    hardware_status: adw::ExpanderRow,
    hardware_meters: HardwareMeters,
    hardware_led: HardwareLed,
    status_microphone: gtk::Label,
    status_headphones: gtk::Label,
    status_rate: gtk::Label,
    status_storage: gtk::Label,
    status_capture_tap: gtk::Label,
    firmware: gtk::Label,
    api: gtk::Label,
    serial: gtk::Label,
}

/// Wave Link's "lock default device" choice for one direction: the first
/// entry unlocks, the rest are hardware node names.
struct DefaultLockRow {
    row: adw::ComboRow,
    model: gtk::StringList,
    entries: RefCell<Vec<Option<String>>>,
}

impl DefaultLockRow {
    fn new(title: &str, subtitle: &str) -> Rc<Self> {
        let model = gtk::StringList::new(&[&tr("settings-default-lock-off")]);
        let row = adw::ComboRow::builder()
            .title(title)
            .subtitle(subtitle)
            .model(&model)
            .build();
        Rc::new(Self {
            row,
            model,
            entries: RefCell::new(vec![None]),
        })
    }

    fn selected_entry(&self) -> Option<Option<String>> {
        let index = usize::try_from(self.row.selected()).ok()?;
        self.entries.borrow().get(index).cloned()
    }

    /// Lists `devices` (node name, label) and selects `locked`, keeping a
    /// locked device that is currently disconnected in the list.
    fn render(&self, devices: Vec<(String, String)>, locked: Option<&str>) {
        let mut entries = vec![None];
        let mut labels = vec![tr("settings-default-lock-off")];
        for (node, label) in devices {
            if entries.iter().flatten().any(|known| *known == node) {
                continue;
            }
            entries.push(Some(node));
            labels.push(label);
        }
        if let Some(locked) = locked
            && !entries.iter().flatten().any(|known| known == locked)
        {
            entries.push(Some(locked.to_owned()));
            labels.push(tr_args(
                "settings-default-lock-missing",
                &[("device", locked)],
            ));
        }
        if *self.entries.borrow() != entries {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            self.model.splice(0, self.model.n_items(), &labels);
            *self.entries.borrow_mut() = entries;
        }
        let selected = self
            .entries
            .borrow()
            .iter()
            .position(|entry| entry.as_deref() == locked)
            .unwrap_or(0);
        self.row.set_selected(selected as u32);
    }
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

const CALIBRATION_UNAVAILABLE: &str = "device-calibrate-unavailable";

fn calibration_source(
    snapshot: &AppSnapshot,
    unit_id: UnitId,
) -> Result<(&Source, &NodeIdentity), &'static str> {
    let unit = snapshot
        .units
        .iter()
        .find(|unit| unit.id == unit_id)
        .ok_or(CALIBRATION_UNAVAILABLE)?;
    if !openwave_core::hardware_status::supported(unit.id.profile, &unit.info.firmware) {
        return Err(CALIBRATION_UNAVAILABLE);
    }
    let units: Vec<_> = snapshot
        .units
        .iter()
        .map(|unit| ConnectedIdentity {
            unit: unit.id,
            serial: &unit.info.serial,
            connected: true,
        })
        .collect();
    let mut matching = snapshot.desired.sources.values().filter_map(|source| {
        if source.kind != SourceKind::Device {
            return None;
        }
        let mut captures = snapshot
            .captures
            .iter()
            .filter(|capture| capture.node_name == source.node_name);
        let capture = captures.next()?;
        (captures.next().is_none()
            && capture
                .properties
                .get("device.serial")
                .and_then(serde_json::Value::as_str)
                .and_then(|serial| device_for_capture(serial, &units))
                == Some(unit_id))
        .then_some((source, capture))
    });
    let (source, capture) = matching.next().ok_or(CALIBRATION_UNAVAILABLE)?;
    if matching.next().is_some() {
        return Err(CALIBRATION_UNAVAILABLE);
    }

    let name = source.node_name.as_str();
    let serial = capture.properties.get("object.serial").and_then(|value| {
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_u64().map(|number| number.to_string()))
    });
    if validate_raw_node(name).is_err()
        || name == "auto"
        || name.starts_with("openwave_")
        || name.ends_with(".monitor")
        || capture_channels(capture.channels).is_err()
        || capture.identity.object_serial.is_empty()
        || serial.as_deref() != Some(capture.identity.object_serial.as_str())
    {
        return Err("device-calibrate-input-unavailable");
    }
    let state = unit
        .state
        .known()
        .ok_or("device-calibrate-state-unavailable")?;
    if state.muted {
        return Err("device-calibrate-muted");
    }
    Ok((source, &capture.identity))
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
        let selector = adw::ComboRow::builder()
            .title(tr("device-selector"))
            .build();
        selector_group.add(&selector);
        content.append(&selector_group);

        let microphone = adw::PreferencesGroup::builder()
            .title(tr("device-microphone"))
            .build();
        content.append(&microphone);
        let mute = adw::SwitchRow::builder()
            .title(tr("device-mute"))
            .subtitle(tr("device-mute-description"))
            .build();
        let gain = DeviceSlider::new(
            &tr("device-gain"),
            8,
            &tr("device-gain-accessible"),
            &gtk::Adjustment::new(0.0, 0.0, 0x5000 as f64, 0x40 as f64, 0x200 as f64, 0.0),
            |unit, value| format_gain(value as u16, unit.profile.profile().gain_scale),
        );
        let gain_lock = gtk::ToggleButton::builder()
            .valign(gtk::Align::Center)
            .tooltip_text(tr("device-gain-lock"))
            .build();
        gain_lock.set_child(Some(&icons.image("changes-allow-symbolic", 16)));
        gain_lock.add_css_class("flat");
        gain.value_row.add_suffix(&gain_lock);
        gain.add_to(&microphone);
        microphone.add(&mute);
        let calibration_row = adw::ActionRow::builder()
            .title(tr("device-calibrate-title"))
            .use_markup(false)
            .build();
        let calibrate = gtk::Button::builder()
            .label(tr("device-calibrate-open"))
            .valign(gtk::Align::Center)
            .build();
        calibration_row.add_suffix(&calibrate);
        calibration_row.set_activatable_widget(Some(&calibrate));
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            calibrate.connect_clicked(move |_| {
                let Some(unit) = interaction.selected() else {
                    return;
                };
                let target = calibration_source(&interaction.snapshot.borrow(), unit)
                    .map(|(source, capture)| (source.id.clone(), capture.clone()));
                if let Ok((source, capture)) = target {
                    submit(AppCommand::StartDeviceCalibration {
                        source,
                        unit,
                        capture,
                    });
                }
            });
        }
        let phantom = adw::SwitchRow::builder()
            .title(tr("device-phantom"))
            .subtitle(tr("device-phantom-description"))
            .build();
        let low_cut = adw::SwitchRow::builder()
            .title(tr("device-low-cut"))
            .subtitle(tr("device-low-cut-description"))
            .build();
        let effects = adw::PreferencesGroup::builder()
            .title(tr("device-hardware-effects"))
            .description(tr("device-hardware-effects-description"))
            .build();
        let expander = adw::SwitchRow::builder()
            .title(tr("device-expander"))
            .subtitle(tr("device-expander-description"))
            .build();
        effects.add(&expander);
        let voice_tune = adw::SwitchRow::builder()
            .title(tr("device-voice-tune"))
            .subtitle(tr("device-voice-tune-description"))
            .build();

        let hardware_clipguard = adw::SwitchRow::builder()
            .title(tr("device-clipguard"))
            .subtitle(tr("device-clipguard-description"))
            .build();
        let hardware_gain_lock = adw::SwitchRow::builder()
            .title(tr("device-hardware-lock"))
            .subtitle(tr("device-hardware-lock-description"))
            .build();
        // Wave Link order: gain, mute, Clipguard, low cut, phantom power,
        // gain lock, then the auto-gain wizard.
        microphone.add(&hardware_clipguard);
        microphone.add(&low_cut);
        microphone.add(&phantom);
        microphone.add(&hardware_gain_lock);
        microphone.add(&calibration_row);
        let compressor = adw::SwitchRow::builder()
            .title(tr("device-compressor"))
            .subtitle(tr("device-compressor-description"))
            .build();
        let expander_details = adw::ExpanderRow::builder()
            .title(tr("device-expander-settings"))
            .build();
        let compressor_details = adw::ExpanderRow::builder()
            .title(tr("device-compressor-settings"))
            .build();
        effects.add(&expander_details);
        effects.add(&compressor);
        effects.add(&compressor_details);
        let hardware_dynamics: Vec<_> = DspParameter::ALL
            .into_iter()
            .map(|parameter| {
                let (low, high, step) = parameter.bounds();
                let title = dsp_title(parameter);
                let slider = DeviceSlider::new(
                    &title,
                    8,
                    &title,
                    &gtk::Adjustment::new(low, low, high, step, step * 10.0, 0.0),
                    |_, value| format!("{value}"),
                );
                slider.value_row.set_subtitle(parameter.suffix());
                slider.add_to_expander(if parameter.is_compressor() {
                    &compressor_details
                } else {
                    &expander_details
                });
                (parameter, slider)
            })
            .collect();
        let voice_tune_strength = DeviceSlider::new(
            &tr("device-voice-strength"),
            8,
            &tr("device-voice-strength-accessible"),
            &gtk::Adjustment::new(0.0, 0.0, 100.0, 1.0, 10.0, 0.0),
            |_, value| format!("{value:.0}%"),
        );
        effects.add(&voice_tune);
        voice_tune_strength.add_to(&effects);
        let general = adw::PreferencesGroup::builder()
            .title(tr("device-general"))
            .build();
        let (knob_row, knob) = value_row(&tr("device-knob"), 0);
        knob_row.set_subtitle(&tr("device-knob-description"));
        knob.remove_css_class("monospace");
        knob.add_css_class("dim-label");
        general.add(&knob_row);

        let headphones = adw::PreferencesGroup::builder()
            .title(tr("device-headphones"))
            .build();
        let monitoring = adw::PreferencesGroup::builder()
            .title(tr("device-self-monitoring"))
            .description(tr("device-self-monitoring-description"))
            .build();
        let hardware_eq = HardwareEq::new(interaction.clone(), submit.clone());
        content.append(&effects);
        content.append(&hardware_eq.group);
        content.append(&headphones);
        content.append(&monitoring);
        content.append(&general);
        let hardware_led = HardwareLed::new(interaction.clone(), submit.clone());
        content.append(&hardware_led.group);
        let headphone = DeviceSlider::new(
            &tr("device-volume"),
            10,
            &tr("device-headphone-volume"),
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
            .title(tr("device-headphone-mode"))
            .subtitle(tr("device-headphone-mode-description"))
            .build();
        headphones.add(&low_z);
        let headphone_mute = adw::SwitchRow::builder()
            .title(tr("device-headphone-mute"))
            .subtitle(tr("device-headphone-mute-description"))
            .build();
        headphones.add(&headphone_mute);
        let monitor = DeviceSlider::new(
            &tr("device-monitor"),
            8,
            &tr("device-monitor-accessible"),
            &gtk::Adjustment::new(0.0, 0.0, 0x6400 as f64, 0x100 as f64, 0x800 as f64, 0.0),
            |unit, value| {
                // Naming both sides keeps the balance readable in either
                // direction; vendor-block devices store the microphone share.
                let profile = unit.profile.profile();
                let share = (value * 100.0 / f64::from(profile.mix_max))
                    .round()
                    .clamp(0.0, 100.0);
                let pc = if profile.monitor_raw_is_mic_share() {
                    100.0 - share
                } else {
                    share
                };
                tr_args(
                    "device-monitor-value",
                    &[
                        ("mic", &format!("{:.0}", 100.0 - pc)),
                        ("pc", &format!("{pc:.0}")),
                    ],
                )
            },
        );
        monitor
            .value_row
            .set_subtitle(&tr("device-monitor-description"));
        monitor.add_to(&monitoring);
        let monitor_linear = adw::SwitchRow::builder()
            .title(tr("device-monitor-linear"))
            .subtitle(tr("device-monitor-linear-description"))
            .build();
        monitoring.add(&monitor_linear);
        let monitor_effects = adw::SwitchRow::builder()
            .title(tr("device-monitor-effects"))
            .subtitle(tr("device-monitor-effects-description"))
            .build();
        monitoring.add(&monitor_effects);
        for (row, linear) in [(&monitor_linear, true), (&monitor_effects, false)] {
            let interaction = interaction.clone();
            let submit = submit.clone();
            row.connect_active_notify(move |row| {
                if interaction.updating.get() || !row.is_sensitive() {
                    return;
                }
                if let Some(unit) = interaction.selected() {
                    let setting = if linear {
                        DeviceSetting::MonitorLinear(row.is_active())
                    } else {
                        DeviceSetting::MonitorEffects(row.is_active())
                    };
                    submit(AppCommand::SetDeviceSetting {
                        unit,
                        setting,
                        timing: EditTiming::Immediate,
                    });
                }
            });
        }
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            let groups: Vec<_> = [&microphone, &effects, &headphones, &monitoring, &general]
                .into_iter()
                .map(|group| group.downgrade())
                .collect();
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
                    for group in groups.iter().filter_map(|group| group.upgrade()) {
                        group.set_sensitive(false);
                    }
                    submit(AppCommand::SelectUnit { unit: Some(unit) });
                }
            });
        }

        let settings = adw::PreferencesGroup::builder()
            .title(tr("settings-group"))
            .build();
        content.append(&settings);
        let appearance_names = gtk::StringList::new(&[
            &tr("settings-appearance-dark"),
            &tr("settings-appearance-system"),
            &tr("settings-appearance-light"),
        ]);
        let appearance = adw::ComboRow::builder()
            .title(tr("settings-appearance"))
            .model(&appearance_names)
            .build();
        appearance.set_widget_name("application-appearance");
        settings.add(&appearance);
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            appearance.connect_selected_notify(move |row| {
                if !interaction.accepting() {
                    return;
                }
                let choice = match row.selected() {
                    0 => AppearancePreference::Dark,
                    1 => AppearancePreference::System,
                    2 => AppearancePreference::Light,
                    _ => return,
                };
                submit(AppCommand::SetPreferences {
                    changes: PreferencesEdit {
                        appearance: Some(choice),
                        ..Default::default()
                    },
                });
            });
        }
        let autostart = adw::SwitchRow::builder()
            .title(tr("settings-autostart"))
            .subtitle(tr("settings-autostart-description"))
            .build();
        settings.add(&autostart);
        let hidden_autostart = adw::SwitchRow::builder()
            .title(tr("settings-hidden"))
            .subtitle(tr("settings-hidden-description"))
            .build();
        settings.add(&hidden_autostart);
        let colors = gtk::StringList::new(&[&tr("settings-white"), &tr("settings-black")]);
        let tray_color = adw::ComboRow::builder()
            .title(tr("settings-tray-color"))
            .subtitle(tr("settings-tray-color-description"))
            .model(&colors)
            .build();
        settings.add(&tray_color);
        let lock_output = DefaultLockRow::new(
            &tr("settings-default-lock-output"),
            &tr("settings-default-lock-output-description"),
        );
        lock_output.row.set_widget_name("default-output-lock");
        settings.add(&lock_output.row);
        let lock_input = DefaultLockRow::new(
            &tr("settings-default-lock-input"),
            &tr("settings-default-lock-input-description"),
        );
        lock_input.row.set_widget_name("default-input-lock");
        settings.add(&lock_input.row);
        for (lock, output) in [(&lock_output, true), (&lock_input, false)] {
            let interaction = interaction.clone();
            let submit = submit.clone();
            let weak = Rc::downgrade(lock);
            lock.row.connect_selected_notify(move |_| {
                if !interaction.accepting() {
                    return;
                }
                let Some(choice) = weak.upgrade().and_then(|lock| lock.selected_entry()) else {
                    return;
                };
                let mut changes = PreferencesEdit::default();
                if output {
                    changes.locked_default_output = Some(choice);
                } else {
                    changes.locked_default_input = Some(choice);
                }
                submit(AppCommand::SetPreferences { changes });
            });
        }
        let language_names =
            gtk::StringList::new(&[&tr("settings-language-system"), "English", "Deutsch"]);
        let language = adw::ComboRow::builder()
            .title(tr("settings-language"))
            .subtitle(tr("settings-language-description"))
            .model(&language_names)
            .build();
        language.set_widget_name("application-language");
        settings.add(&language);
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            language.connect_selected_notify(move |row| {
                if !interaction.accepting() {
                    return;
                }
                let choice = match row.selected() {
                    0 => LanguagePreference::System,
                    1 => LanguagePreference::English,
                    2 => LanguagePreference::German,
                    _ => return,
                };
                if choice == interaction.snapshot.borrow().preferences.language {
                    return;
                }
                submit(AppCommand::SetPreferences {
                    changes: PreferencesEdit {
                        language: Some(choice),
                        ..Default::default()
                    },
                });
            });
        }

        let info_group = adw::PreferencesGroup::new();
        content.append(&info_group);
        let info = adw::ExpanderRow::builder().title(tr("device-info")).build();
        info_group.add(&info);
        let hardware_status = adw::ExpanderRow::builder()
            .title(tr("device-status"))
            .build();
        info_group.add(&hardware_status);
        let hardware_meters = HardwareMeters::new();
        info_group.add(&hardware_meters.row);
        let status_microphone = info_row(&hardware_status, &tr("device-microphone"));
        let status_headphones = info_row(&hardware_status, &tr("device-headphones"));
        let status_rate = info_row(&hardware_status, &tr("device-sample-rate"));
        let status_storage = info_row(&hardware_status, &tr("device-settings-storage"));
        let status_capture_tap = info_row(&hardware_status, &tr("device-capture-signal"));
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
        let firmware = info_row(&info, &tr("device-firmware"));
        let api = info_row(&info, "API");
        let serial = info_row(&info, &tr("device-serial"));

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
            let submit = submit.clone();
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
                    submit(AppCommand::SetDeviceSetting {
                        unit,
                        setting: DeviceSetting::LowImpedance(row.is_active()),
                        timing: EditTiming::Immediate,
                    });
                }
            });
        }
        {
            let interaction = interaction.clone();
            let submit = submit.clone();
            headphone_mute.connect_active_notify(move |row| {
                if !row.is_sensitive() {
                    return;
                }
                if let Some(unit) = interaction.selected() {
                    submit(AppCommand::SetDeviceSetting {
                        unit,
                        setting: DeviceSetting::HeadphoneMute(row.is_active()),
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
            effects,
            headphones,
            monitoring,
            general,
            mute,
            gain,
            gain_lock,
            calibration_row,
            calibrate,
            phantom,
            low_cut,
            expander,
            voice_tune,
            voice_tune_strength,
            hardware_clipguard,
            hardware_gain_lock,
            hardware_dynamics,
            dynamics_details: [expander_details, compressor_details],
            hardware_eq,
            compressor,
            knob,
            knob_row,
            headphone,
            low_z,
            headphone_mute,
            monitor,
            monitor_linear,
            monitor_effects,
            autostart,
            hidden_autostart,
            tray_color,
            lock_output,
            lock_input,
            language,
            appearance,
            info,
            hardware_status,
            hardware_meters,
            hardware_led,
            status_microphone,
            status_headphones,
            status_rate,
            status_storage,
            status_capture_tap,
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
        for group in [&self.effects, &self.monitoring, &self.general] {
            group.set_sensitive(controls_ready && selected.is_some());
        }
        let supports_calibration = selected.is_some_and(|unit| {
            openwave_core::hardware_status::supported(unit.id.profile, &unit.info.firmware)
        });
        self.calibration_row.set_visible(supports_calibration);
        match selected
            .ok_or(CALIBRATION_UNAVAILABLE)
            .and_then(|unit| calibration_source(&snapshot, unit.id))
        {
            Ok((source, _)) => {
                self.calibration_row.set_subtitle(&tr_args(
                    "device-calibrate-channel",
                    &[("channel", source.name.as_str())],
                ));
                self.calibrate.set_sensitive(controls_ready);
            }
            Err(reason) => {
                self.calibration_row.set_subtitle(&tr(reason));
                self.calibrate.set_sensitive(false);
            }
        }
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
        for details in &self.dynamics_details {
            details.set_visible(has_wave_fx);
        }
        self.voice_tune_strength.set_visible(has_wave_fx);
        self.compressor.set_visible(has_wave_fx);
        self.effects.set_visible(has_wave_fx);
        self.low_z
            .set_visible(selected.is_some_and(|unit| unit.id.profile.profile().has_low_z()));
        if selected
            .is_some_and(|unit| unit.id.profile == openwave_core::profiles::ProfileId::WaveXlrMk2)
        {
            self.low_z.set_title(&tr("device-high-power"));
            self.low_z
                .set_subtitle(&tr("device-high-power-description"));
        } else {
            self.low_z.set_title(&tr("device-low-impedance"));
            self.low_z
                .set_subtitle(&tr("device-low-impedance-description"));
        }
        let has_monitor = selected.is_some_and(|unit| unit.id.profile.profile().has_monitor_mix());
        self.monitor.set_visible(has_monitor);
        self.monitoring.set_visible(has_monitor);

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
            .set_tooltip_text(Some(&tr(if snapshot.preferences.gain_locked {
                "device-gain-unlock"
            } else {
                "device-gain-lock-short"
            })));
        self.gain_lock
            .set_sensitive(accepting && selected.is_some());
        self.render_unit(selected, &snapshot);

        self.autostart.set_active(snapshot.autostart);
        self.autostart.set_sensitive(accepting);
        self.hidden_autostart.set_active(snapshot.hidden_autostart);
        self.hidden_autostart
            .set_sensitive(accepting && snapshot.autostart);
        self.tray_color.set_sensitive(accepting);
        let owned = |node: &str| node.starts_with("openwave_") || node.starts_with("openwave.");
        self.lock_output.render(
            snapshot
                .outputs
                .iter()
                .filter(|output| !owned(&output.node_name))
                .map(|output| (output.node_name.clone(), output.name.clone()))
                .collect(),
            snapshot.preferences.locked_default_output.as_deref(),
        );
        self.lock_input.render(
            snapshot
                .captures
                .iter()
                .filter(|capture| !owned(&capture.node_name))
                .map(|capture| (capture.node_name.clone(), capture.name.clone()))
                .collect(),
            snapshot.preferences.locked_default_input.as_deref(),
        );
        self.lock_output.row.set_sensitive(accepting);
        self.lock_input.row.set_sensitive(accepting);
        self.language.set_sensitive(accepting);
        self.appearance.set_sensitive(accepting);
        self.appearance
            .set_selected(match snapshot.preferences.appearance {
                AppearancePreference::Dark => 0,
                AppearancePreference::System => 1,
                AppearancePreference::Light => 2,
            });
        self.language
            .set_selected(match snapshot.preferences.language {
                LanguagePreference::System => 0,
                LanguagePreference::English => 1,
                LanguagePreference::German => 2,
            });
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
        let mut gain = state.map(|state| state.gain_raw);
        let mut headphone = state.map(|state| state.hp_volume_db);
        let mut phantom = state.and_then(|state| state.phantom);
        let mut low_z = state.and_then(|state| state.low_impedance);
        let mut headphone_mute = state.and_then(|state| state.headphone_muted);
        let mut monitor_linear = state.and_then(|state| state.monitor_linear);
        let mut monitor_effects = state.and_then(|state| state.monitor_effects);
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
                    // A remote request can be refused by the device's fresh lock read.
                    DeviceSetting::AdjustGainIfUnlocked(_) => {}
                    DeviceSetting::HeadphoneDb(value) => headphone = Some(value),
                    DeviceSetting::Phantom(value) => phantom = Some(value),
                    DeviceSetting::LowImpedance(value) => low_z = Some(value),
                    DeviceSetting::HeadphoneMute(value) => headphone_mute = Some(value),
                    DeviceSetting::MonitorLinear(value) => monitor_linear = Some(value),
                    DeviceSetting::MonitorEffects(value) => monitor_effects = Some(value),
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
        self.headphone_mute.set_visible(headphone_mute.is_some());
        self.headphone_mute.set_sensitive(headphone_mute.is_some());
        self.headphone_mute
            .set_active(headphone_mute.unwrap_or(false));
        for (row, value) in [
            (&self.monitor_linear, monitor_linear),
            (&self.monitor_effects, monitor_effects),
        ] {
            row.set_visible(value.is_some());
            row.set_sensitive(value.is_some());
            row.set_active(value.unwrap_or(false));
        }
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
        let has_knob = profile.is_some_and(|profile| {
            profile.legacy.is_some() || profile.id == openwave_core::profiles::ProfileId::WaveXlrMk2
        });
        self.knob_row.set_visible(has_knob);
        self.general.set_visible(has_knob);
        self.knob
            .set_label(&match state.map(|state| state.knob_mode) {
                Some(KnobMode::Gain) => tr("device-gain"),
                Some(KnobMode::Headphones) => tr("device-headphones"),
                Some(KnobMode::MonitorMix) => tr("device-monitor"),
                Some(KnobMode::None)
                    if profile.is_some_and(|p| {
                        p.id == openwave_core::profiles::ProfileId::WaveXlrMk2
                    }) =>
                {
                    tr("device-knob-controlled")
                }
                Some(KnobMode::None) | None => "—".into(),
            });
        self.firmware
            .set_label(unit.map_or("—", |unit| nonempty(&unit.info.firmware)));
        let hardware_observations_supported = unit.is_some_and(|unit| {
            openwave_core::hardware_status::supported(unit.id.profile, &unit.info.firmware)
        });
        self.hardware_status
            .set_visible(hardware_observations_supported);
        self.hardware_meters
            .render(hardware_observations_supported, state);
        let observation = state.and_then(|state| state.hardware_status.as_ref());
        self.status_capture_tap.set_label(
            &state
                .filter(|_| hardware_observations_supported)
                .and_then(|state| state.usb_capture_tap)
                .map_or_else(
                    || tr("device-unavailable"),
                    |tap| match tap {
                        openwave_core::capture_tap::CaptureTap::BeforeDsp => {
                            tr("device-tap-before")
                        }
                        openwave_core::capture_tap::CaptureTap::AfterDsp { selector } => {
                            tr_args("device-tap-after", &[("name", &selector.to_string())])
                        }
                        openwave_core::capture_tap::CaptureTap::Unknown => tr("device-tap-unknown"),
                    },
                ),
        );
        let missing = tr(if state.is_some() && observation.is_none() {
            "device-reading"
        } else {
            "device-unavailable"
        });
        let reading = observation.and_then(|value| value.known());
        let connected = |value| {
            tr(if value {
                "device-connected"
            } else {
                "device-not-connected"
            })
        };
        self.status_microphone.set_label(
            &reading.map_or_else(|| missing.clone(), |s| connected(s.microphone_connected)),
        );
        self.status_headphones.set_label(
            &reading.map_or_else(|| missing.clone(), |s| connected(s.headphones_connected)),
        );
        self.status_rate.set_label(&reading.map_or_else(
            || missing.to_owned(),
            |s| format!("{} Hz", s.sample_rate_hz),
        ));
        self.status_storage.set_label(&reading.map_or_else(
            || missing.clone(),
            |s| {
                if s.storing_settings {
                    tr("device-saving")
                } else {
                    tr("device-idle")
                }
            },
        ));
        self.hardware_status.set_subtitle(&match observation {
            Some(openwave_core::model::Observation::Unknown(_)) => tr("device-status-unavailable"),
            _ => String::new(),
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
        let row = self.appearance.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(row) = row.upgrade() {
                row.grab_focus();
            }
        });
    }

    pub(crate) fn language_has_focus(&self) -> bool {
        self.language
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus == self.language || focus.is_ancestor(&self.language))
    }

    pub(crate) fn restore_position(&self, vertical: f64, language_focused: bool) {
        let row = self.language.downgrade();
        let frames = Cell::new(0);
        // New translated rows need allocation before their adjustment has a range.
        self.widget.add_tick_callback(move |widget, _| {
            widget.vadjustment().set_value(vertical);
            if language_focused {
                if let Some(row) = row.upgrade() {
                    row.grab_focus();
                }
            }
            frames.set(frames.get() + 1);
            if frames.get() >= 2 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

pub(crate) fn dsp_title(parameter: DspParameter) -> String {
    tr(match parameter {
        DspParameter::ExpanderThreshold => "hardware-dsp-expander-threshold",
        DspParameter::ExpanderRatio => "hardware-dsp-expander-ratio",
        DspParameter::ExpanderAttack => "hardware-dsp-expander-attack",
        DspParameter::ExpanderRelease => "hardware-dsp-expander-release",
        DspParameter::ExpanderRange => "hardware-dsp-expander-range",
        DspParameter::CompressorThreshold => "hardware-dsp-compressor-threshold",
        DspParameter::CompressorRatio => "hardware-dsp-compressor-ratio",
        DspParameter::CompressorAttack => "hardware-dsp-compressor-attack",
        DspParameter::CompressorRelease => "hardware-dsp-compressor-release",
        DspParameter::CompressorMakeup => "hardware-dsp-compressor-makeup",
    })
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
    fn mk2_sections_follow_wave_link_device_page_order() {
        use openwave_core::{profiles::ProfileId, protocol::ConfigBuffer};
        adw::init().unwrap();
        let mut mk2 = unit("MK2", 1, 0.0);
        mk2.id.profile = ProfileId::WaveXlrMk2;
        mk2.info.firmware = "1.0.15".into();
        let state = ConfigBuffer::decode_vendor(
            ProfileId::WaveXlrMk2,
            &[0; 38],
            &[0x13, 0],
            &[0, 1, 2, 3, 2, 0],
        )
        .unwrap()
        .with_firmware("1.0.15")
        .state();
        mk2.state = openwave_core::model::Observation::Known(state);
        let sidebar = Sidebar::new(icons(), Rc::new(|_| {}));
        sidebar.render(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(mk2.id),
            units: vec![mk2].into(),
            ..Default::default()
        }));
        // descendants() walks siblings last-first; the groups are siblings.
        let titles: Vec<String> = descendants::<adw::PreferencesGroup>(&sidebar.widget)
            .into_iter()
            .rev()
            .filter(|group| group.get_visible() && !group.title().is_empty())
            .map(|group| group.title().to_string())
            .collect();
        let position = |title: &str| {
            titles
                .iter()
                .position(|candidate| candidate == title)
                .unwrap_or_else(|| panic!("{title} missing from {titles:?}"))
        };
        let order = [
            "Microphone",
            "Hardware Effects",
            "Headphones",
            "Self-Monitoring",
            "General",
            "Device lighting",
        ]
        .map(position);
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{titles:?}");
        // Self-monitoring holds the Mic/PC balance and both Wave Link options.
        assert!(sidebar.monitor_linear.get_visible() && sidebar.monitor_effects.get_visible());
        assert!(sidebar.monitor_effects.is_active() && !sidebar.monitor_linear.is_active());
        if let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") {
            let window = gtk::Window::builder()
                .default_width(420)
                .default_height(1100)
                .child(&sidebar.widget)
                .build();
            window.present();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // The sidebar scrolls; capture it page by page.
            let adjustment = sidebar.widget.vadjustment();
            let mut page = 0;
            loop {
                let paintable = gtk::WidgetPaintable::new(Some(&window));
                let snapshot = gtk::Snapshot::new();
                paintable.snapshot(&snapshot, window.width().into(), window.height().into());
                let node = snapshot.to_node().expect("render node");
                window
                    .renderer()
                    .expect("renderer")
                    .render_texture(&node, None)
                    .save_to_png(
                        std::path::Path::new(&directory).join(format!("sidebar-mk2-{page}.png")),
                    )
                    .unwrap();
                let next = adjustment.value() + adjustment.page_size();
                if next >= adjustment.upper() || page > 6 {
                    break;
                }
                adjustment.set_value(next);
                page += 1;
                let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
                while std::time::Instant::now() < until {
                    while context.pending() {
                        context.iteration(false);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }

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
        // Rendering while the sidebar is hidden must retain supported rows for
        // the next reveal, even if no new device snapshot arrives in between.
        sidebar.widget.set_visible(false);
        render(mk2.clone());
        assert!(sidebar.hardware_status.get_visible());
        assert!(sidebar.hardware_meters.row.get_visible());
        assert!(!sidebar.hardware_status.is_visible());
        assert!(!sidebar.hardware_meters.row.is_visible());
        assert_eq!(sidebar.status_microphone.label(), "Connected");
        assert_eq!(sidebar.status_headphones.label(), "Not connected");
        assert_eq!(sidebar.status_rate.label(), "48000 Hz");
        assert_eq!(sidebar.status_storage.label(), "Saving…");
        assert_eq!(
            sidebar.status_capture_tap.label(),
            "Before hardware DSP (selector 0)"
        );
        let window = adw::Window::builder()
            .default_width(460)
            .default_height(900)
            .content(&sidebar.widget)
            .build();
        sidebar.hardware_status.set_expanded(true);
        sidebar.widget.set_visible(true);
        window.present();
        assert!(sidebar.hardware_status.is_visible());
        assert!(sidebar.hardware_meters.row.is_visible());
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
        mk2.state = Observation::Known(state.clone());
        render(mk2.clone());
        assert_eq!(sidebar.status_microphone.label(), "Unavailable");
        assert_eq!(sidebar.status_rate.label(), "Unavailable");
        assert_eq!(
            sidebar.status_capture_tap.label(),
            "Before hardware DSP (selector 0)",
            "a failed independent status read must not discard a known capture selector"
        );
        assert!(sidebar.mute.is_sensitive());
        for (tap, label) in [
            (
                openwave_core::capture_tap::CaptureTap::AfterDsp { selector: 1 },
                "After hardware DSP (selector 1)",
            ),
            (
                openwave_core::capture_tap::CaptureTap::AfterDsp { selector: 2 },
                "After hardware DSP (selector 2)",
            ),
            (
                openwave_core::capture_tap::CaptureTap::Unknown,
                "Unknown (selector 3)",
            ),
        ] {
            state.usb_capture_tap = Some(tap);
            mk2.state = Observation::Known(state.clone());
            render(mk2.clone());
            assert_eq!(sidebar.status_capture_tap.label(), label);
        }
        mk2.info.firmware = "1.0.14".into();
        render(mk2);
        assert!(!sidebar.hardware_status.is_visible());
        assert!(!sidebar.hardware_meters.row.is_visible());
        assert_eq!(sidebar.status_capture_tap.label(), "Unavailable");
        sidebar.render(Arc::new(AppSnapshot::default()));
        assert!(!sidebar.hardware_status.is_visible());
        assert!(!sidebar.hardware_meters.row.is_visible());
        assert_eq!(sidebar.status_microphone.label(), "Unavailable");
        assert_eq!(sidebar.status_capture_tap.label(), "Unavailable");
        assert!(commands.borrow().is_empty());
        window.close();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn mk2_calibration_uses_the_selected_devices_unique_current_capture() {
        use openwave_core::{
            model::{CaptureSnapshot, NodeIdentity, Observation, OperationError, SourceId},
            profiles::ProfileId,
        };

        adw::init().unwrap();
        let mut a = unit("MK2-A", 1, 0.0);
        let mut b = unit("MK2-B", 2, 0.0);
        for unit in [&mut a, &mut b] {
            unit.id.profile = ProfileId::WaveXlrMk2;
            unit.info.firmware = "1.0.15".into();
            if let Observation::Known(state) = &mut unit.state {
                state.muted = false;
            }
        }
        let mut snapshot = AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(a.id),
            units: vec![a.clone(), b.clone()].into(),
            ..Default::default()
        };
        let first = SourceId::new("mic_a").unwrap();
        let second = SourceId::new("mic_b").unwrap();
        for (index, (id, name, capture_serial)) in [
            (&first, "First <mic> & talk", a.info.serial.clone()),
            (
                &second,
                "Second microphone",
                format!("Elgato_Elgato_Wave_XLR_MK.2_{}", b.info.serial),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut source = Source::new(name.into(), SourceKind::Device);
            source.id = id.clone();
            source.node_name = format!("alsa_input.fixture_{index}");
            let object_serial = (index + 200).to_string();
            Arc::make_mut(&mut snapshot.captures).push(CaptureSnapshot {
                identity: NodeIdentity {
                    server_cookie: 1,
                    object_serial: object_serial.clone(),
                },
                node_id: index as u32 + 20,
                node_name: source.node_name.clone(),
                name: name.into(),
                muted: Observation::Known(false),
                channels: Some(2),
                properties: serde_json::Map::from_iter([
                    ("device.serial".into(), capture_serial.into()),
                    ("object.serial".into(), object_serial.into()),
                ]),
            });
            Arc::make_mut(&mut snapshot.desired)
                .sources
                .insert(id.clone(), source);
        }
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        let sidebar = Sidebar::new(
            icons(),
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        sidebar.render(Arc::new(snapshot.clone()));
        assert!(sidebar.calibration_row.is_visible());
        assert!(sidebar.calibrate.is_sensitive() && sidebar.calibrate.is_focusable());
        assert!(
            sidebar
                .calibration_row
                .subtitle()
                .unwrap()
                .contains("First <mic> & talk")
        );
        assert!(commands.borrow().is_empty());
        sidebar.calibrate.emit_clicked();
        assert!(
            matches!(commands.borrow_mut().pop(), Some(AppCommand::StartDeviceCalibration { source, unit, capture })
                if source == first && unit == a.id && capture == snapshot.captures[0].identity)
        );

        sidebar.selector.set_selected(1);
        sidebar.calibrate.emit_clicked();
        assert!(
            matches!(commands.borrow_mut().pop(), Some(AppCommand::SelectUnit { unit: Some(id) }) if id == b.id)
        );
        assert!(commands.borrow().is_empty());
        snapshot.selected_unit = Some(b.id);
        sidebar.render(Arc::new(snapshot.clone()));
        sidebar.calibrate.emit_clicked();
        assert!(
            matches!(commands.borrow_mut().pop(), Some(AppCommand::StartDeviceCalibration { source, unit, capture })
                if source == second && unit == b.id && capture == snapshot.captures[1].identity)
        );

        let assert_unavailable = |shot, reason| {
            sidebar.render(Arc::new(shot));
            assert!(sidebar.calibration_row.is_visible());
            assert!(!sidebar.calibrate.is_sensitive());
            assert_eq!(sidebar.calibration_row.subtitle().unwrap(), tr(reason));
            sidebar.calibrate.emit_clicked();
            assert!(commands.borrow().is_empty());
        };

        let mut muted = snapshot.clone();
        let mut state = b.state.known().unwrap().clone();
        state.muted = true;
        Arc::make_mut(&mut muted.units)[1].state = Observation::Known(state);
        assert_unavailable(muted, "device-calibrate-muted");

        let mut unknown = snapshot.clone();
        Arc::make_mut(&mut unknown.units)[1].state =
            Observation::Unknown(OperationError::unavailable("fixture device read failed"));
        assert_unavailable(unknown, "device-calibrate-state-unavailable");

        let mut incompatible = snapshot.clone();
        Arc::make_mut(&mut incompatible.captures)[1].channels = Some(4);
        assert_unavailable(incompatible, "device-calibrate-input-unavailable");

        let mut stale = snapshot.clone();
        Arc::make_mut(&mut stale.captures)[1].identity.object_serial = "300".into();
        assert_unavailable(stale, "device-calibrate-input-unavailable");

        let mut processed = snapshot.clone();
        Arc::make_mut(&mut processed.desired)
            .sources
            .get_mut(&second)
            .unwrap()
            .node_name = "openwave_fixture".into();
        Arc::make_mut(&mut processed.captures)[1].node_name = "openwave_fixture".into();
        assert_unavailable(processed, "device-calibrate-input-unavailable");

        let mut ambiguous = snapshot.clone();
        let mut duplicate = snapshot.captures[1].clone();
        duplicate.node_id = 44;
        duplicate.identity.object_serial = "400".into();
        Arc::make_mut(&mut ambiguous.captures).push(duplicate);
        assert_unavailable(ambiguous, CALIBRATION_UNAVAILABLE);

        let replacement = &mut Arc::make_mut(&mut snapshot.captures)[1];
        replacement.identity.object_serial = "500".into();
        replacement
            .properties
            .insert("object.serial".into(), 500.into());
        replacement
            .properties
            .insert("device.serial".into(), a.info.serial.into());
        assert_unavailable(snapshot, CALIBRATION_UNAVAILABLE);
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
                .any(|label| label.text().replace(['\u{2068}', '\u{2069}'], "")
                    == "Mic 50 % · PC 50 %")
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

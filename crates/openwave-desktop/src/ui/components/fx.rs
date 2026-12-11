//! Per-channel effects panel, laid out like Wave Link's channel effects list:
//! one card per effect with its own on/off switch, expandable settings,
//! the channel's VST3 plugins below, then an "Add effect" entry point.
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use gtk::glib;
use openwave_core::{effects::FxSettings, plugins::PluginEntry};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// Requests on a channel's VST3 plugin entries.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PluginAction {
    Bypass { entry: String, bypassed: bool },
    Open { entry: String },
}

type Changed = Rc<dyn Fn(FxSettings)>;

pub(crate) struct FxControls {
    pub(crate) popover: gtk::Popover,
    /// "Add effect" opens the plugin chain editor.
    pub(crate) plugins: gtk::Button,
    value: Rc<RefCell<FxSettings>>,
    updating: Rc<Cell<bool>>,
    summary: gtk::Label,
    lowcut: gtk::Switch,
    lowcut_frequency: gtk::DropDown,
    lowcut_memory: Rc<Cell<u16>>,
    gate: gtk::Switch,
    comp: gtk::Switch,
    eq: gtk::Switch,
    clipguard: gtk::Switch,
    mono: gtk::Switch,
    scales: Vec<gtk::Scale>,
    delay: gtk::SpinButton,
    plugin_list: gtk::ListBox,
    plugin_keys: RefCell<Vec<(String, String, bool)>>,
    plugin_action: Rc<dyn Fn(PluginAction)>,
    plugin_count: Cell<usize>,
}

#[derive(Clone, Copy)]
enum Field {
    GateThresh,
    CompThresh,
    CompRatio,
    CompAttack,
    CompRelease,
    CompMakeup,
    EqLow,
    EqMid,
    EqHigh,
}

impl Field {
    fn get(self, settings: &FxSettings) -> f64 {
        match self {
            Self::GateThresh => settings.gate_thresh,
            Self::CompThresh => settings.comp_thresh,
            Self::CompRatio => settings.comp_ratio,
            Self::CompAttack => settings.comp_attack_ms,
            Self::CompRelease => settings.comp_release_ms,
            Self::CompMakeup => settings.comp_makeup_gain_db,
            Self::EqLow => settings.eq_low,
            Self::EqMid => settings.eq_mid,
            Self::EqHigh => settings.eq_high,
        }
    }

    fn set(self, settings: &mut FxSettings, value: f64) {
        match self {
            Self::GateThresh => settings.gate_thresh = value,
            Self::CompThresh => settings.comp_thresh = value,
            Self::CompRatio => settings.comp_ratio = value,
            Self::CompAttack => settings.comp_attack_ms = value,
            Self::CompRelease => settings.comp_release_ms = value,
            Self::CompMakeup => settings.comp_makeup_gain_db = value,
            Self::EqLow => settings.eq_low = value,
            Self::EqMid => settings.eq_mid = value,
            Self::EqHigh => settings.eq_high = value,
        }
    }

    /// (title, min, max, step, unit)
    fn spec(self) -> (&'static str, f64, f64, f64, &'static str) {
        match self {
            Self::GateThresh => ("fx-threshold", -70.0, -20.0, 1.0, "dB"),
            Self::CompThresh => ("fx-threshold", -30.0, 0.0, 1.0, "dB"),
            Self::CompRatio => ("fx-ratio", 1.0, 10.0, 0.5, ":1"),
            Self::CompAttack => ("fx-attack", 1.0, 200.0, 1.0, "ms"),
            Self::CompRelease => ("fx-release", 10.0, 1000.0, 10.0, "ms"),
            Self::CompMakeup => ("fx-makeup", -24.0, 24.0, 0.5, "dB"),
            Self::EqLow => ("fx-eq-low", -12.0, 12.0, 1.0, "dB"),
            Self::EqMid => ("fx-eq-mid", -12.0, 12.0, 1.0, "dB"),
            Self::EqHigh => ("fx-eq-high", -12.0, 12.0, 1.0, "dB"),
        }
    }
}

const FIELDS: [Field; 9] = [
    Field::GateThresh,
    Field::CompThresh,
    Field::CompRatio,
    Field::CompAttack,
    Field::CompRelease,
    Field::CompMakeup,
    Field::EqLow,
    Field::EqMid,
    Field::EqHigh,
];

const LOWCUT_FREQUENCIES: [u16; 2] = [80, 120];

impl FxControls {
    pub(crate) fn new(
        can_calibrate: bool,
        changed: impl Fn(FxSettings) + 'static,
        calibrate: impl Fn() + 'static,
        plugin_action: impl Fn(PluginAction) + 'static,
    ) -> Self {
        let popover = gtk::Popover::new();
        popover.add_css_class("openwave-fx-panel");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_start(12);
        body.set_margin_end(12);
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        body.set_width_request(380);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(640)
            .build();
        scroll.set_child(Some(&body));
        popover.set_child(Some(&scroll));

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::builder()
            .label(tr("fx-effects"))
            .xalign(0.0)
            .hexpand(true)
            .build();
        title.add_css_class("title-4");
        let summary = gtk::Label::new(None);
        summary.add_css_class("dim-label");
        summary.add_css_class("caption");
        header.append(&title);
        header.append(&summary);
        body.append(&header);

        let changed: Changed = Rc::new(changed);
        let updating = Rc::new(Cell::new(false));
        let value = Rc::new(RefCell::new(FxSettings::default()));
        let lowcut_memory = Rc::new(Cell::new(LOWCUT_FREQUENCIES[0]));
        let edit = {
            let (updating, value, changed) = (updating.clone(), value.clone(), changed.clone());
            Rc::new(move |apply: &dyn Fn(&mut FxSettings)| {
                if updating.get() {
                    return;
                }
                let next = {
                    let mut settings = value.borrow_mut();
                    apply(&mut settings);
                    settings.clone()
                };
                changed(next);
            })
        };

        let effects = boxed_list();
        body.append(&effects);

        // Low Cut: the switch keeps the chosen cutoff while off.
        let (lowcut_row, lowcut) = effect_card(
            &effects,
            "fx-low-cut",
            "fx-low-cut-description",
            "audio-input-microphone-symbolic",
        );
        let labels: Vec<String> = LOWCUT_FREQUENCIES
            .iter()
            .map(|hz| format!("{hz} Hz"))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let lowcut_frequency = gtk::DropDown::from_strings(&labels);
        lowcut_frequency.set_valign(gtk::Align::Center);
        let cutoff = adw::ActionRow::builder().title(tr("fx-cutoff")).build();
        cutoff.add_suffix(&lowcut_frequency);
        labelled(&lowcut_frequency, &tr("fx-cutoff"));
        lowcut_row.add_row(&cutoff);
        {
            let (toggle, memory) = (edit.clone(), lowcut_memory.clone());
            lowcut.connect_active_notify(move |switch| {
                let hz = if switch.is_active() { memory.get() } else { 0 };
                toggle(&|settings| settings.lowcut = hz);
            });
            let (edit, memory, switch) = (edit.clone(), lowcut_memory.clone(), lowcut.downgrade());
            lowcut_frequency.connect_selected_notify(move |dropdown| {
                let hz = LOWCUT_FREQUENCIES
                    .get(dropdown.selected() as usize)
                    .copied()
                    .unwrap_or(LOWCUT_FREQUENCIES[0]);
                memory.set(hz);
                if switch.upgrade().is_some_and(|s| s.is_active()) {
                    edit(&|settings| settings.lowcut = hz);
                }
            });
        }

        let (gate_row, gate) = effect_card(
            &effects,
            "fx-noise-gate",
            "fx-noise-gate-description",
            "microphone-sensitivity-muted-symbolic",
        );
        let (comp_row, comp) = effect_card(
            &effects,
            "fx-compressor",
            "fx-compressor-description",
            "preferences-system-symbolic",
        );
        let (eq_row, eq) = effect_card(
            &effects,
            "fx-equalizer",
            "fx-equalizer-description",
            "applications-multimedia-symbolic",
        );
        let clipguard = switch_row(
            &effects,
            "fx-clip-guard",
            "fx-clip-guard-description",
            Some("dialog-warning-symbolic"),
        );
        for (switch, apply) in [
            (
                &gate,
                (|s: &mut FxSettings, on| s.gate = on) as fn(&mut FxSettings, bool),
            ),
            (&comp, |s, on| s.comp = on),
            (&eq, |s, on| s.eq = on),
            (&clipguard, |s, on| s.clipguard = on),
        ] {
            let edit = edit.clone();
            switch.connect_active_notify(move |switch| {
                let on = switch.is_active();
                edit(&|settings| apply(settings, on));
            });
        }

        let mut scales = Vec::new();
        for field in FIELDS {
            let parent = match field {
                Field::GateThresh => &gate_row,
                Field::EqLow | Field::EqMid | Field::EqHigh => &eq_row,
                _ => &comp_row,
            };
            let scale = scale_row(parent, field);
            let edit = edit.clone();
            scale.connect_value_changed(move |scale| {
                let value = scale.value();
                edit(&|settings| field.set(settings, value));
            });
            scales.push(scale);
        }

        let plugin_list = boxed_list();
        plugin_list.set_visible(false);
        body.append(&plugin_list);

        let plugins = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label(tr("fx-add-effect"))
                    .build(),
            )
            .halign(gtk::Align::Start)
            .tooltip_text(tr("vst3-open"))
            .build();
        plugins.add_css_class("flat");
        body.append(&plugins);

        let channel_title = gtk::Label::builder()
            .label(tr("fx-channel"))
            .xalign(0.0)
            .build();
        channel_title.add_css_class("heading");
        body.append(&channel_title);
        let channel = boxed_list();
        body.append(&channel);
        let mono = switch_row(&channel, "fx-mono", "fx-mono-description", None);
        {
            let edit = edit.clone();
            mono.connect_active_notify(move |switch| {
                let on = switch.is_active();
                edit(&|settings| settings.mono = on);
            });
        }
        let delay = gtk::SpinButton::with_range(0.0, 500.0, 5.0);
        delay.set_valign(gtk::Align::Center);
        let delay_row = adw::ActionRow::builder()
            .title(tr("fx-delay"))
            .subtitle(tr("fx-delay-description"))
            .build();
        delay_row.add_suffix(&delay);
        let unit = gtk::Label::new(Some("ms"));
        unit.add_css_class("dim-label");
        delay_row.add_suffix(&unit);
        labelled(&delay, &tr("fx-delay"));
        channel.append(&delay_row);
        {
            let edit = edit.clone();
            delay.connect_value_changed(move |delay| {
                let value = delay.value();
                edit(&|settings| settings.delay_ms = value);
            });
        }

        let calibration = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("audio-input-microphone-symbolic")
                    .label(tr("fx-calibrate"))
                    .build(),
            )
            .halign(gtk::Align::Start)
            .visible(can_calibrate)
            .build();
        calibration.add_css_class("flat");
        let popup = popover.downgrade();
        let calibrate: Rc<dyn Fn()> = Rc::new(calibrate);
        calibration.connect_clicked(move |_| {
            if let Some(popover) = popup.upgrade() {
                popover.popdown();
            }
            let calibrate = calibrate.clone();
            glib::idle_add_local_once(move || calibrate());
        });
        body.append(&calibration);

        let controls = Self {
            popover,
            plugins,
            value,
            updating,
            summary,
            lowcut,
            lowcut_frequency,
            lowcut_memory,
            gate,
            comp,
            eq,
            clipguard,
            mono,
            scales,
            delay,
            plugin_list,
            plugin_keys: RefCell::default(),
            plugin_action: Rc::new(plugin_action),
            plugin_count: Cell::new(0),
        };
        controls.update_summary(&FxSettings::default());
        controls
    }

    /// Marks the button owning this popover while any effect processes the channel.
    pub(crate) fn set_indicator(&self, active: bool) {
        if let Some(button) = self.popover.parent() {
            if active {
                button.add_css_class("openwave-fx-active");
            } else {
                button.remove_css_class("openwave-fx-active");
            }
        }
    }

    pub(crate) fn render(&self, settings: FxSettings) {
        self.updating.set(true);
        if let Some(index) = LOWCUT_FREQUENCIES
            .iter()
            .position(|hz| *hz == settings.lowcut)
        {
            self.lowcut_memory.set(settings.lowcut);
            self.lowcut_frequency.set_selected(index as u32);
        }
        self.lowcut.set_active(settings.lowcut != 0);
        self.gate.set_active(settings.gate);
        self.comp.set_active(settings.comp);
        self.eq.set_active(settings.eq);
        self.clipguard.set_active(settings.clipguard);
        self.mono.set_active(settings.mono);
        for (scale, field) in self.scales.iter().zip(FIELDS) {
            let value = field.get(&settings);
            if scale.value() != value {
                scale.set_value(value);
            }
        }
        // set_value rewrites editable text even when the number is unchanged.
        if self.delay.value() != settings.delay_ms {
            self.delay.set_value(settings.delay_ms);
        }
        self.update_summary(&settings);
        *self.value.borrow_mut() = settings;
        self.updating.set(false);
    }

    /// Lists the channel's VST3 chain; rebuilt only when it changes.
    pub(crate) fn render_plugins(&self, plugins: &[PluginEntry]) {
        let keys: Vec<(String, String, bool)> = plugins
            .iter()
            .map(|entry| (entry.id.clone(), entry.name.clone(), entry.bypassed))
            .collect();
        self.plugin_count
            .set(plugins.iter().filter(|entry| !entry.bypassed).count());
        let settings = self.value.borrow().clone();
        self.update_summary(&settings);
        if *self.plugin_keys.borrow() == keys {
            return;
        }
        while let Some(child) = self.plugin_list.first_child() {
            self.plugin_list.remove(&child);
        }
        for (id, name, bypassed) in &keys {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(name))
                .subtitle(tr(if *bypassed {
                    "fx-plugin-bypassed"
                } else {
                    "fx-plugin"
                }))
                .build();
            let icon = gtk::Image::from_icon_name("audio-card-symbolic");
            row.add_prefix(&icon);
            let open = gtk::Button::from_icon_name("emblem-system-symbolic");
            open.set_valign(gtk::Align::Center);
            open.add_css_class("flat");
            open.set_tooltip_text(Some(&tr("fx-plugin-settings")));
            labelled(&open, &format!("{} {name}", tr("fx-plugin-settings")));
            let (action, entry) = (self.plugin_action.clone(), id.clone());
            let popup = self.popover.downgrade();
            open.connect_clicked(move |_| {
                if let Some(popover) = popup.upgrade() {
                    popover.popdown();
                }
                action(PluginAction::Open {
                    entry: entry.clone(),
                });
            });
            row.add_suffix(&open);
            let switch = gtk::Switch::builder()
                .valign(gtk::Align::Center)
                .active(!bypassed)
                .build();
            labelled(&switch, name);
            let (action, entry) = (self.plugin_action.clone(), id.clone());
            switch.connect_active_notify(move |switch| {
                action(PluginAction::Bypass {
                    entry: entry.clone(),
                    bypassed: !switch.is_active(),
                });
            });
            row.add_suffix(&switch);
            row.set_activatable_widget(Some(&switch));
            self.plugin_list.append(&row);
        }
        self.plugin_list.set_visible(!keys.is_empty());
        *self.plugin_keys.borrow_mut() = keys;
    }

    fn update_summary(&self, settings: &FxSettings) {
        let count = [
            settings.lowcut != 0,
            settings.gate,
            settings.comp && settings.comp_ratio > 1.0,
            settings.eq_active(),
            settings.clipguard,
        ]
        .into_iter()
        .filter(|on| *on)
        .count()
            + self.plugin_count.get();
        self.summary.set_label(&tr_args(
            "fx-active-count",
            &[("count", &count.to_string())],
        ));
    }
}

fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list
}

fn labelled(widget: &impl IsA<gtk::Widget>, label: &str) {
    widget
        .upcast_ref::<gtk::Widget>()
        .update_property(&[gtk::accessible::Property::Label(label)]);
}

/// An effect with its own bypass switch; settings stay editable while off,
/// as in Wave Link.
fn effect_card(
    list: &gtk::ListBox,
    title: &str,
    subtitle: &str,
    icon: &str,
) -> (adw::ExpanderRow, gtk::Switch) {
    let row = adw::ExpanderRow::builder()
        .title(tr(title))
        .subtitle(tr(subtitle))
        .build();
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    labelled(&switch, &tr(title));
    row.add_suffix(&switch);
    list.append(&row);
    (row, switch)
}

fn switch_row(list: &gtk::ListBox, title: &str, subtitle: &str, icon: Option<&str>) -> gtk::Switch {
    let row = adw::ActionRow::builder()
        .title(tr(title))
        .subtitle(tr(subtitle))
        .build();
    if let Some(icon) = icon {
        row.add_prefix(&gtk::Image::from_icon_name(icon));
    }
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    labelled(&switch, &tr(title));
    row.add_suffix(&switch);
    row.set_activatable_widget(Some(&switch));
    list.append(&row);
    switch
}

fn scale_row(parent: &adw::ExpanderRow, field: Field) -> gtk::Scale {
    let (title, low, high, step, unit) = field.spec();
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, low, high, step);
    let digits = if step < 1.0 { 1 } else { 0 };
    scale.set_digits(digits);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_size_request(170, -1);
    scale.set_valign(gtk::Align::Center);
    if low < 0.0 && high > 0.0 {
        scale.add_mark(0.0, gtk::PositionType::Bottom, None);
    }
    let unit = unit.to_owned();
    scale.set_format_value_func(move |_, value| {
        let number = format!("{value:.digits$}", digits = digits as usize);
        if unit.starts_with(':') {
            format!("{number}{unit}")
        } else {
            format!("{number} {unit}")
        }
    });
    let label = tr(title);
    labelled(&scale, &label);
    let row = adw::ActionRow::builder().title(label).build();
    row.add_suffix(&scale);
    parent.add_row(&row);
    scale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controls() -> (FxControls, Rc<RefCell<Vec<FxSettings>>>) {
        adw::init().expect("private GTK display");
        let changes = Rc::new(RefCell::new(Vec::new()));
        let captured = changes.clone();
        let fx = FxControls::new(
            true,
            move |settings| captured.borrow_mut().push(settings),
            || {},
            |_| {},
        );
        (fx, changes)
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn delay_text_survives_unrelated_fx_refresh() {
        let (fx, changes) = controls();
        let settings = FxSettings::default();
        fx.render(settings.clone());
        fx.delay.set_text("125");
        fx.render(settings);
        assert_eq!(fx.delay.text(), "125");
        assert!(changes.borrow().is_empty(), "render must not echo changes");
        fx.delay.update();
        assert!(matches!(
            changes.borrow().as_slice(),
            [settings] if settings.delay_ms == 125.0
        ));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn effect_switches_keep_their_settings_like_wave_link() {
        let (fx, changes) = controls();
        let mut settings = FxSettings {
            lowcut: 120,
            eq_low: 4.0,
            ..FxSettings::default()
        };
        fx.render(settings.clone());
        fx.lowcut.set_active(false);
        fx.lowcut.set_active(true);
        fx.eq.set_active(false);
        let changes = changes.borrow();
        assert_eq!(changes[0].lowcut, 0);
        assert_eq!(changes[1].lowcut, 120, "re-enabling restores the cutoff");
        assert!(!changes[2].eq);
        assert_eq!(changes[2].eq_low, 4.0, "bypassing keeps the EQ gains");
        settings.eq = false;
        assert!(!settings.eq_active());
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn plugin_rows_report_bypass_and_open_requests() {
        adw::init().expect("private GTK display");
        let actions = Rc::new(RefCell::new(Vec::new()));
        let captured = actions.clone();
        let fx = FxControls::new(
            false,
            |_| {},
            || {},
            move |action| captured.borrow_mut().push(action),
        );
        let entry: PluginEntry = serde_json::from_value(serde_json::json!({
            "id": "p1", "name": "Reverb", "module": "/x.vst3", "class_id": "00"
        }))
        .expect("plugin entry");
        fx.render_plugins(std::slice::from_ref(&entry));
        assert!(fx.plugin_list.get_visible());
        assert_eq!(
            fx.summary.label(),
            tr_args("fx-active-count", &[("count", "1")])
        );
        let row = fx.plugin_list.row_at_index(0).expect("plugin row");
        let switch = descendant::<gtk::Switch>(row.upcast_ref()).expect("switch");
        switch.set_active(false);
        let open = descendant::<gtk::Button>(row.upcast_ref()).expect("open button");
        open.emit_clicked();
        assert_eq!(
            actions.borrow().as_slice(),
            [
                PluginAction::Bypass {
                    entry: "p1".into(),
                    bypassed: true
                },
                PluginAction::Open { entry: "p1".into() }
            ]
        );
        fx.render_plugins(&[]);
        assert!(!fx.plugin_list.get_visible());
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn effects_panel_renders_wave_link_cards() {
        let (fx, _) = controls();
        fx.render(FxSettings {
            lowcut: 80,
            comp: true,
            eq_low: 3.0,
            clipguard: true,
            ..FxSettings::default()
        });
        let entry: PluginEntry = serde_json::from_value(serde_json::json!({
            "id": "p1", "name": "Reverb", "module": "/x.vst3", "class_id": "00"
        }))
        .expect("plugin entry");
        fx.render_plugins(std::slice::from_ref(&entry));
        assert_eq!(
            fx.summary.label(),
            tr_args("fx-active-count", &[("count", "5")])
        );
        let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") else {
            return;
        };
        let content = fx.popover.child().expect("panel");
        fx.popover.set_child(None::<&gtk::Widget>);
        let rows = descendants::<adw::ExpanderRow>(&content);
        rows[2].set_expanded(true);
        let window = gtk::Window::builder()
            .default_width(410)
            .default_height(1000)
            .child(&content)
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
        let paintable = gtk::WidgetPaintable::new(Some(&window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, window.width().into(), window.height().into());
        let node = snapshot.to_node().expect("render node");
        window
            .renderer()
            .expect("renderer")
            .render_texture(&node, None)
            .save_to_png(std::path::Path::new(&directory).join("fx-panel.png"))
            .unwrap();
    }

    fn descendants<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Vec<T> {
        let mut found = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Ok(hit) = current.clone().downcast::<T>() {
                found.push(hit);
            }
            found.extend(descendants::<T>(&current));
            child = current.next_sibling();
        }
        found
    }

    fn descendant<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<T> {
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Ok(found) = current.clone().downcast::<T>() {
                return Some(found);
            }
            if let Some(found) = descendant::<T>(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
}

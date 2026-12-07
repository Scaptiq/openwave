use adw::prelude::*;
use openwave_core::{
    audio_flow::{AudioFlowGraph, FlowSelection, FlowStatus, FlowTrace},
    model::AppSnapshot,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

pub(crate) struct AudioFlowWindow {
    pub window: adw::Window,
    banner: gtk::Label,
    sources_box: gtk::Box,
    mixes_box: gtk::Box,
    outputs_box: gtk::Box,
    trace_summary: gtk::Label,
    trace_steps: gtk::Box,
    source_cards: RefCell<HashMap<openwave_core::model::SourceId, gtk::Button>>,
    mix_cards: RefCell<HashMap<openwave_core::model::MixId, gtk::Button>>,
    output_cards: RefCell<HashMap<(openwave_core::model::MixId, String), gtk::Button>>,
    selection: RefCell<Option<FlowSelection>>,
    graph: RefCell<Option<AudioFlowGraph>>,
    rendered: RefCell<Option<Arc<AppSnapshot>>>,
}

impl AudioFlowWindow {
    pub fn new(parent: &impl IsA<gtk::Window>, snapshot: Arc<AppSnapshot>) -> Rc<Self> {
        let window = adw::Window::builder()
            .title("Audio Flow — OpenWave")
            .transient_for(parent)
            .default_width(880)
            .default_height(560)
            .hide_on_close(true)
            .build();
        if let Some(app) = parent.as_ref().application() {
            window.set_application(Some(&app));
        }

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(
            "Audio Flow",
            "Click any source, mix, or output to trace signal paths",
        )));
        content.append(&header);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_start(16);
        body.set_margin_end(16);
        body.set_margin_top(12);
        body.set_margin_bottom(16);
        body.set_vexpand(true);

        let banner = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .build();
        banner.add_css_class("openwave-flow-banner");
        body.append(&banner);

        let columns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        columns.set_homogeneous(true);
        columns.set_vexpand(true);
        let (sources_col, sources_box) = column("Sources");
        let (mixes_col, mixes_box) = column("Mixes");
        let (outputs_col, outputs_box) = column("Outputs");
        columns.append(&sources_col);
        columns.append(&mixes_col);
        columns.append(&outputs_col);
        body.append(&columns);

        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let inspector = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let trace_summary = gtk::Label::builder()
            .label("Click any source, mix, or output card above to trace its audio path.")
            .xalign(0.0)
            .wrap(true)
            .build();
        trace_summary.add_css_class("heading");
        trace_summary.set_widget_name("audio-flow-summary");
        inspector.append(&trace_summary);

        let trace_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(110)
            .max_content_height(160)
            .build();
        let trace_steps = gtk::Box::new(gtk::Orientation::Vertical, 4);
        trace_steps.set_widget_name("audio-flow-steps");
        trace_scroll.set_child(Some(&trace_steps));
        inspector.append(&trace_scroll);
        body.append(&inspector);

        content.append(&body);
        window.set_content(Some(&content));

        let view = Rc::new(Self {
            window,
            banner,
            sources_box,
            mixes_box,
            outputs_box,
            trace_summary,
            trace_steps,
            source_cards: RefCell::new(HashMap::new()),
            mix_cards: RefCell::new(HashMap::new()),
            output_cards: RefCell::new(HashMap::new()),
            selection: RefCell::new(None),
            graph: RefCell::new(None),
            rendered: RefCell::new(None),
        });
        view.render(snapshot);
        view
    }

    pub fn render(self: &Rc<Self>, snapshot: Arc<AppSnapshot>) {
        if let Some(previous) = self.rendered.borrow().as_ref()
            && Arc::ptr_eq(&previous.desired, &snapshot.desired)
            && Arc::ptr_eq(&previous.units, &snapshot.units)
            && Arc::ptr_eq(&previous.captures, &snapshot.captures)
            && Arc::ptr_eq(&previous.streams, &snapshot.streams)
            && Arc::ptr_eq(&previous.outputs, &snapshot.outputs)
            && Arc::ptr_eq(&previous.errors, &snapshot.errors)
            && Arc::ptr_eq(&previous.pending_cells, &snapshot.pending_cells)
            && Arc::ptr_eq(&previous.pending_fx, &snapshot.pending_fx)
            && previous.default_output == snapshot.default_output
        {
            return;
        }
        *self.rendered.borrow_mut() = Some(snapshot.clone());

        let graph = AudioFlowGraph::analyze(&snapshot);
        if graph.double_monitoring_warnings.is_empty() {
            self.banner.set_visible(false);
        } else {
            self.banner
                .set_label(&graph.double_monitoring_warnings.join("\n"));
            self.banner.set_visible(true);
        }

        clear_box(&self.sources_box);
        clear_box(&self.mixes_box);
        clear_box(&self.outputs_box);
        self.source_cards.borrow_mut().clear();
        self.mix_cards.borrow_mut().clear();
        self.output_cards.borrow_mut().clear();

        for source in &graph.sources {
            let mut detail = format!("{:.0}% trim", source.level * 100.0);
            if !source.processing.is_empty() {
                detail.push_str(" · ");
                detail.push_str(&source.processing.join(", "));
            }
            if let Some(issue) = source.issues.first() {
                detail.push_str("\n");
                detail.push_str(issue);
            }
            let card = flow_card(&source.name, &detail, source.status);
            card.set_widget_name(&format!("flow-source-{}", source.id));
            let weak = Rc::downgrade(self);
            let sel = FlowSelection::Source(source.id.clone());
            card.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.select(sel.clone());
                }
            });
            self.sources_box.append(&card);
            self.source_cards
                .borrow_mut()
                .insert(source.id.clone(), card);
        }

        for mix in &graph.mixes {
            let mut detail = format!(
                "{:.0}% master · {} active send{}",
                mix.level * 100.0,
                mix.active_sends,
                if mix.active_sends == 1 { "" } else { "s" }
            );
            if mix.listening {
                detail.push_str(" · Listening");
            }
            if mix.smart_switch_active {
                detail.push_str(" · Smart Switch");
            }
            if let Some(issue) = mix.issues.first() {
                detail.push_str("\n");
                detail.push_str(issue);
            }
            let card = flow_card(&mix.name, &detail, mix.status);
            card.set_widget_name(&format!("flow-mix-{}", mix.id));
            let weak = Rc::downgrade(self);
            let sel = FlowSelection::Mix(mix.id.clone());
            card.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.select(sel.clone());
                }
            });
            self.mixes_box.append(&card);
            self.mix_cards.borrow_mut().insert(mix.id.clone(), card);
        }

        for output in &graph.outputs {
            let title = format!("{} → {}", output.mix, output.label);
            let card = flow_card(&title, &output.explanation, output.status);
            card.set_widget_name(&format!("flow-output-{}-{}", output.mix, output.choice));
            let weak = Rc::downgrade(self);
            let sel = FlowSelection::Output(output.mix.clone(), output.choice.clone());
            card.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.select(sel.clone());
                }
            });
            self.outputs_box.append(&card);
            self.output_cards
                .borrow_mut()
                .insert((output.mix.clone(), output.choice.clone()), card);
        }

        if self.selection.borrow().is_none()
            && let Some(listening) = graph
                .mixes
                .iter()
                .find(|mix| mix.listening)
                .or_else(|| graph.mixes.first())
        {
            *self.selection.borrow_mut() = Some(FlowSelection::Mix(listening.id.clone()));
        }
        *self.graph.borrow_mut() = Some(graph);
        self.apply_trace();
    }

    fn select(&self, selection: FlowSelection) {
        *self.selection.borrow_mut() = Some(selection);
        self.apply_trace();
    }

    fn apply_trace(&self) {
        clear_box(&self.trace_steps);
        let graph_ref = self.graph.borrow();
        let Some(graph) = graph_ref.as_ref() else {
            return;
        };
        let selection = self.selection.borrow().clone();
        let trace: Option<FlowTrace> = selection.as_ref().map(|sel| graph.trace(sel));

        for (id, card) in self.source_cards.borrow().iter() {
            let exact = matches!(&selection, Some(FlowSelection::Source(sel)) if sel == id);
            let linked = trace
                .as_ref()
                .is_some_and(|trace| trace.highlighted_sources.contains(id));
            apply_highlight(card, trace.is_some(), exact, linked);
        }
        for (id, card) in self.mix_cards.borrow().iter() {
            let exact = matches!(&selection, Some(FlowSelection::Mix(sel)) if sel == id);
            let linked = trace
                .as_ref()
                .is_some_and(|trace| trace.highlighted_mixes.contains(id));
            apply_highlight(card, trace.is_some(), exact, linked);
        }
        for (key, card) in self.output_cards.borrow().iter() {
            let exact = matches!(&selection, Some(FlowSelection::Output(mix, choice)) if mix == &key.0 && choice == &key.1);
            let linked = trace
                .as_ref()
                .is_some_and(|trace| trace.highlighted_outputs.contains(key));
            apply_highlight(card, trace.is_some(), exact, linked);
        }

        if let Some(trace) = trace {
            self.trace_summary.set_label(&trace.summary);
            for step in trace.steps {
                let label = gtk::Label::builder()
                    .label(&step)
                    .xalign(0.0)
                    .wrap(true)
                    .build();
                label.add_css_class("caption");
                self.trace_steps.append(&label);
            }
        } else {
            self.trace_summary
                .set_label("Click any source, mix, or output card above to trace its audio path.");
        }
    }
}

fn column(title: &str) -> (gtk::Box, gtk::Box) {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let heading = gtk::Label::builder().label(title).xalign(0.0).build();
    heading.add_css_class("title-4");
    container.append(&heading);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    scroll.set_child(Some(&list));
    container.append(&scroll);
    (container, list)
}

fn flow_card(title: &str, detail: &str, status: FlowStatus) -> gtk::Button {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title_label = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .build();
    title_label.add_css_class("heading");
    top.append(&title_label);
    let badge = gtk::Label::new(Some(match status {
        FlowStatus::Active => "Live",
        FlowStatus::Muted => "Muted",
        FlowStatus::Idle => "Idle",
        FlowStatus::Warning => "Warning",
        FlowStatus::Error => "Error",
    }));
    badge.add_css_class("caption");
    badge.add_css_class(match status {
        FlowStatus::Active => "success",
        FlowStatus::Muted | FlowStatus::Error => "error",
        FlowStatus::Warning => "warning",
        FlowStatus::Idle => "dim-label",
    });
    top.append(&badge);
    body.append(&top);

    let detail_label = gtk::Label::builder()
        .label(detail)
        .xalign(0.0)
        .wrap(true)
        .build();
    detail_label.add_css_class("caption");
    detail_label.add_css_class("dim-label");
    body.append(&detail_label);

    let button = gtk::Button::new();
    button.set_child(Some(&body));
    button.add_css_class("card");
    button.add_css_class("openwave-flow-card");
    button.add_css_class(match status {
        FlowStatus::Active => "openwave-flow-active",
        FlowStatus::Muted => "openwave-flow-muted",
        FlowStatus::Idle => "openwave-flow-idle",
        FlowStatus::Warning => "openwave-flow-warning",
        FlowStatus::Error => "openwave-flow-error",
    });
    button
}

fn apply_highlight(card: &gtk::Button, active_trace: bool, exact: bool, linked: bool) {
    for class in [
        "openwave-flow-selected",
        "openwave-flow-highlighted",
        "openwave-flow-dimmed",
    ] {
        card.remove_css_class(class);
    }
    if !active_trace {
        return;
    }
    if exact {
        card.add_css_class("openwave-flow-selected");
    } else if linked {
        card.add_css_class("openwave-flow-highlighted");
    } else {
        card.add_css_class("openwave-flow-dimmed");
    }
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        model::*,
        profiles::ProfileId,
        protocol::{DeviceInfo, DeviceState, KnobMode},
    };
    use serde_json::Map;

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn audio_flow_window_traces_clicked_source_and_surfaces_double_monitoring() {
        adw::init().expect("private GTK display");
        let parent = gtk::Window::new();
        let mut snapshot = AppSnapshot::default();
        let mic = SourceId::new("mic").unwrap();
        let personal = MixId::new("personal").unwrap();
        let mut source = Source::new("Wave Mic".into(), SourceKind::Device);
        source.id = mic.clone();
        source.node_name = "alsa_input.mk2".into();
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.mixes = default_mixes();
        desired.sources.insert(mic.clone(), source);
        desired.matrix.cells.insert(
            format!("{mic}.{personal}"),
            LevelState {
                volume: 0.9,
                muted: false,
                ..LevelState::default()
            },
        );
        desired
            .matrix
            .outputs
            .insert(personal.clone(), "alsa_output.mk2".into());
        let mut props = Map::new();
        props.insert("device.serial".into(), "MK2-999".into());
        snapshot.captures = Arc::new(vec![CaptureSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "cap".into(),
            },
            node_id: 1,
            node_name: "alsa_input.mk2".into(),
            name: "Wave Mic".into(),
            muted: Observation::Known(false),
            channels: Some(2),
            properties: props.clone(),
        }]);
        snapshot.outputs = Arc::new(vec![OutputSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "out".into(),
            },
            node_id: 2,
            node_name: "alsa_output.mk2".into(),
            name: "Wave XLR MK.2 Headphones".into(),
            priority: 1,
            is_wave: true,
            properties: props,
        }]);
        snapshot.units = Arc::new(vec![UnitSnapshot {
            id: UnitId {
                profile: ProfileId::WaveXlrMk2,
                bus: 1,
                address: 2,
                incarnation: 1,
            },
            info: DeviceInfo {
                serial: "MK2-999".into(),
                firmware: "1.0.15".into(),
                api: "1.0".into(),
            },
            state: Observation::Known(DeviceState {
                hardware_status: None,
                hardware_meters: None,
                hardware_led: None,
                usb_capture_tap: None,
                gain_raw: 25,
                muted: false,
                hp_volume_db: -10.0,
                phantom: Some(false),
                low_impedance: Some(false),
                low_cut: Some(false),
                expander: Some(false),
                voice_tune: Some(false),
                voice_tune_strength: None,
                hardware_clipguard: Some(false),
                hardware_gain_lock: None,
                hardware_dynamics: None,
                hardware_eq: None,
                compressor: Some(false),
                monitor_mix: Some(100),
                knob_mode: KnobMode::Gain,
            }),
            desired_mute: None,
            input_peak: 0.0,
            output_peak: 0.0,
            errors: vec![],
        }]);

        let view = AudioFlowWindow::new(&parent, Arc::new(snapshot));
        parent.present();
        view.window.present();
        assert!(view.banner.is_visible());
        assert!(view.banner.text().contains("Double monitoring"));

        let mic_card = view.source_cards.borrow()[&mic].clone();
        mic_card.emit_clicked();
        assert!(view.trace_summary.text().contains("Wave Mic"));
        assert!(mic_card.has_css_class("openwave-flow-selected"));
        assert!(view.mix_cards.borrow()[&personal].has_css_class("openwave-flow-highlighted"));
        view.window.destroy();
        parent.destroy();
    }
}

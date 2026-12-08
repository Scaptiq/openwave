use adw::prelude::*;
use openwave_core::{
    audio_flow::{AudioFlowGraph, FlowIssue, FlowIssueKind, FlowSelection, FlowStatus, FlowTrace},
    model::{AppSnapshot, MixId, SourceId, UiLanguage},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
};

use crate::i18n::{self, tr, tr_args};

pub(crate) struct AudioFlowWindow {
    pub window: adw::Window,
    banner: gtk::Label,
    issues: FlowIssues,
    sources_box: gtk::Box,
    mixes_box: gtk::Box,
    outputs_box: gtk::Box,
    trace_summary: gtk::Label,
    trace_steps: gtk::Box,
    source_cards: RefCell<HashMap<SourceId, gtk::Button>>,
    mix_cards: RefCell<HashMap<MixId, gtk::Button>>,
    output_cards: RefCell<HashMap<(MixId, String), gtk::Button>>,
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
        let issues = FlowIssues::new();
        header.pack_start(&issues.button);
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
            issues,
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
            && self.issues.language.get() == Some(i18n::current())
        {
            return;
        }
        *self.rendered.borrow_mut() = Some(snapshot.clone());

        let graph = AudioFlowGraph::analyze(&snapshot);
        self.issues.render(self, &graph.issues);
        if self.graph.borrow().as_ref() == Some(&graph) {
            return;
        }

        if graph.double_monitoring_warnings.is_empty() {
            self.banner.set_visible(false);
        } else {
            self.banner
                .set_label(&graph.double_monitoring_warnings.join("\n"));
            self.banner.set_visible(true);
        }

        let rebuild_cards = self.graph.borrow().as_ref().is_none_or(|previous| {
            previous.sources != graph.sources
                || previous.mixes != graph.mixes
                || previous.outputs != graph.outputs
        });
        let focused_card = if rebuild_cards {
            let focused = self.focused_card();
            self.render_cards(&graph);
            focused
        } else {
            None
        };
        let selection = self.selection.borrow().clone();
        if selection
            .as_ref()
            .and_then(|item| self.card(item))
            .is_none()
        {
            *self.selection.borrow_mut() = graph
                .mixes
                .iter()
                .find(|mix| mix.listening)
                .or_else(|| graph.mixes.first())
                .map(|mix| FlowSelection::Mix(mix.id.clone()));
        }
        *self.graph.borrow_mut() = Some(graph);
        self.apply_trace();

        if let Some(focused) = focused_card {
            let card = self.card(&focused).or_else(|| {
                self.selection
                    .borrow()
                    .as_ref()
                    .and_then(|item| self.card(item))
            });
            if let Some(card) = card {
                card.grab_focus();
            } else {
                self.issues.button.grab_focus();
            }
        }
    }

    fn render_cards(self: &Rc<Self>, graph: &AudioFlowGraph) {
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
    }

    fn card(&self, selection: &FlowSelection) -> Option<gtk::Button> {
        match selection {
            FlowSelection::Source(id) => self.source_cards.borrow().get(id).cloned(),
            FlowSelection::Mix(id) => self.mix_cards.borrow().get(id).cloned(),
            FlowSelection::Output(mix, choice) => self
                .output_cards
                .borrow()
                .get(&(mix.clone(), choice.clone()))
                .cloned(),
        }
    }

    fn focused_card(&self) -> Option<FlowSelection> {
        self.source_cards
            .borrow()
            .iter()
            .find(|(_, card)| card.is_focus())
            .map(|(id, _)| FlowSelection::Source(id.clone()))
            .or_else(|| {
                self.mix_cards
                    .borrow()
                    .iter()
                    .find(|(_, card)| card.is_focus())
                    .map(|(id, _)| FlowSelection::Mix(id.clone()))
            })
            .or_else(|| {
                self.output_cards
                    .borrow()
                    .iter()
                    .find(|(_, card)| card.is_focus())
                    .map(|((mix, choice), _)| FlowSelection::Output(mix.clone(), choice.clone()))
            })
    }

    fn jump_to_issue(&self, issue: &FlowIssue) {
        let still_present = self
            .graph
            .borrow()
            .as_ref()
            .is_some_and(|graph| graph.issues.contains(issue));
        if still_present && let Some(card) = self.card(&issue.target) {
            self.issues.button.popdown();
            self.select(issue.target.clone());
            card.grab_focus();
        }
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

struct FlowIssues {
    button: gtk::MenuButton,
    list: gtk::Box,
    rows: RefCell<Vec<(FlowIssue, gtk::Button)>>,
    language: Cell<Option<UiLanguage>>,
}

impl FlowIssues {
    fn new() -> Self {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .width_request(320)
            .max_content_height(330)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        let popover = gtk::Popover::builder().child(&scroll).build();
        let button = gtk::MenuButton::builder().popover(&popover).build();
        button.set_widget_name("audio-flow-potential-issues");
        Self {
            button,
            list,
            rows: RefCell::new(Vec::new()),
            language: Cell::new(None),
        }
    }

    fn render(&self, view: &Rc<AudioFlowWindow>, issues: &[FlowIssue]) {
        let mut rows = self.rows.borrow_mut();
        let current_language = Some(i18n::current());
        if self.language.replace(current_language) == current_language
            && rows.iter().map(|(issue, _)| issue).eq(issues)
        {
            return;
        }

        let focused = rows
            .iter()
            .find(|(_, button)| button.is_focus())
            .map(|(issue, _)| (issue.target.clone(), issue.kind));
        let empty_focused = rows.is_empty()
            && self
                .list
                .first_child()
                .is_some_and(|child| child.is_focus());
        let count = issues.len().to_string();
        self.button.set_label(&tr_args(
            "audio-flow-potential-issues",
            &[("count", &count)],
        ));
        clear_box(&self.list);
        rows.clear();

        if issues.is_empty() {
            let empty = gtk::Label::builder()
                .label(tr("audio-flow-no-issues"))
                .wrap(true)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .focusable(true)
                .build();
            empty.add_css_class("dim-label");
            self.list.append(&empty);
            if focused.is_some() {
                empty.grab_focus();
            }
            return;
        }

        for issue in issues {
            let row = issue_button(issue);
            let weak = Rc::downgrade(view);
            let target = issue.clone();
            row.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.jump_to_issue(&target);
                }
            });
            self.list.append(&row);
            rows.push((issue.clone(), row));
        }
        if let Some((target, kind)) = focused {
            if let Some((_, button)) = rows
                .iter()
                .find(|(issue, _)| issue.target == target && issue.kind == kind)
                .or_else(|| rows.first())
            {
                button.grab_focus();
            }
        } else if empty_focused && let Some((_, button)) = rows.first() {
            button.grab_focus();
        }
    }
}

fn issue_button(issue: &FlowIssue) -> gtk::Button {
    let cause = tr(match issue.kind {
        FlowIssueKind::DisconnectedInput => "audio-flow-issue-disconnected-input",
        FlowIssueKind::InputMuted => "audio-flow-issue-input-muted",
        FlowIssueKind::SourceMuted => "audio-flow-issue-source-muted",
        FlowIssueKind::HardwareMuted => "audio-flow-issue-hardware-muted",
        FlowIssueKind::SourceTrimZero => "audio-flow-issue-source-trim-zero",
        FlowIssueKind::SourceUnrouted => "audio-flow-issue-source-unrouted",
        FlowIssueKind::PluginError => "audio-flow-issue-plugin-error",
        FlowIssueKind::MixMuted => "audio-flow-issue-mix-muted",
        FlowIssueKind::MixVolumeZero => "audio-flow-issue-mix-volume-zero",
        FlowIssueKind::OutputUnavailable => "audio-flow-issue-output-unavailable",
        FlowIssueKind::DoubleMonitoring => "audio-flow-issue-double-monitoring",
    });
    let target = gtk::Label::builder()
        .label(&issue.label)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(32)
        .build();
    target.add_css_class("heading");
    let cause_label = gtk::Label::builder()
        .label(&cause)
        .xalign(0.0)
        .wrap(true)
        .build();
    cause_label.add_css_class("caption");
    cause_label.add_css_class("dim-label");
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
    labels.set_hexpand(true);
    labels.append(&target);
    labels.append(&cause_label);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.append(&labels);
    content.append(&gtk::Image::from_icon_name("go-next-symbolic"));
    let button = gtk::Button::builder().child(&content).build();
    button.add_css_class("flat");
    let accessible_name = tr_args(
        "audio-flow-issue-row-label",
        &[("target", &issue.label), ("cause", &cause)],
    );
    button.update_property(&[gtk::accessible::Property::Label(&accessible_name)]);
    button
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
    let accessible_detail = format!("{} · {detail}", badge.text());
    button.update_property(&[
        gtk::accessible::Property::Label(title),
        gtk::accessible::Property::Description(&accessible_detail),
    ]);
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

        let view = AudioFlowWindow::new(&parent, Arc::new(snapshot.clone()));
        parent.present();
        view.window.present();
        assert!(view.banner.is_visible());
        assert!(view.banner.text().contains("Double monitoring"));

        let mic_card = view.source_cards.borrow()[&mic].clone();
        mic_card.emit_clicked();
        assert!(view.trace_summary.text().contains("Wave Mic"));
        assert!(mic_card.has_css_class("openwave-flow-selected"));
        assert!(view.mix_cards.borrow()[&personal].has_css_class("openwave-flow-highlighted"));

        assert!(
            view.issues
                .button
                .label()
                .unwrap()
                .starts_with("Potential issues (")
        );
        let (issue, issue_row) = view
            .issues
            .rows
            .borrow()
            .iter()
            .find(|(issue, _)| issue.kind == FlowIssueKind::DoubleMonitoring)
            .unwrap()
            .clone();
        view.issues.button.popup();
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        assert!(issue_row.grab_focus());
        issue_row.emit_clicked();
        let selected_card = view.card(&issue.target).unwrap();
        assert!(selected_card.has_css_class("openwave-flow-selected"));
        assert!(selected_card.is_focus());
        assert!(view.trace_summary.text().contains("Headphones"));

        let unit = &mut Arc::make_mut(&mut snapshot.units)[0];
        let Observation::Known(state) = &mut unit.state else {
            unreachable!("fixture provides the hardware monitor state");
        };
        state.monitor_mix = Some(unit.id.profile.profile().mix_max);
        view.render(Arc::new(snapshot.clone()));
        assert!(!view.banner.is_visible());
        assert!(
            view.issues
                .rows
                .borrow()
                .iter()
                .all(|(item, _)| item != &issue)
        );
        let selected_card = view.card(&issue.target).unwrap();
        assert!(selected_card.has_css_class("openwave-flow-selected"));
        assert!(selected_card.is_focus());

        view.card(&FlowSelection::Source(mic))
            .unwrap()
            .emit_clicked();
        issue_row.emit_clicked();
        assert!(view.trace_summary.text().contains("Wave Mic"));
        view.select(issue.target.clone());
        selected_card.grab_focus();
        Arc::make_mut(&mut snapshot.desired)
            .matrix
            .outputs
            .shift_remove(&personal);
        view.render(Arc::new(snapshot));
        assert!(view.card(&issue.target).is_none());
        let fallback = view.selection.borrow().clone().unwrap();
        assert!(matches!(fallback, FlowSelection::Mix(_)));
        assert!(view.card(&fallback).unwrap().is_focus());
        view.window.destroy();
        parent.destroy();
    }
}

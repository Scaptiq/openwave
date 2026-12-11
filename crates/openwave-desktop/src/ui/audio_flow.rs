use adw::prelude::*;
use openwave_core::{
    audio_flow::{
        AudioFlowGraph, FlowIssue, FlowIssueKind, FlowSelection, FlowStatus, FlowTrace, InputFlow,
        InputId, OutputKind,
    },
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
    heading: adw::WindowTitle,
    column_headings: [gtk::Label; 4],
    graph_viewports: [gtk::Viewport; 5],
    banner: gtk::Label,
    issues: FlowIssues,
    inputs_box: gtk::Box,
    sources_box: gtk::Box,
    mixes_box: gtk::Box,
    outputs_box: gtk::Box,
    trace_summary: gtk::Label,
    trace_steps: gtk::Box,
    input_cards: RefCell<HashMap<InputId, gtk::Button>>,
    source_cards: RefCell<HashMap<SourceId, gtk::Button>>,
    mix_cards: RefCell<HashMap<MixId, gtk::Button>>,
    output_cards: RefCell<HashMap<(MixId, String), gtk::Button>>,
    selection: RefCell<Option<FlowSelection>>,
    recording_selected: Cell<bool>,
    graph: RefCell<Option<AudioFlowGraph>>,
    rendered: RefCell<Option<Arc<AppSnapshot>>>,
    language: Cell<Option<UiLanguage>>,
}

impl AudioFlowWindow {
    pub fn new(parent: &impl IsA<gtk::Window>, snapshot: Arc<AppSnapshot>) -> Rc<Self> {
        let window = adw::Window::builder()
            .transient_for(parent)
            .default_width(960)
            .default_height(560)
            .hide_on_close(true)
            .build();
        if let Some(app) = parent.as_ref().application() {
            window.set_application(Some(&app));
        }

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = adw::HeaderBar::new();
        let heading = adw::WindowTitle::new("", "");
        header.set_title_widget(Some(&heading));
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
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .visible(false)
            .build();
        banner.add_css_class("openwave-flow-banner");
        body.append(&banner);

        let columns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        columns.set_homogeneous(true);
        let (inputs_col, inputs_title, inputs_box, inputs_viewport) = column();
        let (sources_col, sources_title, sources_box, sources_viewport) = column();
        let (mixes_col, mixes_title, mixes_box, mixes_viewport) = column();
        let (outputs_col, outputs_title, outputs_box, outputs_viewport) = column();
        columns.append(&inputs_col);
        columns.append(&sources_col);
        columns.append(&mixes_col);
        columns.append(&outputs_col);
        let viewport = gtk::Viewport::builder()
            .child(&columns)
            .scroll_to_focus(true)
            .build();
        let graph_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .overlay_scrolling(false)
            .vexpand(true)
            .child(&viewport)
            .build();
        body.append(&graph_scroll);

        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let inspector = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let trace_summary = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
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
            heading,
            column_headings: [inputs_title, sources_title, mixes_title, outputs_title],
            graph_viewports: [
                viewport,
                inputs_viewport,
                sources_viewport,
                mixes_viewport,
                outputs_viewport,
            ],
            banner,
            issues,
            inputs_box,
            sources_box,
            mixes_box,
            outputs_box,
            trace_summary,
            trace_steps,
            input_cards: RefCell::new(HashMap::new()),
            source_cards: RefCell::new(HashMap::new()),
            mix_cards: RefCell::new(HashMap::new()),
            output_cards: RefCell::new(HashMap::new()),
            selection: RefCell::new(None),
            recording_selected: Cell::new(false),
            graph: RefCell::new(None),
            rendered: RefCell::new(None),
            language: Cell::new(None),
        });
        view.render(snapshot);
        view
    }

    pub fn render(self: &Rc<Self>, snapshot: Arc<AppSnapshot>) {
        let language = Some(i18n::current());
        let language_changed = self.language.replace(language) != language;
        if !language_changed
            && let Some(previous) = self.rendered.borrow().as_ref()
            && Arc::ptr_eq(&previous.desired, &snapshot.desired)
            && Arc::ptr_eq(&previous.units, &snapshot.units)
            && Arc::ptr_eq(&previous.captures, &snapshot.captures)
            && Arc::ptr_eq(&previous.streams, &snapshot.streams)
            && Arc::ptr_eq(&previous.outputs, &snapshot.outputs)
            && Arc::ptr_eq(&previous.recording_clients, &snapshot.recording_clients)
            && Arc::ptr_eq(&previous.errors, &snapshot.errors)
            && Arc::ptr_eq(&previous.pending_cells, &snapshot.pending_cells)
            && Arc::ptr_eq(&previous.pending_fx, &snapshot.pending_fx)
            && previous.default_output == snapshot.default_output
            && previous.soundboard_output == snapshot.soundboard_output
            && (previous.soundboard_voices == 0) == (snapshot.soundboard_voices == 0)
            && previous
                .soundboard
                .known()
                .and_then(|library| library.output_source.as_ref())
                == snapshot
                    .soundboard
                    .known()
                    .and_then(|library| library.output_source.as_ref())
            && previous
                .wavecast_routes
                .as_ref()
                .map(|routes| (&routes.inputs, &routes.publications))
                == snapshot
                    .wavecast_routes
                    .as_ref()
                    .map(|routes| (&routes.inputs, &routes.publications))
        {
            return;
        }
        *self.rendered.borrow_mut() = Some(snapshot.clone());

        if language_changed {
            self.retranslate();
        }
        let graph = AudioFlowGraph::analyze(&snapshot);
        self.issues.render(self, &graph.issues, language_changed);
        if !language_changed && self.graph.borrow().as_ref() == Some(&graph) {
            return;
        }

        if graph.double_monitoring_warnings.is_empty() {
            self.banner.set_visible(false);
        } else {
            self.banner
                .set_label(&graph.double_monitoring_warnings.join("\n"));
            self.banner.set_visible(true);
        }

        let rebuild_cards = language_changed
            || self.graph.borrow().as_ref().is_none_or(|previous| {
                previous.inputs != graph.inputs
                    || previous.sources != graph.sources
                    || previous.mixes != graph.mixes
                    || previous.sends != graph.sends
                    || previous.outputs != graph.outputs
            });
        let focused_card = if rebuild_cards {
            let focused = self.focused_card();
            // Removing a focused card moves GTK focus while the new cards have
            // no allocation yet. Suppress that transient focus-driven scroll.
            for viewport in &self.graph_viewports {
                viewport.set_scroll_to_focus(false);
            }
            self.render_cards(&graph);
            focused
        } else {
            None
        };
        let selection = self.selection.borrow().clone();
        let keep_selection = selection.as_ref().is_some_and(|item| match item {
            FlowSelection::Output(mix, choice) if self.recording_selected.get() => {
                // A missing witness is inconclusive. A verified replacement
                // or removal of the owning mix retires the remembered choice.
                graph.mixes.iter().any(|entry| &entry.id == mix)
                    && recording_choice(&graph, mix)
                        .is_none_or(|current| current == choice.as_str())
            }
            _ => self.card(item).is_some(),
        });
        if !keep_selection {
            self.recording_selected.set(false);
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
        if rebuild_cards {
            for viewport in &self.graph_viewports {
                viewport.set_scroll_to_focus(true);
            }
        }
    }

    fn retranslate(&self) {
        let title = tr("app-audio-flow");
        self.window.set_title(Some(&format!("{title} — OpenWave")));
        self.heading.set_title(&title);
        self.heading.set_subtitle(&tr("audio-flow-trace-help"));
        for (label, key) in self.column_headings.iter().zip([
            "audio-flow-inputs",
            "audio-flow-channels",
            "audio-flow-mixes",
            "audio-flow-outputs",
        ]) {
            label.set_label(&tr(key));
        }
    }

    fn render_cards(self: &Rc<Self>, graph: &AudioFlowGraph) {
        clear_box(&self.inputs_box);
        clear_box(&self.sources_box);
        clear_box(&self.mixes_box);
        clear_box(&self.outputs_box);
        self.input_cards.borrow_mut().clear();
        self.source_cards.borrow_mut().clear();
        self.mix_cards.borrow_mut().clear();
        self.output_cards.borrow_mut().clear();

        let mut input_names = HashMap::new();
        for input in &graph.inputs {
            *input_names.entry(input.name.as_str()).or_insert(0_u32) += 1;
        }
        for input in &graph.inputs {
            let title = if input_names[input.name.as_str()] > 1 {
                let identity = match &input.id {
                    InputId::Application(identity)
                    | InputId::Capture(identity)
                    | InputId::Soundboard(identity)
                    | InputId::WaveCast(identity) => identity,
                };
                tr_args(
                    "audio-flow-input-instance",
                    &[("name", &input.name), ("serial", &identity.object_serial)],
                )
            } else {
                input.name.clone()
            };
            let card = flow_card(&title, &input_detail(input), input.status);
            card.set_widget_name("flow-input");
            let weak = Rc::downgrade(self);
            let selection = FlowSelection::Input(input.id.clone());
            card.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.select(selection.clone());
                }
            });
            self.inputs_box.append(&card);
            self.input_cards.borrow_mut().insert(input.id.clone(), card);
        }
        if graph.inputs.is_empty() {
            let empty = gtk::Label::builder()
                .label(tr("audio-flow-no-inputs"))
                .wrap(true)
                .xalign(0.0)
                .build();
            empty.add_css_class("dim-label");
            self.inputs_box.append(&empty);
        }

        let mix_names: HashMap<_, _> = graph
            .mixes
            .iter()
            .map(|mix| (&mix.id, mix.name.as_str()))
            .collect();
        let mut sends_by_source = HashMap::<_, Vec<_>>::new();
        for send in &graph.sends {
            let level = format!("{:.0}", send.level * 100.0);
            let summary = tr_args(
                if send.level <= 0.0 {
                    "audio-flow-channel-send-off"
                } else if send.muted {
                    "audio-flow-channel-send-muted"
                } else {
                    "audio-flow-channel-send"
                },
                &[("mix", mix_names[&send.mix]), ("level", &level)],
            );
            sends_by_source
                .entry(&send.source)
                .or_default()
                .push(summary);
        }

        for source in &graph.sources {
            let level = format!("{:.0}", source.level * 100.0);
            let mut detail = tr_args("audio-flow-channel-trim", &[("level", &level)]);
            if !source.processing.is_empty() {
                detail.push_str(" · ");
                detail.push_str(&source.processing.join(", "));
            }
            if let Some(sends) = sends_by_source.get(&source.id) {
                detail.push('\n');
                detail.push_str(&sends.join("\n"));
            }
            if let Some(issue) = source.issues.first() {
                detail.push('\n');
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
            let level = format!("{:.0}", mix.level * 100.0);
            let mut detail = tr_args(
                if mix.muted {
                    "audio-flow-mix-master-muted"
                } else {
                    "audio-flow-mix-master"
                },
                &[("level", &level)],
            );
            detail.push('\n');
            detail.push_str(&if mix.active_sends == 1 {
                tr("audio-flow-mix-one-active-send")
            } else {
                tr_args(
                    "audio-flow-mix-active-sends",
                    &[("count", &mix.active_sends.to_string())],
                )
            });
            if mix.listening {
                detail.push_str(" · ");
                detail.push_str(&tr("audio-flow-mix-listening"));
            }
            if mix.smart_switch_active {
                detail.push_str(" · ");
                detail.push_str(&tr("matrix-smart-switch"));
            }
            if !mix.muted
                && let Some(issue) = mix.issues.first()
            {
                detail.push('\n');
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
            let (label, detail) = match &output.kind {
                OutputKind::Monitor => (
                    output.label.as_str().into(),
                    output.explanation.as_str().into(),
                ),
                OutputKind::Recording { clients } => {
                    let label = tr("audio-flow-recording-output");
                    let detail = if clients.is_empty() {
                        tr("audio-flow-recording-no-clients")
                    } else {
                        let names: Vec<_> =
                            clients.iter().map(|client| client.name.as_str()).collect();
                        tr_args(
                            "audio-flow-recording-clients",
                            &[("clients", &names.join("\n"))],
                        )
                    };
                    (label, detail)
                }
            };
            let title = format!("{} → {label}", output.mix);
            let card = flow_card(&title, &detail, output.status);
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
            FlowSelection::Input(id) => self.input_cards.borrow().get(id).cloned(),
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
        self.input_cards
            .borrow()
            .iter()
            .find(|(_, card)| card.is_focus())
            .map(|(id, _)| FlowSelection::Input(id.clone()))
            .or_else(|| {
                self.source_cards
                    .borrow()
                    .iter()
                    .find(|(_, card)| card.is_focus())
                    .map(|(id, _)| FlowSelection::Source(id.clone()))
            })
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
        if self.card(&selection).is_none() {
            return;
        }
        self.recording_selected
            .set(matches!(&selection, FlowSelection::Output(mix, choice)
                if self.graph.borrow().as_ref().and_then(|graph| recording_choice(graph, mix))
                    == Some(choice.as_str())));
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
        let recording_unavailable = self.recording_selected.get()
            && matches!(&selection, Some(FlowSelection::Output(mix, choice))
                if recording_choice(graph, mix) != Some(choice.as_str()));
        let selection = selection.filter(|_| !recording_unavailable);
        let trace: Option<FlowTrace> = selection.as_ref().map(|sel| graph.trace(sel));

        for (id, card) in self.input_cards.borrow().iter() {
            let exact = matches!(&selection, Some(FlowSelection::Input(sel)) if sel == id);
            let linked = trace
                .as_ref()
                .is_some_and(|trace| trace.highlighted_inputs.contains(id));
            apply_highlight(card, trace.is_some(), exact, linked);
        }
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
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .build();
                label.add_css_class("caption");
                self.trace_steps.append(&label);
            }
        } else if recording_unavailable {
            self.trace_summary
                .set_label(&tr("audio-flow-recording-unavailable"));
        } else {
            self.trace_summary.set_label(&tr("audio-flow-trace-help"));
        }
    }
}

fn recording_choice<'a>(graph: &'a AudioFlowGraph, mix: &MixId) -> Option<&'a str> {
    graph
        .outputs
        .iter()
        .find(|output| &output.mix == mix && matches!(output.kind, OutputKind::Recording { .. }))
        .map(|output| output.choice.as_str())
}

struct FlowIssues {
    button: gtk::MenuButton,
    list: gtk::Box,
    rows: RefCell<Vec<(FlowIssue, gtk::Button)>>,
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
        }
    }

    fn render(&self, view: &Rc<AudioFlowWindow>, issues: &[FlowIssue], language_changed: bool) {
        let mut rows = self.rows.borrow_mut();
        if !language_changed && rows.iter().map(|(issue, _)| issue).eq(issues) {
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
        FlowIssueKind::AmbiguousInput => "audio-flow-issue-ambiguous-input",
        FlowIssueKind::InputMuted => "audio-flow-issue-input-muted",
        FlowIssueKind::SourceMuted => "audio-flow-issue-source-muted",
        FlowIssueKind::HardwareMuted => "audio-flow-issue-hardware-muted",
        FlowIssueKind::SourceTrimZero => "audio-flow-issue-source-trim-zero",
        FlowIssueKind::SourceUnrouted => "audio-flow-issue-source-unrouted",
        FlowIssueKind::SendMuted => "audio-flow-issue-send-muted",
        FlowIssueKind::PluginError => "audio-flow-issue-plugin-error",
        FlowIssueKind::MixMuted => "audio-flow-issue-mix-muted",
        FlowIssueKind::MixVolumeZero => "audio-flow-issue-mix-volume-zero",
        FlowIssueKind::OutputUnavailable => "audio-flow-issue-output-unavailable",
        FlowIssueKind::OutputMuted => "audio-flow-issue-output-muted",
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

fn input_detail(input: &InputFlow) -> String {
    if input.channels.is_empty() {
        return tr("audio-flow-input-unassigned");
    }
    input
        .channels
        .iter()
        .map(|channel| {
            tr_args(
                if channel.observed {
                    "audio-flow-input-assigned"
                } else {
                    "audio-flow-input-pending"
                },
                &[("channel", &channel.name)],
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn column() -> (gtk::Box, gtk::Label, gtk::Box, gtk::Viewport) {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    container.set_width_request(176);
    let heading = gtk::Label::builder()
        .accessible_role(gtk::AccessibleRole::Heading)
        .xalign(0.0)
        .build();
    heading.add_css_class("title-4");
    container.append(&heading);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let viewport = gtk::Viewport::builder()
        .child(&list)
        .scroll_to_focus(true)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&viewport)
        .build();
    container.append(&scroll);
    (container, heading, list, viewport)
}

fn flow_card(title: &str, detail: &str, status: FlowStatus) -> gtk::Button {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title_label = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    title_label.add_css_class("heading");
    top.append(&title_label);
    let badge = gtk::Label::new(Some(&tr(match status {
        FlowStatus::Active => "audio-flow-status-live",
        FlowStatus::Muted => "audio-flow-status-muted",
        FlowStatus::Idle => "audio-flow-status-idle",
        FlowStatus::Warning => "audio-flow-status-warning",
        FlowStatus::Error => "audio-flow-status-error",
    })));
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
        .wrap_mode(gtk::pango::WrapMode::WordChar)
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
    fn audio_flow_preserves_exact_recording_selection_through_missing_publication() {
        adw::init().expect("private GTK display");
        let parent = gtk::Window::new();
        let mut connected = AppSnapshot::default();
        let record = MixId::new("record").unwrap();
        let chat = FlowSelection::Mix(MixId::new("chat").unwrap());
        let recording = FlowSelection::Output(record.clone(), "openwave_recording:1:42".into());
        let identity = NodeIdentity {
            server_cookie: 1,
            object_serial: "42".into(),
        };
        Arc::make_mut(&mut connected.desired).mixes = default_mixes();
        connected.wavecast_routes = Some(Arc::new(WaveCastRoutes {
            observed_at: std::time::Instant::now(),
            publications: [(record.clone(), identity.clone())].into_iter().collect(),
            inputs: Default::default(),
        }));
        Arc::make_mut(&mut connected.recording_clients).insert(
            record.clone(),
            vec![RecordingClient {
                identity: NodeIdentity {
                    server_cookie: 1,
                    object_serial: "43".into(),
                },
                name: "Fixture recorder".into(),
            }],
        );
        let mut idle = connected.clone();
        idle.recording_clients = Arc::default();
        let mut missing = idle.clone();
        missing.wavecast_routes = None;
        let view = AudioFlowWindow::new(&parent, Arc::new(connected));
        let last_step = || {
            view.trace_steps
                .last_child()
                .unwrap()
                .downcast::<gtk::Label>()
                .unwrap()
                .text()
        };
        view.card(&recording).unwrap().emit_clicked();
        assert!(last_step().contains("Connected apps: Fixture recorder"));

        view.render(Arc::new(missing.clone()));
        assert_eq!(view.selection.borrow().as_ref(), Some(&recording));
        assert!(view.card(&recording).is_none());
        assert!(view.trace_steps.first_child().is_none());
        assert_eq!(
            view.trace_summary.text().as_str(),
            "Selected recording output is unavailable"
        );

        view.render(Arc::new(idle.clone()));
        let recording_card = view.card(&recording).unwrap();
        assert!(recording_card.has_css_class("openwave-flow-selected"));
        assert!(recording_card.has_css_class("openwave-flow-idle"));
        assert_eq!(
            view.trace_summary.text().as_str(),
            "Signal trace for output 'Recording output'"
        );
        assert!(last_step().contains("No connected apps"));

        view.render(Arc::new(missing.clone()));
        view.card(&chat).unwrap().emit_clicked();
        view.render(Arc::new(idle.clone()));
        assert_eq!(view.selection.borrow().as_ref(), Some(&chat));
        assert!(
            view.card(&chat)
                .unwrap()
                .has_css_class("openwave-flow-selected")
        );

        view.card(&recording).unwrap().emit_clicked();
        view.render(Arc::new(missing.clone()));
        let mut replaced = idle.clone();
        Arc::make_mut(replaced.wavecast_routes.as_mut().unwrap())
            .publications
            .insert(
                record.clone(),
                NodeIdentity {
                    server_cookie: 2,
                    ..identity
                },
            );
        view.render(Arc::new(replaced));
        let replacement = FlowSelection::Output(record.clone(), "openwave_recording:2:42".into());
        assert!(
            !view
                .card(&replacement)
                .unwrap()
                .has_css_class("openwave-flow-selected")
        );
        assert!(matches!(
            view.selection.borrow().as_ref(),
            Some(FlowSelection::Mix(_))
        ));

        view.render(Arc::new(idle.clone()));
        assert!(
            !view
                .card(&recording)
                .unwrap()
                .has_css_class("openwave-flow-selected")
        );
        view.card(&recording).unwrap().emit_clicked();
        Arc::make_mut(&mut missing.desired)
            .mixes
            .shift_remove(&record);
        view.render(Arc::new(missing));
        view.render(Arc::new(idle));
        assert!(
            !view
                .card(&recording)
                .unwrap()
                .has_css_class("openwave-flow-selected")
        );
        view.window.destroy();
        parent.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn audio_flow_cards_refresh_send_levels_and_master_mute() {
        adw::init().expect("private GTK display");
        let parent = gtk::Window::new();
        let mut snapshot = AppSnapshot::default();
        let voice = SourceId::new("voice").unwrap();
        let personal = MixId::new("personal").unwrap();
        let chat = MixId::new("chat").unwrap();
        let mut source = Source::new("Fixture Voice".into(), SourceKind::Device);
        source.id = voice.clone();
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.mixes = default_mixes();
        desired.sources.insert(voice.clone(), source);
        desired.matrix.cells.insert(
            format!("{voice}.{personal}"),
            LevelState {
                volume: 0.9,
                ..LevelState::default()
            },
        );
        desired.matrix.cells.insert(
            format!("{voice}.{chat}"),
            LevelState {
                volume: 0.35,
                muted: true,
                ..LevelState::default()
            },
        );
        let view = AudioFlowWindow::new(&parent, Arc::new(snapshot.clone()));
        parent.present();
        view.window.present();
        let detail = |card: &gtk::Button| {
            card.child()
                .unwrap()
                .last_child()
                .unwrap()
                .downcast::<gtk::Label>()
                .unwrap()
                .text()
        };
        let selection = FlowSelection::Source(voice.clone());
        let card = view.card(&selection).unwrap();
        assert!(card.grab_focus());
        card.emit_clicked();
        let initial = detail(&card);
        assert!(initial.contains("\nPersonal Mix · 90%\n"));
        assert!(initial.contains("\nChat Mix · 35% · Muted\n"));
        assert!(initial.lines().any(|line| line == "Record Mix · 0% · Off"));

        Arc::make_mut(&mut snapshot.pending_cells).insert(
            format!("{voice}.{personal}"),
            LevelState {
                volume: 0.62,
                ..LevelState::default()
            },
        );
        view.render(Arc::new(snapshot.clone()));
        let updated_card = view.card(&selection).unwrap();
        assert!(detail(&updated_card).contains("\nPersonal Mix · 62%\n"));
        assert!(updated_card.has_css_class("openwave-flow-selected"));
        assert!(updated_card.is_focus());
        assert!(view.trace_summary.text().contains("Fixture Voice"));

        Arc::make_mut(&mut snapshot.desired).matrix.volumes.insert(
            personal.clone(),
            LevelState {
                volume: 0.75,
                muted: true,
                ..LevelState::default()
            },
        );
        view.render(Arc::new(snapshot.clone()));
        assert!(
            detail(&view.card(&FlowSelection::Mix(personal.clone())).unwrap())
                .starts_with("Master 75% · Muted\n")
        );

        i18n::set_language(UiLanguage::German);
        view.render(Arc::new(snapshot));
        assert!(detail(&view.card(&selection).unwrap()).contains("\nChat Mix · 35 % · Stumm\n"));
        assert!(
            detail(&view.card(&FlowSelection::Mix(personal)).unwrap())
                .starts_with("Master 75 % · Stumm\n")
        );
        i18n::set_language(UiLanguage::English);
        view.window.destroy();
        parent.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn audio_flow_refresh_preserves_focused_and_manually_scrolled_viewports() {
        adw::init().expect("private GTK display");
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let parent = gtk::Window::new();
        let mut snapshot = AppSnapshot::default();
        snapshot.captures = Arc::new(
            (1..=16)
                .map(|number| CaptureSnapshot {
                    identity: NodeIdentity {
                        server_cookie: 1,
                        object_serial: number.to_string(),
                    },
                    node_id: number,
                    node_name: format!("fixture_input_{number}"),
                    name: format!("Fixture input {number}"),
                    muted: Observation::Known(false),
                    channels: Some(2),
                    properties: Map::new(),
                })
                .collect(),
        );
        let selection =
            FlowSelection::Input(InputId::Capture(snapshot.captures[15].identity.clone()));
        let view = AudioFlowWindow::new(&parent, Arc::new(snapshot.clone()));
        parent.present();
        view.window.present();
        let settle = || {
            let frames = Rc::new(Cell::new(0));
            let frame_count = frames.clone();
            view.window.add_tick_callback(move |_, _| {
                frame_count.set(frame_count.get() + 1);
                if frame_count.get() == 2 {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while frames.get() < 2 {
                while context.pending() {
                    context.iteration(false);
                }
                assert!(std::time::Instant::now() < deadline, "GTK layout deadline");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        settle();
        let adjustment = view.graph_viewports[1].vadjustment().unwrap();
        let bottom = adjustment.upper() - adjustment.page_size();
        assert!(bottom > 40.0);
        let card = view.card(&selection).unwrap();
        assert!(card.grab_focus());
        card.emit_clicked();
        adjustment.set_value(bottom);
        settle();

        Arc::make_mut(&mut snapshot.captures)[15].name = "Fixture input AB".into();
        view.render(Arc::new(snapshot.clone()));
        settle();
        assert!(view.card(&selection).unwrap().is_focus());
        assert!((adjustment.value() - bottom).abs() <= 1.0);

        adjustment.set_value(24.0);
        settle();
        Arc::make_mut(&mut snapshot.captures)[15].name = "Fixture input CD".into();
        view.render(Arc::new(snapshot));
        settle();
        assert!(view.card(&selection).unwrap().is_focus());
        assert!((adjustment.value() - 24.0).abs() <= 1.0);
        view.window.destroy();
        parent.destroy();
    }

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
            name: "Fixture Wave Capture".into(),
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
            volume: 1.0,
            muted: false,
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
                headphone_muted: Some(false),
                monitor_linear: Some(false),
                monitor_effects: Some(true),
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

        let input = FlowSelection::Input(
            view.graph
                .borrow()
                .as_ref()
                .unwrap()
                .inputs
                .iter()
                .find(|input| input.name == "Fixture Wave Capture")
                .unwrap()
                .id
                .clone(),
        );
        let input_card = view.card(&input).unwrap();
        assert!(input_card.grab_focus());
        input_card.emit_clicked();
        assert_eq!(
            view.trace_summary.text().as_str(),
            "Signal trace for input 'Fixture Wave Capture'"
        );
        assert!(input_card.has_css_class("openwave-flow-selected"));
        assert!(view.source_cards.borrow()[&mic].has_css_class("openwave-flow-highlighted"));
        assert!(view.mix_cards.borrow()[&personal].has_css_class("openwave-flow-highlighted"));
        assert!(
            view.card(&FlowSelection::Output(
                personal.clone(),
                "alsa_output.mk2".into()
            ))
            .unwrap()
            .has_css_class("openwave-flow-highlighted")
        );

        Arc::make_mut(&mut snapshot.captures)[0].name = "Renamed Wave Capture".into();
        view.render(Arc::new(snapshot.clone()));
        assert_eq!(view.selection.borrow().as_ref(), Some(&input));
        assert!(view.card(&input).unwrap().is_focus());
        assert_eq!(
            view.trace_summary.text().as_str(),
            "Signal trace for input 'Renamed Wave Capture'"
        );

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
        // Raw 0 is PC only on vendor-block devices, so nothing is self-monitored.
        state.monitor_mix = Some(0);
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
        view.render(Arc::new(snapshot.clone()));
        assert!(view.card(&issue.target).is_none());
        let fallback = view.selection.borrow().clone().unwrap();
        assert!(matches!(fallback, FlowSelection::Mix(_)));
        assert!(view.card(&fallback).unwrap().is_focus());

        let disconnected = view.card(&input).unwrap();
        assert!(disconnected.grab_focus());
        disconnected.emit_clicked();
        Arc::make_mut(&mut snapshot.captures).clear();
        view.render(Arc::new(snapshot));
        assert!(view.card(&input).is_none());
        assert_eq!(view.selection.borrow().as_ref(), Some(&fallback));
        assert!(view.card(&fallback).unwrap().is_focus());
        disconnected.emit_clicked();
        assert_eq!(view.selection.borrow().as_ref(), Some(&fallback));

        view.window.destroy();
        parent.destroy();
    }
}

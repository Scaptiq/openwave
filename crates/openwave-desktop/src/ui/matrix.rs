use super::{
    components::{
        fader::{Fader, FaderChange, LevelMute},
        fx::{FxControls, PluginAction},
        level_meter::LevelMeter,
    },
    dialogs,
    smart_switch::SmartSwitchControls,
};
use crate::i18n::{tr, tr_args};
use crate::{Submit, icons::Icons};
use adw::prelude::*;
use gtk::{gdk, glib};
use openwave_core::{
    model::*,
    routing::{claim_streams, eligible_output, resolve_mix_outputs},
};
use openwave_runtime::controller::{AppCommand, EditTiming};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
};

type Latest = Rc<RefCell<Arc<AppSnapshot>>>;

pub struct MatrixView {
    pub widget: gtk::Box,
    state: Rc<MatrixState>,
}
struct MatrixState {
    grid: gtk::Grid,
    corner: gtk::Box,
    stack: gtk::Stack,
    fixed_layout: Option<MixerLayout>,
    compact_root: gtk::Box,
    matrix_scroll: gtk::ScrolledWindow,
    compact_scroll: gtk::ScrolledWindow,
    compact_channels: gtk::Box,
    compact_separator: gtk::Separator,
    compact_master_slot: gtk::Box,
    listening_mix: gtk::DropDown,
    listening_output: gtk::DropDown,
    smart_switch_menu: gtk::MenuButton,
    smart_switch_body: gtk::Box,
    listening_smart_switch: RefCell<Option<(MixId, SmartSwitchControls)>>,
    layout_selector: gtk::DropDown,
    compact_scope: gtk::DropDown,
    compact_scope_entries: RefCell<Vec<(CompactMixerView, String)>>,
    listening_mix_entries: RefCell<Vec<(MixId, String)>>,
    listening_output_entries: RefCell<Vec<(Option<String>, String)>>,
    icons: Rc<Icons>,
    submit: Submit,
    latest: Latest,
    updating: Rc<Cell<bool>>,
    rows: RefCell<HashMap<SourceId, SourceRow>>,
    headers: RefCell<HashMap<MixId, MixHeader>>,
    cells: RefCell<HashMap<(SourceId, MixId), MixCell>>,
    source_order: RefCell<Vec<SourceId>>,
    mix_order: RefCell<Vec<MixId>>,
    mix_drag: RefCell<Option<MixId>>,
    compact_key: RefCell<Option<(MixerLayout, Option<MixId>, Vec<SourceId>)>>,
    compact_rows: RefCell<HashMap<SourceId, CompactChannelStrip>>,
    compact_master: RefCell<Option<CompactMasterStrip>>,
}
struct CompactChannelStrip {
    widget: gtk::Box,
    icon: gtk::Box,
    title: gtk::Label,
    status: gtk::Label,
    fader: Fader,
    meter: LevelMeter,
    fx: FxControls,
    meter_key: String,
}
struct CompactMasterStrip {
    icon: gtk::Box,
    title: gtk::Label,
    output: gtk::Label,
    listen: gtk::Button,
    fader: Fader,
    meter: LevelMeter,
    meter_key: String,
}
struct SourceRow {
    widget: gtk::Box,
    icon: gtk::Box,
    title: gtk::Label,
    group: gtk::Label,
    status: gtk::Label,
    switch: gtk::Button,
    remove: gtk::Button,
    leave: gtk::Button,
    fader: Fader,
    meter: LevelMeter,
    fx: Option<FxControls>,
    meter_key: String,
}
struct MixCell {
    widget: gtk::Stack,
    add: gtk::Button,
    fader: Fader,
    meter: LevelMeter,
    /// The fader track holding the scale over its level meter.
    track: gtk::Widget,
    level_menu: gtk::MenuButton,
    level_popup: gtk::Box,
}
impl MixCell {
    fn set_inline_scale(&self, inline: bool) {
        let was_inline = !self.level_menu.is_visible();
        if was_inline == inline {
            return;
        }
        let restore_focus = self.level_has_focus();
        if inline {
            self.level_menu.popdown();
            self.level_menu.set_child(gtk::Widget::NONE);
            self.level_menu.set_visible(false);
            self.level_popup.remove(&self.track);
            self.fader
                .widget
                .insert_child_after(&self.track, Some(&self.fader.mute));
            self.fader
                .widget
                .insert_child_after(&self.fader.percent, Some(&self.track));
        } else {
            self.fader.widget.remove(&self.track);
            self.fader.widget.remove(&self.fader.percent);
            self.level_popup.append(&self.track);
            self.level_menu.set_child(Some(&self.fader.percent));
            self.level_menu.set_visible(true);
        }
        if restore_focus {
            self.focus_level();
        }
    }

    fn level_has_focus(&self) -> bool {
        self.fader.scale.has_focus()
            || self
                .level_menu
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_WITHIN)
    }

    fn focus_level(&self) {
        if self.level_menu.is_visible() {
            self.level_menu.grab_focus();
        } else {
            self.fader.scale.grab_focus();
        }
    }
}
struct MixHeader {
    widget: gtk::Box,
    drag_area: gtk::Box,
    smart_switch: super::smart_switch::SmartSwitchControls,
    icon: gtk::Box,
    title: gtk::Label,
    subtitle: gtk::Label,
    output: gtk::Label,
    fader: Fader,
    meter: LevelMeter,
    output_list: gtk::ListBox,
    output_names: Rc<RefCell<Vec<String>>>,
    output_entries: RefCell<Vec<(String, String)>>,
    output_selected: Rc<RefCell<Vec<String>>>,
    add_source: gtk::MenuButton,
    remove_source: gtk::MenuButton,
    always_show_sliders: gtk::CheckButton,
    listen: gtk::Button,
    menu: gtk::MenuButton,
    remove: gtk::Button,
    delete_hint: gtk::Label,
    meter_key: String,
}

#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "OpenWaveMatrixMixDrag")]
struct MixDrag(MixId);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MixDropSide {
    Before,
    After,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MixSourcePicker {
    Add,
    Remove,
}

#[derive(Clone, Copy, PartialEq)]
enum MixSourceChoice {
    Add,
    Remove { level: f64, muted: bool },
}

impl MixSourceChoice {
    fn command(self, source: SourceId, mix: MixId) -> AppCommand {
        match self {
            Self::Add => AppCommand::AddMixSend { source, mix },
            Self::Remove { level, muted } => AppCommand::RemoveMixSend {
                source,
                mix,
                expected_level: level,
                expected_muted: muted,
            },
        }
    }
}

fn css(widget: &impl IsA<gtk::Widget>, class: &str, enabled: bool) {
    if enabled {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

fn bind_master_mute_style(
    card: &gtk::Box,
    title: &gtk::Label,
    icon: &gtk::Box,
    mute: &gtk::ToggleButton,
) {
    title.add_css_class("openwave-master-title");
    icon.add_css_class("openwave-master-icon");
    let card = card.downgrade();
    mute.connect_toggled(move |mute| {
        if let Some(card) = card.upgrade() {
            css(&card, "openwave-master-muted", mute.is_active());
        }
    });
}

fn render_master_mute_label(mute: &gtk::ToggleButton, mix: &Mix) {
    let label = tr_args("matrix-mute-mix", &[("mix", &mix.name)]);
    mute.update_property(&[gtk::accessible::Property::Label(&label)]);
}
fn reserve(widget: &impl IsA<gtk::Widget>, visible: bool) {
    widget.set_opacity(if visible { 1.0 } else { 0.0 });
    widget.set_sensitive(visible);
    widget.set_can_target(visible);
}
fn label(text: &str, width: i32, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .width_chars(width)
        .max_width_chars(width)
        .build();
    if !class.is_empty() {
        label.add_css_class(class);
    }
    label
}
fn padding(widget: &impl IsA<gtk::Widget>, horizontal: i32, vertical: i32) {
    widget.set_margin_start(horizontal);
    widget.set_margin_end(horizontal);
    widget.set_margin_top(vertical);
    widget.set_margin_bottom(vertical);
}
fn button(icons: &Icons, icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .tooltip_text(tooltip)
        .build();
    button.set_child(Some(&icons.image(icon, 16)));
    button.add_css_class("flat");
    button.add_css_class("circular");
    button
}
fn menu_button(
    pop: &gtk::Popover,
    body: &gtk::Box,
    title: &str,
    callback: impl Fn() + 'static,
) -> gtk::Button {
    let button = gtk::Button::with_label(title);
    button.add_css_class("flat");
    let weak = pop.downgrade();
    let callback: Rc<dyn Fn()> = Rc::new(callback);
    button.connect_clicked(move |_| {
        if let Some(pop) = weak.upgrade() {
            pop.popdown();
        }
        let callback = callback.clone();
        glib::idle_add_local_once(move || callback());
    });
    body.append(&button);
    button
}
fn parent(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Window> {
    widget.root()?.downcast::<gtk::Window>().ok()
}

impl MatrixView {
    pub fn new(icons: Rc<Icons>, submit: Submit) -> Self {
        Self::build(icons, submit, None)
    }

    pub fn new_compact(icons: Rc<Icons>, submit: Submit, layout: MixerLayout) -> Self {
        assert!(
            layout.is_compact(),
            "a detached mixer needs a compact layout"
        );
        Self::build(icons, submit, Some(layout))
    }

    fn build(icons: Rc<Icons>, submit: Submit, fixed_layout: Option<MixerLayout>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.add_css_class("openwave-matrix");
        let listening_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        listening_toolbar.set_margin_start(12);
        listening_toolbar.set_margin_end(12);
        listening_toolbar.set_margin_top(8);
        listening_toolbar.set_margin_bottom(4);
        listening_toolbar.append(&gtk::Label::new(Some(&tr("matrix-listening"))));
        let listening_mix = gtk::DropDown::from_strings(&[]);
        listening_mix.set_widget_name("listening-mix");
        listening_mix.set_hexpand(false);
        listening_mix.set_size_request(150, -1);
        listening_mix.update_property(&[gtk::accessible::Property::Label(&tr(
            "matrix-listening-mix",
        ))]);
        listening_toolbar.append(&listening_mix);
        listening_toolbar.append(&gtk::Label::new(Some(&tr("matrix-on"))));
        let listening_output = gtk::DropDown::from_strings(&[]);
        listening_output.set_widget_name("listening-output");
        listening_output.set_hexpand(false);
        listening_output.set_size_request(190, -1);
        listening_output.update_property(&[gtk::accessible::Property::Label(&tr(
            "matrix-listening-output",
        ))]);
        // The default popup exposes the label but can leave its selectable
        // row unnamed. Keep the visual and accessible names in sync on bind.
        let output_rows = gtk::SignalListItemFactory::new();
        // The popup has its own selection while navigating. Compare item
        // identity against the dropdown's committed selection for the check.
        let committed_item = gtk::PropertyExpression::new(
            gtk::DropDown::static_type(),
            Some(gtk::ObjectExpression::new(&listening_output)),
            "selected-item",
        );
        let row_item = gtk::PropertyExpression::new(
            gtk::ListItem::static_type(),
            gtk::Expression::NONE,
            "item",
        );
        let check_opacity = gtk::ClosureExpression::new::<f64>(
            [committed_item, row_item],
            glib::closure_local!(|_row: glib::Object,
                                  committed: Option<glib::Object>,
                                  item: Option<glib::Object>| {
                if item.is_some() && committed == item {
                    1.0
                } else {
                    0.0
                }
            }),
        );
        output_rows.connect_setup(move |_, object| {
            let row = object.downcast_ref::<gtk::ListItem>().unwrap();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            content.append(&gtk::Label::builder().xalign(0.0).build());
            let check = gtk::Image::builder()
                .icon_name("object-select-symbolic")
                .accessible_role(gtk::AccessibleRole::Presentation)
                .opacity(0.0)
                .build();
            check_opacity.bind(&check, "opacity", Some(row));
            content.append(&check);
            row.set_child(Some(&content));
        });
        output_rows.connect_bind(|_, object| {
            let row = object.downcast_ref::<gtk::ListItem>().unwrap();
            let item = row.item().and_downcast::<gtk::StringObject>().unwrap();
            let label = row
                .child()
                .and_then(|content| content.first_child())
                .and_downcast::<gtk::Label>()
                .unwrap();
            let name = item.string();
            label.set_label(&name);
            row.set_accessible_label(&name);
        });
        listening_output.set_list_factory(Some(&output_rows));
        listening_toolbar.append(&listening_output);
        let smart_switch_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        padding(&smart_switch_body, 8, 8);
        let smart_switch_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .min_content_width(300)
            .max_content_height(400)
            .child(&smart_switch_body)
            .build();
        let smart_switch_popover = gtk::Popover::builder().child(&smart_switch_scroll).build();
        let smart_switch_menu = gtk::MenuButton::builder()
            .label(tr("matrix-smart-switch"))
            .tooltip_text(tr("matrix-smart-switch-settings"))
            .popover(&smart_switch_popover)
            .sensitive(false)
            .build();
        smart_switch_menu.set_widget_name("listening-smart-switch");
        listening_toolbar.append(&smart_switch_menu);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        listening_toolbar.append(&spacer);
        let add_source_compact = gtk::Button::with_label(&tr("matrix-add-source"));
        add_source_compact.add_css_class("openwave-add-source");
        let layout_label = gtk::Label::new(Some(&tr("matrix-layout")));
        layout_label.add_css_class("dim-label");
        listening_toolbar.append(&layout_label);
        let layout_selector = gtk::DropDown::from_strings(&[
            &tr("matrix-layout-matrix"),
            &tr("matrix-layout-vertical"),
            &tr("matrix-layout-horizontal"),
        ]);
        layout_selector.set_widget_name("mixer-layout");
        layout_selector.set_hexpand(false);
        layout_selector.update_property(&[gtk::accessible::Property::Label(&tr(
            "matrix-layout-accessible",
        ))]);
        listening_toolbar.append(&layout_selector);
        if fixed_layout.is_none() {
            widget.append(&listening_toolbar);
        }

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.set_hexpand(true);
        widget.append(&stack);

        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .build();
        if fixed_layout.is_none() {
            stack.add_named(&scroll, Some("matrix"));
        }
        let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 10);
        scroll.set_child(Some(&wrapper));
        // The add buttons live in the grid's otherwise empty top-left cell,
        // above the source column, instead of spending a row of their own.
        let corner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        corner.set_size_request(400, 64);
        corner.set_valign(gtk::Align::End);
        corner.set_margin_bottom(6);
        let grid = gtk::Grid::builder()
            .row_spacing(6)
            .column_spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        wrapper.append(&grid);

        let compact_page = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let editing_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        padding(&editing_toolbar, 12, 4);
        let editing_label = gtk::Label::new(Some(&tr("matrix-compact-editing")));
        editing_label.add_css_class("heading");
        editing_toolbar.append(&editing_label);
        let compact_scope = gtk::DropDown::from_strings(&[]);
        compact_scope.set_widget_name("compact-scope");
        compact_scope.set_size_request(168, -1);
        compact_scope.update_property(&[gtk::accessible::Property::Label(&tr(
            "matrix-compact-scope",
        ))]);
        editing_toolbar.append(&compact_scope);
        let editing_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        editing_spacer.set_hexpand(true);
        editing_toolbar.append(&editing_spacer);
        editing_toolbar.append(&add_source_compact);
        compact_page.append(&editing_toolbar);

        let compact_root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        compact_root.set_widget_name("compact-view");
        compact_root.set_vexpand(true);
        padding(&compact_root, 12, 8);
        let compact_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .build();
        let compact_channels = gtk::Box::new(gtk::Orientation::Vertical, 6);
        compact_channels.set_widget_name("compact-channels");
        compact_scroll.set_child(Some(&compact_channels));
        compact_root.append(&compact_scroll);
        let compact_separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        compact_root.append(&compact_separator);
        let compact_master_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        compact_root.append(&compact_master_slot);
        compact_page.append(&compact_root);
        stack.add_named(&compact_page, Some("compact"));
        stack.set_visible_child_name(if fixed_layout.is_some() {
            "compact"
        } else {
            "matrix"
        });

        let state = Rc::new(MatrixState {
            grid,
            corner: corner.clone(),
            stack,
            fixed_layout,
            compact_root,
            matrix_scroll: scroll,
            compact_scroll,
            compact_channels,
            compact_separator,
            compact_master_slot,
            listening_mix,
            listening_output,
            smart_switch_menu,
            smart_switch_body,
            listening_smart_switch: RefCell::new(None),
            layout_selector,
            compact_scope,
            compact_scope_entries: RefCell::new(Vec::new()),
            listening_mix_entries: RefCell::new(Vec::new()),
            listening_output_entries: RefCell::new(Vec::new()),
            icons,
            submit,
            latest: Rc::new(RefCell::new(Arc::new(AppSnapshot::default()))),
            updating: Rc::new(Cell::new(false)),
            rows: RefCell::new(HashMap::new()),
            headers: RefCell::new(HashMap::new()),
            cells: RefCell::new(HashMap::new()),
            source_order: RefCell::new(Vec::new()),
            mix_order: RefCell::new(Vec::new()),
            mix_drag: RefCell::new(None),
            compact_key: RefCell::new(None),
            compact_rows: RefCell::new(HashMap::new()),
            compact_master: RefCell::new(None),
        });
        {
            let weak = Rc::downgrade(&state);
            state
                .listening_mix
                .connect_selected_notify(move |selector| {
                    let Some(state) = weak.upgrade() else { return };
                    if state.updating.get() {
                        return;
                    }
                    let index = selector.selected() as usize;
                    if let Some((mix, _)) = state.listening_mix_entries.borrow().get(index).cloned()
                    {
                        (state.submit)(AppCommand::ListenToMix { mix });
                    }
                });
        }
        {
            let weak = Rc::downgrade(&state);
            state
                .listening_output
                .connect_selected_notify(move |selector| {
                    let Some(state) = weak.upgrade() else { return };
                    if state.updating.get() {
                        return;
                    }
                    let index = selector.selected() as usize;
                    if let Some((Some(choice), _)) =
                        state.listening_output_entries.borrow().get(index).cloned()
                    {
                        (state.submit)(AppCommand::SetListeningOutput { choice });
                    }
                });
        }
        {
            let weak = Rc::downgrade(&state);
            state
                .layout_selector
                .connect_selected_notify(move |selector| {
                    let Some(state) = weak.upgrade() else { return };
                    if state.fixed_layout.is_some() || state.updating.get() {
                        return;
                    }
                    let layout = match selector.selected() {
                        1 => MixerLayout::CompactVertical,
                        2 => MixerLayout::CompactHorizontal,
                        _ => MixerLayout::Matrix,
                    };
                    if state.latest.borrow().preferences.layout != layout {
                        (state.submit)(AppCommand::SetPreferences {
                            changes: PreferencesEdit {
                                layout: Some(layout),
                                ..PreferencesEdit::default()
                            },
                        });
                    }
                });
        }
        {
            let weak = Rc::downgrade(&state);
            state
                .compact_scope
                .connect_selected_notify(move |selector| {
                    let Some(state) = weak.upgrade() else { return };
                    if state.updating.get() {
                        return;
                    }
                    let view = state
                        .compact_scope_entries
                        .borrow()
                        .get(selector.selected() as usize)
                        .map(|(view, _)| view.clone());
                    let layout = state
                        .fixed_layout
                        .unwrap_or(state.latest.borrow().preferences.layout);
                    if let Some(view) = view
                        && *state.latest.borrow().preferences.compact_view_for(layout) != view
                    {
                        let changes = if layout == MixerLayout::CompactHorizontal {
                            PreferencesEdit {
                                compact_view_horizontal: Some(view),
                                ..PreferencesEdit::default()
                            }
                        } else {
                            PreferencesEdit {
                                compact_view: Some(view),
                                ..PreferencesEdit::default()
                            }
                        };
                        (state.submit)(AppCommand::SetPreferences { changes });
                    }
                });
        }
        {
            let weak = Rc::downgrade(&state);
            add_source_compact.connect_clicked(move |button| {
                if let (Some(state), Some(parent)) = (weak.upgrade(), parent(button)) {
                    let snapshot = state.latest.borrow().clone();
                    dialogs::add_source(
                        &parent,
                        snapshot,
                        state.icons.clone(),
                        state.submit.clone(),
                    );
                }
            });
        }
        for (title, class, source) in [
            ("matrix-add-source", "openwave-add-source", true),
            ("matrix-add-mix", "openwave-add-mix", false),
        ] {
            let button = gtk::Button::with_label(&tr(title));
            button.add_css_class(class);
            corner.append(&button);
            let weak = Rc::downgrade(&state);
            button.connect_clicked(move |button| {
                if let (Some(state), Some(parent)) = (weak.upgrade(), parent(button)) {
                    let snapshot = state.latest.borrow().clone();
                    if source {
                        dialogs::add_source(
                            &parent,
                            snapshot,
                            state.icons.clone(),
                            state.submit.clone(),
                        );
                    } else {
                        dialogs::add_mix(
                            &parent,
                            snapshot,
                            state.icons.clone(),
                            state.submit.clone(),
                        );
                    }
                }
            });
        }
        Self { widget, state }
    }
    pub(crate) fn scroll_positions(&self) -> [(f64, f64); 2] {
        [&self.state.matrix_scroll, &self.state.compact_scroll]
            .map(|scroll| (scroll.hadjustment().value(), scroll.vadjustment().value()))
    }

    pub(crate) fn restore_positions(&self, positions: [(f64, f64); 2]) {
        for (scroll, (horizontal, vertical)) in
            [&self.state.matrix_scroll, &self.state.compact_scroll]
                .into_iter()
                .zip(positions)
        {
            let frames = Cell::new(0);
            scroll.add_tick_callback(move |scroll, _| {
                scroll.hadjustment().set_value(horizontal);
                scroll.vadjustment().set_value(vertical);
                frames.set(frames.get() + 1);
                if frames.get() >= 2 {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        }
    }

    pub fn render(&self, snapshot: Arc<AppSnapshot>) {
        let previous = self.state.latest.replace(snapshot.clone());
        let desired_changed = !Arc::ptr_eq(&previous.desired, &snapshot.desired);
        let layout = self
            .state
            .fixed_layout
            .unwrap_or(snapshot.preferences.layout);
        let layout_changed = (self.state.fixed_layout.is_none()
            && previous.preferences.layout != snapshot.preferences.layout)
            || previous.preferences.compact_view_for(layout)
                != snapshot.preferences.compact_view_for(layout);
        let data_changed = desired_changed
            || layout_changed
            || !Arc::ptr_eq(&previous.pending_cells, &snapshot.pending_cells)
            || !Arc::ptr_eq(&previous.pending_fx, &snapshot.pending_fx)
            || !Arc::ptr_eq(&previous.captures, &snapshot.captures)
            || !Arc::ptr_eq(&previous.streams, &snapshot.streams)
            || !Arc::ptr_eq(&previous.outputs, &snapshot.outputs)
            || previous.default_output != snapshot.default_output;
        let topology_changed = self.state.fixed_layout.is_none()
            && (!self
                .state
                .source_order
                .borrow()
                .iter()
                .eq(snapshot.desired.sources.keys())
                || !self
                    .state
                    .mix_order
                    .borrow()
                    .iter()
                    .eq(snapshot.desired.mixes.keys()));
        self.state.updating.set(true);
        if topology_changed {
            self.state.rebuild(&snapshot);
        }
        if self.state.fixed_layout.is_none() {
            let refresh_cells = topology_changed
                || previous.preferences.matrix_hidden_faders
                    != snapshot.preferences.matrix_hidden_faders;
            self.state
                .render_fader_display(&snapshot.preferences, refresh_cells);
        }
        if data_changed || topology_changed {
            if self.state.fixed_layout.is_none() {
                self.state.render_listening_controls(&snapshot);
                self.state.render_data(&snapshot, &previous);
            }
            self.state.render_compact(&snapshot, &previous, layout);
        }
        self.widget.set_sensitive(matches!(
            snapshot.lifecycle,
            Lifecycle::Starting | Lifecycle::Running
        ));
        self.state.updating.set(false);
        if self.widget.is_mapped() {
            if layout == MixerLayout::Matrix {
                for (id, row) in self.state.rows.borrow().iter() {
                    row.meter.push(channel_peak(&snapshot, id));
                }
                for ((source, mix), cell) in self.state.cells.borrow().iter() {
                    cell.meter.push(send_peak(&snapshot, source, mix));
                }
                for header in self.state.headers.borrow().values() {
                    let peak = snapshot
                        .meters
                        .get(&header.meter_key)
                        .copied()
                        .unwrap_or(0.0)
                        .clamp(0.0, 1.0);
                    header.meter.push(peak);
                }
            } else {
                let editing_mix = self
                    .state
                    .compact_key
                    .borrow()
                    .as_ref()
                    .and_then(|(_, mix, _)| mix.clone());
                for (id, strip) in self.state.compact_rows.borrow().iter() {
                    strip.meter.push(match &editing_mix {
                        Some(mix) => send_peak(&snapshot, id, mix),
                        None => channel_peak(&snapshot, id),
                    });
                }
                if let Some(master) = self.state.compact_master.borrow().as_ref() {
                    let peak = snapshot
                        .meters
                        .get(&master.meter_key)
                        .copied()
                        .unwrap_or(0.0)
                        .clamp(0.0, 1.0);
                    master.meter.push(peak);
                }
            }
        }
    }
}
impl MatrixState {
    fn render_fader_display(&self, preferences: &Preferences, refresh_cells: bool) {
        for (mix, header) in self.headers.borrow().iter() {
            header
                .always_show_sliders
                .set_active(!preferences.matrix_hidden_faders.contains(mix));
        }
        if refresh_cells {
            for ((_, mix), cell) in self.cells.borrow().iter() {
                cell.set_inline_scale(!preferences.matrix_hidden_faders.contains(mix));
            }
        }
    }

    fn render_listening_controls(&self, snapshot: &AppSnapshot) {
        let layout_index = match snapshot.preferences.layout {
            MixerLayout::Matrix => 0,
            MixerLayout::CompactVertical => 1,
            MixerLayout::CompactHorizontal => 2,
        };
        if self.layout_selector.selected() != layout_index {
            self.layout_selector.set_selected(layout_index);
        }
        self.stack
            .set_visible_child_name(if snapshot.preferences.layout == MixerLayout::Matrix {
                "matrix"
            } else {
                "compact"
            });

        let Ok(policy) = snapshot.desired.matrix.smart_switch() else {
            self.listening_mix.set_sensitive(false);
            self.listening_output.set_sensitive(false);
            self.smart_switch_menu.set_sensitive(false);
            return;
        };

        let mix_entries: Vec<(MixId, String)> = snapshot
            .desired
            .mixes
            .iter()
            .map(|(id, mix)| (id.clone(), mix.name.clone()))
            .collect();
        if *self.listening_mix_entries.borrow() != mix_entries {
            let labels: Vec<&str> = mix_entries.iter().map(|(_, name)| name.as_str()).collect();
            self.listening_mix
                .set_model(Some(&gtk::StringList::new(&labels)));
            *self.listening_mix_entries.borrow_mut() = mix_entries.clone();
        }
        let selected_mix = mix_entries
            .iter()
            .position(|(id, _)| id == &policy.listening_mix);
        self.listening_mix
            .set_selected(selected_mix.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32));
        self.listening_mix.set_sensitive(!mix_entries.is_empty());
        self.smart_switch_menu.set_sensitive(selected_mix.is_some());
        css(
            &self.smart_switch_menu,
            "accent",
            policy.enabled && selected_mix.is_some(),
        );
        if selected_mix.is_some() {
            let mut controls = self.listening_smart_switch.borrow_mut();
            if controls
                .as_ref()
                .is_none_or(|(mix, _)| mix != &policy.listening_mix)
            {
                if let Some((_, previous)) = controls.take() {
                    self.smart_switch_body.remove(&previous.widget);
                }
                let switch = SmartSwitchControls::for_listening_output(
                    policy.listening_mix.clone(),
                    self.submit.clone(),
                );
                self.smart_switch_body.append(&switch.widget);
                *controls = Some((policy.listening_mix.clone(), switch));
            }
            if let Some((_, controls)) = controls.as_ref() {
                controls.render(snapshot);
            }
        }

        let output_assignments = resolve_mix_outputs(
            &snapshot.desired.mixes,
            &snapshot.desired.matrix,
            &snapshot.outputs,
            snapshot.default_output.as_deref(),
            None,
        )
        .unwrap_or_default();
        let current = snapshot
            .desired
            .matrix
            .output(&policy.listening_mix)
            .to_owned();
        let resolved = output_assignments.get(&(policy.listening_mix.clone(), 0));
        let auto_label = if current == "auto" {
            match resolved {
                Some(output) => tr_args("matrix-automatic-device", &[("name", &output.name)]),
                None => tr("matrix-automatic"),
            }
        } else {
            tr("matrix-automatic")
        };
        let mut output_entries = vec![
            (Some("none".to_owned()), tr("matrix-not-monitored")),
            (Some("auto".to_owned()), auto_label),
        ];
        if policy.enabled && selected_mix.is_some() {
            // This row describes automatic routing. Selecting a physical
            // device, even the same one, represents a separate manual edit.
            let smart_switch_label = match resolved
                .filter(|output| policy.priority.contains(&output.node_name))
            {
                Some(output) => tr_args("matrix-smart-switch-device", &[("name", &output.name)]),
                None => tr("matrix-smart-switch-unavailable"),
            };
            output_entries.insert(0, (None, smart_switch_label));
        }
        for output in snapshot
            .outputs
            .iter()
            .filter(|output| eligible_output(output))
        {
            if output_entries
                .iter()
                .any(|(name, _)| name.as_ref() == Some(&output.node_name))
            {
                continue;
            }
            output_entries.push((Some(output.node_name.clone()), output.name.clone()));
        }
        if selected_mix.is_some()
            && !output_entries
                .iter()
                .any(|(name, _)| name.as_ref() == Some(&current))
        {
            output_entries.push((
                Some(current.clone()),
                tr_args("matrix-unavailable", &[("name", &current)]),
            ));
        }
        if *self.listening_output_entries.borrow() != output_entries {
            let labels: Vec<&str> = output_entries
                .iter()
                .map(|(_, label)| label.as_str())
                .collect();
            self.listening_output
                .set_model(Some(&gtk::StringList::new(&labels)));
            *self.listening_output_entries.borrow_mut() = output_entries.clone();
        }
        let selected_output = if selected_mix.is_none() {
            gtk::INVALID_LIST_POSITION
        } else {
            let choice = (!policy.enabled).then_some(current.as_str());
            output_entries
                .iter()
                .position(|(name, _)| name.as_deref() == choice)
                .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32)
        };
        self.listening_output.set_selected(selected_output);
        self.listening_output
            .set_sensitive(!mix_entries.is_empty() && selected_mix.is_some());
        self.listening_output
            .set_tooltip_text(Some(&tr(if policy.enabled {
                "matrix-smart-switch-manual-output"
            } else if matches!(current.as_str(), "auto" | "none") {
                "matrix-output-mode-description"
            } else {
                "matrix-output-primary-description"
            })));
    }

    fn render_compact(
        self: &Rc<Self>,
        snapshot: &AppSnapshot,
        previous: &AppSnapshot,
        layout: MixerLayout,
    ) {
        if layout == MixerLayout::Matrix {
            if self.compact_key.borrow().is_some() {
                while let Some(child) = self.compact_channels.first_child() {
                    self.compact_channels.remove(&child);
                }
                while let Some(child) = self.compact_master_slot.first_child() {
                    self.compact_master_slot.remove(&child);
                }
                self.compact_rows.borrow_mut().clear();
                *self.compact_master.borrow_mut() = None;
                *self.compact_key.borrow_mut() = None;
            }
            return;
        }
        let scope = self.render_compact_scope(snapshot, layout);
        let listening_mix = snapshot
            .desired
            .matrix
            .smart_switch()
            .ok()
            .map(|policy| policy.listening_mix);
        let editing_mix = match scope {
            CompactMixerView::AllChannels => None,
            CompactMixerView::Mix(id) => Some(id),
            CompactMixerView::FollowListening => listening_mix
                .clone()
                .filter(|id| snapshot.desired.mixes.contains_key(id))
                .or_else(|| snapshot.desired.mixes.keys().next().cloned()),
        };
        // Like Wave Link, a compact view of one mix lists only the channels in it.
        let source_order: Vec<_> = snapshot
            .desired
            .sources
            .keys()
            .filter(|id| {
                editing_mix
                    .as_ref()
                    .is_none_or(|mix| compact_in_mix(snapshot, id, mix))
            })
            .cloned()
            .collect();
        let key = (layout, editing_mix.clone(), source_order);
        if self.compact_key.borrow().as_ref() != Some(&key) {
            self.rebuild_compact(snapshot, layout, editing_mix.as_ref());
            *self.compact_key.borrow_mut() = Some(key);
        }

        let claims = claim_streams(&snapshot.desired.sources, &snapshot.streams);
        let playing = playing_apps(snapshot);
        let output_assignments = resolve_mix_outputs(
            &snapshot.desired.mixes,
            &snapshot.desired.matrix,
            &snapshot.outputs,
            snapshot.default_output.as_deref(),
            None,
        )
        .unwrap_or_default();

        let muted_label = tr("matrix-muted");
        for (id, strip) in self.compact_rows.borrow().iter() {
            if let Some(source) = snapshot.desired.sources.get(id) {
                strip.title.set_label(&source.name);
                strip.title.set_tooltip_text(Some(&source.name));
                fill_source_icon(&self.icons, &strip.icon, source, &playing, 22);
                let (status_text, available, waiting) = source_status(source, snapshot, &claims);
                let display_status = if !status_text.is_empty() {
                    status_text.as_str()
                } else if source.muted {
                    muted_label.as_str()
                } else {
                    ""
                };
                strip.status.set_label(display_status);
                strip.status.set_visible(!display_status.is_empty());
                css(&strip.widget, "openwave-source-waiting", waiting);
                css(&strip.widget, "openwave-muted", source.muted);
                css(&strip.title, "dim-label", !available);
                if let Some(mix) = &editing_mix {
                    let cell_key = format!("{id}.{mix}");
                    let committed = snapshot.desired.matrix.cells.get(&cell_key);
                    if let Some(level) = snapshot.pending_cells.get(&cell_key).or(committed) {
                        strip
                            .fader
                            .render(level.volume, level.muted || level.volume == 0.0);
                    } else {
                        strip.fader.render(0.0, true);
                    }
                } else {
                    strip.fader.render(source.level, source.muted);
                }
                let settings = snapshot
                    .pending_fx
                    .get(id)
                    .or(source.fx.as_ref())
                    .cloned()
                    .unwrap_or_default();
                strip.fx.set_indicator(fx_active(source, &settings));
                strip.fx.render(settings);
                strip.fx.render_plugins(&source.plugins);
            }
        }

        if let (Some(master), Some(id)) = (self.compact_master.borrow().as_ref(), &editing_mix) {
            if let Some(mix) = snapshot.desired.mixes.get(id) {
                master.title.set_label(&mix.name);
                master.title.set_tooltip_text(Some(&mix.name));
                render_master_mute_label(&master.fader.mute, mix);
                render_listen_button(&master.listen, mix, listening_mix.as_ref());
                if previous
                    .desired
                    .mixes
                    .get(id)
                    .is_some_and(|old| old.icon_name != mix.icon_name)
                {
                    while let Some(child) = master.icon.first_child() {
                        master.icon.remove(&child);
                    }
                    master.icon.append(&self.icons.image(&mix.icon_name, 22));
                }
                let level = snapshot.desired.matrix.volumes.get(id);
                master.fader.render(
                    level.map(|m| m.volume).unwrap_or(1.0),
                    level.is_some_and(|m| m.muted),
                );
                let (description, _) = mix_output_summary(id, snapshot, &output_assignments);
                master.output.set_label(&description);
                master.output.set_tooltip_text(Some(&description));
            }
        }
    }

    fn render_compact_scope(
        &self,
        snapshot: &AppSnapshot,
        layout: MixerLayout,
    ) -> CompactMixerView {
        let mut entries = vec![(CompactMixerView::AllChannels, tr("matrix-compact-all"))];
        if !snapshot.desired.mixes.is_empty() {
            entries.push((
                CompactMixerView::FollowListening,
                tr("matrix-compact-follow"),
            ));
            entries.extend(
                snapshot
                    .desired
                    .mixes
                    .iter()
                    .map(|(id, mix)| (CompactMixerView::Mix(id.clone()), mix.name.clone())),
            );
        }
        let view = snapshot.preferences.compact_view_for(layout);
        let selected = entries
            .iter()
            .position(|(item, _)| item == view)
            .unwrap_or_else(|| usize::from(entries.len() > 1));
        let effective = entries[selected].0.clone();
        if *self.compact_scope_entries.borrow() != entries {
            let labels: Vec<_> = entries.iter().map(|(_, label)| label.as_str()).collect();
            self.compact_scope
                .set_model(Some(&gtk::StringList::new(&labels)));
            *self.compact_scope_entries.borrow_mut() = entries;
        }
        if self.compact_scope.selected() != selected as u32 {
            self.compact_scope.set_selected(selected as u32);
        }
        effective
    }

    fn rebuild_compact(
        self: &Rc<Self>,
        snapshot: &AppSnapshot,
        layout: MixerLayout,
        editing_mix: Option<&MixId>,
    ) {
        while let Some(child) = self.compact_channels.first_child() {
            self.compact_channels.remove(&child);
        }
        while let Some(child) = self.compact_master_slot.first_child() {
            self.compact_master_slot.remove(&child);
        }
        self.compact_rows.borrow_mut().clear();
        *self.compact_master.borrow_mut() = None;
        let editing_mix = editing_mix.and_then(|id| snapshot.desired.mixes.get(id));
        self.compact_separator.set_visible(editing_mix.is_some());
        self.compact_master_slot.set_visible(editing_mix.is_some());

        let horizontal = layout == MixerLayout::CompactHorizontal;
        self.compact_root.set_orientation(if horizontal {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        self.compact_channels.set_orientation(if horizontal {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        self.compact_separator.set_orientation(if horizontal {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        if horizontal {
            self.compact_scroll
                .set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        } else {
            self.compact_scroll
                .set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        }

        let in_view =
            |id: &SourceId| editing_mix.is_none_or(|mix| compact_in_mix(snapshot, id, &mix.id));
        if !snapshot.desired.sources.keys().any(in_view) {
            let text = if snapshot.desired.sources.is_empty() {
                tr("matrix-empty")
            } else {
                tr("compact-mix-empty")
            };
            let empty = gtk::Label::new(Some(&text));
            empty.add_css_class("dim-label");
            empty.set_wrap(true);
            empty.set_hexpand(true);
            empty.set_vexpand(true);
            self.compact_channels.append(&empty);
        } else {
            for (id, source) in snapshot
                .desired
                .sources
                .iter()
                .filter(|(id, _)| in_view(id))
            {
                let strip = self.build_compact_channel(source, editing_mix, horizontal);
                self.compact_channels.append(&strip.widget);
                self.compact_rows.borrow_mut().insert(id.clone(), strip);
            }
        }

        if let Some(mix) = editing_mix {
            let (widget, master) = self.build_compact_master(mix, horizontal);
            self.compact_master_slot.append(&widget);
            *self.compact_master.borrow_mut() = Some(master);
        }
    }

    fn build_compact_channel(
        self: &Rc<Self>,
        source: &Source,
        editing_mix: Option<&Mix>,
        horizontal: bool,
    ) -> CompactChannelStrip {
        let orientation = if horizontal {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        };
        let widget = gtk::Box::new(orientation, if horizontal { 6 } else { 10 });
        widget.add_css_class("openwave-compact-channel");
        widget.add_css_class("card");
        if horizontal {
            widget.set_size_request(132, 240);
        } else {
            widget.set_hexpand(true);
        }

        let icon = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon.set_halign(gtk::Align::Center);
        icon.append(&self.icons.source_image(source, 22));

        let title = label(&source.name, if horizontal { 12 } else { 16 }, "heading");
        if horizontal {
            title.set_xalign(0.5);
        }
        let status = label("", if horizontal { 12 } else { 16 }, "caption");
        status.add_css_class("dim-label");
        if horizontal {
            status.set_xalign(0.5);
        }

        let fader_orientation = if horizontal {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        };
        let fader = Fader::new_with_orientation(
            fader_orientation,
            editing_mix.is_none() && source.kind == SourceKind::Device,
            &match editing_mix {
                Some(mix) => tr_args(
                    "matrix-compact-send-level",
                    &[("source", &source.name), ("mix", &mix.name)],
                ),
                None => tr_args("matrix-compact-source-level", &[("source", &source.name)]),
            },
        );
        if let Some(mix) = editing_mix {
            fader
                .scale
                .set_widget_name(&format!("compact-send-{}", source.id));
            let (sid, mid, weak) = (source.id.clone(), mix.id.clone(), Rc::downgrade(self));
            fader.connect_changed(LevelMute::FollowLevel, move |change| {
                if let Some(state) = weak.upgrade() {
                    let (level, muted, timing) = match change {
                        FaderChange::Level { level, muted } => {
                            (level, muted, EditTiming::Debounced)
                        }
                        FaderChange::Mute { level, muted } => (level, muted, EditTiming::Immediate),
                    };
                    (state.submit)(AppCommand::SetCell {
                        source: sid.clone(),
                        mix: mid.clone(),
                        level,
                        muted,
                        timing,
                    });
                }
            });
        } else {
            fader
                .scale
                .set_widget_name(&format!("compact-input-{}", source.id));
            self.bind_source_fader(&fader, source.id.clone());
        }

        let meter = fader.embed_meter();
        let (fx_button, fx) = self.build_fx_button(source, &title);

        if horizontal {
            let header = gtk::Box::new(gtk::Orientation::Vertical, 2);
            header.append(&icon);
            header.append(&title);
            header.append(&status);
            widget.append(&header);

            let strip = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            strip.set_halign(gtk::Align::Center);
            strip.set_vexpand(true);
            strip.append(&fader.widget);
            widget.append(&strip);
            widget.append(&fx_button);
        } else {
            let info = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            info.set_size_request(180, -1);
            info.append(&icon);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
            text.set_valign(gtk::Align::Center);
            text.append(&title);
            text.append(&status);
            info.append(&text);
            widget.append(&info);
            fader.widget.set_hexpand(true);
            widget.append(&fader.widget);
            widget.append(&fx_button);
        }

        CompactChannelStrip {
            widget,
            icon,
            title,
            status,
            fader,
            meter,
            fx,
            meter_key: format!("src:{}", source.id),
        }
    }

    fn build_compact_master(
        self: &Rc<Self>,
        mix: &Mix,
        horizontal: bool,
    ) -> (gtk::Box, CompactMasterStrip) {
        let orientation = if horizontal {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        };
        let widget = gtk::Box::new(orientation, if horizontal { 6 } else { 10 });
        widget.add_css_class("openwave-compact-master");
        widget.add_css_class("card");
        if horizontal {
            widget.set_size_request(152, 240);
        } else {
            widget.set_hexpand(true);
        }

        let icon = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon.set_halign(gtk::Align::Center);
        icon.append(&self.icons.image(&mix.icon_name, 22));
        let title = label(&mix.name, if horizontal { 14 } else { 16 }, "heading");
        if horizontal {
            title.set_xalign(0.5);
        }
        let output = label("", if horizontal { 14 } else { 20 }, "caption");
        output.add_css_class("dim-label");
        if horizontal {
            output.set_xalign(0.5);
        }
        let listen = self.build_listen_button(mix);

        let fader_orientation = if horizontal {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        };
        let fader = Fader::new_with_orientation(
            fader_orientation,
            false,
            &tr_args("matrix-compact-master-level", &[("mix", &mix.name)]),
        );
        fader
            .scale
            .set_widget_name(&format!("compact-master-{}", mix.id));
        bind_master_mute_style(&widget, &title, &icon, &fader.mute);
        let (mid, weak) = (mix.id.clone(), Rc::downgrade(self));
        fader.connect_changed(LevelMute::Independent, move |change| {
            if let Some(state) = weak.upgrade() {
                let (FaderChange::Level { level, muted } | FaderChange::Mute { level, muted }) =
                    change;
                (state.submit)(AppCommand::SetMaster {
                    mix: mid.clone(),
                    level,
                    muted,
                });
            }
        });

        let meter = fader.embed_meter();

        if horizontal {
            let header = gtk::Box::new(gtk::Orientation::Vertical, 2);
            header.append(&icon);
            header.append(&title);
            header.append(&output);
            widget.append(&header);

            let strip = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            strip.set_halign(gtk::Align::Center);
            strip.set_vexpand(true);
            strip.append(&fader.widget);
            widget.append(&strip);
            let badge = gtk::Label::new(Some(&tr("matrix-compact-master")));
            badge.add_css_class("caption");
            badge.add_css_class("dim-label");
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            actions.set_halign(gtk::Align::Center);
            actions.append(&badge);
            actions.append(&listen);
            widget.append(&actions);
        } else {
            let info = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            info.set_size_request(180, -1);
            info.append(&icon);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
            text.set_valign(gtk::Align::Center);
            text.append(&title);
            text.append(&output);
            info.append(&text);
            widget.append(&info);
            fader.widget.set_hexpand(true);
            widget.append(&fader.widget);
            widget.append(&listen);
        }

        (
            widget,
            CompactMasterStrip {
                icon,
                title,
                output,
                listen,
                fader,
                meter,
                meter_key: format!("mix:{}", mix.id),
            },
        )
    }

    fn bind_source_fader(self: &Rc<Self>, fader: &Fader, source: SourceId) {
        let weak = Rc::downgrade(self);
        fader.connect_changed(LevelMute::Independent, move |change| {
            if let Some(state) = weak.upgrade() {
                let command = match change {
                    FaderChange::Level { level, .. } => AppCommand::SetSourceLevel {
                        source: source.clone(),
                        level,
                    },
                    FaderChange::Mute { .. } => AppCommand::ToggleSourceMute {
                        source: source.clone(),
                    },
                };
                (state.submit)(command);
            }
        });
    }

    fn build_fx_button(
        self: &Rc<Self>,
        source: &Source,
        title: &gtk::Label,
    ) -> (gtk::MenuButton, FxControls) {
        let fx_button = gtk::MenuButton::builder()
            .label("FX")
            .valign(gtk::Align::Center)
            .tooltip_text(tr("vst3-fx-tooltip"))
            .build();
        fx_button.add_css_class("flat");
        let label_button = |button: &gtk::MenuButton, title: &gtk::Label| {
            button.update_property(&[gtk::accessible::Property::Label(&tr_args(
                "vst3-fx-accessible",
                &[("name", title.label().as_str())],
            ))]);
        };
        label_button(&fx_button, title);
        let accessible_button = fx_button.downgrade();
        title.connect_label_notify(move |title| {
            if let Some(button) = accessible_button.upgrade() {
                label_button(&button, title);
            }
        });
        let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
        let (calibration_source, calibration_state) = (source.id.clone(), Rc::downgrade(self));
        let (plugin_source, plugin_state) = (source.id.clone(), Rc::downgrade(self));
        let fx = FxControls::new(
            source.kind == SourceKind::Device,
            move |settings| {
                if let Some(state) = weak.upgrade() {
                    (state.submit)(AppCommand::SetFx {
                        source: sid.clone(),
                        settings,
                        timing: EditTiming::Debounced,
                    });
                }
            },
            move || {
                if let Some(state) = calibration_state.upgrade() {
                    (state.submit)(AppCommand::StartCalibration {
                        source: calibration_source.clone(),
                    });
                }
            },
            move |action| {
                let Some(state) = plugin_state.upgrade() else {
                    return;
                };
                let Some(expected) = state
                    .latest
                    .borrow()
                    .desired
                    .sources
                    .get(&plugin_source)
                    .map(|source| source.plugins.clone())
                else {
                    return;
                };
                let command = match action {
                    PluginAction::Bypass { entry, bypassed } => {
                        let mut plugins = expected.clone();
                        let Some(plugin) = plugins.iter_mut().find(|p| p.id == entry) else {
                            return;
                        };
                        if plugin.bypassed == bypassed {
                            return;
                        }
                        plugin.bypassed = bypassed;
                        AppCommand::EditPlugins {
                            source: plugin_source.clone(),
                            expected,
                            plugins,
                        }
                    }
                    PluginAction::Open { entry } => AppCommand::OpenPluginEditor {
                        source: plugin_source.clone(),
                        expected,
                        entry,
                    },
                };
                (state.submit)(command);
            },
        );
        fx_button.set_popover(Some(&fx.popover));
        let (sid, weak, popup) = (
            source.id.clone(),
            Rc::downgrade(self),
            fx.popover.downgrade(),
        );
        fx.plugins.connect_clicked(move |button| {
            if let (Some(state), Some(parent)) = (weak.upgrade(), parent(button)) {
                if let Some(popup) = popup.upgrade() {
                    popup.popdown();
                }
                if let Some(source) = state.latest.borrow().desired.sources.get(&sid) {
                    super::plugins::present(&parent, source.clone(), state.submit.clone());
                }
            }
        });
        (fx_button, fx)
    }

    fn rebuild(self: &Rc<Self>, snapshot: &AppSnapshot) {
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        self.rows.borrow_mut().clear();
        self.headers.borrow_mut().clear();
        self.cells.borrow_mut().clear();
        *self.source_order.borrow_mut() = snapshot.desired.sources.keys().cloned().collect();
        *self.mix_order.borrow_mut() = snapshot.desired.mixes.keys().cloned().collect();
        self.grid.attach(&self.corner, 0, 0, 1, 1);
        for (column, (id, mix)) in snapshot.desired.mixes.iter().enumerate() {
            let header = self.build_header(mix);
            self.grid.attach(&header.widget, column as i32 + 1, 0, 1, 1);
            self.headers.borrow_mut().insert(id.clone(), header);
        }
        for (index, (id, source)) in snapshot.desired.sources.iter().enumerate() {
            let row = self.build_source(source);
            self.grid.attach(&row.widget, 0, index as i32 + 1, 1, 1);
            self.rows.borrow_mut().insert(id.clone(), row);
            for (column, mid) in snapshot.desired.mixes.keys().enumerate() {
                let cell = self.build_cell(id, mid);
                self.grid
                    .attach(&cell.widget, column as i32 + 1, index as i32 + 1, 1, 1);
                self.cells
                    .borrow_mut()
                    .insert((id.clone(), mid.clone()), cell);
            }
        }
    }
    fn build_cell(self: &Rc<Self>, source: &SourceId, mix: &MixId) -> MixCell {
        let widget = gtk::Stack::new();
        widget.add_css_class("openwave-mix-cell");
        widget.add_css_class("card");
        // Padding comes from CSS, inside the card: margins here would sit
        // outside it, narrowing the card below its header's width and
        // leaving the percent label flush against the card's edge.
        widget.set_size_request(220, 64);
        let add = gtk::Button::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .icon_name("list-add-symbolic")
            .build();
        add.add_css_class("circular");
        add.set_widget_name(&format!("add-send-{source}-{mix}"));
        widget.add_child(&add);
        let (sid, mid, weak) = (source.clone(), mix.clone(), Rc::downgrade(self));
        add.connect_clicked(move |button| {
            if let Some(state) = weak.upgrade().filter(|_| button.is_mapped()) {
                let choice =
                    mix_source_choice(&state.latest.borrow(), &sid, &mid, MixSourcePicker::Add);
                if let Some(choice) = choice {
                    (state.submit)(choice.command(sid.clone(), mid.clone()));
                }
            }
        });
        let fader = Fader::new(false, &format!("{source} send to {mix}"));
        fader.scale.set_widget_name(&format!("send-{source}-{mix}"));
        widget.add_child(&fader.widget);
        let level_menu = gtk::MenuButton::builder()
            .always_show_arrow(true)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .visible(false)
            .build();
        level_menu.add_css_class("flat");
        level_menu.set_widget_name(&format!("edit-send-{source}-{mix}"));
        let level_popup = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        padding(&level_popup, 8, 8);
        level_popup.set_width_request(176);
        let popover = gtk::Popover::builder().child(&level_popup).build();
        level_menu.set_popover(Some(&popover));
        fader.widget.append(&level_menu);
        // Like Wave Link, each send shows its own post-fader level in its fader.
        let meter = fader.embed_meter();
        let (sid, mid, weak) = (source.clone(), mix.clone(), Rc::downgrade(self));
        fader.connect_changed(LevelMute::FollowLevel, move |change| {
            if let Some(state) = weak.upgrade() {
                let (level, muted, timing) = match change {
                    FaderChange::Level { level, muted } => (level, muted, EditTiming::Debounced),
                    FaderChange::Mute { level, muted } => (level, muted, EditTiming::Immediate),
                };
                (state.submit)(AppCommand::SetCell {
                    source: sid.clone(),
                    mix: mid.clone(),
                    level,
                    muted,
                    timing,
                });
            }
        });
        // Like Wave Link, a right click on a send offers to remove it from the mix.
        let context = gtk::Popover::new();
        context.set_has_arrow(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
        padding(&body, 6, 6);
        context.set_child(Some(&body));
        // A popover parented to the Stack itself breaks the Stack's page
        // mapping, so it hangs off the fader that the menu is about.
        context.set_parent(&fader.widget);
        let remove_label = gtk::Label::new(None);
        let remove = menu_button(&context, &body, "", {
            let (sid, mid, weak) = (source.clone(), mix.clone(), Rc::downgrade(self));
            move || {
                if let Some(state) = weak.upgrade() {
                    let choice = mix_source_choice(
                        &state.latest.borrow(),
                        &sid,
                        &mid,
                        MixSourcePicker::Remove,
                    );
                    if let Some(choice) = choice {
                        (state.submit)(choice.command(sid.clone(), mid.clone()));
                    }
                }
            }
        });
        remove.set_child(Some(&remove_label));
        remove.set_widget_name(&format!("remove-send-{source}-{mix}"));
        let context_click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let (sid, mid, weak, pop, anchor) = (
            source.clone(),
            mix.clone(),
            Rc::downgrade(self),
            context.downgrade(),
            fader.widget.downgrade(),
        );
        context_click.connect_pressed(move |gesture, count, x, y| {
            let (Some(state), Some(pop)) = (weak.upgrade(), pop.upgrade()) else {
                return;
            };
            let snapshot = state.latest.borrow();
            if count != 1
                || mix_source_choice(&snapshot, &sid, &mid, MixSourcePicker::Remove).is_none()
            {
                return;
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let (Some(source), Some(mix)) = (
                snapshot.desired.sources.get(&sid),
                snapshot.desired.mixes.get(&mid),
            ) else {
                return;
            };
            remove_label.set_label(&tr_args(
                "matrix-remove-from-mix-source",
                &[("source", &source.name), ("mix", &mix.name)],
            ));
            let point = anchor.upgrade().and_then(|anchor| {
                gesture
                    .widget()?
                    .compute_point(&anchor, &gtk::graphene::Point::new(x as f32, y as f32))
            });
            let (x, y) = point.map_or((x, y), |point| (f64::from(point.x()), f64::from(point.y())));
            pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            pop.popup();
        });
        widget.add_controller(context_click);
        let weak_context = context.downgrade();
        widget.connect_destroy(move |_| {
            if let Some(context) = weak_context.upgrade() {
                context.unparent();
            }
        });
        let track = meter
            .widget()
            .parent()
            .expect("an embedded meter sits in the fader track");
        MixCell {
            widget,
            add,
            fader,
            meter,
            track,
            level_menu,
            level_popup,
        }
    }
    fn build_source(self: &Rc<Self>, source: &Source) -> SourceRow {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        widget.add_css_class("openwave-source-cell");
        widget.add_css_class("card");
        widget.set_size_request(400, 64);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        padding(&content, 12, 10);
        content.set_hexpand(true);
        widget.append(&content);
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&inner);
        let handle = self.icons.image("list-drag-handle-symbolic", 14);
        handle.add_css_class("dim-label");
        handle.set_tooltip_text(Some(&tr("matrix-drag-handle")));
        inner.append(&handle);
        let icon = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon.append(&self.icons.source_image(source, 26));
        inner.append(&icon);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        inner.append(&text);
        let group = label("", 0, "openwave-group-badge");
        group.set_max_width_chars(10);
        text.append(&group);
        let title = label(&source.name, 10, "heading");
        text.append(&title);
        let status = label("", 0, "dim-label");
        status.set_max_width_chars(10);
        status.add_css_class("caption");
        text.append(&status);
        let switch = button(
            &self.icons,
            "mail-send-receive-symbolic",
            &tr("matrix-switch-source"),
        );
        inner.append(&switch);
        let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
        switch.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                let snapshot = state.latest.borrow();
                if let Some(source) = snapshot.desired.sources.get(&sid) {
                    let command = if source.muted {
                        AppCommand::SetSourceMute {
                            source: sid.clone(),
                            muted: false,
                        }
                    } else {
                        AppCommand::SwitchGroup {
                            group: source.group.clone(),
                        }
                    };
                    (state.submit)(command);
                }
            }
        });
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&controls);
        let fader = Fader::new(
            source.kind == SourceKind::Device,
            &format!("{} source trim", source.name),
        );
        fader.scale.set_size_request(110, -1);
        fader
            .scale
            .set_widget_name(&format!("source-{}-trim", source.id));
        fader.widget.set_hexpand(true);
        controls.append(&fader.widget);
        self.bind_source_fader(&fader, source.id.clone());
        let meter = fader.embed_meter();
        let (fx_button, fx) = self.build_fx_button(source, &title);
        controls.append(&fx_button);
        let fx = Some(fx);
        let edit = button(
            &self.icons,
            "document-edit-symbolic",
            &tr("matrix-edit-source"),
        );
        inner.append(&edit);
        let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
        edit.connect_clicked(move |button| {
            if let (Some(state), Some(parent)) = (weak.upgrade(), parent(button)) {
                dialogs::edit_source(
                    &parent,
                    &sid,
                    state.latest.borrow().clone(),
                    state.icons.clone(),
                    state.submit.clone(),
                );
            }
        });
        let remove_label = tr("matrix-remove-source");
        let remove = button(&self.icons, "window-close-symbolic", &remove_label);
        inner.append(&remove);
        let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
        remove.connect_clicked(move |button| {
            if let (Some(state), Some(parent)) = (weak.upgrade(), parent(button)) {
                dialogs::remove_source(
                    &parent,
                    &sid,
                    state.latest.borrow().clone(),
                    state.submit.clone(),
                );
            }
        });
        let order_menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(tr("matrix-source-actions"))
            .build();
        order_menu.add_css_class("flat");
        inner.append(&order_menu);
        let pop = gtk::Popover::new();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
        padding(&body, 8, 8);
        pop.set_child(Some(&body));
        order_menu.set_popover(Some(&pop));
        for (text, delta) in [(tr("matrix-move-up"), -1), (tr("matrix-move-down"), 1)] {
            let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
            menu_button(&pop, &body, &text, move || {
                if let Some(state) = weak.upgrade() {
                    state.move_source(&sid, delta);
                }
            });
        }
        let (sid, weak) = (source.id.clone(), Rc::downgrade(self));
        let leave = menu_button(&pop, &body, &tr("matrix-leave-group"), move || {
            if let Some(state) = weak.upgrade() {
                (state.submit)(AppCommand::LeaveGroup {
                    source: sid.clone(),
                });
            }
        });
        let remove_from_menu = remove.downgrade();
        menu_button(&pop, &body, &remove_label, move || {
            if let Some(button) = remove_from_menu.upgrade() {
                button.emit_clicked();
            }
        });
        let context_click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let menu = order_menu.downgrade();
        context_click.connect_pressed(move |gesture, count, _, _| {
            if count == 1
                && let Some(menu) = menu.upgrade()
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                menu.popup();
            }
        });
        widget.add_controller(context_click);
        self.drag_source(&widget, &source.id);
        SourceRow {
            widget,
            icon,
            title,
            group,
            status,
            switch,
            remove,
            leave,
            fader,
            meter,
            fx,
            meter_key: format!("src:{}", source.id),
        }
    }
    fn build_header(self: &Rc<Self>, mix: &Mix) -> MixHeader {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        widget.add_css_class("openwave-mix-header");
        widget.add_css_class("card");
        widget.set_size_request(220, 78);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 1);
        padding(&column, 10, 8);
        column.set_hexpand(true);
        widget.append(&column);
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        column.append(&inner);
        let drag_area = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        drag_area.set_hexpand(true);
        drag_area.set_widget_name(&format!("mix-{}-drag", mix.id));
        inner.append(&drag_area);
        let symbols = gtk::Box::new(gtk::Orientation::Vertical, 3);
        symbols.set_valign(gtk::Align::Center);
        let handle = self.icons.image("list-drag-handle-symbolic", 14);
        handle.add_css_class("dim-label");
        handle.set_visible(self.mix_order.borrow().len() > 1);
        symbols.append(&handle);
        let icon = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        icon.append(&self.icons.image(&mix.icon_name, 22));
        symbols.append(&icon);
        drag_area.append(&symbols);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        drag_area.append(&text);
        let title = label(&mix.name, 14, "heading");
        text.append(&title);
        let subtitle = label(&mix.subtitle, 16, "caption");
        subtitle.add_css_class("dim-label");
        text.append(&subtitle);
        let output = label("", 16, "caption");
        output.add_css_class("dim-label");
        text.append(&output);
        let fader = Fader::new(false, &format!("{} master volume", mix.name));
        fader.scale.set_size_request(110, -1);
        fader
            .scale
            .set_widget_name(&format!("mix-{}-master", mix.id));
        bind_master_mute_style(&widget, &title, &icon, &fader.mute);
        column.append(&fader.widget);
        let (mid, weak) = (mix.id.clone(), Rc::downgrade(self));
        fader.connect_changed(LevelMute::Independent, move |change| {
            if let Some(state) = weak.upgrade() {
                let (FaderChange::Level { level, muted } | FaderChange::Mute { level, muted }) =
                    change;
                (state.submit)(AppCommand::SetMaster {
                    mix: mid.clone(),
                    level,
                    muted,
                });
            }
        });
        let meter = fader.embed_meter();
        let add_source = self.build_mix_source_picker(&mix.id, MixSourcePicker::Add);
        add_source.set_hexpand(true);
        let listen = self.build_listen_button(mix);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.append(&add_source);
        actions.append(&listen);
        column.append(&actions);
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(format!("{} output, rename, delete", mix.name))
            .build();
        menu.set_widget_name(&format!("mix-{}-menu", mix.id));
        menu.add_css_class("flat");
        inner.append(&menu);
        menu.update_property(&[gtk::accessible::Property::Label(&format!(
            "{} output",
            mix.name
        ))]);
        let pop = gtk::Popover::new();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
        padding(&body, 8, 8);
        body.set_size_request(360, -1);
        let menu_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .max_content_height(520)
            .child(&body)
            .build();
        pop.set_child(Some(&menu_scroll));
        menu.set_popover(Some(&pop));
        body.append(&label(&tr("matrix-output"), 20, "heading"));
        let output_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        output_list.add_css_class("boxed-list");
        body.append(&output_list);
        let smart_switch =
            super::smart_switch::SmartSwitchControls::new(mix.id.clone(), self.submit.clone());
        let output_names: Rc<RefCell<Vec<String>>> = Rc::default();
        body.append(&label(&tr("matrix-output-hint"), 28, "caption"));
        // Like Wave Link, Smart Switch is global and lives with the listening
        // controls; a mix menu must not be able to move the main output.
        smart_switch.widget.set_visible(false);
        body.append(&smart_switch.widget);
        let published = gtk::Label::builder()
            .label(tr_args(
                "matrix-published-input",
                &[
                    ("name", &mix.description),
                    ("node", &format!("openwave_capture_{}", mix.id)),
                ],
            ))
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .build();
        published.add_css_class("caption");
        published.add_css_class("dim-label");
        body.append(&published);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let always_show_sliders = gtk::CheckButton::with_label(&tr("matrix-always-show-sliders"));
        always_show_sliders.set_widget_name(&format!("mix-{}-always-show-sliders", mix.id));
        body.append(&always_show_sliders);
        let (mid, weak) = (mix.id.clone(), Rc::downgrade(self));
        always_show_sliders.connect_toggled(move |check| {
            let Some(state) = weak.upgrade() else { return };
            if state.updating.get() {
                return;
            }
            (state.submit)(AppCommand::SetPreferences {
                changes: PreferencesEdit {
                    matrix_hide_faders: Some((mid.clone(), !check.is_active())),
                    ..PreferencesEdit::default()
                },
            });
        });
        let remove_source = self.build_mix_source_picker(&mix.id, MixSourcePicker::Remove);
        body.append(&remove_source);
        let (mid, weak) = (mix.id.clone(), Rc::downgrade(self));
        menu_button(&pop, &body, "Rename Mix…", move || {
            if let Some(state) = weak.upgrade() {
                if let Some(parent) = parent(&state.grid) {
                    dialogs::edit_mix(
                        &parent,
                        &mid,
                        state.latest.borrow().clone(),
                        state.icons.clone(),
                        state.submit.clone(),
                    );
                }
            }
        });
        for (key, delta) in [("matrix-move-mix-left", -1), ("matrix-move-mix-right", 1)] {
            let (mid, weak, card) = (mix.id.clone(), Rc::downgrade(self), widget.downgrade());
            menu_button(&pop, &body, &tr(key), move || {
                if let Some(state) = weak.upgrade() {
                    let delta = if card
                        .upgrade()
                        .is_some_and(|card| card.direction() == gtk::TextDirection::Rtl)
                    {
                        -delta
                    } else {
                        delta
                    };
                    let mut order: Vec<_> = state
                        .latest
                        .borrow()
                        .desired
                        .mixes
                        .keys()
                        .cloned()
                        .collect();
                    if shift(&mut order, &mid, delta) {
                        (state.submit)(AppCommand::OrderMixes { order });
                    }
                }
            });
        }
        let (mid, weak) = (mix.id.clone(), Rc::downgrade(self));
        let remove = menu_button(&pop, &body, &tr("matrix-delete-mix"), move || {
            if let Some(state) = weak.upgrade() {
                if let Some(parent) = parent(&state.grid) {
                    dialogs::remove_mix(
                        &parent,
                        &mid,
                        state.latest.borrow().clone(),
                        state.submit.clone(),
                    );
                }
            }
        });
        remove.add_css_class("error");
        let delete_hint = gtk::Label::builder()
            .label("OpenWave needs at least one mix.")
            .wrap(true)
            .xalign(0.0)
            .build();
        delete_hint.add_css_class("caption");
        delete_hint.add_css_class("dim-label");
        body.append(&delete_hint);
        self.drag_mix(&widget, &drag_area, &mix.id);
        MixHeader {
            widget,
            drag_area,
            smart_switch,
            icon,
            title,
            subtitle,
            output,
            fader,
            meter,
            output_list,
            output_names,
            output_entries: RefCell::new(Vec::new()),
            output_selected: Rc::new(RefCell::new(Vec::new())),
            add_source,
            remove_source,
            always_show_sliders,
            listen,
            menu,
            remove,
            delete_hint,
            meter_key: format!("mix:{}", mix.id),
        }
    }

    fn build_listen_button(self: &Rc<Self>, mix: &Mix) -> gtk::Button {
        let tooltip = tr_args("matrix-listen-to-mix", &[("mix", &mix.name)]);
        let button = button(&self.icons, "audio-headphones-symbolic", &tooltip);
        button.set_widget_name(&format!("mix-{}-listen", mix.id));
        let (mix_id, weak_state) = (mix.id.clone(), Rc::downgrade(self));
        button.connect_clicked(move |button| {
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            if !button.is_mapped() {
                return;
            }
            let available = {
                let snapshot = state.latest.borrow();
                matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running)
                    && snapshot.desired.mixes.contains_key(&mix_id)
                    && snapshot.desired.matrix.smart_switch().is_ok()
            };
            if available {
                (state.submit)(AppCommand::ListenToMix {
                    mix: mix_id.clone(),
                });
            }
        });
        button
    }

    fn build_mix_source_picker(
        self: &Rc<Self>,
        mix: &MixId,
        picker: MixSourcePicker,
    ) -> gtk::MenuButton {
        const PICKER_WIDTH: i32 = 240;
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 0);
        choices.add_css_class("card");
        let empty = gtk::Label::builder().wrap(true).max_width_chars(28).build();
        padding(&empty, 12, 12);
        empty.add_css_class("dim-label");

        let level = gtk::Label::builder()
            .label(tr("matrix-add-to-mix-level"))
            .xalign(0.0)
            .wrap(true)
            .build();
        level.add_css_class("caption");
        level.add_css_class("dim-label");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        padding(&body, 6, 6);
        body.append(&level);
        body.append(&empty);
        body.append(&choices);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .width_request(PICKER_WIDTH)
            .max_content_height(320)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .child(&body)
            .build();
        let popover = gtk::Popover::new();
        popover.set_cascade_popdown(picker == MixSourcePicker::Remove);
        popover.set_child(Some(&scroll));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let key_choices = choices.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let focused = key_choices.focus_child();
            let next = match key {
                gdk::Key::Home | gdk::Key::KP_Home => key_choices.first_child(),
                gdk::Key::End | gdk::Key::KP_End => key_choices.last_child(),
                gdk::Key::Down | gdk::Key::KP_Down => focused
                    .and_then(|row| row.next_sibling())
                    .or_else(|| key_choices.first_child()),
                gdk::Key::Up | gdk::Key::KP_Up => focused
                    .and_then(|row| row.prev_sibling())
                    .or_else(|| key_choices.last_child()),
                _ => return glib::Propagation::Proceed,
            };
            if let Some(next) = next {
                next.grab_focus();
            }
            glib::Propagation::Stop
        });
        popover.add_controller(keys);
        let (mix_id, weak_state) = (mix.clone(), Rc::downgrade(self));
        popover.connect_show(move |popover| {
            while let Some(row) = choices.first_child() {
                choices.remove(&row);
            }
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            let snapshot = state.latest.borrow();
            let Some(mix) = snapshot.desired.mixes.get(&mix_id) else {
                return;
            };
            empty.set_label(&tr(match picker {
                MixSourcePicker::Add if snapshot.desired.sources.is_empty() => {
                    "matrix-add-to-mix-no-sources"
                }
                MixSourcePicker::Add => "matrix-add-to-mix-all-sources",
                MixSourcePicker::Remove => "matrix-no-sources",
            }));
            for source in snapshot.desired.sources.values() {
                let Some(choice) = mix_source_choice(&snapshot, &source.id, &mix_id, picker) else {
                    continue;
                };
                let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                content.append(&state.icons.source_image(source, 16));
                let name = label(&source.name, 22, "");
                name.set_hexpand(true);
                content.append(&name);
                let row = gtk::Button::builder()
                    .focusable(true)
                    .tooltip_text(&source.name)
                    .child(&content)
                    .build();
                row.add_css_class("flat");
                let action_name = match picker {
                    MixSourcePicker::Add => source.name.clone(),
                    MixSourcePicker::Remove => tr_args(
                        "matrix-remove-from-mix-source",
                        &[("source", &source.name), ("mix", &mix.name)],
                    ),
                };
                row.update_property(&[gtk::accessible::Property::Label(&action_name)]);
                let (source, mix) = (source.id.clone(), mix_id.clone());
                let (state, popover) = (weak_state.clone(), popover.downgrade());
                row.connect_clicked(move |_| {
                    if let Some(popover) = popover.upgrade() {
                        popover.popdown();
                    }
                    let Some(state) = state.upgrade() else {
                        return;
                    };
                    let current = mix_source_choice(&state.latest.borrow(), &source, &mix, picker);
                    if current != Some(choice) {
                        return;
                    }
                    (state.submit)(choice.command(source.clone(), mix.clone()));
                });
                choices.append(&row);
            }
            let first = choices.first_child();
            let has_choices = first.is_some();
            choices.set_visible(has_choices);
            level.set_visible(has_choices && picker == MixSourcePicker::Add);
            empty.set_visible(!has_choices);
            if let Some(first) = first {
                first.grab_focus();
            }
        });
        let (label_key, name) = match picker {
            MixSourcePicker::Add => ("matrix-add-to-mix", format!("mix-{mix}-add-source")),
            MixSourcePicker::Remove => {
                ("matrix-remove-from-mix", format!("mix-{mix}-remove-source"))
            }
        };
        let button = gtk::MenuButton::builder()
            .label(tr(label_key))
            .halign(gtk::Align::Start)
            .popover(&popover)
            .build();
        button.add_css_class("flat");
        button.set_widget_name(&name);
        button
    }

    fn render_data(&self, snapshot: &AppSnapshot, previous: &AppSnapshot) {
        let claims = claim_streams(&snapshot.desired.sources, &snapshot.streams);
        let playing = playing_apps(snapshot);
        let listening_mix = snapshot
            .desired
            .matrix
            .smart_switch()
            .ok()
            .map(|policy| policy.listening_mix);
        let output_assignments = resolve_mix_outputs(
            &snapshot.desired.mixes,
            &snapshot.desired.matrix,
            &snapshot.outputs,
            snapshot.default_output.as_deref(),
            None,
        )
        .unwrap_or_default();
        for (id, row) in self.rows.borrow().iter() {
            if let Some(source) = snapshot.desired.sources.get(id) {
                row.title.set_label(&source.name);
                row.title.set_tooltip_text(Some(&source.name));
                let trim_label = format!("{} source trim", source.name);
                row.fader.scale.set_tooltip_text(Some(&trim_label));
                row.fader
                    .scale
                    .update_property(&[gtk::accessible::Property::Label(&trim_label)]);
                fill_source_icon(&self.icons, &row.icon, source, &playing, 26);
                row.group.set_label(&source.group);
                row.group.set_visible(!source.group.is_empty());
                reserve(&row.switch, !source.group.is_empty());
                row.leave.set_sensitive(!source.group.is_empty());
                row.group.set_tooltip_text(Some(&tr_args(
                    "matrix-group-exclusive",
                    &[("group", &source.group)],
                )));
                row.fader.render(source.level, source.muted);
                css(&row.widget, "openwave-muted", source.muted);
                let (status_text, available, waiting) = source_status(source, snapshot, &claims);
                row.status.set_label(&status_text);
                row.status.set_visible(!status_text.is_empty());
                css(&row.widget, "openwave-source-waiting", waiting);
                css(&row.title, "dim-label", !available);
                reserve(&row.remove, true);
                if let Some(fx) = &row.fx {
                    let settings = snapshot
                        .pending_fx
                        .get(id)
                        .or(source.fx.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    fx.set_indicator(fx_active(source, &settings));
                    fx.render(settings);
                    fx.render_plugins(&source.plugins);
                }
            }
        }
        for ((sid, mid), cell) in self.cells.borrow().iter() {
            let key = format!("{sid}.{mid}");
            let committed = snapshot.desired.matrix.cells.get(&key);
            let source = &snapshot.desired.sources[sid];
            let mix = &snapshot.desired.mixes[mid];
            if let Some(level) = snapshot.pending_cells.get(&key).or(committed) {
                let edit_label = tr_args(
                    "matrix-adjust-send",
                    &[("source", &source.name), ("mix", &mix.name)],
                );
                if cell.level_menu.tooltip_text().as_deref() != Some(edit_label.as_str()) {
                    cell.level_menu.set_tooltip_text(Some(&edit_label));
                    cell.level_menu
                        .update_property(&[gtk::accessible::Property::Description(&edit_label)]);
                    cell.fader.scale.set_tooltip_text(Some(&edit_label));
                    cell.fader
                        .scale
                        .update_property(&[gtk::accessible::Property::Label(&edit_label)]);
                }
                let focus_fader = cell.add.has_focus();
                // A zero-level send still has a fader so moving through zero
                // never interrupts a drag or a keyboard adjustment.
                cell.fader
                    .render(level.volume, level.muted || level.volume == 0.0);
                cell.widget.set_visible_child(&cell.fader.widget);
                if focus_fader {
                    cell.focus_level();
                }
            } else {
                let add_label = tr_args(
                    "matrix-add-source-to-mix",
                    &[("source", &source.name), ("mix", &mix.name)],
                );
                if cell.add.tooltip_text().as_deref() != Some(add_label.as_str()) {
                    cell.add.set_tooltip_text(Some(&add_label));
                    cell.add
                        .update_property(&[gtk::accessible::Property::Label(&add_label)]);
                }
                let focus_add = cell.level_has_focus() || cell.fader.mute.has_focus();
                if cell
                    .level_menu
                    .popover()
                    .is_some_and(|pop| pop.is_visible())
                {
                    cell.level_menu.popdown();
                }
                cell.fader.render(0.0, true);
                cell.widget.set_visible_child(&cell.add);
                if focus_add {
                    cell.add.grab_focus();
                }
            }
        }
        for (id, header) in self.headers.borrow().iter() {
            header.smart_switch.render(snapshot);
            if let Some(mix) = snapshot.desired.mixes.get(id) {
                let can_reorder = snapshot.desired.mixes.len() > 1;
                header
                    .drag_area
                    .set_cursor_from_name(can_reorder.then_some("grab"));
                let drag_label = tr_args("matrix-drag-mix", &[("mix", &mix.name)]);
                header
                    .drag_area
                    .set_tooltip_text(can_reorder.then_some(drag_label.as_str()));
                if can_reorder {
                    header
                        .drag_area
                        .update_property(&[gtk::accessible::Property::Label(&drag_label)]);
                } else {
                    header
                        .drag_area
                        .reset_property(gtk::AccessibleProperty::Label);
                }
                header.title.set_label(&mix.name);
                header.title.set_tooltip_text(Some(&mix.name));
                render_master_mute_label(&header.fader.mute, mix);
                // An empty subtitle still holds its line, so every header's
                // fader and meter sit at the same height across the row.
                header.subtitle.set_label(&mix.subtitle);
                for (button, key) in [
                    (&header.add_source, "matrix-add-to-mix-tooltip"),
                    (&header.remove_source, "matrix-remove-from-mix-tooltip"),
                ] {
                    let text = tr_args(key, &[("mix", &mix.name)]);
                    button.set_tooltip_text(Some(&text));
                    button.update_property(&[gtk::accessible::Property::Label(&text)]);
                }
                render_listen_button(&header.listen, mix, listening_mix.as_ref());
                let master_label = format!("{} master volume", mix.name);
                header.fader.scale.set_tooltip_text(Some(&master_label));
                header
                    .fader
                    .scale
                    .update_property(&[gtk::accessible::Property::Label(&master_label)]);
                header
                    .menu
                    .update_property(&[gtk::accessible::Property::Label(&format!(
                        "{} output",
                        mix.name
                    ))]);
                header
                    .menu
                    .set_tooltip_text(Some(&format!("{} output, rename, delete", mix.name)));
                if previous
                    .desired
                    .mixes
                    .get(id)
                    .is_some_and(|old| old.icon_name != mix.icon_name)
                {
                    while let Some(child) = header.icon.first_child() {
                        header.icon.remove(&child);
                    }
                    header.icon.append(&self.icons.image(&mix.icon_name, 22));
                }
                let master = snapshot.desired.matrix.volumes.get(id);
                header.fader.render(
                    master.map(|m| m.volume).unwrap_or(1.0),
                    master.is_some_and(|m| m.muted),
                );
                header
                    .remove
                    .set_sensitive(snapshot.desired.mixes.len() > 1);
                header
                    .delete_hint
                    .set_visible(snapshot.desired.mixes.len() <= 1);
                let current = snapshot.desired.matrix.output(id);
                let (description, selected) = mix_output_summary(id, snapshot, &output_assignments);
                if header.output_selected.borrow().is_empty()
                    || previous.desired.matrix.outputs != snapshot.desired.matrix.outputs
                {
                    *header.output_selected.borrow_mut() = selected.clone();
                }
                let resolved = output_assignments.get(&(id.clone(), 0));
                let fed = snapshot.desired.sources.iter().any(|(sid, source)| {
                    let key = format!("{sid}.{id}");
                    !source.muted
                        && source.level > 0.0
                        && snapshot
                            .pending_cells
                            .get(&key)
                            .or(snapshot.desired.matrix.cells.get(&key))
                            .is_some_and(|cell| !cell.muted && cell.volume > 0.0)
                });
                let warning = mix_output_warning(id, snapshot, &selected);
                let display_output = match &warning {
                    Some(warning) => warning.clone(),
                    None if fed => description.clone(),
                    None => tr("matrix-no-sources"),
                };
                header.output.set_label(&display_output);
                css(&header.output, "warning", warning.is_some());
                let output_tooltip = if warning.is_some() || fed {
                    description.clone()
                } else {
                    tr("matrix-no-sources-description")
                };
                header.output.set_tooltip_text(Some(&output_tooltip));
                let auto = if current == "auto" {
                    match resolved {
                        Some(output) => {
                            tr_args("matrix-automatic-device", &[("name", &output.name)])
                        }
                        _ => tr("matrix-automatic"),
                    }
                } else {
                    tr("matrix-automatic")
                };
                let mut choices = vec![
                    ("auto".to_owned(), auto),
                    ("none".to_owned(), tr("matrix-not-monitored")),
                ];
                // Like Wave Link, free devices come first and devices of other
                // mixes are named with their mix; choosing one moves it here.
                let owner = |node: &str| {
                    snapshot.desired.mixes.iter().find_map(|(other, mix)| {
                        (other != id
                            && snapshot
                                .desired
                                .matrix
                                .outputs
                                .get(other)
                                .is_some_and(|sel| sel.choices().iter().any(|c| c == node)))
                        .then(|| mix.name.clone())
                    })
                };
                let mut devices: Vec<_> = snapshot
                    .outputs
                    .iter()
                    .filter(|output| eligible_output(output))
                    .map(|output| {
                        let owner = owner(&output.node_name);
                        let title = match &owner {
                            Some(mix) => tr_args(
                                "matrix-output-in-mix",
                                &[("name", &output.name), ("mix", mix)],
                            ),
                            None => output.name.clone(),
                        };
                        (owner.is_some(), output.node_name.clone(), title)
                    })
                    .collect();
                devices.sort_by_key(|(claimed, _, _)| *claimed);
                choices.extend(devices.into_iter().map(|(_, name, title)| (name, title)));
                for selected in &selected {
                    if !choices.iter().any(|(name, _)| name == selected) {
                        choices.push((
                            selected.clone(),
                            tr_args("matrix-device-unavailable", &[("name", selected)]),
                        ));
                    }
                }
                if *header.output_entries.borrow() != choices {
                    while let Some(child) = header.output_list.first_child() {
                        header.output_list.remove(&child);
                    }
                    *header.output_names.borrow_mut() =
                        choices.iter().map(|(name, _)| name.clone()).collect();
                    for (index, (name, title)) in choices.iter().enumerate() {
                        let row = gtk::ListBoxRow::new();
                        row.set_activatable(false);
                        row.set_selectable(false);
                        let check = gtk::CheckButton::with_label(title);
                        padding(&check, 12, 8);
                        check.set_tooltip_text(Some(name));
                        check.set_active(header.output_selected.borrow().contains(name));
                        let (selected, updating, submit, mix, choice) = (
                            header.output_selected.clone(),
                            self.updating.clone(),
                            self.submit.clone(),
                            id.clone(),
                            name.clone(),
                        );
                        check.connect_toggled(move |check| {
                            if updating.get() || !check.is_sensitive() {
                                return;
                            }
                            let mut values = selected.borrow_mut();
                            if matches!(choice.as_str(), "auto" | "none") {
                                *values = vec![if check.is_active() {
                                    choice.clone()
                                } else {
                                    "none".into()
                                }];
                            } else {
                                values.retain(|value| {
                                    !matches!(value.as_str(), "auto" | "none") && value != &choice
                                });
                                if check.is_active() {
                                    values.push(choice.clone());
                                }
                                if values.is_empty() {
                                    values.push("none".into());
                                }
                            }
                            submit(AppCommand::SetOutputs {
                                mix: mix.clone(),
                                choices: values.clone(),
                            });
                        });
                        row.set_child(Some(&check));
                        header.output_list.append(&row);
                        row.update_property(&[gtk::accessible::Property::Label(title)]);
                        row.set_widget_name(&format!("mix-{id}-output-{index}"));
                    }
                    *header.output_entries.borrow_mut() = choices;
                }
                for (index, name) in header.output_names.borrow().iter().enumerate() {
                    if let Some(check) = header
                        .output_list
                        .row_at_index(index as i32)
                        .and_then(|row| row.child())
                        .and_then(|child| child.downcast::<gtk::CheckButton>().ok())
                    {
                        check.set_active(header.output_selected.borrow().contains(name));
                    }
                }
            }
        }
    }
    fn move_source(&self, source: &SourceId, delta: i32) {
        let mut order: Vec<_> = self
            .latest
            .borrow()
            .desired
            .sources
            .keys()
            .cloned()
            .collect();
        if shift(&mut order, source, delta) {
            (self.submit)(AppCommand::OrderSources { order });
        }
    }
    fn drag_source(self: &Rc<Self>, widget: &gtk::Box, source: &SourceId) {
        let drag = gtk::DragSource::new();
        drag.set_actions(gdk::DragAction::MOVE);
        let id = source.to_string();
        drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&id.to_value())));
        let weak = widget.downgrade();
        drag.connect_drag_begin(move |_, drag| {
            if let Some(widget) = weak.upgrade() {
                let paintable = gtk::WidgetPaintable::new(Some(&widget));
                let picture = gtk::Picture::for_paintable(&paintable);
                picture.set_size_request(widget.width().max(320), widget.height().max(64));
                gtk::DragIcon::for_drag(drag).set_child(Some(&picture));
                widget.set_opacity(0.35);
            }
        });
        let weak = widget.downgrade();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(widget) = weak.upgrade() {
                widget.set_opacity(1.0);
            }
        });
        let weak = widget.downgrade();
        drag.connect_drag_cancel(move |_, _, _| {
            if let Some(widget) = weak.upgrade() {
                widget.set_opacity(1.0);
            }
            false
        });
        widget.add_controller(drag);
        let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let weak = widget.downgrade();
        // Exclusive groups switch between microphones; other rows only reorder.
        let is_device = |state: &Self, id: &SourceId| {
            state
                .latest
                .borrow()
                .desired
                .sources
                .get(id)
                .is_some_and(|source| source.kind == SourceKind::Device)
        };
        let (motion_state, motion_target) = (Rc::downgrade(self), source.clone());
        drop.connect_motion(move |target, _, y| {
            if let Some(widget) = weak.upgrade() {
                let dragged_device = target
                    .value()
                    .and_then(|value| value.get::<String>().ok())
                    .and_then(|value| SourceId::new(value).ok())
                    .zip(motion_state.upgrade())
                    .is_some_and(|(id, state)| is_device(&state, &id));
                let grouping = grouping(&widget, y)
                    && dragged_device
                    && motion_state
                        .upgrade()
                        .is_some_and(|state| is_device(&state, &motion_target));
                css(&widget, "openwave-drop-group", grouping);
                css(&widget, "openwave-drop-target", !grouping);
            }
            gdk::DragAction::MOVE
        });
        let weak = widget.downgrade();
        drop.connect_leave(move |_| {
            if let Some(widget) = weak.upgrade() {
                clear_drop(&widget);
            }
        });
        let (target, state, weak_widget) =
            (source.clone(), Rc::downgrade(self), widget.downgrade());
        drop.connect_drop(move |_, value, _, y| {
            let (Some(state), Some(widget), Ok(value)) = (
                state.upgrade(),
                weak_widget.upgrade(),
                value.get::<String>(),
            ) else {
                return false;
            };
            clear_drop(&widget);
            let Ok(dragged) = SourceId::new(value) else {
                return false;
            };
            if dragged == target || !state.latest.borrow().desired.sources.contains_key(&dragged) {
                return false;
            }
            let command = if grouping(&widget, y)
                && is_device(&state, &dragged)
                && is_device(&state, &target)
            {
                AppCommand::JoinGroup {
                    source: dragged,
                    target: target.clone(),
                }
            } else {
                let mut order: Vec<_> = state
                    .latest
                    .borrow()
                    .desired
                    .sources
                    .keys()
                    .cloned()
                    .collect();
                let Some(target_index) = order.iter().position(|id| id == &target) else {
                    return false;
                };
                order.retain(|id| id != &dragged);
                order.insert(target_index.min(order.len()), dragged);
                AppCommand::OrderSources { order }
            };
            let submit = state.submit.clone();
            glib::idle_add_local_once(move || submit(command));
            true
        });
        widget.add_controller(drop);
    }

    fn drag_mix(self: &Rc<Self>, card: &gtk::Box, area: &gtk::Box, mix: &MixId) {
        let drag = gtk::DragSource::new();
        drag.set_actions(gdk::DragAction::MOVE);
        let (state, card_ref, id) = (Rc::downgrade(self), card.downgrade(), mix.clone());
        drag.connect_prepare(move |drag, x, y| {
            let (state, card, area) = (state.upgrade()?, card_ref.upgrade()?, drag.widget()?);
            let order = state.mix_order.borrow();
            if order.len() < 2 || !order.contains(&id) {
                return None;
            }
            let hot = area.compute_point(&card, &gtk::graphene::Point::new(x as f32, y as f32))?;
            let preview = gtk::WidgetPaintable::new(Some(&card)).current_image();
            drag.set_icon(
                Some(&preview),
                hot.x().round() as i32,
                hot.y().round() as i32,
            );
            Some(gdk::ContentProvider::for_value(
                &MixDrag(id.clone()).to_value(),
            ))
        });
        let (state, card_ref, id) = (Rc::downgrade(self), card.downgrade(), mix.clone());
        drag.connect_drag_begin(move |_, _| {
            if let (Some(state), Some(card)) = (state.upgrade(), card_ref.upgrade()) {
                *state.mix_drag.borrow_mut() = Some(id.clone());
                card.set_opacity(0.35);
            }
        });
        let (state, card_ref) = (Rc::downgrade(self), card.downgrade());
        let finish = move || {
            if let Some(card) = card_ref.upgrade() {
                card.set_opacity(1.0);
            }
            if let Some(state) = state.upgrade() {
                state.mix_drag.borrow_mut().take();
                for header in state.headers.borrow().values() {
                    render_mix_drop(&header.widget, None);
                }
            }
        };
        let cancel = finish.clone();
        drag.connect_drag_end(move |_, _, _| finish());
        drag.connect_drag_cancel(move |_, _, _| {
            cancel();
            false
        });
        area.add_controller(drag);

        let drop = gtk::DropTarget::new(MixDrag::static_type(), gdk::DragAction::MOVE);
        let (state, card_ref, target) = (Rc::downgrade(self), card.downgrade(), mix.clone());
        let preview = move |_: &gtk::DropTarget, x: f64, _: f64| {
            let (Some(state), Some(card)) = (state.upgrade(), card_ref.upgrade()) else {
                return gdk::DragAction::empty();
            };
            let side = mix_drop_side(x, card.width(), card.direction());
            let valid = state.mix_drag.borrow().as_ref().is_some_and(|id| {
                mix_drop_indices(&state.mix_order.borrow(), id, &target, side).is_some()
            });
            render_mix_drop(&card, valid.then_some(side));
            if valid {
                gdk::DragAction::MOVE
            } else {
                gdk::DragAction::empty()
            }
        };
        drop.connect_enter(preview.clone());
        drop.connect_motion(preview);
        let card_ref = card.downgrade();
        drop.connect_leave(move |_| {
            if let Some(card) = card_ref.upgrade() {
                render_mix_drop(&card, None);
            }
        });
        let (state, card_ref, target) = (Rc::downgrade(self), card.downgrade(), mix.clone());
        drop.connect_drop(move |_, value, x, _| {
            let (Some(state), Some(card), Ok(MixDrag(id))) =
                (state.upgrade(), card_ref.upgrade(), value.get::<MixDrag>())
            else {
                return false;
            };
            render_mix_drop(&card, None);
            if state.mix_drag.borrow().as_ref() != Some(&id) {
                return false;
            }
            let side = mix_drop_side(x, card.width(), card.direction());
            let mut order = state.mix_order.borrow().clone();
            let Some((from, to)) = mix_drop_indices(&order, &id, &target, side) else {
                return false;
            };
            let source = order.remove(from);
            order.insert(to, source);
            let submit = state.submit.clone();
            glib::idle_add_local_once(move || submit(AppCommand::OrderMixes { order }));
            true
        });
        card.add_controller(drop);
    }
}
fn mix_drop_side(x: f64, width: i32, direction: gtk::TextDirection) -> MixDropSide {
    let left_half = x < f64::from(width) / 2.0;
    if left_half == (direction != gtk::TextDirection::Rtl) {
        MixDropSide::Before
    } else {
        MixDropSide::After
    }
}
fn mix_drop_indices(
    order: &[MixId],
    source: &MixId,
    target: &MixId,
    side: MixDropSide,
) -> Option<(usize, usize)> {
    let source = order.iter().position(|id| id == source)?;
    let edge = order.iter().position(|id| id == target)? + usize::from(side == MixDropSide::After);
    let destination = edge - usize::from(source < edge);
    (source != destination).then_some((source, destination))
}
fn render_mix_drop(card: &gtk::Box, side: Option<MixDropSide>) {
    css(
        card,
        "openwave-mix-drop-before",
        side == Some(MixDropSide::Before),
    );
    css(
        card,
        "openwave-mix-drop-after",
        side == Some(MixDropSide::After),
    );
}
fn shift<T: PartialEq>(order: &mut Vec<T>, id: &T, delta: i32) -> bool {
    let Some(index) = order.iter().position(|value| value == id) else {
        return false;
    };
    let destination = (index as i32 + delta).clamp(0, order.len() as i32 - 1) as usize;
    if index == destination {
        return false;
    }
    let value = order.remove(index);
    order.insert(destination, value);
    true
}
fn grouping(widget: &gtk::Box, y: f64) -> bool {
    let height = widget.height().max(64) as f64;
    y >= height * 0.28 && y <= height * 0.72
}
fn clear_drop(widget: &gtk::Box) {
    widget.remove_css_class("openwave-drop-group");
    widget.remove_css_class("openwave-drop-target");
}
fn render_listen_button(button: &gtk::Button, mix: &Mix, listening_mix: Option<&MixId>) {
    let active = listening_mix == Some(&mix.id);
    let label = tr_args("matrix-listen-to-mix", &[("mix", &mix.name)]);
    let tooltip = if active {
        tr_args("matrix-selected-listening-mix", &[("mix", &mix.name)])
    } else {
        label.clone()
    };
    button.set_tooltip_text(Some(&tooltip));
    button.set_sensitive(listening_mix.is_some());
    css(button, "flat", !active);
    css(button, "suggested-action", active);
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
    button.update_state(&[gtk::accessible::State::Pressed(if active {
        gtk::AccessibleTristate::True
    } else {
        gtk::AccessibleTristate::False
    })]);
}
fn mix_source_choice(
    snapshot: &AppSnapshot,
    source: &SourceId,
    mix: &MixId,
    picker: MixSourcePicker,
) -> Option<MixSourceChoice> {
    if !matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running)
        || !snapshot.desired.sources.contains_key(source)
        || !snapshot.desired.mixes.contains_key(mix)
    {
        return None;
    }
    let key = format!("{source}.{mix}");
    let send = snapshot
        .pending_cells
        .get(&key)
        .or_else(|| snapshot.desired.matrix.cells.get(&key));
    match (picker, send) {
        // Membership is the existence of the send, not its level: a send
        // turned down to 0 % is still in the mix and can be removed.
        (MixSourcePicker::Add, None) => Some(MixSourceChoice::Add),
        (MixSourcePicker::Remove, Some(send)) => Some(MixSourceChoice::Remove {
            level: send.volume,
            muted: send.muted,
        }),
        _ => None,
    }
}
/// Fader positions use wpctl's cubic volume scale, so linear gain is level³.
fn fader_gain(level: f64, muted: bool) -> f64 {
    if muted {
        0.0
    } else {
        level.clamp(0.0, 1.0).powi(3)
    }
}
/// Like Wave Link, a channel meter shows the input after the channel fader.
fn channel_peak(snapshot: &AppSnapshot, source: &SourceId) -> f64 {
    let peak = snapshot
        .meters
        .get(&format!("src:{source}"))
        .copied()
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    snapshot
        .desired
        .sources
        .get(source)
        .map_or(peak, |s| peak * fader_gain(s.level, s.muted))
}
/// Post-fader level of one send; silent while the send is not in the mix.
fn send_peak(snapshot: &AppSnapshot, source: &SourceId, mix: &MixId) -> f64 {
    let key = format!("{source}.{mix}");
    snapshot
        .pending_cells
        .get(&key)
        .or_else(|| snapshot.desired.matrix.cells.get(&key))
        .map_or(0.0, |cell| {
            channel_peak(snapshot, source) * fader_gain(cell.volume, cell.muted)
        })
}
/// A channel belongs to a mix while its send exists, committed or pending.
fn compact_in_mix(snapshot: &AppSnapshot, source: &SourceId, mix: &MixId) -> bool {
    let key = format!("{source}.{mix}");
    snapshot.pending_cells.contains_key(&key) || snapshot.desired.matrix.cells.contains_key(&key)
}
/// True while a built-in effect or a VST plugin that is not bypassed processes the channel.
fn fx_active(source: &Source, settings: &openwave_core::effects::FxSettings) -> bool {
    settings.active() || source.plugins.iter().any(|plugin| !plugin.bypassed)
}
/// Normalized names of every application currently playing audio.
fn playing_apps(snapshot: &AppSnapshot) -> std::collections::BTreeSet<String> {
    use openwave_core::routing::normalize_identity;
    snapshot
        .streams
        .iter()
        .flat_map(|stream| {
            [
                stream.app_name.as_str(),
                stream.node_name.as_str(),
                stream.binary.as_str(),
                stream.binary.rsplit('/').next().unwrap_or_default(),
            ]
        })
        .map(normalize_identity)
        .filter(|name| !name.is_empty())
        .collect()
}
/// The apps an application channel carries, deduplicated, in rule order.
fn channel_app_names(source: &Source) -> Vec<&str> {
    use openwave_core::routing::normalize_identity;
    let mut names: Vec<&str> = Vec::new();
    for name in &source.match_app_names {
        let name = name.trim();
        let short = name.rsplit('/').next().unwrap_or(name);
        if !short.is_empty()
            && !names
                .iter()
                .any(|seen| normalize_identity(seen) == normalize_identity(name))
        {
            names.push(name);
        }
    }
    names
}
/// Wave Link's channel icon: without a chosen icon, an app channel shows the
/// icons of up to three member apps plus "+N"; apps that are not playing are
/// drawn faded. A chosen (non-placeholder) icon is shown as is.
fn fill_source_icon(
    icons: &crate::icons::Icons,
    container: &gtk::Box,
    source: &Source,
    playing: &std::collections::BTreeSet<String>,
    size: i32,
) {
    use openwave_core::routing::normalize_identity;
    let stacked = source.kind == SourceKind::App
        && source.icon_name.ends_with("-symbolic")
        && !source.icon_chosen()
        && !source.catch_all()
        && !source.is_wavecast_input();
    let apps: Vec<(&str, bool)> = if stacked {
        channel_app_names(source)
            .into_iter()
            .map(|name| {
                let short = name.rsplit('/').next().unwrap_or(name);
                let live = playing.contains(&normalize_identity(name))
                    || playing.contains(&normalize_identity(short));
                (name, live)
            })
            .collect()
    } else {
        Vec::new()
    };
    let key = format!(
        "{}|{size}|{}",
        source.icon_name,
        apps.iter()
            .map(|(name, live)| format!("{name}:{live}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    if container.widget_name() == key.as_str() {
        return;
    }
    container.set_widget_name(&key);
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if apps.is_empty() {
        container.append(&icons.image(&source.icon_name, size));
        return;
    }
    let shown = if apps.len() > 3 { 2 } else { apps.len() };
    let each = if shown == 1 { size } else { size * 3 / 4 };
    container.set_spacing(2);
    for (name, live) in &apps[..shown] {
        let short = name.rsplit('/').next().unwrap_or(name);
        let image = icons
            .application_icon(name)
            .or_else(|| icons.application_icon(short))
            .map_or_else(
                || icons.image(&source.icon_name, each),
                |icon| gtk::Image::from_gicon(&icon),
            );
        image.set_pixel_size(each);
        image.set_opacity(if *live { 1.0 } else { 0.3 });
        image.set_tooltip_text(Some(short));
        container.append(&image);
    }
    if apps.len() > shown {
        let more = gtk::Label::new(Some(&format!("+{}", apps.len() - shown)));
        more.add_css_class("caption");
        more.add_css_class("dim-label");
        container.append(&more);
    }
}
/// Channel warning line: a missing input device or an app channel without
/// apps. As in Wave Link, member apps are shown by the icon stack instead.
fn source_status(
    source: &Source,
    snapshot: &AppSnapshot,
    claims: &indexmap::IndexMap<SourceId, Vec<NodeIdentity>>,
) -> (String, bool, bool) {
    if source.is_wavecast_input() {
        return ("Wave Cast".into(), true, false);
    }
    let available = source.kind != SourceKind::Device
        || snapshot
            .captures
            .iter()
            .any(|capture| capture.node_name == source.node_name);
    let waiting =
        source.kind == SourceKind::App && claims.get(&source.id).is_none_or(Vec::is_empty);
    let text = if !available {
        tr("matrix-capture-missing")
    } else if source.kind == SourceKind::App
        && channel_app_names(source).is_empty()
        && !source.catch_all()
    {
        tr("matrix-channel-no-apps")
    } else {
        String::new()
    };
    (text, available, waiting)
}
/// Wave Link's mix warnings, most severe first.
fn mix_output_warning(id: &MixId, snapshot: &AppSnapshot, selected: &[String]) -> Option<String> {
    if snapshot
        .desired
        .matrix
        .volumes
        .get(id)
        .is_some_and(|master| master.muted)
    {
        return Some(tr("matrix-warning-mix-muted"));
    }
    let explicit = selected
        .iter()
        .filter(|choice| !matches!(choice.as_str(), "auto" | "none"));
    let (mut missing, mut muted) = (false, false);
    for choice in explicit {
        match snapshot.outputs.iter().find(|o| o.node_name == *choice) {
            Some(output) => muted |= output.muted,
            None => missing = true,
        }
    }
    match (missing, muted) {
        (true, true) => Some(tr("matrix-warning-output-unavailable-muted")),
        (true, false) => Some(tr("matrix-warning-output-unavailable")),
        (false, true) => Some(tr("matrix-warning-output-muted")),
        (false, false) => None,
    }
}
fn mix_output_summary(
    id: &MixId,
    snapshot: &AppSnapshot,
    output_assignments: &indexmap::IndexMap<(MixId, usize), &OutputSnapshot>,
) -> (String, Vec<String>) {
    let current = snapshot.desired.matrix.output(id);
    let selected: Vec<String> = snapshot
        .desired
        .matrix
        .outputs
        .get(id)
        .map(|selection| selection.choices().to_vec())
        .unwrap_or_else(|| vec![current.into()]);
    let resolved = output_assignments.get(&(id.clone(), 0));
    let description = if selected.len() > 1 {
        selected
            .iter()
            .map(|name| {
                snapshot
                    .outputs
                    .iter()
                    .find(|output| output.node_name == *name)
                    .map(|output| output.name.clone())
                    .unwrap_or_else(|| tr_args("matrix-device-unavailable", &[("name", name)]))
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        match resolved {
            Some(output) => output.name.clone(),
            _ if current == "none" => tr("matrix-not-monitored"),
            _ => tr("matrix-no-output"),
        }
    };
    (description, selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants, icons};

    #[test]
    fn meters_follow_the_channel_and_send_faders() {
        let mut snapshot = AppSnapshot::default();
        let mut source = Source::new("Mic".into(), SourceKind::Device);
        source.level = 0.5;
        let id = source.id.clone();
        let personal = MixId::new("personal").unwrap();
        let record = MixId::new("record").unwrap();
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.sources.insert(id.clone(), source);
        desired.matrix.cells.insert(
            format!("{id}.personal"),
            openwave_core::model::LevelState {
                volume: 0.5,
                ..Default::default()
            },
        );
        snapshot.meters = Arc::new([(format!("src:{id}"), 0.8)].into_iter().collect());
        assert!((channel_peak(&snapshot, &id) - 0.1).abs() < 1e-9);
        assert!((send_peak(&snapshot, &id, &personal) - 0.0125).abs() < 1e-9);
        assert_eq!(send_peak(&snapshot, &id, &record), 0.0);
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .get_mut(&id)
            .unwrap()
            .muted = true;
        assert_eq!(channel_peak(&snapshot, &id), 0.0);
    }

    #[test]
    fn mix_drop_edges_account_for_removal_and_mirror_in_rtl() {
        use MixDropSide::{After, Before};
        let [a, b, c] = ["a", "b", "c"].map(|id| MixId::new(id).unwrap());
        let order = [a.clone(), b.clone(), c.clone()];
        assert_eq!(mix_drop_indices(&order, &a, &c, Before), Some((0, 1)));
        assert_eq!(mix_drop_indices(&order, &a, &c, After), Some((0, 2)));
        assert_eq!(mix_drop_indices(&order, &c, &a, Before), Some((2, 0)));
        assert_eq!(mix_drop_indices(&order, &c, &a, After), Some((2, 1)));
        assert_eq!(mix_drop_indices(&order, &a, &b, Before), None);
        assert_eq!(mix_drop_indices(&order, &b, &a, After), None);
        assert_eq!(mix_drop_indices(&order, &b, &b, After), None);
        assert_eq!(mix_drop_side(49.0, 100, gtk::TextDirection::Ltr), Before);
        assert_eq!(mix_drop_side(51.0, 100, gtk::TextDirection::Ltr), After);
        assert_eq!(mix_drop_side(49.0, 100, gtk::TextDirection::Rtl), After);
        assert_eq!(mix_drop_side(51.0, 100, gtk::TextDirection::Rtl), Before);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner and X11 pointer injection"]
    fn secondary_click_source_menu_removes_only_after_confirmation() {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };

        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let source = Source::new("Player".into(), SourceKind::App);
        let id = source.id.clone();
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .insert(id.clone(), source);
        view.render(Arc::new(snapshot));

        let row = view.state.rows.borrow()[&id].widget.clone();
        let menu = descendants::<gtk::MenuButton>(&row)
            .into_iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Source actions"))
            .expect("source actions menu");
        let popover = menu.popover().expect("source actions popover");
        let remove = descendants::<gtk::Button>(&popover)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Remove source"))
            .expect("source removal action");
        let window = adw::Window::builder()
            .title("OpenWave source actions test")
            .decorated(false)
            .default_width(1340)
            .default_height(640)
            .build();
        window.set_content(Some(&view.widget));
        window.present();
        let until = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !ready() {
                let context = glib::MainContext::default();
                while context.pending() {
                    context.iteration(false);
                }
                assert!(Instant::now() < deadline, "GTK test deadline");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until(&|| row.is_mapped() && row.width() > 0);
        let bounds = row.compute_bounds(&window).expect("channel card bounds");
        let x = (bounds.x() + 8.0).round().to_string();
        let y = (bounds.y() + bounds.height() / 2.0).round().to_string();
        let found = Command::new("xdotool")
            .args([
                "search",
                "--onlyvisible",
                "--name",
                "^OpenWave source actions test$",
            ])
            .output()
            .expect("private X11 tooling");
        assert!(found.status.success());
        let id_text = String::from_utf8(found.stdout).unwrap();
        let clicked = Command::new("xdotool")
            .args([
                "mousemove",
                "--window",
                id_text.trim(),
                &x,
                &y,
                "click",
                "3",
            ])
            .status()
            .expect("secondary pointer click");
        assert!(clicked.success());
        until(&|| popover.is_mapped());
        assert!(commands.borrow().is_empty());

        let confirm = || {
            remove.emit_clicked();
            until(&|| window.visible_dialog().is_some());
            window
                .visible_dialog()
                .unwrap()
                .downcast::<adw::AlertDialog>()
                .unwrap()
        };
        let dialog = confirm();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(dialog.body().contains("Player"));
        assert!(commands.borrow().is_empty());
        assert!(dialog.close());
        until(&|| window.visible_dialog().is_none());
        assert!(commands.borrow().is_empty());

        menu.popup();
        until(&|| popover.is_mapped());
        confirm().emit_by_name::<()>("response", &[&"confirm"]);
        assert!(matches!(
            commands.borrow().as_slice(),
            [AppCommand::RemoveSource { source }] if source == &id
        ));
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner and X11 pointer injection"]
    fn pointer_drag_places_a_mix_at_the_previewed_edge() {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };

        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        view.render(rig.snapshot());
        let order = view.state.mix_order.borrow().clone();
        assert_eq!(order.len(), 3);
        let (source, target) = {
            let headers = view.state.headers.borrow();
            (
                headers[&order[0]].drag_area.clone(),
                headers[&order[2]].widget.clone(),
            )
        };
        let window = gtk::Window::builder()
            .title("OpenWave mix drag test")
            .decorated(false)
            .default_width(1340)
            .default_height(640)
            .child(&view.widget)
            .build();
        window.present();
        let pump = || {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while !source.is_mapped() || source.width() == 0 {
            assert!(Instant::now() < deadline, "source mapping deadline");
            pump();
        }
        let from = source.compute_bounds(&window).expect("source bounds");
        let to = target.compute_bounds(&window).expect("target bounds");
        let x = (from.x() + 12.0).round() as i32;
        let y = (from.y() + from.height() / 2.0).round() as i32;
        let destination = (to.x() + to.width() * 0.8).round() as i32;
        let found = Command::new("xdotool")
            .args([
                "search",
                "--onlyvisible",
                "--name",
                "^OpenWave mix drag test$",
            ])
            .output()
            .expect("private X11 tooling");
        assert!(found.status.success());
        let id = String::from_utf8(found.stdout).unwrap();
        let id = id.trim();
        let mut input = Command::new("xdotool");
        input.args([
            "mousemove",
            "--window",
            id,
            &x.to_string(),
            &y.to_string(),
            "mousedown",
            "1",
            "sleep",
            "0.2",
        ]);
        for step in 1..=16 {
            let motion_x = x + (destination - x) * step / 16;
            input.args([
                "mousemove",
                "--window",
                id,
                &motion_x.to_string(),
                &y.to_string(),
                "sleep",
                "0.06",
            ]);
        }
        input.args(["sleep", "0.3", "mouseup", "1"]);
        let mut mouse = input.spawn().expect("pointer injection");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut previewed = false;
        loop {
            pump();
            previewed |= target.has_css_class("openwave-mix-drop-after");
            if let Some(status) = mouse.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                let _ = mouse.kill();
                let _ = mouse.wait();
                panic!("pointer injection timed out");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while commands.borrow().is_empty() && Instant::now() < deadline {
            pump();
        }
        assert!(
            previewed,
            "drop should show the trailing edge before release"
        );
        assert!(!target.has_css_class("openwave-mix-drop-after"));
        let mut commands = commands.borrow_mut();
        assert_eq!(commands.len(), 1);
        let command = commands.pop().unwrap();
        let expected = [order[1].clone(), order[2].clone(), order[0].clone()];
        assert!(matches!(&command, AppCommand::OrderMixes { order } if order == &expected));
        rig.handle().submit(command).expect("submit the GTK order");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = rig.snapshot();
            if snapshot.desired.mixes.keys().eq(expected.iter()) {
                view.render(snapshot);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "controller did not publish the mix order"
            );
            pump();
        }
        assert_eq!(*view.state.mix_order.borrow(), expected);
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn mix_listen_buttons_share_selection_with_toolbar_and_detached_mixer() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let submit: Submit = Rc::new(move |command| commands.borrow_mut().push(command));
        let view = MatrixView::new(icons(), submit.clone());
        let compact = MatrixView::new_compact(icons(), submit, MixerLayout::CompactVertical);
        let personal = MixId::new("personal").unwrap();
        let record = MixId::new("record").unwrap();
        let chat = MixId::new("chat").unwrap();
        let mut snapshot = (*rig.snapshot()).clone();
        Arc::make_mut(&mut snapshot.preferences).compact_view =
            CompactMixerView::Mix(record.clone());
        let render = |snapshot: &AppSnapshot| {
            let snapshot = Arc::new(snapshot.clone());
            view.render(snapshot.clone());
            compact.render(snapshot);
        };
        let window = adw::Window::builder()
            .default_width(1180)
            .default_height(640)
            .build();
        window.set_content(Some(&view.widget));
        let detached = adw::Window::builder()
            .default_width(540)
            .default_height(400)
            .build();
        detached.set_content(Some(&compact.widget));
        render(&snapshot);
        window.present();
        detached.present();
        let compact_record = compact
            .state
            .compact_master
            .borrow()
            .as_ref()
            .unwrap()
            .listen
            .clone();
        let main_chat = view.state.headers.borrow()[&chat].listen.clone();
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !compact_record.is_mapped() || !main_chat.is_mapped() {
            while context.pending() {
                context.iteration(false);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "listening controls did not map"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let expect_only_selected = |id: &MixId| {
            for (mix, header) in view.state.headers.borrow().iter() {
                assert_eq!(header.listen.has_css_class("suggested-action"), mix == id);
            }
            let index = view.state.listening_mix.selected() as usize;
            assert_eq!(&view.state.listening_mix_entries.borrow()[index].0, id);
        };
        let select = |snapshot: &mut AppSnapshot, mix: &MixId| {
            let matrix = &mut Arc::make_mut(&mut snapshot.desired).matrix;
            let mut policy = matrix.smart_switch().unwrap();
            policy.listening_mix = mix.clone();
            matrix.set_smart_switch(&policy).unwrap();
            render(snapshot);
        };
        expect_only_selected(&personal);
        assert!(!compact_record.has_css_class("suggested-action"));
        assert!(submitted.borrow().is_empty());

        compact_record.emit_clicked();
        assert!(
            matches!(submitted.borrow().as_slice(), [AppCommand::ListenToMix { mix }] if mix == &record)
        );
        expect_only_selected(&personal);
        select(&mut snapshot, &record);
        expect_only_selected(&record);
        assert!(compact_record.has_css_class("suggested-action"));

        main_chat.emit_clicked();
        assert!(
            matches!(submitted.borrow().last(), Some(AppCommand::ListenToMix { mix }) if mix == &chat)
        );
        select(&mut snapshot, &chat);
        expect_only_selected(&chat);
        assert!(!compact_record.has_css_class("suggested-action"));
        assert_eq!(
            compact.state.compact_scope_entries.borrow()
                [compact.state.compact_scope.selected() as usize]
                .0,
            CompactMixerView::Mix(record.clone())
        );

        Arc::make_mut(&mut snapshot.desired)
            .mixes
            .shift_remove(&record);
        render(&snapshot);
        compact_record.emit_clicked();
        assert_eq!(submitted.borrow().len(), 2);
        detached.destroy();
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn empty_matrix_send_adds_to_the_selected_mix_and_keeps_zero_faders_editable() {
        adw::init().expect("private GTK display");
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let mut source = Source::new("Music".into(), SourceKind::App);
        source.id = SourceId::new("inline_music").unwrap();
        let source_id = source.id.clone();
        let personal = MixId::new("personal").unwrap();
        let record = MixId::new("record").unwrap();
        let record_key = format!("{source_id}.{record}");
        let send = |volume, muted| LevelState {
            volume,
            muted,
            ..Default::default()
        };
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.sources.insert(source_id.clone(), source);
        desired
            .matrix
            .cells
            .insert(format!("{source_id}.{personal}"), send(0.45, true));
        view.render(Arc::new(snapshot.clone()));

        let (add, fader, other_fader, cell) = {
            let cells = view.state.cells.borrow();
            let other = &cells[&(source_id.clone(), personal)];
            let record = &cells[&(source_id.clone(), record.clone())];
            (
                record.add.clone(),
                record.fader.clone(),
                other.fader.clone(),
                record.widget.clone(),
            )
        };
        let window = adw::Window::builder()
            .default_width(1280)
            .default_height(640)
            .build();
        window.set_content(Some(&view.widget));
        window.present();
        let until = |condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let context = glib::MainContext::default();
            while !condition() {
                while context.pending() {
                    context.iteration(false);
                }
                assert!(std::time::Instant::now() < deadline, "matrix send deadline");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        until(&|| add.is_mapped() && other_fader.scale.is_mapped());
        let width = cell.measure(gtk::Orientation::Horizontal, -1);
        assert!(!fader.scale.is_mapped());
        assert_eq!(
            add.tooltip_text().as_deref(),
            Some("Add Music to Record Mix")
        );
        assert_eq!(other_fader.scale.value(), 0.45);
        assert!(other_fader.mute.is_active());
        assert!(add.grab_focus());
        assert!(submitted.borrow().is_empty());
        assert!(add.activate());
        until(&|| submitted.borrow().len() == 1);
        assert!(
            matches!(submitted.borrow().as_slice(), [AppCommand::AddMixSend { source, mix }]
                if source == &source_id && mix == &record)
        );

        Arc::make_mut(&mut snapshot.pending_cells).insert(record_key.clone(), send(1.0, false));
        view.render(Arc::new(snapshot.clone()));
        until(&|| fader.scale.is_mapped() && fader.scale.has_focus());
        assert!(!add.is_mapped());
        assert_eq!(fader.scale.value(), 1.0);
        assert_eq!(cell.measure(gtk::Orientation::Horizontal, -1), width);
        add.emit_clicked();
        assert_eq!(submitted.borrow().len(), 1);

        Arc::make_mut(&mut snapshot.pending_cells).shift_remove(&record_key);
        Arc::make_mut(&mut snapshot.desired)
            .matrix
            .cells
            .insert(record_key.clone(), send(0.0, true));
        view.render(Arc::new(snapshot.clone()));
        assert!(fader.scale.is_mapped());
        assert!(fader.scale.has_focus());
        assert_eq!(fader.scale.value(), 0.0);

        Arc::make_mut(&mut snapshot.desired)
            .matrix
            .cells
            .shift_remove(&record_key);
        view.render(Arc::new(snapshot));
        until(&|| add.is_mapped() && add.has_focus());
        assert!(!fader.scale.is_mapped());
        assert_eq!(other_fader.scale.value(), 0.45);
        assert!(other_fader.mute.is_active());
        assert_eq!(submitted.borrow().len(), 1);
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn matrix_mix_can_hide_inline_sliders_and_still_adjust_a_muted_send() {
        use std::time::{Duration, Instant};

        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let source = Source::new("Music".into(), SourceKind::App);
        let source_id = source.id.clone();
        let [personal, chat] = ["personal", "chat"].map(|id| MixId::new(id).unwrap());
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.sources.insert(source_id.clone(), source);
        for id in [&personal, &chat] {
            desired.matrix.cells.insert(
                format!("{source_id}.{id}"),
                LevelState {
                    volume: 0.42,
                    muted: id == &personal,
                    ..Default::default()
                },
            );
        }
        view.render(Arc::new(snapshot.clone()));
        let (fader, level_menu, other_scale) = {
            let cells = view.state.cells.borrow();
            let cell = &cells[&(source_id.clone(), personal.clone())];
            (
                cell.fader.clone(),
                cell.level_menu.clone(),
                cells[&(source_id.clone(), chat)].fader.scale.clone(),
            )
        };
        let always_show = view.state.headers.borrow()[&personal]
            .always_show_sliders
            .clone();
        let window = adw::Window::builder()
            .default_width(1280)
            .default_height(640)
            .build();
        window.set_content(Some(&view.widget));
        window.present();
        let until = |condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            let context = glib::MainContext::default();
            while !condition() {
                while context.pending() {
                    context.iteration(false);
                }
                assert!(Instant::now() < deadline, "matrix fader mapping deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        until(&|| fader.scale.is_mapped());
        assert!(always_show.is_active());
        assert!(!level_menu.is_mapped());
        assert!(submitted.borrow().is_empty());

        always_show.set_active(false);
        assert!(matches!(
            submitted.borrow().as_slice(),
            [AppCommand::SetPreferences { changes }]
                if changes.matrix_hide_faders == Some((personal.clone(), true))
        ));
        // A rejected write leaves the old preference authoritative.
        view.render(Arc::new(snapshot.clone()));
        assert!(always_show.is_active());
        assert!(fader.scale.is_mapped());

        always_show.set_active(false);
        Arc::make_mut(&mut snapshot.preferences)
            .matrix_hidden_faders
            .insert(personal.clone());
        view.render(Arc::new(snapshot.clone()));
        until(&|| level_menu.is_mapped());
        assert!(other_scale.is_mapped());
        assert!(!fader.scale.is_mapped());
        assert_eq!(fader.percent.label(), "42%");
        assert!(fader.percent.is_mapped() && fader.mute.is_active());
        assert!(level_menu.grab_focus());
        level_menu.popup();
        until(&|| fader.scale.is_mapped());
        fader.scale.set_value(0.61);
        assert_eq!(fader.percent.label(), "61%");
        assert!(matches!(
            submitted.borrow().last(),
            Some(AppCommand::SetCell { source, mix, level, timing: EditTiming::Debounced, .. })
                if source == &source_id && mix == &personal && (*level - 0.61).abs() < 0.001
        ));
        level_menu.popdown();

        always_show.set_active(true);
        Arc::make_mut(&mut snapshot.preferences)
            .matrix_hidden_faders
            .clear();
        view.render(Arc::new(snapshot));
        until(&|| fader.scale.is_mapped());
        assert!(!level_menu.is_mapped());
        assert_eq!(submitted.borrow().len(), 4);
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn mix_source_picker_adds_only_to_the_chosen_mix_and_rechecks_pending_sends() {
        adw::init().expect("private GTK display");
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let record = MixId::new("record").unwrap();
        let fresh = SourceId::new("fresh").unwrap();
        let desired = Arc::make_mut(&mut snapshot.desired);
        for id in ["fresh", "stale", "muted", "pending", "zero"] {
            let mut source = Source::new(id.into(), SourceKind::App);
            source.id = SourceId::new(id).unwrap();
            desired.sources.insert(source.id.clone(), source);
        }
        let send = |volume, muted| LevelState {
            volume,
            muted,
            ..Default::default()
        };
        desired
            .matrix
            .cells
            .insert("fresh.personal".into(), send(0.45, false));
        desired
            .matrix
            .cells
            .insert("muted.record".into(), send(0.35, true));
        desired
            .matrix
            .cells
            .insert("zero.record".into(), send(0.0, true));
        Arc::make_mut(&mut snapshot.pending_cells)
            .insert("pending.record".into(), send(0.25, false));
        view.render(Arc::new(snapshot.clone()));

        let add = view.state.headers.borrow()[&record].add_source.clone();
        let popover = add.popover().unwrap();
        let rows = || {
            let mut rows = descendants::<gtk::Button>(&popover);
            rows.reverse();
            rows
        };
        let names = || {
            rows()
                .iter()
                .map(|row| row.tooltip_text().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let row = |name| {
            rows()
                .into_iter()
                .find(|row| row.tooltip_text().as_deref() == Some(name))
                .unwrap()
        };
        let until = |condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let context = glib::MainContext::default();
            while !condition() {
                while context.pending() {
                    context.iteration(false);
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "source-picker deadline"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let window = adw::Window::builder()
            .default_width(1280)
            .default_height(640)
            .build();
        window.set_content(Some(&view.widget));
        window.present();
        until(&|| add.is_mapped());
        add.popup();
        until(&|| popover.is_mapped());
        // A 0 % send is still in the mix, so it is offered for removal, not adding.
        assert_eq!(names(), ["fresh", "stale"]);
        let first = row("fresh");
        until(&|| popover.width() >= 240 && first.has_focus());
        for choice in rows() {
            assert!(choice.is_focusable());
            let name = descendants::<gtk::Label>(&choice).pop().unwrap();
            assert!(name.width() > 0);
            assert!(!name.layout().is_ellipsized());
        }
        assert!(submitted.borrow().is_empty());

        Arc::make_mut(&mut snapshot.pending_cells).insert("stale.record".into(), send(0.3, false));
        view.render(Arc::new(snapshot));
        let stale = row("stale");
        assert!(stale.grab_focus());
        assert!(stale.activate());
        until(&|| !popover.is_mapped());
        assert!(submitted.borrow().is_empty());

        add.popup();
        until(&|| popover.is_mapped());
        assert_eq!(names(), ["fresh"]);
        let first = row("fresh");
        until(&|| first.has_focus());
        assert!(first.activate());
        until(&|| !submitted.borrow().is_empty());
        assert!(
            matches!(submitted.borrow().as_slice(), [AppCommand::AddMixSend { source, mix }]
                if source == &fresh && mix == &record)
        );
        until(&|| !popover.is_mapped());

        let (menu, remove) = {
            let headers = view.state.headers.borrow();
            let header = &headers[&record];
            (header.menu.clone(), header.remove_source.clone())
        };
        menu.popup();
        until(&|| remove.is_mapped());
        let remove_popover = remove.popover().unwrap();
        remove.popup();
        until(&|| remove_popover.is_mapped() && remove_popover.width() >= 240);
        let choices = descendants::<gtk::Button>(&remove_popover);
        assert_eq!(choices.len(), 4);
        assert!(
            choices
                .iter()
                .all(|choice| choice.tooltip_text().as_deref() != Some("fresh"))
        );
        let muted = choices
            .into_iter()
            .find(|row| row.tooltip_text().as_deref() == Some("muted"))
            .unwrap();
        assert!(muted.grab_focus());
        assert_eq!(submitted.borrow().len(), 1);
        assert!(muted.activate());
        until(&|| submitted.borrow().len() == 2);
        assert!(
            matches!(submitted.borrow().last(), Some(AppCommand::RemoveMixSend {
            source, mix, expected_level: 0.35, expected_muted: true,
        }) if source.as_str() == "muted" && mix == &record)
        );
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn output_picker_combines_devices_without_losing_an_unacknowledged_choice() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({"outputs":{"personal":"none"}}), vec![]);
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut initial = (*rig.snapshot()).clone();
        initial.outputs = Arc::new(
            ["headphones", "speakers"]
                .into_iter()
                .enumerate()
                .map(|(index, name)| OutputSnapshot {
                    identity: NodeIdentity {
                        server_cookie: 1,
                        object_serial: name.into(),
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
        );
        view.render(Arc::new(initial.clone()));
        assert!(submitted.borrow().is_empty());
        let personal = MixId::new("personal").unwrap();
        let button = |name: &str| {
            let headers = view.state.headers.borrow();
            let header = &headers[&personal];
            let index = header
                .output_names
                .borrow()
                .iter()
                .position(|value| value == name)
                .unwrap();
            header
                .output_list
                .row_at_index(index as i32)
                .unwrap()
                .child()
                .unwrap()
                .downcast::<gtk::CheckButton>()
                .unwrap()
        };
        button("headphones").set_active(true);
        initial.outputs = Arc::new((*initial.outputs).clone());
        view.render(Arc::new(initial.clone()));
        assert!(button("headphones").is_active());
        button("speakers").set_active(true);
        let commands = submitted.borrow();
        assert_eq!(commands.len(), 2);
        match &commands[1] {
            AppCommand::SetOutputs { mix, choices } => {
                assert_eq!(mix, &personal);
                assert_eq!(choices, &["headphones", "speakers"]);
            }
            other => panic!("unexpected output command: {other:?}"),
        }
        drop(commands);

        // An explicit destination on another mix wins over Automatic. The
        // picker must not advertise that device as this mix's destination.
        let desired = Arc::make_mut(&mut initial.desired);
        desired
            .matrix
            .outputs
            .insert(personal.clone(), "auto".into());
        desired
            .matrix
            .outputs
            .insert(MixId::new("chat").unwrap(), "headphones".into());
        initial.default_output = Some("headphones".into());
        view.render(Arc::new(initial.clone()));
        assert_eq!(button("auto").label().as_deref(), Some("Automatic"));

        Arc::make_mut(&mut initial.desired)
            .matrix
            .outputs
            .insert(MixId::new("chat").unwrap(), "none".into());
        view.render(Arc::new(initial));
        assert!(button("auto").label().unwrap().ends_with("headphones"));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn paired_master_edits_preserve_level_and_mute() {
        adw::init().expect("private GTK display");
        for mute_first in [false, true] {
            let rig = Rig::new(
                serde_json::json!({
                    "volumes": {"personal": {"volume": 1.0, "muted": false}}
                }),
                vec![],
            );
            let view = MatrixView::new(icons(), rig.submitter());
            let initial = rig.snapshot();
            view.render(initial.clone());
            let personal = MixId::new("personal").unwrap();
            let fader = view
                .state
                .headers
                .borrow()
                .get(&personal)
                .unwrap()
                .fader
                .clone();
            assert_eq!((fader.scale.value(), fader.mute.is_active()), (1.0, false));
            if mute_first {
                fader.mute.set_active(true);
                let mut poll = (*initial).clone();
                poll.outputs = Arc::new((*poll.outputs).clone());
                view.render(Arc::new(poll));
                assert!(fader.mute.is_active());
                fader.scale.set_value(0.25);
            } else {
                fader.scale.set_value(0.25);
                let mut poll = (*initial).clone();
                poll.outputs = Arc::new((*poll.outputs).clone());
                view.render(Arc::new(poll));
                assert_eq!(fader.scale.value(), 0.25);
                fader.mute.set_active(true);
            }
            rig.finish_submissions();
            let snapshot = rig.snapshot();
            let master = snapshot.desired.matrix.volumes.get(&personal).unwrap();
            assert_eq!(
                (master.volume, master.muted),
                (0.25, true),
                "mute_first={mute_first}"
            );
        }
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn muted_master_cards_share_theme_and_follow_live_mute_state() {
        adw::init().expect("private GTK display");
        let settings = gtk::Settings::default().unwrap();
        let animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(false);
        let style = adw::StyleManager::default();
        let scheme = style.color_scheme();
        let display = gdk::Display::default().unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_data(include_str!("../../../../data/style.css"));
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let rig = Rig::new(serde_json::json!({}), vec![]);
        let matrix = MatrixView::new(icons(), rig.submitter());
        let compact =
            MatrixView::new_compact(icons(), rig.submitter(), MixerLayout::CompactVertical);
        let personal = MixId::new("personal").unwrap();
        let record = MixId::new("record").unwrap();
        let render = |mut snapshot: Arc<AppSnapshot>| {
            Arc::make_mut(&mut Arc::make_mut(&mut snapshot).preferences).compact_view =
                CompactMixerView::Mix(personal.clone());
            matrix.render(snapshot.clone());
            compact.render(snapshot);
        };
        let initial = rig.snapshot();
        render(initial.clone());
        let (header, title, mute, other_title) = {
            let headers = matrix.state.headers.borrow();
            let master = &headers[&personal];
            (
                master.widget.clone(),
                master.title.clone(),
                master.fader.mute.clone(),
                headers[&record].title.clone(),
            )
        };
        let compact_card = compact.state.compact_master_slot.first_child().unwrap();
        let (compact_title, compact_mute) = {
            let master = compact.state.compact_master.borrow();
            let master = master.as_ref().unwrap();
            (master.title.clone(), master.fader.mute.clone())
        };
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&matrix.widget);
        content.append(&compact.widget);
        let window = adw::Window::builder()
            .default_width(1180)
            .default_height(720)
            .build();
        window.set_content(Some(&content));
        window.present();
        for control in [&mute, &compact_mute] {
            assert!(gtk::test_accessible_has_property(
                control,
                gtk::AccessibleProperty::Label,
            ));
        }

        let class = "openwave-master-muted";
        assert!(!header.has_css_class(class) && !compact_card.has_css_class(class));
        mute.set_active(true);
        let mut unrelated_poll = (*initial).clone();
        unrelated_poll.outputs = Arc::new((*unrelated_poll.outputs).clone());
        render(Arc::new(unrelated_poll));
        assert!(header.has_css_class(class) && !compact_card.has_css_class(class));

        rig.finish_submissions();
        render(rig.snapshot());
        assert!(header.has_css_class(class) && compact_card.has_css_class(class));
        assert!(compact_mute.is_active());
        for color_scheme in [adw::ColorScheme::ForceDark, adw::ColorScheme::ForceLight] {
            style.set_color_scheme(color_scheme);
            let context = glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            let color = title.color();
            assert!(color.red() - color.green() > 0.1, "muted title is red");
            assert_eq!(color, compact_title.color());
            assert_ne!(color, other_title.color());
        }

        compact_mute.set_active(false);
        rig.finish_submissions();
        render(rig.snapshot());
        assert!(!header.has_css_class(class) && !compact_card.has_css_class(class));
        assert!(!mute.is_active() && !compact_mute.is_active());
        window.destroy();
        gtk::style_context_remove_provider_for_display(&display, &provider);
        style.set_color_scheme(scheme);
        settings.set_gtk_enable_animations(animations);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn master_slider_keeps_source_width_without_widening_header() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let view = MatrixView::new(icons(), rig.submitter());
        view.render(rig.snapshot());
        let headers = view.state.headers.borrow();
        assert!(!headers.is_empty());
        for (id, header) in headers.iter() {
            let card = std::iter::successors(header.fader.scale.parent(), |w| w.parent())
                .find(|w| w.has_css_class("openwave-mix-header"))
                .unwrap();
            let width = |w: &gtk::Widget| w.measure(gtk::Orientation::Horizontal, -1).0;
            let slider = width(header.fader.scale.upcast_ref());
            let with = width(&card);
            header.fader.widget.set_visible(false);
            let without = width(&card);
            header.fader.widget.set_visible(true);
            assert!(slider >= 110, "{id} master slider {slider}px");
            assert_eq!(with, without, "{id} master fader widens the header");
        }
    }
}

#[cfg(test)]
mod smart_switch_visual_tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants, icons};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn detached_compact_layouts_keep_their_orientation_when_the_main_layout_changes() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let mut snapshot = (*rig.snapshot()).clone();
        let submitted = Rc::new(Cell::new(0));
        let commands = submitted.clone();
        let submit: Submit = Rc::new(move |_| commands.set(commands.get() + 1));
        let views = [
            (MixerLayout::CompactVertical, gtk::Orientation::Vertical),
            (MixerLayout::CompactHorizontal, gtk::Orientation::Horizontal),
        ]
        .map(|(layout, orientation)| {
            (
                MatrixView::new_compact(icons(), submit.clone(), layout),
                orientation,
            )
        });

        for layout in [
            MixerLayout::Matrix,
            MixerLayout::CompactVertical,
            MixerLayout::CompactHorizontal,
        ] {
            Arc::make_mut(&mut snapshot.preferences).layout = layout;
            let current = Arc::new(snapshot.clone());
            for (view, orientation) in &views {
                view.render(current.clone());
                assert_eq!(
                    view.state.stack.visible_child_name().as_deref(),
                    Some("compact")
                );
                assert_eq!(view.state.compact_root.orientation(), *orientation);
                assert!(view.state.stack.child_by_name("matrix").is_none());
                assert!(view.state.compact_master.borrow().is_some());
            }
        }
        assert_eq!(submitted.get(), 0);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn smart_switch_output_menu_maps_with_connected_and_disconnected_preferences() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(
            serde_json::json!({
                "outputs":{"personal":"headphones"},
                "smart_switch":{"enabled":true,"listening_mix":"personal",
                    "priority":["studio-speakers","headphones"]}
            }),
            vec![],
        );
        let commands = Rc::new(Cell::new(0));
        let observed = commands.clone();
        let view = MatrixView::new(icons(), Rc::new(move |_| observed.set(observed.get() + 1)));
        let mut snapshot = (*rig.snapshot()).clone();
        snapshot.outputs = Arc::new(
            [
                ("headphones", "Wave XLR MK.2 Headphones"),
                ("display", "Display Audio"),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (id, name))| OutputSnapshot {
                identity: NodeIdentity {
                    server_cookie: 1,
                    object_serial: id.into(),
                },
                node_id: index as u32 + 1,
                node_name: id.into(),
                name: name.into(),
                priority: 1,
                is_wave: false,
                volume: 1.0,
                muted: false,
                properties: Default::default(),
            })
            .collect(),
        );
        view.render(Arc::new(snapshot));
        let window = gtk::Window::builder()
            .title("OpenWave output selection")
            .default_width(960)
            .default_height(640)
            .child(&view.widget)
            .build();
        window.present();
        let mix = MixId::new("personal").unwrap();
        let (menu, expander) = {
            let headers = view.state.headers.borrow();
            let header = &headers[&mix];
            (header.menu.clone(), header.smart_switch.widget.clone())
        };
        expander.set_expanded(true);
        menu.popup();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(menu.popover().unwrap().is_mapped());
        // Smart Switch is managed only from the listening controls.
        assert!(!expander.is_mapped());
        assert_eq!(commands.get(), 0, "opening the menu must not alter routing");
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/smart-switch-output-menu.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        menu.popdown();
        window.close();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn listening_output_displays_smart_switch_route_and_targets_the_listening_mix() {
        use openwave_core::smart_switch::SmartSwitchEdit;

        adw::init().expect("private GTK display");
        let rig = Rig::new(
            serde_json::json!({
                "outputs": {"personal": "none", "record": "headphones"},
                "smart_switch": {
                    "enabled": true, "listening_mix": "record",
                    "priority": ["headphones", "speakers"]
                }
            }),
            vec![],
        );
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let output = OutputSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "101".into(),
            },
            node_id: 1,
            node_name: "headphones".into(),
            name: "Fixture Headphones".into(),
            priority: 1,
            is_wave: false,
            volume: 1.0,
            muted: false,
            properties: Default::default(),
        };
        snapshot.outputs = Arc::new(vec![output]);
        let matrix = &mut Arc::make_mut(&mut snapshot.desired).matrix;
        matrix
            .assign_outputs(MixId::new("record").unwrap(), "headphones".into())
            .unwrap();
        let output_text = || {
            view.state
                .listening_output
                .selected_item()
                .unwrap()
                .downcast::<gtk::StringObject>()
                .unwrap()
                .string()
        };
        let enable = || {
            descendants::<gtk::CheckButton>(&view.state.smart_switch_body)
                .into_iter()
                .find(|button| button.widget_name() == "listening-smart-switch-enable")
                .unwrap()
        };
        view.render(Arc::new(snapshot.clone()));
        assert!(view.state.smart_switch_menu.is_sensitive());
        assert_eq!(
            output_text(),
            tr_args(
                "matrix-smart-switch-device",
                &[("name", "Fixture Headphones")]
            )
        );
        assert!(enable().is_active());
        assert!(submitted.borrow().is_empty());

        let manual = view
            .state
            .listening_output_entries
            .borrow()
            .iter()
            .position(|(choice, _)| choice.as_deref() == Some("headphones"))
            .unwrap();
        view.state.listening_output.set_selected(manual as u32);
        assert!(matches!(
            submitted.borrow_mut().pop(),
            Some(AppCommand::SetListeningOutput { choice }) if choice == "headphones"
        ));
        enable().set_active(false);
        assert!(matches!(
            submitted.borrow_mut().pop(),
            Some(AppCommand::EditSmartSwitch {
                edit: SmartSwitchEdit::SetEnabled { mix, enabled: false }
            }) if mix.as_str() == "record"
        ));

        let matrix = &mut Arc::make_mut(&mut snapshot.desired).matrix;
        let mut policy = matrix.smart_switch().unwrap();
        policy.listening_mix = MixId::new("personal").unwrap();
        matrix.set_smart_switch(&policy).unwrap();
        snapshot.outputs = Arc::default();
        view.render(Arc::new(snapshot));
        assert_eq!(output_text(), tr("matrix-smart-switch-unavailable"));
        assert!(enable().is_active());
        assert!(submitted.borrow().is_empty());
        enable().set_active(false);
        assert!(matches!(
            submitted.borrow_mut().pop(),
            Some(AppCommand::EditSmartSwitch {
                edit: SmartSwitchEdit::SetEnabled { mix, enabled: false }
            }) if mix.as_str() == "personal"
        ));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn listening_controls_and_compact_layouts_switch_without_meter_tick_resets() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(
            serde_json::json!({
                "outputs": {"personal": "headphones", "record": "none"},
                "smart_switch": {"enabled": false, "listening_mix": "personal", "priority": ["headphones"]}
            }),
            vec![],
        );
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let commands = submitted.clone();
        let view = MatrixView::new(
            icons(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let mut snapshot = (*rig.snapshot()).clone();
        let mic = SourceId::new("mic").unwrap();
        let mut source = Source::new("Mic".into(), SourceKind::Device);
        source.id = mic.clone();
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .insert(mic.clone(), source);
        // Compact views of one mix list only the channels routed to it.
        for key in ["mic.personal", "mic.record"] {
            Arc::make_mut(&mut snapshot.desired).matrix.cells.insert(
                key.into(),
                openwave_core::model::LevelState {
                    volume: 1.0,
                    ..Default::default()
                },
            );
        }
        snapshot.outputs = Arc::new(
            [("headphones", "Headphones"), ("speakers", "Speakers")]
                .into_iter()
                .enumerate()
                .map(|(index, (id, name))| OutputSnapshot {
                    identity: NodeIdentity {
                        server_cookie: 1,
                        object_serial: id.into(),
                    },
                    node_id: index as u32 + 1,
                    node_name: id.into(),
                    name: name.into(),
                    priority: 1,
                    is_wave: false,
                    volume: 1.0,
                    muted: false,
                    properties: Default::default(),
                })
                .collect(),
        );
        view.render(Arc::new(snapshot.clone()));
        assert!(submitted.borrow().is_empty());

        // Meter-only updates must not rebuild dropdown models or emit commands.
        let before_mix_model = view.state.listening_mix.model().unwrap();
        let before_out_model = view.state.listening_output.model().unwrap();
        let mut meter_tick = snapshot.clone();
        meter_tick.meters = Arc::new([("src:mic".into(), 0.5)].into_iter().collect());
        view.render(Arc::new(meter_tick));
        assert_eq!(view.state.listening_mix.model().unwrap(), before_mix_model);
        assert_eq!(
            view.state.listening_output.model().unwrap(),
            before_out_model
        );
        assert!(submitted.borrow().is_empty());

        // Switching listening mix and layout emits exact commands.
        let record_index = view
            .state
            .listening_mix_entries
            .borrow()
            .iter()
            .position(|(id, _)| id.as_str() == "record")
            .unwrap() as u32;
        view.state.listening_mix.set_selected(record_index);
        view.state.layout_selector.set_selected(2);
        let cmds = submitted.borrow();
        assert!(matches!(
            &cmds[0],
            AppCommand::ListenToMix { mix } if mix.as_str() == "record"
        ));
        assert!(matches!(
            &cmds[1],
            AppCommand::SetPreferences {
                changes: PreferencesEdit {
                    layout: Some(MixerLayout::CompactHorizontal),
                    ..
                }
            }
        ));
        drop(cmds);

        // Rendering CompactHorizontal creates vertical channel and master faders.
        Arc::make_mut(&mut snapshot.preferences).layout = MixerLayout::CompactHorizontal;
        view.render(Arc::new(snapshot.clone()));
        assert_eq!(
            view.state.stack.visible_child_name().as_deref(),
            Some("compact")
        );
        assert_eq!(
            view.state.compact_root.orientation(),
            gtk::Orientation::Horizontal
        );
        let strip_scale = view.state.compact_rows.borrow()[&mic].fader.scale.clone();
        assert_eq!(strip_scale.orientation(), gtk::Orientation::Vertical);
        assert!(strip_scale.is_inverted());
        strip_scale.set_value(0.45);
        assert!(matches!(
            submitted.borrow().last().unwrap(),
            AppCommand::SetCell { source, mix, level, .. }
                if source == &mic && mix.as_str() == "personal" && (*level - 0.45).abs() < 1e-6
        ));

        // Rendering CompactVertical switches container and fader orientation cleanly.
        Arc::make_mut(&mut snapshot.preferences).layout = MixerLayout::CompactVertical;
        view.render(Arc::new(snapshot.clone()));
        assert_eq!(
            view.state.compact_root.orientation(),
            gtk::Orientation::Vertical
        );
        assert_eq!(
            view.state.compact_rows.borrow()[&mic]
                .fader
                .scale
                .orientation(),
            gtk::Orientation::Horizontal
        );

        let record = MixId::new("record").unwrap();
        let record_scope = CompactMixerView::Mix(record.clone());
        let index = view
            .state
            .compact_scope_entries
            .borrow()
            .iter()
            .position(|(scope, _)| scope == &record_scope)
            .unwrap() as u32;
        submitted.borrow_mut().clear();
        view.state.compact_scope.set_selected(index);
        assert!(
            matches!(submitted.borrow().as_slice(), [AppCommand::SetPreferences {
            changes: PreferencesEdit { compact_view: Some(CompactMixerView::Mix(mix)), .. }
        }] if mix == &record)
        );
        Arc::make_mut(&mut snapshot.preferences).compact_view = record_scope;
        view.render(Arc::new(snapshot.clone()));
        let selected_listening = view.state.listening_mix.selected() as usize;
        assert_eq!(
            view.state.listening_mix_entries.borrow()[selected_listening]
                .0
                .as_str(),
            "personal"
        );
        let scope_model = view.state.compact_scope.model().unwrap();
        let record_fader = view.state.compact_rows.borrow()[&mic].fader.scale.clone();
        snapshot.meters = Arc::new([("src:mic".into(), 0.6)].into_iter().collect());
        view.render(Arc::new(snapshot.clone()));
        assert_eq!(view.state.compact_scope.model().unwrap(), scope_model);
        assert_eq!(view.state.compact_scope.selected(), index);
        assert_eq!(
            view.state.compact_rows.borrow()[&mic].fader.scale,
            record_fader
        );
        record_fader.set_value(0.61);
        assert!(
            matches!(submitted.borrow().last(), Some(AppCommand::SetCell { source, mix, level, .. })
            if source == &mic && mix == &record && (*level - 0.61).abs() < 1e-6)
        );
        let master = view
            .state
            .compact_master
            .borrow()
            .as_ref()
            .unwrap()
            .fader
            .scale
            .clone();
        master.set_value(0.82);
        assert!(
            matches!(submitted.borrow().last(), Some(AppCommand::SetMaster { mix, level, .. })
            if mix == &record && (*level - 0.82).abs() < 1e-6)
        );

        submitted.borrow_mut().clear();
        view.state.compact_scope.set_selected(0);
        assert!(matches!(
            submitted.borrow().as_slice(),
            [AppCommand::SetPreferences {
                changes: PreferencesEdit {
                    compact_view: Some(CompactMixerView::AllChannels),
                    ..
                }
            }]
        ));
        Arc::make_mut(&mut snapshot.preferences).compact_view = CompactMixerView::AllChannels;
        view.render(Arc::new(snapshot.clone()));
        assert!(view.state.compact_master.borrow().is_none());
        assert!(!view.state.compact_master_slot.is_visible());
        let input = view.state.compact_rows.borrow()[&mic].fader.scale.clone();
        input.set_value(0.58);
        assert!(
            matches!(submitted.borrow().last(), Some(AppCommand::SetSourceLevel { source, level })
            if source == &mic && (*level - 0.58).abs() < 1e-6)
        );

        if let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
            gtk::Settings::default()
                .unwrap()
                .set_gtk_enable_animations(false);
            let window = adw::Window::builder()
                .default_width(820)
                .default_height(480)
                .build();
            window.set_content(Some(&view.widget));
            window.present();
            capture_compact_window(&window, &directory.join("compact-all-channels.png"));
            Arc::make_mut(&mut snapshot.preferences).compact_view =
                CompactMixerView::Mix(record.clone());
            Arc::make_mut(&mut snapshot.preferences).layout = MixerLayout::CompactHorizontal;
            view.render(Arc::new(snapshot.clone()));
            capture_compact_window(&window, &directory.join("compact-record-mix.png"));
            window.close();
        }

        Arc::make_mut(&mut snapshot.preferences).compact_view =
            CompactMixerView::Mix(record.clone());
        Arc::make_mut(&mut snapshot.desired)
            .mixes
            .shift_remove(&record);
        view.render(Arc::new(snapshot));
        let fallback = view.state.compact_scope.selected() as usize;
        assert_eq!(
            view.state.compact_scope_entries.borrow()[fallback].0,
            CompactMixerView::FollowListening
        );
        assert!(view.state.compact_master.borrow().is_some());
    }

    fn capture_compact_window(window: &adw::Window, path: &std::path::Path) {
        let context = glib::MainContext::default();
        let paintable = gtk::WidgetPaintable::new(Some(window));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            while context.pending() {
                context.iteration(false);
            }
            let snapshot = gtk::Snapshot::new();
            if window.is_mapped() {
                paintable.snapshot(&snapshot, window.width().into(), window.height().into());
                if let Some(node) = snapshot.to_node() {
                    window
                        .renderer()
                        .unwrap()
                        .render_texture(&node, None)
                        .save_to_png(path)
                        .unwrap();
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "compact mixer mapping deadline"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

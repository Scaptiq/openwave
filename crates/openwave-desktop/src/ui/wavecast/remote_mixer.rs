use super::{Choice, WaveCastWindow, accessible_label, describe, entry_title, icon};
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::model::{MixId, OperationError, Result, SourceId};
use openwave_runtime::wavecast::remote::{MixerMix, MixerRequest, MixerSnapshot, MixerSource};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Refresh,
    Poll,
    MasterLevel,
    MasterMute,
    SendLevel,
    SendMute,
    CreateChannel,
    CreateMix,
}

struct LevelControl {
    row: adw::ActionRow,
    input: gtk::SpinButton,
    apply: gtk::Button,
    edited: Cell<bool>,
}

impl LevelControl {
    fn new(input_name: &str, action_name: &str) -> Self {
        let row = adw::ActionRow::new();
        let input = gtk::SpinButton::with_range(0.0, 100.0, 1.0);
        input.set_digits(1);
        input.set_numeric(true);
        input.set_width_chars(5);
        input.set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
        input.set_widget_name(input_name);
        let apply = gtk::Button::new();
        apply.set_widget_name(action_name);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        controls.set_valign(gtk::Align::Center);
        controls.append(&input);
        controls.append(&apply);
        row.add_suffix(&controls);
        row.set_activatable_widget(Some(&input));
        Self {
            row,
            input,
            apply,
            edited: Cell::new(false),
        }
    }

    fn translate(&self, label: &str, apply: &str) {
        self.row.set_title(label);
        accessible_label(&self.input, label);
        self.apply.set_label(&tr("wavecast-remote-apply"));
        describe(&self.apply, apply);
    }

    fn render(&self, level: f64, reset: bool) {
        if reset {
            self.edited.set(false);
        }
        if !self.edited.get() {
            self.input.set_value(level * 100.0);
        }
    }

    fn requested_level(&self) -> f64 {
        self.input.update();
        self.input.value() / 100.0
    }
}

enum Feedback {
    None,
    Applied,
    Failed(OperationError),
}

pub(super) struct RemoteMixerWindow {
    pub(super) window: adw::Window,
    owner: Weak<WaveCastWindow>,
    heading: adw::WindowTitle,
    refresh: gtk::Button,
    output: adw::PreferencesGroup,
    mix: Choice<MixId>,
    master_level: LevelControl,
    master_mute_row: adw::ActionRow,
    master_mute: gtk::Switch,
    send: adw::PreferencesGroup,
    source: Choice<SourceId>,
    send_level: LevelControl,
    send_mute_row: adw::ActionRow,
    send_mute: gtk::Switch,
    create: adw::PreferencesGroup,
    new_channel: adw::ExpanderRow,
    channel_name: adw::EntryRow,
    application: adw::EntryRow,
    create_channel: gtk::Button,
    new_mix: adw::ExpanderRow,
    mix_name: adw::EntryRow,
    create_mix: gtk::Button,
    status: gtk::Label,
    snapshot: RefCell<Option<MixerSnapshot>>,
    feedback: RefCell<Feedback>,
    rendering: Cell<bool>,
    polling: Cell<bool>,
    action: Cell<Option<Action>>,
    action_generation: Cell<u64>,
}

impl RemoteMixerWindow {
    pub(super) fn new(owner: &Rc<WaveCastWindow>) -> Rc<Self> {
        let window = adw::Window::builder()
            .transient_for(&owner.window)
            .destroy_with_parent(true)
            .default_width(560)
            .default_height(720)
            .build();
        if let Some(app) = owner.window.application() {
            window.set_application(Some(&app));
        }
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let heading = adw::WindowTitle::new("", "");
        header.set_title_widget(Some(&heading));
        let refresh = icon("view-refresh-symbolic", "wavecast-remote-refresh");
        header.pack_start(&refresh);
        toolbar.add_top_bar(&header);

        let output = adw::PreferencesGroup::new();
        let mix = Choice::new("wavecast-remote-output-mix");
        let master_level =
            LevelControl::new("wavecast-remote-master-level", "wavecast-apply-master");
        let (master_mute_row, master_mute) = switch_row("wavecast-remote-master-mute");
        output.add(&mix.row);
        output.add(&master_level.row);
        output.add(&master_mute_row);

        let send = adw::PreferencesGroup::new();
        let source = Choice::new("wavecast-remote-channel");
        let send_level = LevelControl::new("wavecast-remote-send-level", "wavecast-apply-send");
        let (send_mute_row, send_mute) = switch_row("wavecast-remote-send-mute");
        send.add(&source.row);
        send.add(&send_level.row);
        send.add(&send_mute_row);

        let create = adw::PreferencesGroup::new();
        let new_channel = adw::ExpanderRow::new();
        let channel_name = adw::EntryRow::new();
        channel_name.set_widget_name("wavecast-remote-channel-name");
        let application = adw::EntryRow::new();
        application.set_widget_name("wavecast-remote-application-name");
        let create_channel = gtk::Button::new();
        create_channel.set_valign(gtk::Align::Center);
        create_channel.set_widget_name("wavecast-remote-create-channel");
        application.add_suffix(&create_channel);
        new_channel.add_row(&channel_name);
        new_channel.add_row(&application);
        create.add(&new_channel);

        let new_mix = adw::ExpanderRow::new();
        let mix_name = adw::EntryRow::new();
        mix_name.set_widget_name("wavecast-remote-mix-name");
        let create_mix = gtk::Button::new();
        create_mix.set_valign(gtk::Align::Center);
        create_mix.set_widget_name("wavecast-remote-create-mix");
        mix_name.add_suffix(&create_mix);
        new_mix.add_row(&mix_name);
        create.add(&new_mix);

        let form = gtk::Box::new(gtk::Orientation::Vertical, 24);
        inset(&form);
        form.append(&output);
        form.append(&send);
        form.append(&create);
        let clamp = adw::Clamp::builder().maximum_size(560).child(&form).build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        toolbar.set_content(Some(&scroll));

        let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
        status.set_widget_name("wavecast-remote-status");
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        status.set_margin_start(18);
        status.set_margin_end(18);
        status.set_margin_top(10);
        status.set_margin_bottom(10);
        let footer = adw::Clamp::builder()
            .maximum_size(560)
            .child(&status)
            .build();
        toolbar.add_bottom_bar(&footer);
        window.set_content(Some(&toolbar));

        let view = Rc::new(Self {
            window,
            owner: Rc::downgrade(owner),
            heading,
            refresh,
            output,
            mix,
            master_level,
            master_mute_row,
            master_mute,
            send,
            source,
            send_level,
            send_mute_row,
            send_mute,
            create,
            new_channel,
            channel_name,
            application,
            create_channel,
            new_mix,
            mix_name,
            create_mix,
            status,
            snapshot: RefCell::new(None),
            feedback: RefCell::new(Feedback::None),
            rendering: Cell::new(false),
            polling: Cell::new(false),
            action: Cell::new(None),
            action_generation: Cell::new(0),
        });
        view.connect();
        view.retranslate();
        view
    }

    pub(super) fn present(self: &Rc<Self>) {
        self.window.present();
        self.request(Action::Refresh);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(REFRESH_INTERVAL, move || {
            let Some(view) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if view.window.is_visible() && view.snapshot.borrow().is_some() {
                view.request(Action::Poll);
            }
            glib::ControlFlow::Continue
        });
    }

    fn connect(self: &Rc<Self>) {
        let owner = self.owner.clone();
        self.window.connect_close_request(move |_| {
            if let Some(owner) = owner.upgrade() {
                owner.remote_mixer.borrow_mut().take();
            }
            glib::Propagation::Proceed
        });

        for (button, action) in [
            (&self.refresh, Action::Refresh),
            (&self.master_level.apply, Action::MasterLevel),
            (&self.send_level.apply, Action::SendLevel),
            (&self.create_channel, Action::CreateChannel),
            (&self.create_mix, Action::CreateMix),
        ] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.request(action);
                }
            });
        }
        for (input, action) in [
            (&self.master_level.input, Action::MasterLevel),
            (&self.send_level.input, Action::SendLevel),
        ] {
            let weak = Rc::downgrade(self);
            input.connect_activate(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.request(action);
                }
            });
            let weak = Rc::downgrade(self);
            input.connect_changed(move |_| {
                if let Some(view) = weak.upgrade().filter(|view| !view.rendering.get()) {
                    let control = if action == Action::MasterLevel {
                        &view.master_level
                    } else {
                        &view.send_level
                    };
                    control.edited.set(true);
                    view.sensitivity();
                }
            });
        }
        for (selector, reset_master) in [(&self.mix.row, true), (&self.source.row, false)] {
            let weak = Rc::downgrade(self);
            selector.connect_selected_notify(move |_| {
                if let Some(view) = weak.upgrade().filter(|view| !view.rendering.get()) {
                    view.render_controls(reset_master, true);
                }
            });
        }
        for (switch, action) in [
            (&self.master_mute, Action::MasterMute),
            (&self.send_mute, Action::SendMute),
        ] {
            let weak = Rc::downgrade(self);
            switch.connect_active_notify(move |_| {
                if let Some(view) = weak.upgrade().filter(|view| !view.rendering.get()) {
                    view.request(action);
                }
            });
        }
        for (entry, action) in [
            (&self.channel_name, Action::CreateChannel),
            (&self.application, Action::CreateChannel),
            (&self.mix_name, Action::CreateMix),
        ] {
            let weak = Rc::downgrade(self);
            entry.connect_entry_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.request(action);
                }
            });
            let weak = Rc::downgrade(self);
            entry.connect_changed(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.sensitivity();
                }
            });
        }
    }

    pub(super) fn retranslate(&self) {
        let title = tr("wavecast-remote-title");
        self.window.set_title(Some(&title));
        self.heading.set_title(&title);
        describe(&self.refresh, &tr("wavecast-remote-refresh"));
        self.output.set_title(&tr("wavecast-remote-output"));
        self.send.set_title(&tr("wavecast-remote-send"));
        self.create.set_title(&tr("wavecast-remote-add"));
        for (row, key) in [
            (&self.mix.row, "wavecast-remote-select-mix"),
            (&self.source.row, "wavecast-remote-select-channel"),
        ] {
            let text = tr(key);
            row.set_title(&text);
            accessible_label(row, &text);
        }
        self.master_level.translate(
            &tr("wavecast-remote-master-level"),
            &tr("wavecast-remote-apply-master"),
        );
        self.send_level.translate(
            &tr("wavecast-remote-send-level"),
            &tr("wavecast-remote-apply-send"),
        );
        for (row, switch, key) in [
            (
                &self.master_mute_row,
                &self.master_mute,
                "wavecast-remote-master-mute",
            ),
            (
                &self.send_mute_row,
                &self.send_mute,
                "wavecast-remote-send-mute",
            ),
        ] {
            let text = tr(key);
            row.set_title(&text);
            accessible_label(switch, &text);
        }
        self.new_channel
            .set_title(&tr("wavecast-remote-new-channel"));
        self.new_mix.set_title(&tr("wavecast-remote-new-mix"));
        entry_title(&self.channel_name, "wavecast-remote-channel-name");
        entry_title(&self.application, "wavecast-remote-application-name");
        entry_title(&self.mix_name, "wavecast-remote-mix-name");
        for (button, key) in [
            (&self.create_channel, "wavecast-remote-create-channel"),
            (&self.create_mix, "wavecast-remote-create-mix"),
        ] {
            let text = tr(key);
            button.set_label(&text);
            accessible_label(button, &text);
        }
        self.render_choices();
        self.render_controls(false, false);
        self.render_status();
    }

    fn build_request(&self, action: Action) -> Option<MixerRequest> {
        Some(match action {
            Action::Refresh | Action::Poll => MixerRequest::Snapshot,
            Action::MasterLevel if self.master_level.apply.is_sensitive() => {
                MixerRequest::SetMasterLevel {
                    mix: self.mix.selected()?,
                    level: self.master_level.requested_level(),
                }
            }
            Action::MasterMute if self.master_mute.is_sensitive() => MixerRequest::SetMasterMute {
                mix: self.mix.selected()?,
                muted: self.master_mute.is_active(),
            },
            Action::SendLevel if self.send_level.apply.is_sensitive() => {
                MixerRequest::SetSendLevel {
                    source: self.source.selected()?,
                    mix: self.mix.selected()?,
                    level: self.send_level.requested_level(),
                }
            }
            Action::SendMute if self.send_mute.is_sensitive() => MixerRequest::SetSendMute {
                source: self.source.selected()?,
                mix: self.mix.selected()?,
                muted: self.send_mute.is_active(),
            },
            Action::CreateChannel if self.create_channel.is_sensitive() => {
                let application = self.application.text().trim().to_owned();
                MixerRequest::CreateSource {
                    name: self.channel_name.text().trim().to_owned(),
                    application: (!application.is_empty()).then_some(application),
                }
            }
            Action::CreateMix if self.create_mix.is_sensitive() => MixerRequest::CreateMix {
                name: self.mix_name.text().trim().to_owned(),
            },
            _ => return None,
        })
    }

    fn request(self: &Rc<Self>, action: Action) {
        if self.action.get().is_some()
            || (matches!(action, Action::Poll | Action::Refresh) && self.polling.get())
        {
            return;
        }
        let Some(request) = self.build_request(action) else {
            return;
        };
        let receiver = self.owner.upgrade().map_or_else(
            || Err(unavailable()),
            |owner| {
                owner.session.borrow().as_ref().map_or_else(
                    || Err(unavailable()),
                    |session| session.remote_mixer(request),
                )
            },
        );
        if action == Action::Poll {
            self.polling.set(true);
        } else {
            self.action.set(Some(action));
            self.action_generation
                .set(self.action_generation.get().wrapping_add(1));
        }
        let generation = self.action_generation.get();
        self.render_controls(false, false);
        self.render_status();

        match receiver {
            Ok(receiver) => {
                let weak = Rc::downgrade(self);
                glib::MainContext::default().spawn_local(async move {
                    let result = receiver.await.unwrap_or_else(|_| Err(unavailable()));
                    if let Some(view) = weak.upgrade() {
                        view.complete(action, generation, result);
                    }
                });
            }
            Err(error) => self.complete(action, generation, Err(error)),
        }
    }

    fn complete(&self, action: Action, generation: u64, result: Result<MixerSnapshot>) {
        if action == Action::Poll {
            self.polling.set(false);
            if generation != self.action_generation.get() {
                self.sensitivity();
                return;
            }
        } else {
            self.action.set(None);
        }

        match result {
            Ok(snapshot) => {
                self.update_snapshot(snapshot, action);
                if action != Action::Poll {
                    *self.feedback.borrow_mut() = if action == Action::Refresh {
                        Feedback::None
                    } else {
                        Feedback::Applied
                    };
                }
            }
            Err(error) => {
                if matches!(action, Action::Refresh | Action::Poll) {
                    self.snapshot.borrow_mut().take();
                    self.render_choices();
                }
                *self.feedback.borrow_mut() = Feedback::Failed(error);
                self.render_controls(false, false);
            }
        }
        self.render_status();
    }

    fn update_snapshot(&self, snapshot: MixerSnapshot, action: Action) {
        let (mix_before, source_before) = (self.mix.selected(), self.source.selected());
        let choices_changed = self.snapshot.borrow().as_ref().is_none_or(|old| {
            !mix_names(&old.mixes).eq(mix_names(&snapshot.mixes))
                || !source_names(&old.sources).eq(source_names(&snapshot.sources))
        });
        *self.snapshot.borrow_mut() = Some(snapshot);
        if choices_changed {
            self.render_choices();
        }
        if action == Action::CreateChannel {
            self.channel_name.set_text("");
            self.application.set_text("");
        }
        if action == Action::CreateMix {
            self.mix_name.set_text("");
        }
        let mix_changed = mix_before != self.mix.selected();
        self.render_controls(
            mix_changed || action == Action::MasterLevel,
            mix_changed || source_before != self.source.selected() || action == Action::SendLevel,
        );
    }

    fn render_choices(&self) {
        let snapshot = self.snapshot.borrow();
        let (mut mixes, mut sources) = (Vec::new(), Vec::new());
        if let Some(snapshot) = snapshot.as_ref() {
            mixes.extend(
                mix_names(&snapshot.mixes)
                    .map(|(id, name)| (id.clone(), choice_name(name, id.as_str()))),
            );
            sources.extend(
                source_names(&snapshot.sources)
                    .map(|(id, name)| (id.clone(), choice_name(name, id.as_str()))),
            );
        }
        self.rendering.set(true);
        self.mix.render(&tr("wavecast-choose-mix"), &mixes);
        self.source
            .render(&tr("wavecast-remote-choose-channel"), &sources);
        if self.mix.selected().is_none() && !mixes.is_empty() {
            self.mix.row.set_selected(1);
        }
        if self.source.selected().is_none() && !sources.is_empty() {
            self.source.row.set_selected(1);
        }
        self.rendering.set(false);
    }

    fn render_controls(&self, reset_master: bool, reset_send: bool) {
        let snapshot = self.snapshot.borrow();
        let mix = self
            .mix
            .selected()
            .and_then(|id| snapshot.as_ref()?.mixes.iter().find(|mix| mix.id == id));
        let cell = mix.and_then(|mix| {
            let source = self.source.selected()?;
            mix.cells.iter().find(|cell| cell.source == source)
        });
        self.rendering.set(true);
        self.master_level
            .render(mix.map_or(0.0, |mix| mix.level), reset_master);
        self.master_mute
            .set_active(mix.is_some_and(|mix| mix.muted));
        self.send_level
            .render(cell.map_or(0.0, |cell| cell.level), reset_send);
        self.send_mute
            .set_active(cell.is_some_and(|cell| cell.muted));
        self.rendering.set(false);
        self.sensitivity();
    }

    fn sensitivity(&self) {
        let idle = self.action.get().is_none();
        let ready = idle && self.snapshot.borrow().is_some();
        let master = ready && self.mix.selected().is_some();
        let send = master && self.source.selected().is_some();
        self.refresh.set_sensitive(idle && !self.polling.get());
        self.mix.row.set_sensitive(ready);
        self.source.row.set_sensitive(master);
        self.master_level.input.set_sensitive(master);
        self.master_level
            .apply
            .set_sensitive(master && self.master_level.edited.get());
        self.master_mute.set_sensitive(master);
        self.send_level.input.set_sensitive(send);
        self.send_level
            .apply
            .set_sensitive(send && self.send_level.edited.get());
        self.send_mute.set_sensitive(send);
        self.new_channel.set_sensitive(ready);
        self.new_mix.set_sensitive(ready);
        self.create_channel
            .set_sensitive(ready && !self.channel_name.text().trim().is_empty());
        self.create_mix
            .set_sensitive(ready && !self.mix_name.text().trim().is_empty());
    }

    fn render_status(&self) {
        let feedback = self.feedback.borrow();
        let status = match self.action.get() {
            Some(Action::Refresh) => tr("wavecast-remote-loading"),
            Some(_) => tr("wavecast-remote-applying"),
            None => match &*feedback {
                Feedback::None => String::new(),
                Feedback::Applied => tr("wavecast-remote-applied"),
                Feedback::Failed(error) => {
                    tr_args("wavecast-remote-error", &[("error", &error.message)])
                }
            },
        };
        self.status.set_visible(!status.is_empty());
        if self.status.label() != status {
            self.status.set_label(&status);
        }
    }
}

fn inset(form: &gtk::Box) {
    form.set_margin_start(18);
    form.set_margin_end(18);
    form.set_margin_top(18);
    form.set_margin_bottom(18);
}

fn switch_row(widget_name: &str) -> (adw::ActionRow, gtk::Switch) {
    let row = adw::ActionRow::new();
    let switch = gtk::Switch::new();
    switch.set_widget_name(widget_name);
    switch.set_valign(gtk::Align::Center);
    row.add_suffix(&switch);
    row.set_activatable_widget(Some(&switch));
    (row, switch)
}

fn mix_names(mixes: &[MixerMix]) -> impl Iterator<Item = (&MixId, &str)> {
    mixes.iter().map(|mix| (&mix.id, mix.name.as_str()))
}

fn source_names(sources: &[MixerSource]) -> impl Iterator<Item = (&SourceId, &str)> {
    sources
        .iter()
        .map(|source| (&source.id, source.name.as_str()))
}

fn choice_name(name: &str, id: &str) -> String {
    tr_args("wavecast-choice", &[("name", name), ("id", id)])
}

fn unavailable() -> OperationError {
    OperationError::unavailable(tr("wavecast-remote-disconnected"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{i18n::set_language, ui::test_support::Rig};
    use openwave_core::model::UiLanguage;
    use openwave_runtime::wavecast::remote::MixerCell;

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn remote_controls_keep_draft_and_stable_ids_across_refresh() {
        adw::init().expect("private GTK display");
        set_language(UiLanguage::English);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let parent = adw::Window::new();
        let workers = Rc::new(RefCell::new(Vec::new()));
        let owner = WaveCastWindow::new(&parent, rig.handle(), rig.submitter(), workers.clone());
        let view = RemoteMixerWindow::new(&owner);
        *owner.remote_mixer.borrow_mut() = Some(view.clone());
        assert!(!owner.allow_remote_mixer.is_active());
        assert!(!view.master_level.input.is_sensitive());

        let mix = MixId::new("stream").unwrap();
        let player = SourceId::new("player").unwrap();
        let mut snapshot = MixerSnapshot {
            revision: 1,
            mixes: vec![
                MixerMix {
                    id: MixId::new("personal").unwrap(),
                    name: "Personal".into(),
                    level: 1.0,
                    muted: false,
                    cells: vec![],
                },
                MixerMix {
                    id: mix.clone(),
                    name: "Live stream".into(),
                    level: 0.75,
                    muted: false,
                    cells: vec![MixerCell {
                        source: player.clone(),
                        level: 0.25,
                        muted: false,
                    }],
                },
            ],
            sources: vec![
                MixerSource {
                    id: SourceId::new("browser").unwrap(),
                    name: "Browser".into(),
                },
                MixerSource {
                    id: player.clone(),
                    name: "Music player".into(),
                },
            ],
        };
        view.complete(Action::Refresh, 0, Ok(snapshot.clone()));
        view.mix.row.set_selected(2);
        view.source.row.set_selected(2);
        assert_eq!(view.master_level.input.value(), 75.0);
        assert_eq!(view.send_level.input.value(), 25.0);
        assert!(!view.master_level.apply.is_sensitive());

        view.master_level.input.set_value(62.5);
        view.send_level.input.set_value(37.5);
        assert!(view.master_level.apply.is_sensitive() && view.send_level.apply.is_sensitive());
        snapshot.revision += 1;
        snapshot.mixes.swap(0, 1);
        snapshot.sources.swap(0, 1);
        snapshot.mixes[0].name = "Stream and recordings".into();
        snapshot.sources[0].name = "Music".into();
        snapshot.mixes[0].level = 0.875;
        snapshot.mixes[0].cells[0].level = 0.5;
        view.complete(Action::Poll, 0, Ok(snapshot.clone()));
        assert_eq!(view.mix.row.selected(), 1);
        assert_eq!(view.source.row.selected(), 1);
        assert!(matches!(
            view.build_request(Action::MasterLevel),
            Some(MixerRequest::SetMasterLevel { mix: selected, level })
                if selected == mix && level == 0.625
        ));
        assert!(matches!(
            view.build_request(Action::SendLevel),
            Some(MixerRequest::SetSendLevel { source, mix: selected, level })
                if source == player && selected == mix && level == 0.375
        ));

        snapshot.revision += 1;
        snapshot.mixes[0].level = 0.625;
        view.complete(Action::MasterLevel, 0, Ok(snapshot.clone()));
        assert_eq!(view.master_level.input.value(), 62.5);
        assert!(!view.master_level.apply.is_sensitive());
        assert_eq!(view.send_level.input.value(), 37.5);
        assert!(view.send_level.apply.is_sensitive());

        snapshot.revision += 1;
        snapshot.mixes[0].cells[0].level = 0.375;
        view.complete(Action::SendLevel, 0, Ok(snapshot));
        assert_eq!(view.send_level.input.value(), 37.5);
        assert!(!view.send_level.apply.is_sensitive());
        if let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            view.window.present();
            for language in [UiLanguage::English, UiLanguage::German] {
                set_language(language);
                view.retranslate();
                capture_window(
                    &view.window,
                    &directory.join(format!("remote-mixer-{}.png", language.tag())),
                );
            }
            set_language(UiLanguage::English);
            view.retranslate();
        }

        let denied = OperationError::unavailable("Fixture permission denied");
        view.complete(Action::Refresh, 0, Err(denied.clone()));
        assert!(!view.master_level.input.is_sensitive());
        assert!(!view.send_mute.is_sensitive());
        assert!(!view.new_mix.is_sensitive());
        assert!(view.refresh.is_sensitive());
        assert!(view.status.text().contains(&denied.message));
        owner.close_remote_mixer();
        assert!(owner.remote_mixer.borrow().is_none());
        assert!(!view.window.is_visible());

        owner.shutdown();
        for worker in workers.borrow_mut().drain(..) {
            worker.join().expect("pairing worker");
        }
        owner.window.destroy();
        parent.destroy();
        rig.finish_submissions();
    }

    fn capture_window(window: &adw::Window, destination: &std::path::Path) {
        let paintable = gtk::WidgetPaintable::new(Some(window));
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let node = loop {
            while context.pending() {
                context.iteration(false);
            }
            let snapshot = gtk::Snapshot::new();
            if window.is_mapped() {
                paintable.snapshot(&snapshot, window.width().into(), window.height().into());
                if let Some(node) = snapshot.to_node() {
                    break node;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "remote mixer mapping deadline"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        window
            .renderer()
            .expect("remote mixer renderer")
            .render_texture(&node, None)
            .save_to_png(destination)
            .expect("remote mixer screenshot");
    }
}

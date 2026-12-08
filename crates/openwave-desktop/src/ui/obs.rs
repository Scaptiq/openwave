//! OBS presentation only. The session, disk IO and RPC run on an owned worker.
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::model::{Mixes, ObsPreferences, OperationError, PreferencesEdit};
use openwave_runtime::{
    controller::AppCommand,
    obs::{
        self, Command, Credentials, Event, LaunchOptions,
        audio::RestorePreview,
        history::{Entry, Reason},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    sync::Arc,
    thread::JoinHandle,
};

#[cfg(test)]
mod automatic_tests;
#[cfg(test)]
mod live_tests;

pub(crate) struct ObsWindow {
    pub window: adw::Window,
    port: adw::SpinRow,
    password: adw::PasswordEntryRow,
    auto_connect: adw::SwitchRow,
    automatic_backups: adw::SwitchRow,
    connect: gtk::Button,
    disconnect: gtk::Button,
    export: gtk::Button,
    inspect: gtk::Button,
    restore: gtk::Button,
    status: gtk::Label,
    automatic_status: gtk::Label,
    history: adw::ComboRow,
    history_preview: gtk::Button,
    snapshot: gtk::Button,
    history_entries: RefCell<Vec<Entry>>,
    preview_box: gtk::Box,
    connected: Cell<bool>,
    busy: Cell<bool>,
    snapshot_pending: Cell<bool>,
    preserve_status: Cell<bool>,
    chooser_open: Cell<bool>,
    closing: Cell<bool>,
    generation: Cell<u64>,
    session_port: Cell<Option<u16>>,
    startup_started: Cell<bool>,
    rendering_preferences: Cell<bool>,
    preferences: Cell<ObsPreferences>,
    submit: Option<crate::Submit>,
    handle: RefCell<Option<obs::Handle>>,
    preview: RefCell<Option<Arc<RestorePreview>>>,
    devices: RefCell<BTreeMap<String, (Vec<Option<String>>, adw::ComboRow)>>,
    mixes: RefCell<Mixes>,
    workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
}

impl ObsWindow {
    #[cfg(test)]
    pub fn new(
        parent: &impl IsA<gtk::Window>,
        mixes: Mixes,
        workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
    ) -> Rc<Self> {
        Self::build(
            parent,
            mixes,
            workers,
            ObsPreferences {
                automatic_backups: false,
                ..ObsPreferences::default()
            },
            None,
        )
    }
    pub fn new_configured(
        parent: &impl IsA<gtk::Window>,
        mixes: Mixes,
        workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
        preferences: ObsPreferences,
        submit: crate::Submit,
    ) -> Rc<Self> {
        Self::build(parent, mixes, workers, preferences, Some(submit))
    }
    fn build(
        parent: &impl IsA<gtk::Window>,
        mixes: Mixes,
        workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
        preferences: ObsPreferences,
        submit: Option<crate::Submit>,
    ) -> Rc<Self> {
        let window = adw::Window::builder()
            .title("OBS Studio — OpenWave")
            .transient_for(parent)
            .default_width(700)
            .default_height(640)
            .hide_on_close(true)
            .build();
        if let Some(app) = parent.as_ref().application() {
            window.set_application(Some(&app));
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(
            "OBS Studio",
            &tr("obs-heading"),
        )));
        content.append(&header);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
        body.set_margin_start(18);
        body.set_margin_end(18);
        body.set_margin_top(12);
        body.set_margin_bottom(18);
        let connection = adw::PreferencesGroup::builder()
            .title(tr("obs-connection"))
            .description(tr("obs-instructions"))
            .build();
        let port = adw::SpinRow::builder()
            .title(tr("obs-port"))
            .adjustment(&gtk::Adjustment::new(4455.0, 1.0, 65535.0, 1.0, 10.0, 0.0))
            .build();
        port.set_widget_name("obs-port");
        let password = adw::PasswordEntryRow::builder()
            .title(tr("obs-password"))
            .build();
        password.set_widget_name("obs-password");
        let auto_connect = adw::SwitchRow::builder()
            .title(tr("obs-auto-connect"))
            .subtitle(tr("obs-keyring-hint"))
            .active(preferences.auto_connect)
            .build();
        auto_connect.set_widget_name("obs-auto-connect");
        port.set_value(preferences.port.into());
        connection.add(&port);
        connection.add(&password);
        connection.add(&auto_connect);
        body.append(&connection);
        let connect = gtk::Button::with_label(&tr("obs-connect"));
        connect.add_css_class("suggested-action");
        connect.set_widget_name("obs-connect");
        let disconnect = gtk::Button::with_label(&tr("obs-disconnect"));
        disconnect.set_widget_name("obs-disconnect");
        let connection_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        connection_buttons.append(&connect);
        connection_buttons.append(&disconnect);
        body.append(&connection_buttons);
        let status = gtk::Label::builder()
            .label(tr("obs-disconnected"))
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .build();
        status.set_widget_name("obs-status");
        body.append(&status);
        let backups = adw::PreferencesGroup::builder()
            .title(tr("obs-backups"))
            .description(tr("obs-backup-scope"))
            .build();
        let export = gtk::Button::with_label(&tr("obs-export"));
        export.set_widget_name("obs-export");
        let inspect = gtk::Button::with_label(&tr("obs-preview"));
        inspect.set_widget_name("obs-preview");
        let backup_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        backup_buttons.append(&export);
        backup_buttons.append(&inspect);
        body.append(&backups);
        backup_buttons.set_halign(gtk::Align::Start);
        body.append(&backup_buttons);
        let automatic_backups = adw::SwitchRow::builder()
            .title(tr("obs-automatic-backups"))
            .active(preferences.automatic_backups)
            .build();
        automatic_backups.set_widget_name("obs-automatic-backups");
        backups.add(&automatic_backups);
        let history = adw::ComboRow::builder()
            .title(tr("obs-history"))
            .model(&gtk::StringList::new(&[&tr("obs-history-empty")]))
            .build();
        history.set_widget_name("obs-history");
        backups.add(&history);
        let history_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let history_preview = gtk::Button::with_label(&tr("obs-history-preview"));
        history_preview.set_widget_name("obs-history-preview");
        let snapshot = gtk::Button::with_label(&tr("obs-snapshot"));
        snapshot.set_widget_name("obs-snapshot");
        history_buttons.append(&history_preview);
        history_buttons.append(&snapshot);
        body.append(&history_buttons);
        let automatic_status = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .build();
        automatic_status.set_widget_name("obs-automatic-status");
        body.append(&automatic_status);
        let preview_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.append(&preview_box);
        let restore = gtk::Button::with_label(&tr("obs-restore"));
        restore.set_widget_name("obs-restore");
        restore.add_css_class("destructive-action");
        restore.set_halign(gtk::Align::Start);
        body.append(&restore);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&body)
            .build();
        content.append(&scroll);
        window.set_content(Some(&content));
        let view = Rc::new(Self {
            window,
            port,
            password,
            auto_connect,
            automatic_backups,
            connect,
            disconnect,
            export,
            inspect,
            restore,
            status,
            automatic_status,
            history,
            history_preview,
            snapshot,
            history_entries: RefCell::new(Vec::new()),
            preview_box,
            connected: Cell::new(false),
            busy: Cell::new(false),
            snapshot_pending: Cell::new(false),
            preserve_status: Cell::new(false),
            chooser_open: Cell::new(false),
            closing: Cell::new(false),
            generation: Cell::new(0),
            session_port: Cell::new(None),
            startup_started: Cell::new(false),
            rendering_preferences: Cell::new(false),
            preferences: Cell::new(preferences),
            submit,
            handle: RefCell::new(None),
            preview: RefCell::new(None),
            devices: RefCell::new(BTreeMap::new()),
            mixes: RefCell::new(mixes),
            workers,
        });
        let weak = Rc::downgrade(&view);
        view.connect.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.connect();
            }
        });
        let weak = Rc::downgrade(&view);
        view.disconnect.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.shutdown();
                view.busy.set(true);
                view.status.set_label(&tr("obs-disconnecting"));
                view.buttons();
            }
        });
        for (button, saving) in [(&view.export, true), (&view.inspect, false)] {
            let weak = Rc::downgrade(&view);
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.choose(saving);
                }
            });
        }
        let weak = Rc::downgrade(&view);
        view.restore.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.confirm_restore();
            }
        });
        let weak = Rc::downgrade(&view);
        view.window.connect_close_request(move |_| {
            if let Some(view) = weak.upgrade().filter(|view| view.busy.get()) {
                view.closing.set(true);
                view.shutdown();
                view.status.set_label(&tr("obs-disconnecting"));
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(&view);
        view.auto_connect.connect_active_notify(move |row| {
            let Some(view) = weak
                .upgrade()
                .filter(|view| !view.rendering_preferences.get())
            else {
                return;
            };
            if row.is_active() {
                // Opting in is a request to save the next verified password.
                // Startup is enabled only after the keyring acknowledges it.
                view.automatic_status
                    .set_label(&tr("obs-keyring-connect-first"));
            } else {
                let mut preferences = view.preferences.get();
                preferences.auto_connect = false;
                view.save_preferences(preferences);
            }
        });
        let weak = Rc::downgrade(&view);
        view.port.connect_value_notify(move |row| {
            let Some(view) = weak
                .upgrade()
                .filter(|view| !view.rendering_preferences.get())
            else {
                return;
            };
            let mut preferences = view.preferences.get();
            let port = row.value() as u16;
            if preferences.port != port {
                preferences.port = port;
                // Credentials belong to one port. A newly selected server
                // needs its own successful explicit keyring acknowledgement.
                preferences.auto_connect = false;
                view.rendering_preferences.set(true);
                view.auto_connect.set_active(false);
                view.rendering_preferences.set(false);
                view.save_preferences(preferences);
            }
        });
        let weak = Rc::downgrade(&view);
        view.automatic_backups.connect_active_notify(move |row| {
            let Some(view) = weak
                .upgrade()
                .filter(|view| !view.rendering_preferences.get())
            else {
                return;
            };
            let mut preferences = view.preferences.get();
            preferences.automatic_backups = row.is_active();
            view.save_preferences(preferences);
            view.configure();
        });
        let weak = Rc::downgrade(&view);
        view.history.connect_selected_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                view.buttons();
            }
        });
        let weak = Rc::downgrade(&view);
        view.history_preview.connect_clicked(move |_| {
            if let Some(view) = weak
                .upgrade()
                .filter(|view| view.connected.get() && !view.busy.get())
            {
                let selected = view.selected_history().map(|entry| entry.id.clone());
                if let Some(id) = selected {
                    view.send(
                        Command::InspectAutomatic {
                            id,
                            mixes: view.mixes.borrow().clone(),
                        },
                        &tr("obs-inspecting"),
                    );
                }
            }
        });
        let weak = Rc::downgrade(&view);
        view.snapshot.connect_clicked(move |_| {
            let Some(view) = weak
                .upgrade()
                .filter(|view| view.connected.get() && !view.busy.get())
            else {
                return;
            };
            let result = view
                .handle
                .borrow()
                .as_ref()
                .ok_or_else(|| OperationError::unavailable(tr("obs-disconnected")))
                .and_then(|handle| {
                    handle.submit(Command::Snapshot {
                        reason: Reason::Changed,
                    })
                });
            match result {
                Ok(()) => {
                    view.snapshot_pending.set(true);
                    view.busy.set(true);
                    view.automatic_status.set_label(&tr("obs-history-working"));
                    view.buttons();
                }
                Err(error) => view.automatic_failure(&error),
            }
        });
        view.buttons();
        view
    }
    pub fn set_mixes(&self, mixes: &Mixes) {
        if *self.mixes.borrow() != *mixes {
            *self.mixes.borrow_mut() = mixes.clone();
            self.configure();
        }
    }
    pub fn set_preferences(&self, preferences: &ObsPreferences) {
        if self.preferences.replace(*preferences) == *preferences {
            return;
        }
        self.rendering_preferences.set(true);
        if self.handle.borrow().is_none() {
            self.port.set_value(preferences.port.into());
            self.auto_connect.set_active(preferences.auto_connect);
        }
        self.automatic_backups
            .set_active(preferences.automatic_backups);
        self.rendering_preferences.set(false);
        self.configure();
        self.buttons();
    }
    fn save_preferences(&self, preferences: ObsPreferences) {
        if self.preferences.replace(preferences) != preferences {
            if let Some(submit) = &self.submit {
                submit(AppCommand::SetPreferences {
                    changes: PreferencesEdit {
                        obs: Some(preferences),
                        ..PreferencesEdit::default()
                    },
                });
            }
        }
    }
    fn configure(&self) {
        if let Some(handle) = self.handle.borrow().as_ref() {
            if let Err(error) = handle.configure(
                self.automatic_backups.is_active(),
                self.mixes.borrow().clone(),
            ) {
                self.automatic_failure(&error);
            }
        }
    }
    pub fn auto_start(self: &Rc<Self>) {
        if self.submit.is_some()
            && self.preferences.get().auto_connect
            && !self.startup_started.replace(true)
        {
            self.start(Credentials::Keyring);
        }
    }
    pub fn shutdown(&self) {
        if let Some(handle) = self.handle.borrow().as_ref() {
            handle.cancel();
        }
    }
    fn connect(self: &Rc<Self>) {
        if self.busy.get() || self.connected.get() || self.handle.borrow().is_some() {
            return;
        }
        let password = self.password.text().to_string();
        self.password.set_text("");
        self.start(Credentials::Password(password));
    }
    fn start(self: &Rc<Self>, credentials: Credentials) {
        if self.handle.borrow().is_some() || self.busy.get() || self.connected.get() {
            return;
        }
        let port = self.port.value() as u16;
        let result = if self.submit.is_some() {
            obs::launch_configured(LaunchOptions {
                port,
                remember: matches!(&credentials, Credentials::Password(_))
                    && self.auto_connect.is_active(),
                credentials,
                automatic_backups: self.automatic_backups.is_active(),
                mixes: self.mixes.borrow().clone(),
            })
        } else {
            match credentials {
                Credentials::Password(password) => obs::launch(port, password),
                Credentials::Keyring => return,
            }
        };
        match result {
            Ok((handle, events, worker)) => {
                let mut workers = self.workers.borrow_mut();
                let mut index = 0;
                while index < workers.len() {
                    if workers[index].is_finished() {
                        if workers.swap_remove(index).join().is_err() {
                            log::error!("An owned inspection worker panicked");
                        }
                    } else {
                        index += 1;
                    }
                }
                workers.push(worker);
                drop(workers);
                *self.handle.borrow_mut() = Some(handle);
                self.session_port.set(Some(port));
                self.generation.set(self.generation.get().wrapping_add(1));
                let generation = self.generation.get();
                self.busy.set(true);
                self.snapshot_pending.set(false);
                self.preserve_status.set(false);
                self.connected.set(false);
                *self.preview.borrow_mut() = None;
                self.clear_preview();
                self.show_history(Vec::new());
                self.automatic_status.set_label("");
                self.status.set_label(&tr("obs-connecting"));
                self.buttons();
                let weak = Rc::downgrade(self);
                glib::MainContext::default().spawn_local(async move {
                    while let Ok(event) = events.recv().await {
                        let Some(view) = weak
                            .upgrade()
                            .filter(|view| view.generation.get() == generation)
                        else {
                            break;
                        };
                        view.event(event);
                    }
                    if let Some(view) = weak
                        .upgrade()
                        .filter(|view| view.generation.get() == generation)
                    {
                        view.event(Event::Disconnected);
                    }
                });
            }
            Err(error) => self.failure(&error),
        }
    }
    fn send(&self, command: Command, status: &str) {
        if self.busy.get() {
            return;
        }
        let result = self
            .handle
            .borrow()
            .as_ref()
            .ok_or_else(|| OperationError::unavailable(tr("obs-disconnected")))
            .and_then(|handle| handle.submit(command));
        match result {
            Ok(()) => {
                self.busy.set(true);
                self.preserve_status.set(false);
                self.status.set_label(status);
                self.buttons();
            }
            Err(error) => self.operation_failure(&error),
        }
    }
    fn choose(self: &Rc<Self>, saving: bool) {
        if !self.connected.get() || self.busy.get() || self.chooser_open.replace(true) {
            return;
        }
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&tr("obs-file-filter")));
        filter.add_pattern("*.json");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let chooser = gtk::FileDialog::builder()
            .title(tr(if saving { "obs-export" } else { "obs-preview" }))
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .initial_name("obs-audio-backup.json")
            .build();
        let parent = self.window.clone();
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = if saving {
                chooser.save_future(Some(&parent)).await
            } else {
                chooser.open_future(Some(&parent)).await
            };
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.chooser_open.set(false);
            if view.generation.get() != generation || view.busy.get() || !view.connected.get() {
                return;
            }
            match result {
                Ok(file) => match file.path() {
                    Some(path) => {
                        let mixes = view.mixes.borrow().clone();
                        view.send(
                            if saving {
                                Command::Export {
                                    destination: path,
                                    mixes,
                                }
                            } else {
                                Command::Inspect {
                                    archive: path,
                                    mixes,
                                }
                            },
                            &tr(if saving {
                                "obs-exporting"
                            } else {
                                "obs-inspecting"
                            }),
                        );
                    }
                    None => view.operation_failure(&OperationError::invalid(tr("obs-local-file"))),
                },
                Err(error)
                    if error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gio::IOErrorEnum::Cancelled) => {}
                Err(error) => {
                    view.operation_failure(&OperationError::unavailable(error.to_string()))
                }
            }
        });
    }
    fn clear_preview(&self) {
        while let Some(child) = self.preview_box.first_child() {
            self.preview_box.remove(&child);
        }
        self.devices.borrow_mut().clear();
    }
    fn selected_history(&self) -> Option<Entry> {
        let index = self.history.selected().checked_sub(1)? as usize;
        self.history_entries.borrow().get(index).cloned()
    }
    fn show_history(&self, entries: Vec<Entry>) {
        let selected = self.selected_history().map(|entry| entry.id);
        let selection = selected
            .as_ref()
            .and_then(|id| entries.iter().position(|entry| &entry.id == id))
            .map_or(0, |index| index as u32 + 1);
        let labels: Vec<String> = std::iter::once(tr(if entries.is_empty() {
            "obs-history-empty"
        } else {
            "obs-history-choose"
        }))
        .chain(entries.iter().map(|entry| {
            let time = i64::try_from(entry.created_unix_seconds)
                .ok()
                .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
                .and_then(|date| date.format("%Y-%m-%d %H:%M:%S").ok())
                .map(|date| date.to_string())
                .unwrap_or_else(|| entry.created_unix_seconds.to_string());
            tr_args(
                "obs-history-entry",
                &[
                    ("time", &time),
                    ("collection", &entry.scene_collection),
                    ("count", &entry.input_count.to_string()),
                ],
            )
        }))
        .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        *self.history_entries.borrow_mut() = entries;
        self.history.set_model(Some(&gtk::StringList::new(&labels)));
        self.history.set_selected(selection);
    }
    fn show_preview(self: &Rc<Self>, preview: Arc<RestorePreview>) {
        self.clear_preview();
        let summary = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .label(tr_args(
                "obs-preview-summary",
                &[
                    ("collection", &preview.archive.scene_collection),
                    ("count", &preview.inputs.len().to_string()),
                ],
            ))
            .build();
        self.preview_box.append(&summary);
        let group = adw::PreferencesGroup::new();
        self.preview_box.append(&group);
        for input in &preview.inputs {
            let target = preview
                .archive
                .inputs
                .iter()
                .find(|saved| saved.name == input.name);
            let detail = input.issue.clone().unwrap_or_else(|| {
                target
                    .map(|saved| {
                        let current = preview
                            .before
                            .inputs
                            .iter()
                            .find(|current| Some(&current.name) == input.current_name.as_ref());
                        tr_args(
                            "obs-audio-change",
                            &[
                                ("current", &current.map(audio_summary).unwrap_or_default()),
                                ("saved", &audio_summary(saved)),
                            ],
                        )
                    })
                    .unwrap_or_default()
            });
            if !input.devices.is_empty() || target.is_some_and(|input| input.device.is_some()) {
                let choices: Vec<_> = input
                    .devices
                    .iter()
                    .filter(|device| device.enabled)
                    .collect();
                // AdwComboRow always selects an item. A real placeholder keeps
                // a missing device unresolved instead of implicitly picking 0.
                let labels: Vec<String> = std::iter::once(tr("obs-choose-device"))
                    .chain(
                        choices
                            .iter()
                            .map(|device| format!("{} — {}", device.label, device.value)),
                    )
                    .collect();
                let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                let row = adw::ComboRow::builder()
                    .title(&input.name)
                    .subtitle(&detail)
                    .title_lines(2)
                    .subtitle_lines(0)
                    .model(&gtk::StringList::new(&labels))
                    .build();
                let factory = gtk::SignalListItemFactory::new();
                factory.connect_setup(|_, object| {
                    let item = object.downcast_ref::<gtk::ListItem>().unwrap();
                    item.set_child(Some(
                        &gtk::Label::builder()
                            .xalign(0.0)
                            .max_width_chars(28)
                            .ellipsize(gtk::pango::EllipsizeMode::End)
                            .build(),
                    ));
                });
                factory.connect_bind(|_, object| {
                    let item = object.downcast_ref::<gtk::ListItem>().unwrap();
                    if let (Some(value), Some(label)) = (
                        item.item().and_downcast::<gtk::StringObject>(),
                        item.child().and_downcast::<gtk::Label>(),
                    ) {
                        label.set_label(&value.string());
                        label.set_tooltip_text(Some(&value.string()));
                    }
                });
                row.set_factory(Some(&factory));
                row.set_list_factory(Some(&factory));
                row.set_selected(
                    input
                        .suggested_device
                        .as_ref()
                        .and_then(|value| choices.iter().position(|device| &device.value == value))
                        .map_or(0, |index| index as u32 + 1),
                );
                row.set_sensitive(input.issue.is_none());
                let weak = Rc::downgrade(self);
                row.connect_selected_notify(move |_| {
                    if let Some(view) = weak.upgrade() {
                        view.buttons();
                    }
                });
                group.add(&row);
                self.devices.borrow_mut().insert(
                    input.name.clone(),
                    (
                        std::iter::once(None)
                            .chain(choices.iter().map(|device| Some(device.value.clone())))
                            .collect(),
                        row,
                    ),
                );
            } else {
                let row = adw::ActionRow::builder()
                    .title(&input.name)
                    .subtitle(&detail)
                    .title_lines(2)
                    .subtitle_lines(0)
                    .build();
                group.add(&row);
            }
        }
        *self.preview.borrow_mut() = Some(preview);
    }
    fn mappings(&self) -> Option<BTreeMap<String, String>> {
        self.devices
            .borrow()
            .iter()
            .map(|(name, (values, row))| {
                values
                    .get(row.selected() as usize)
                    .and_then(|value| value.as_ref().map(|value| (name.clone(), value.clone())))
            })
            .collect()
    }
    fn can_restore(&self) -> bool {
        self.connected.get()
            && !self.busy.get()
            && self.preview.borrow().as_ref().is_some_and(|preview| {
                !preview.inputs.is_empty()
                    && preview.inputs.iter().all(|input| input.issue.is_none())
            })
            && self.mappings().is_some()
    }
    fn confirm_restore(self: &Rc<Self>) {
        if !self.can_restore() {
            return;
        }
        let expected = self.preview.borrow().clone();
        let devices = self.mappings().unwrap();
        let dialog = adw::AlertDialog::new(
            Some(&tr("obs-confirm-title")),
            Some(&tr("obs-confirm-body")),
        );
        dialog.add_responses(&[
            ("cancel", &tr("obs-cancel")),
            ("restore", &tr("obs-restore")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("restore", adw::ResponseAppearance::Destructive);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response != "restore" {
                return;
            }
            let Some(view) = weak.upgrade().filter(|view| view.can_restore()) else {
                return;
            };
            let unchanged = match (&expected, &*view.preview.borrow()) {
                (Some(old), Some(current)) => Arc::ptr_eq(old, current),
                _ => false,
            };
            if !unchanged {
                return;
            }
            match obs::beforeimage_path() {
                Ok(beforeimage) => view.send(
                    Command::Restore {
                        devices: devices.clone(),
                        beforeimage,
                    },
                    &tr("obs-restoring"),
                ),
                Err(error) => view.operation_failure(&error),
            }
        });
        dialog.present(Some(&self.window));
    }
    fn event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Connected(archive) => {
                self.connected.set(true);
                self.busy.set(false);
                if self.window.is_visible() {
                    self.export.grab_focus();
                }
                if !self.preserve_status.get() {
                    self.status.set_label(&tr_args(
                        "obs-connected",
                        &[
                            ("version", &archive.obs_version),
                            ("collection", &archive.scene_collection),
                            ("count", &archive.inputs.len().to_string()),
                        ],
                    ));
                }
            }
            Event::Exported(path) => {
                self.busy.set(false);
                self.preserve_status.set(true);
                self.status.set_label(&tr_args(
                    "obs-exported",
                    &[("path", &path.display().to_string())],
                ));
            }
            Event::Preview(preview) => {
                self.busy.set(false);
                self.preserve_status.set(false);
                self.show_preview(preview);
                self.status.set_label(&tr("obs-preview-ready"));
            }
            Event::Restored(report) => {
                self.busy.set(false);
                self.preserve_status.set(true);
                *self.preview.borrow_mut() = None;
                self.clear_preview();
                self.status.set_label(&format!(
                    "{}\n{}\n{}",
                    tr(if report.complete {
                        "obs-restored"
                    } else if report.outcome_unknown {
                        "obs-outcome-unknown"
                    } else {
                        "obs-restore-partial"
                    }),
                    report.issues.join("\n"),
                    tr_args(
                        "obs-beforeimage",
                        &[("path", &report.beforeimage.display().to_string())]
                    )
                ));
                if !report.complete {
                    self.closing.set(false);
                }
            }
            Event::CredentialsSaved { port } => {
                if self.session_port.get() == Some(port) && self.auto_connect.is_active() {
                    let mut preferences = self.preferences.get();
                    preferences.port = port;
                    preferences.auto_connect = true;
                    self.save_preferences(preferences);
                    self.automatic_status.set_label(&tr("obs-keyring-saved"));
                }
            }
            Event::CredentialSaveFailed(error) => {
                self.rendering_preferences.set(true);
                self.auto_connect.set_active(false);
                self.rendering_preferences.set(false);
                let mut preferences = self.preferences.get();
                preferences.auto_connect = false;
                self.save_preferences(preferences);
                self.automatic_status
                    .set_label(&format!("{}\n{error}", tr("obs-keyring-failed")));
            }
            Event::History(entries) => self.show_history(entries),
            Event::SnapshotSaved => {
                if self.snapshot_pending.replace(false) {
                    self.busy.set(false);
                }
                self.automatic_status.set_label(&tr("obs-history-saved"));
            }
            Event::AutomaticFailed(error) => self.automatic_failure(&error),
            Event::OperationFailed(error) => {
                if self.snapshot_pending.replace(false) {
                    self.busy.set(false);
                    *self.preview.borrow_mut() = None;
                    self.clear_preview();
                    self.automatic_failure(&error);
                } else {
                    self.operation_failure(&error);
                }
            }
            Event::Waiting(error) => {
                self.connected.set(false);
                self.busy.set(false);
                self.snapshot_pending.set(false);
                *self.preview.borrow_mut() = None;
                self.clear_preview();
                self.automatic_status
                    .set_label(&format!("{}\n{error}", tr("obs-reconnecting")));
                if !self.preserve_status.get() {
                    self.status.set_label(&tr("obs-reconnecting"));
                }
            }
            Event::Failed(error) => self.failure(&error),
            Event::Disconnected => {
                self.connected.set(false);
                self.handle.borrow_mut().take();
                self.session_port.set(None);
                self.busy.set(false);
                self.snapshot_pending.set(false);
                *self.preview.borrow_mut() = None;
                self.clear_preview();
                if !self.preserve_status.get() {
                    self.status.set_label(&tr("obs-disconnected"));
                }
                if self.closing.replace(false) {
                    self.window.set_visible(false);
                }
            }
        }
        self.buttons();
    }
    fn failure(&self, error: &OperationError) {
        self.busy.set(false);
        self.snapshot_pending.set(false);
        self.connected.set(false);
        *self.preview.borrow_mut() = None;
        self.clear_preview();
        if !self.preserve_status.get() {
            self.status.set_label(&error.to_string());
            self.preserve_status.set(true);
        } else {
            self.automatic_status.set_label(&error.to_string());
        }
        self.buttons();
    }
    fn operation_failure(&self, error: &OperationError) {
        self.busy.set(false);
        self.snapshot_pending.set(false);
        *self.preview.borrow_mut() = None;
        self.clear_preview();
        self.status.set_label(&error.to_string());
        self.preserve_status.set(true);
        self.buttons();
    }
    fn automatic_failure(&self, error: &OperationError) {
        self.automatic_status
            .set_label(&format!("{}\n{error}", tr("obs-automatic-failed")));
    }
    fn buttons(&self) {
        let active = self.handle.borrow().is_some() || self.connected.get() || self.busy.get();
        self.port.set_sensitive(!active);
        self.password.set_sensitive(!active);
        self.auto_connect.set_sensitive(!active);
        self.connect.set_sensitive(!active);
        self.disconnect
            .set_sensitive(self.handle.borrow().is_some());
        self.disconnect.set_label(&tr(if self.busy.get() {
            "obs-cancel"
        } else {
            "obs-disconnect"
        }));
        self.export
            .set_sensitive(self.connected.get() && !self.busy.get());
        self.inspect
            .set_sensitive(self.connected.get() && !self.busy.get());
        self.history_preview.set_sensitive(
            self.connected.get() && !self.busy.get() && self.selected_history().is_some(),
        );
        self.snapshot
            .set_sensitive(self.connected.get() && !self.busy.get());
        self.history
            .set_sensitive(!self.busy.get() && !self.history_entries.borrow().is_empty());
        self.restore.set_sensitive(self.can_restore());
        for (name, (_, row)) in self.devices.borrow().iter() {
            row.set_sensitive(
                !self.busy.get()
                    && self.preview.borrow().as_ref().is_some_and(|preview| {
                        preview
                            .inputs
                            .iter()
                            .any(|input| &input.name == name && input.issue.is_none())
                    }),
            );
        }
    }
}
impl Drop for ObsWindow {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
fn capture_test_window(window: &adw::Window, destination: &std::path::Path) {
    use std::time::{Duration, Instant};
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let deadline = Instant::now() + Duration::from_secs(3);
    let node = loop {
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, window.width().into(), window.height().into());
        if window.is_mapped() {
            if let Some(node) = snapshot.to_node() {
                break node;
            }
        }
        assert!(Instant::now() < deadline, "OBS screenshot mapping deadline");
        std::thread::sleep(Duration::from_millis(5));
    };
    window
        .renderer()
        .expect("mapped OBS window renderer")
        .render_texture(&node, None)
        .save_to_png(destination)
        .expect("OBS window screenshot");
}

fn audio_summary(input: &openwave_core::obs_backup::ObsAudioInput) -> String {
    use openwave_core::obs_backup::MonitorType;
    let gain = if input.volume_mul > 0.0 {
        format!("{:.1}", 20.0 * input.volume_mul.log10())
    } else {
        "-inf".into()
    };
    let tracks: Vec<_> = input
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, enabled)| **enabled)
        .map(|(index, _)| (index + 1).to_string())
        .collect();
    let tracks = if tracks.is_empty() {
        tr("obs-no-tracks")
    } else {
        tracks.join(", ")
    };
    let monitor = tr(match input.monitor_type {
        MonitorType::None => "obs-monitor-none",
        MonitorType::MonitorOnly => "obs-monitor-only",
        MonitorType::MonitorAndOutput => "obs-monitor-output",
    });
    tr_args(
        "obs-audio-state",
        &[
            ("gain", &gain),
            (
                "mute",
                &tr(if input.muted { "obs-muted" } else { "obs-live" }),
            ),
            ("tracks", &tracks),
            ("balance", &format!("{:.0}", input.balance * 100.0)),
            ("offset", &input.sync_offset_ms.to_string()),
            ("monitor", &monitor),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        model::UiLanguage,
        obs_backup::{
            DeviceBinding, DeviceChoice, MonitorType, ObsAudioArchive, ObsAudioInput, SCHEMA,
        },
    };
    use openwave_runtime::obs::audio::{RestoreInput, RestoreReport};
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    fn archive() -> ObsAudioArchive {
        ObsAudioArchive {
            schema: SCHEMA,
            created_unix_seconds: 1,
            obs_version: "32.0".into(),
            websocket_version: "5.6".into(),
            platform: "linux".into(),
            scene_collection: "Streaming".into(),
            inputs: vec![ObsAudioInput {
                name: "Microphone / 私の音".into(),
                uuid: None,
                kind: "pulse_input_capture".into(),
                muted: false,
                volume_mul: 0.5,
                tracks: [true, false, true, false, false, true],
                balance: 0.5,
                sync_offset_ms: -50,
                monitor_type: MonitorType::MonitorOnly,
                device: Some(DeviceBinding {
                    value: "missing-device".into(),
                    label: None,
                    openwave_mix: None,
                }),
            }],
        }
    }
    fn wait(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            if condition() {
                return;
            }
            assert!(Instant::now() < deadline, "OBS GTK state deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn obs_preview_requires_real_device_values_and_confirmation_and_retains_unknown_result() {
        adw::init().unwrap();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        for language in [UiLanguage::English, UiLanguage::German] {
            crate::i18n::set_language(language);
            let parent = adw::Window::new();
            parent.present();
            let workers = Rc::new(RefCell::new(Vec::new()));
            let view = ObsWindow::new(&parent, Mixes::new(), workers.clone());
            assert!(workers.borrow().is_empty());
            assert!(!view.export.is_sensitive() && !view.restore.is_sensitive());
            let archive = Arc::new(archive());
            let mut before = (*archive).clone();
            before.inputs[0].volume_mul = 0.25;
            view.event(Event::Connected(before.clone()));
            let preview = Arc::new(RestorePreview {
                archive: archive.clone(),
                before,
                inputs: vec![RestoreInput {
                    name: archive.inputs[0].name.clone(),
                    current_name: Some(archive.inputs[0].name.clone()),
                    devices: vec![
                        DeviceChoice {
                            value: "disabled".into(),
                            label: "Same label".into(),
                            enabled: false,
                        },
                        DeviceChoice {
                            value: "source-a".into(),
                            label: "Same label".into(),
                            enabled: true,
                        },
                        DeviceChoice {
                            value: "source-b".into(),
                            label: "Same label".into(),
                            enabled: true,
                        },
                    ],
                    suggested_device: None,
                    issue: None,
                }],
            });
            view.event(Event::Preview(preview.clone()));
            view.window.present();
            wait(|| view.window.is_mapped());
            assert!(
                !view.restore.is_sensitive(),
                "missing devices need an explicit selection"
            );
            let row = view.devices.borrow()[&archive.inputs[0].name].1.clone();
            assert_eq!(
                row.model().unwrap().n_items(),
                3,
                "unavailable device must not be selectable"
            );
            row.set_selected(2);
            assert_eq!(
                view.mappings().unwrap()[&archive.inputs[0].name],
                "source-b"
            );
            assert!(view.restore.is_sensitive());
            assert!(row.subtitle().unwrap().contains("1, 3, 6"));
            assert!(row.subtitle().unwrap().contains("-50"));
            view.confirm_restore();
            wait(|| view.window.visible_dialog().is_some());
            let dialog = view
                .window
                .visible_dialog()
                .unwrap()
                .downcast::<adw::AlertDialog>()
                .unwrap();
            assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
            dialog.emit_by_name::<()>("response", &[&"cancel"]);
            dialog.close();
            wait(|| view.window.visible_dialog().is_none());
            assert!(
                workers.borrow().is_empty(),
                "preview and cancellation never initiate a connection or restore"
            );
            if let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") {
                view.export.grab_focus();
                let directory = PathBuf::from(directory);
                std::fs::create_dir_all(&directory).unwrap();
                capture_test_window(
                    &view.window,
                    &directory.join(format!("obs-preview-{}.png", language.tag())),
                );
            }
            let mut invalid = (*preview).clone();
            invalid.inputs[0].issue = Some("Input replaced".into());
            view.event(Event::Preview(Arc::new(invalid)));
            assert!(!view.restore.is_sensitive());
            assert!(
                !view.devices.borrow()[&archive.inputs[0].name]
                    .1
                    .is_sensitive()
            );
            view.event(Event::Restored(RestoreReport {
                complete: false,
                verified_inputs: Vec::new(),
                completed_requests: 1,
                issues: vec!["Connection lost".into()],
                outcome_unknown: true,
                beforeimage: PathBuf::from("/private/before-restore.json"),
            }));
            let report = view.status.text().to_string();
            view.event(Event::Disconnected);
            assert_eq!(view.status.text(), report);
            assert!(report.contains("/private/before-restore.json"));
            assert!(!view.restore.is_sensitive());
            view.window.destroy();
            parent.destroy();
        }
        crate::i18n::set_language(UiLanguage::English);
    }
}

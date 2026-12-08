//! Wave Cast pairing and route selection. Certificate I/O and network audio
//! stay with owned background workers.
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::{
    model::{AppSnapshot, DesiredState, Lifecycle, MixId, OperationError, Result, SourceId},
    wavecast::MAX_STREAMS,
};
use openwave_runtime::{
    controller::{AppCommand, RuntimeHandle},
    paths::{RuntimePaths, config_dir},
    wavecast::{
        AudioPlan, ReceiveMix,
        identity::{decode_share_code, encode_share_code, load_or_create},
        session::{LinkSnapshot, Session, SessionConfig, SessionStatus},
    },
};
mod remote_mixer;

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    net::SocketAddr,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

const LISTEN_BIND: &str = "127.0.0.1:39725";
const CONNECT_BIND: &str = "0.0.0.0:0";

type Workers = Rc<RefCell<Vec<JoinHandle<()>>>>;

struct LocalPairing {
    code: String,
    paths: RuntimePaths,
    configuration: PathBuf,
}

/// Keep choices tied to application IDs. Gtk's selected integer is only
/// meaningful against the exact displayed model, never a new snapshot.
struct Choice<Id> {
    row: adw::ComboRow,
    ids: RefCell<Vec<Id>>,
}

impl<Id: Clone + Eq> Choice<Id> {
    fn new(name: &str) -> Self {
        let row = adw::ComboRow::new();
        row.set_widget_name(name);
        Self {
            row,
            ids: RefCell::new(Vec::new()),
        }
    }

    fn selected(&self) -> Option<Id> {
        let index = usize::try_from(self.row.selected()).ok()?.checked_sub(1)?;
        self.ids.borrow().get(index).cloned()
    }

    fn render(&self, placeholder: &str, values: &[(Id, String)]) {
        let selected = self.selected();
        let mut ids = Vec::with_capacity(values.len());
        let names = gtk::StringList::new(&[placeholder]);
        for (id, name) in values {
            ids.push(id.clone());
            names.append(name);
        }
        let index = selected
            .and_then(|id| ids.iter().position(|candidate| candidate == &id))
            .map_or(0, |index| index as u32 + 1);
        *self.ids.borrow_mut() = ids;
        self.row.set_model(Some(&names));
        self.row.set_selected(index);
    }
}

struct SendLane {
    mix: Choice<MixId>,
    remove: gtk::Button,
}

struct ReceiveLane {
    row: adw::ExpanderRow,
    remote: adw::EntryRow,
    input: Choice<SourceId>,
    remove: gtk::Button,
}

struct LinkMetric {
    row: adw::ActionRow,
    label: gtk::Label,
    title_key: &'static str,
}

impl LinkMetric {
    fn new(group: &adw::PreferencesGroup, title_key: &'static str) -> Self {
        let row = adw::ActionRow::builder().title_lines(2).build();
        let label = gtk::Label::builder().xalign(1.0).build();
        label.add_css_class("numeric");
        row.add_suffix(&label);
        group.add(&row);
        Self {
            row,
            label,
            title_key,
        }
    }

    fn set_value(&self, value: Option<&str>) {
        if let Some(value) = value
            && self.label.text() != value
        {
            self.label.set_text(value);
        }
        self.row.set_visible(value.is_some());
    }

    fn set_count(&self, count: Option<u64>) {
        self.set_value(count.map(|count| count.to_string()).as_deref());
    }
}

struct LinkDetails {
    button: gtk::MenuButton,
    group: adw::PreferencesGroup,
    displayed: Cell<Option<LinkSnapshot>>,
    rtt: LinkMetric,
    network_loss: LinkMetric,
    sent: LinkMetric,
    received: LinkMetric,
    concealed: LinkMetric,
    rebuffered: LinkMetric,
    backpressure: LinkMetric,
}

impl LinkDetails {
    fn new() -> Self {
        let group = adw::PreferencesGroup::builder()
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(12)
            .width_request(300)
            .build();
        let popover = gtk::Popover::builder().child(&group).build();
        let button = gtk::MenuButton::builder()
            .popover(&popover)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        button.set_widget_name("wavecast-link-details");
        Self {
            button,
            displayed: Cell::new(None),
            rtt: LinkMetric::new(&group, "wavecast-link-rtt"),
            network_loss: LinkMetric::new(&group, "wavecast-link-network-loss"),
            sent: LinkMetric::new(&group, "wavecast-link-sent"),
            received: LinkMetric::new(&group, "wavecast-link-received"),
            concealed: LinkMetric::new(&group, "wavecast-link-concealed"),
            rebuffered: LinkMetric::new(&group, "wavecast-link-rebuffered"),
            backpressure: LinkMetric::new(&group, "wavecast-link-backpressure"),
            group,
        }
    }

    fn retranslate(&self) {
        self.displayed.set(None);
        let title = tr("wavecast-link-details");
        self.button.set_label(&title);
        accessible_label(&self.button, &title);
        self.group
            .set_description(Some(&tr("wavecast-link-sample-help")));
        for metric in [
            &self.rtt,
            &self.network_loss,
            &self.sent,
            &self.received,
            &self.concealed,
            &self.rebuffered,
            &self.backpressure,
        ] {
            metric.row.set_title(&tr(metric.title_key));
        }
        for (metric, description) in [
            (&self.network_loss, "wavecast-link-network-loss-help"),
            (&self.concealed, "wavecast-link-concealed-help"),
            (&self.rebuffered, "wavecast-link-rebuffered-help"),
            (&self.backpressure, "wavecast-link-backpressure-help"),
        ] {
            metric.row.set_tooltip_text(Some(&tr(description)));
        }
    }

    fn render(&self, snapshot: Option<LinkSnapshot>) {
        let unchanged = self.displayed.replace(snapshot) == snapshot;
        let Some(snapshot) = snapshot else {
            if self.button.is_visible() {
                self.button.popdown();
                self.button.set_visible(false);
            }
            return;
        };
        if unchanged {
            return;
        }
        let milliseconds = snapshot.network_rtt.as_millis();
        let rtt = if milliseconds == 0 {
            tr("wavecast-link-rtt-under-one-ms")
        } else {
            tr_args(
                "wavecast-link-rtt-value",
                &[("milliseconds", &milliseconds.to_string())],
            )
        };
        self.rtt.set_value(Some(&rtt));
        self.network_loss
            .set_count(Some(snapshot.lost_network_packets));
        self.sent.set_count(snapshot.sent_audio_blocks);
        let receive = snapshot.receive_audio.as_ref();
        self.received
            .set_count(receive.map(|audio| audio.received_blocks));
        self.concealed
            .set_count(receive.map(|audio| audio.concealed_blocks));
        self.rebuffered
            .set_count(receive.map(|audio| audio.rebufferings));
        self.backpressure
            .set_count(receive.map(|audio| audio.playback_backpressure));
        self.button.set_visible(true);
    }
}

pub(crate) struct WaveCastWindow {
    pub window: adw::Window,
    heading: adw::WindowTitle,
    form: gtk::Box,
    connection: adw::PreferencesGroup,
    mode: adw::ComboRow,
    bind: adw::EntryRow,
    peer: adw::EntryRow,
    pairing: adw::PreferencesGroup,
    peer_code: adw::EntryRow,
    local_code_row: adw::ActionRow,
    local_code: gtk::Entry,
    copy_local: gtk::Button,
    remote_permission: adw::ActionRow,
    allow_remote_mixer: gtk::Switch,
    outbound: adw::PreferencesGroup,
    add_send: gtk::Button,
    copy_mix_ids: gtk::Button,
    inbound: adw::PreferencesGroup,
    add_receive: gtk::Button,
    input_name: adw::EntryRow,
    create_input: gtk::Button,
    start: gtk::Button,
    disconnect: gtk::Button,
    open_remote_mixer: gtk::Button,
    remote_mixer: RefCell<Option<Rc<remote_mixer::RemoteMixerWindow>>>,
    status: gtk::Label,
    link_details: LinkDetails,
    toast: adw::ToastOverlay,
    sends: RefCell<Vec<SendLane>>,
    receives: RefCell<Vec<ReceiveLane>>,
    desired: RefCell<Option<Arc<DesiredState>>>,
    local: RefCell<Option<Result<LocalPairing>>>,
    session: RefCell<Option<Session>>,
    session_status: RefCell<Option<SessionStatus>>,
    form_error: RefCell<Option<OperationError>>,
    stopping: Cell<bool>,
    closing: Cell<bool>,
    running: Cell<bool>,
    changing_mode: Cell<bool>,
    handle: RuntimeHandle,
    submit: crate::Submit,
    workers: Workers,
}

impl WaveCastWindow {
    pub(crate) fn new(
        parent: &impl IsA<gtk::Window>,
        handle: RuntimeHandle,
        submit: crate::Submit,
        workers: Workers,
    ) -> Rc<Self> {
        let window = adw::Window::builder()
            .transient_for(parent)
            .default_width(620)
            .default_height(690)
            .hide_on_close(true)
            .build();
        if let Some(app) = parent.as_ref().application() {
            window.set_application(Some(&app));
        }
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let heading = adw::WindowTitle::new("", "");
        header.set_title_widget(Some(&heading));
        toolbar.add_top_bar(&header);

        let form = gtk::Box::new(gtk::Orientation::Vertical, 24);
        form.set_margin_start(18);
        form.set_margin_end(18);
        form.set_margin_top(18);
        form.set_margin_bottom(18);
        let connection = adw::PreferencesGroup::new();
        let mode = adw::ComboRow::new();
        mode.set_widget_name("wavecast-mode");
        let bind = adw::EntryRow::new();
        bind.set_text(LISTEN_BIND);
        bind.set_widget_name("wavecast-bind");
        let peer = adw::EntryRow::new();
        peer.set_widget_name("wavecast-peer-address");
        connection.add(&mode);
        connection.add(&bind);
        connection.add(&peer);
        form.append(&connection);

        let pairing = adw::PreferencesGroup::new();
        let local_code_row = adw::ActionRow::new();
        let local_code = gtk::Entry::builder()
            .editable(false)
            .valign(gtk::Align::Center)
            .width_chars(12)
            .max_width_chars(16)
            .build();
        local_code.set_widget_name("wavecast-local-code");
        local_code.add_css_class("monospace");
        let copy_local = icon("edit-copy-symbolic", "wavecast-copy-local");
        local_code_row.add_suffix(&local_code);
        local_code_row.add_suffix(&copy_local);
        let peer_code = adw::EntryRow::new();
        peer_code.set_widget_name("wavecast-peer-code");
        let remote_permission = adw::ActionRow::new();
        let allow_remote_mixer = gtk::Switch::new();
        allow_remote_mixer.set_valign(gtk::Align::Center);
        allow_remote_mixer.set_widget_name("wavecast-allow-remote-mixer");
        remote_permission.add_suffix(&allow_remote_mixer);
        remote_permission.set_activatable_widget(Some(&allow_remote_mixer));
        pairing.add(&local_code_row);
        pairing.add(&peer_code);
        pairing.add(&remote_permission);
        form.append(&pairing);

        let outbound = adw::PreferencesGroup::new();
        let add_send = icon("list-add-symbolic", "wavecast-add-send");
        let copy_mix_ids = icon("edit-copy-symbolic", "wavecast-copy-mix-ids");
        let send_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        send_actions.append(&copy_mix_ids);
        send_actions.append(&add_send);
        outbound.set_header_suffix(Some(&send_actions));
        form.append(&outbound);

        let inbound = adw::PreferencesGroup::new();
        let add_receive = icon("list-add-symbolic", "wavecast-add-receive");
        inbound.set_header_suffix(Some(&add_receive));
        let input_name = adw::EntryRow::new();
        input_name.set_widget_name("wavecast-input-name");
        let create_input = icon("list-add-symbolic", "wavecast-create-input");
        input_name.add_suffix(&create_input);
        inbound.add(&input_name);
        form.append(&inbound);

        let clamp = adw::Clamp::builder().maximum_size(560).child(&form).build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        toolbar.set_content(Some(&scroll));

        let footer = gtk::Box::new(gtk::Orientation::Vertical, 8);
        footer.set_margin_start(18);
        footer.set_margin_end(18);
        footer.set_margin_top(10);
        footer.set_margin_bottom(12);
        let status = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .build();
        status.set_widget_name("wavecast-status");
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        let link_details = LinkDetails::new();
        let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        status_row.append(&status);
        status_row.append(&link_details.button);
        footer.append(&status_row);
        let start = gtk::Button::new();
        start.set_widget_name("wavecast-start");
        start.add_css_class("suggested-action");
        footer.append(&start);
        let disconnect = gtk::Button::new();
        disconnect.set_widget_name("wavecast-disconnect");
        let open_remote_mixer = gtk::Button::new();
        open_remote_mixer.set_widget_name("wavecast-open-remote-mixer");
        footer.append(&open_remote_mixer);
        footer.append(&disconnect);
        let footer = adw::Clamp::builder()
            .maximum_size(560)
            .child(&footer)
            .build();
        toolbar.add_bottom_bar(&footer);
        let toast = adw::ToastOverlay::new();
        toast.set_child(Some(&toolbar));
        window.set_content(Some(&toast));

        let view = Rc::new(Self {
            window,
            heading,
            form,
            connection,
            mode,
            bind,
            peer,
            pairing,
            peer_code,
            local_code_row,
            local_code,
            copy_local,
            remote_permission,
            allow_remote_mixer,
            outbound,
            add_send,
            copy_mix_ids,
            inbound,
            add_receive,
            input_name,
            create_input,
            start,
            disconnect,
            open_remote_mixer,
            remote_mixer: RefCell::new(None),
            status,
            link_details,
            toast,
            sends: RefCell::new(Vec::new()),
            receives: RefCell::new(Vec::new()),
            desired: RefCell::new(None),
            local: RefCell::new(None),
            session: RefCell::new(None),
            session_status: RefCell::new(None),
            form_error: RefCell::new(None),
            stopping: Cell::new(false),
            closing: Cell::new(false),
            running: Cell::new(false),
            changing_mode: Cell::new(false),
            handle,
            submit,
            workers,
        });
        view.connect_widgets();
        view.refresh(&view.handle.snapshot());
        view.retranslate();
        view.load_pairing();
        view
    }

    fn connect_widgets(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.mode.connect_selected_notify(move |_| {
            let Some(view) = weak.upgrade().filter(|view| !view.changing_mode.get()) else {
                return;
            };
            let listening = view.listening();
            let known_defaults = [LISTEN_BIND, CONNECT_BIND];
            if known_defaults.contains(&view.bind.text().as_str()) {
                view.bind
                    .set_text(if listening { LISTEN_BIND } else { CONNECT_BIND });
            }
            view.buttons();
        });
        let weak = Rc::downgrade(self);
        self.input_name.connect_changed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.buttons();
            }
        });
        let weak = Rc::downgrade(self);
        self.input_name.connect_entry_activated(move |_| {
            if let Some(view) = weak.upgrade() {
                view.create_input();
            }
        });
        let weak = Rc::downgrade(self);
        self.create_input.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.create_input();
            }
        });
        let weak = Rc::downgrade(self);
        self.copy_local.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade()
                && let Some(Ok(local)) = view.local.borrow().as_ref()
            {
                view.copy(&local.code);
            }
        });
        let weak = Rc::downgrade(self);
        self.copy_mix_ids.connect_clicked(move |_| {
            let Some(view) = weak.upgrade() else { return };
            let text = view
                .sends
                .borrow()
                .iter()
                .filter_map(|lane| lane.mix.selected())
                .map(|mix| mix.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                view.copy(&text);
            }
        });
        let weak = Rc::downgrade(self);
        self.add_send.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.add_send_lane();
            }
        });
        let weak = Rc::downgrade(self);
        self.add_receive.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.add_receive_lane();
            }
        });
        let weak = Rc::downgrade(self);
        self.start.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.start_session();
            }
        });
        let weak = Rc::downgrade(self);
        self.open_remote_mixer.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.open_remote_mixer();
            }
        });
        let weak = Rc::downgrade(self);
        self.disconnect.connect_clicked(move |_| {
            let Some(view) = weak.upgrade() else { return };
            if let Some(session) = view.session.borrow().as_ref() {
                view.stopping.set(true);
                session.request_stop();
            }
            view.close_remote_mixer();
            view.buttons();
            view.render_status();
        });
    }

    fn open_remote_mixer(self: &Rc<Self>) {
        if !self.open_remote_mixer.is_sensitive() {
            return;
        }
        let current = self.remote_mixer.borrow().clone();
        if let Some(view) = current {
            view.window.present();
            return;
        }
        let view = remote_mixer::RemoteMixerWindow::new(self);
        *self.remote_mixer.borrow_mut() = Some(view.clone());
        view.present();
    }

    fn close_remote_mixer(&self) {
        let current = self.remote_mixer.borrow_mut().take();
        if let Some(view) = current {
            view.window.destroy();
        }
    }

    fn copy(&self, text: &str) {
        self.window.clipboard().set_text(text);
        self.toast
            .add_toast(adw::Toast::new(&tr("wavecast-copied")));
    }

    fn create_input(&self) {
        if !self.create_input.is_sensitive() {
            return;
        }
        let name = self.input_name.text().trim().to_owned();
        (self.submit)(AppCommand::CreateWaveCastInput { name });
        self.input_name.set_text("");
    }

    fn load_pairing(self: &Rc<Self>) {
        let (sender, receiver) = async_channel::bounded(1);
        let worker = thread::Builder::new()
            .name("wavecast-pairing".into())
            .spawn(move || {
                let _ = sender.send_blocking((|| -> Result<LocalPairing> {
                    let configuration = config_dir()?;
                    let paths = RuntimePaths::discover()?;
                    let identity = load_or_create(&configuration)?;
                    let code = encode_share_code(identity.certificate_der())?;
                    Ok(LocalPairing {
                        code,
                        paths,
                        configuration,
                    })
                })());
            });
        match worker {
            Ok(worker) => self.remember_worker(worker),
            Err(error) => {
                *self.local.borrow_mut() = Some(Err(error.into()));
                self.buttons();
                self.render_status();
                return;
            }
        }
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = receiver
                .recv()
                .await
                .unwrap_or_else(|_| Err(OperationError::invalid(tr("wavecast-code-worker-error"))));
            if let Some(view) = weak.upgrade().filter(|view| !view.closing.get()) {
                if let Ok(local) = &result {
                    view.local_code.set_text(&local.code);
                    view.local_code.set_position(0);
                }
                *view.local.borrow_mut() = Some(result);
                view.buttons();
                view.render_status();
            }
        });
    }

    fn remember_worker(&self, worker: JoinHandle<()>) {
        let mut workers = self.workers.borrow_mut();
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                if workers.swap_remove(index).join().is_err() {
                    log::error!("An owned desktop worker panicked");
                }
            } else {
                index += 1;
            }
        }
        workers.push(worker);
    }

    fn listening(&self) -> bool {
        self.mode.selected() != 1
    }

    fn add_send_lane(self: &Rc<Self>) {
        if !self.add_send.is_sensitive() {
            return;
        }
        let mix = Choice::new("wavecast-send-mix");
        let remove = icon("list-remove-symbolic", "wavecast-remove-send");
        mix.row.add_suffix(&remove);
        self.outbound.add(&mix.row);
        let weak = Rc::downgrade(self);
        let row = mix.row.downgrade();
        remove.connect_clicked(move |_| {
            if let (Some(view), Some(row)) = (weak.upgrade(), row.upgrade()) {
                view.sends.borrow_mut().retain(|lane| lane.mix.row != row);
                view.outbound.remove(&row);
                view.name_lanes();
                view.buttons();
            }
        });
        let weak = Rc::downgrade(self);
        mix.row.connect_selected_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                view.buttons();
            }
        });
        mix.render(&tr("wavecast-choose-mix"), &self.mix_choices());
        mix.row.grab_focus();
        self.sends.borrow_mut().push(SendLane { mix, remove });
        self.name_lanes();
        self.buttons();
    }

    fn add_receive_lane(self: &Rc<Self>) {
        if !self.add_receive.is_sensitive() {
            return;
        }
        let row = adw::ExpanderRow::builder().expanded(true).build();
        let remote = adw::EntryRow::new();
        remote.set_widget_name("wavecast-remote-mix");
        let input = Choice::new("wavecast-receive-input");
        let remove = icon("list-remove-symbolic", "wavecast-remove-receive");
        row.add_suffix(&remove);
        row.add_row(&remote);
        row.add_row(&input.row);
        self.inbound.add(&row);
        let weak = Rc::downgrade(self);
        let lane_row = row.downgrade();
        remove.connect_clicked(move |_| {
            if let (Some(view), Some(row)) = (weak.upgrade(), lane_row.upgrade()) {
                view.receives.borrow_mut().retain(|lane| lane.row != row);
                view.inbound.remove(&row);
                view.name_lanes();
                view.buttons();
            }
        });
        input.render(&tr("wavecast-choose-input"), &self.input_choices());
        remote.grab_focus();
        self.receives.borrow_mut().push(ReceiveLane {
            row,
            remote,
            input,
            remove,
        });
        self.name_lanes();
        self.buttons();
    }

    fn mix_choices(&self) -> Vec<(MixId, String)> {
        self.desired
            .borrow()
            .iter()
            .flat_map(|desired| &desired.mixes)
            .map(|(id, mix)| {
                (
                    id.clone(),
                    tr_args(
                        "wavecast-choice",
                        &[("name", &mix.name), ("id", id.as_str())],
                    ),
                )
            })
            .collect()
    }

    fn input_choices(&self) -> Vec<(SourceId, String)> {
        self.desired
            .borrow()
            .iter()
            .flat_map(|desired| &desired.sources)
            .filter(|(_, input)| input.is_wavecast_input())
            .map(|(id, input)| {
                (
                    id.clone(),
                    tr_args(
                        "wavecast-choice",
                        &[("name", &input.name), ("id", id.as_str())],
                    ),
                )
            })
            .collect()
    }

    fn name_lanes(&self) {
        for (index, lane) in self.sends.borrow().iter().enumerate() {
            let number = (index + 1).to_string();
            let title = tr_args("wavecast-send-lane", &[("number", &number)]);
            lane.mix.row.set_title(&title);
            accessible_label(&lane.mix.row, &title);
            describe(
                &lane.remove,
                &tr_args("wavecast-remove-send-lane", &[("number", &number)]),
            );
        }
        for (index, lane) in self.receives.borrow().iter().enumerate() {
            let number = (index + 1).to_string();
            lane.row
                .set_title(&tr_args("wavecast-receive-lane", &[("number", &number)]));
            entry_title(&lane.remote, "wavecast-remote-mix");
            let title = tr("wavecast-receive-input");
            lane.input.row.set_title(&title);
            accessible_label(&lane.input.row, &title);
            describe(
                &lane.remove,
                &tr_args("wavecast-remove-receive-lane", &[("number", &number)]),
            );
        }
    }

    fn render_choices(&self) {
        let mixes = self.mix_choices();
        let inputs = self.input_choices();
        for lane in self.sends.borrow().iter() {
            lane.mix.render(&tr("wavecast-choose-mix"), &mixes);
        }
        for lane in self.receives.borrow().iter() {
            lane.input.render(&tr("wavecast-choose-input"), &inputs);
        }
    }

    pub(crate) fn refresh(&self, snapshot: &AppSnapshot) {
        self.running.set(snapshot.lifecycle == Lifecycle::Running);
        if !self.running.get() {
            self.link_details.render(None);
        }
        if self
            .desired
            .borrow()
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &snapshot.desired))
        {
            *self.desired.borrow_mut() = Some(snapshot.desired.clone());
            self.render_choices();
        }
        self.buttons();
    }

    pub(crate) fn retranslate(&self) {
        self.window.set_title(Some(&tr("wavecast-window-title")));
        self.heading.set_title(&tr("menu-wavecast"));
        self.link_details.retranslate();
        self.connection.set_title(&tr("wavecast-connection"));
        self.connection
            .set_description(Some(&tr("wavecast-address-help")));
        let mode = tr("wavecast-mode");
        self.mode.set_title(&mode);
        accessible_label(&self.mode, &mode);
        let selected = self.listening();
        self.changing_mode.set(true);
        self.mode.set_model(Some(&gtk::StringList::new(&[
            &tr("wavecast-listen-mode"),
            &tr("wavecast-connect-mode"),
        ])));
        self.mode.set_selected(u32::from(!selected));
        self.changing_mode.set(false);
        entry_title(&self.bind, "wavecast-bind");
        entry_title(&self.peer, "wavecast-peer-address");
        self.pairing.set_title(&tr("wavecast-pairing"));
        self.pairing
            .set_description(Some(&tr("wavecast-pairing-help")));
        let local_code = tr("wavecast-local-code");
        self.local_code_row.set_title(&local_code);
        accessible_label(&self.local_code, &local_code);
        entry_title(&self.peer_code, "wavecast-peer-code");
        let permission = tr("wavecast-allow-remote-mixer");
        self.remote_permission.set_title(&permission);
        self.remote_permission
            .set_subtitle(&tr("wavecast-remote-permission-help"));
        accessible_label(&self.allow_remote_mixer, &permission);
        self.open_remote_mixer
            .set_label(&tr("wavecast-open-remote-mixer"));
        if let Some(view) = self.remote_mixer.borrow().as_ref() {
            view.retranslate();
        }
        self.outbound.set_title(&tr("wavecast-send"));
        self.outbound
            .set_description(Some(&tr("wavecast-send-help")));
        self.inbound.set_title(&tr("wavecast-receive"));
        self.inbound
            .set_description(Some(&tr("wavecast-receive-help")));
        entry_title(&self.input_name, "wavecast-input-name");
        self.disconnect.set_label(&tr("wavecast-disconnect"));
        for (button, label) in [
            (&self.copy_local, "wavecast-copy-local"),
            (&self.copy_mix_ids, "wavecast-copy-mix-ids"),
            (&self.add_send, "wavecast-add-send"),
            (&self.add_receive, "wavecast-add-receive"),
            (&self.create_input, "wavecast-create-input"),
        ] {
            describe(button, &tr(label));
        }
        self.name_lanes();
        self.render_choices();
        self.buttons();
        self.render_status();
    }

    fn buttons(&self) {
        let active = self.session.borrow().is_some();
        let available = self.running.get() && !self.closing.get();
        let edit = available && !active;
        let paired = matches!(self.local.borrow().as_ref(), Some(Ok(_)));
        let listening = self.listening();
        self.form.set_sensitive(available);
        self.mode.set_sensitive(edit);
        self.bind.set_sensitive(edit);
        self.peer.set_visible(!listening);
        self.peer.set_sensitive(edit);
        self.peer_code.set_sensitive(edit);
        self.remote_permission.set_sensitive(edit);
        self.input_name.set_sensitive(edit);
        self.copy_local.set_sensitive(available && paired);
        self.copy_mix_ids.set_sensitive(
            available
                && self
                    .sends
                    .borrow()
                    .iter()
                    .any(|lane| lane.mix.selected().is_some()),
        );
        for lane in self.sends.borrow().iter() {
            lane.mix.row.set_sensitive(edit);
        }
        for lane in self.receives.borrow().iter() {
            lane.row.set_sensitive(edit);
        }
        self.add_send
            .set_sensitive(edit && self.sends.borrow().len() < MAX_STREAMS);
        self.add_receive
            .set_sensitive(edit && self.receives.borrow().len() < MAX_STREAMS);
        self.create_input
            .set_sensitive(edit && !self.input_name.text().trim().is_empty());
        self.start.set_label(&tr(if listening {
            "wavecast-listen"
        } else {
            "wavecast-connect"
        }));
        self.start.set_visible(!active);
        self.start.set_sensitive(edit && paired);
        self.disconnect.set_visible(active);
        self.disconnect
            .set_sensitive(available && !self.stopping.get());
        let streaming = matches!(
            self.session_status.borrow().as_ref(),
            Some(SessionStatus::Running { .. })
        );
        self.open_remote_mixer.set_visible(streaming);
        self.open_remote_mixer
            .set_sensitive(available && streaming && !self.stopping.get());
    }

    fn collect_plan(&self) -> Result<AudioPlan> {
        let send = self
            .sends
            .borrow()
            .iter()
            .map(|lane| {
                lane.mix
                    .selected()
                    .ok_or_else(|| form_error("wavecast-invalid-send"))
            })
            .collect::<Result<Vec<_>>>()?;
        let receive = self
            .receives
            .borrow()
            .iter()
            .map(|lane| {
                Ok(ReceiveMix {
                    remote_mix: MixId::new(lane.remote.text().trim())
                        .map_err(|_| form_error("wavecast-invalid-remote-mix"))?,
                    input: lane
                        .input
                        .selected()
                        .ok_or_else(|| form_error("wavecast-invalid-input"))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if send.is_empty() && receive.is_empty() {
            return Err(form_error("wavecast-empty-plan"));
        }
        if send.iter().collect::<HashSet<_>>().len() != send.len()
            || receive
                .iter()
                .map(|route| &route.remote_mix)
                .collect::<HashSet<_>>()
                .len()
                != receive.len()
            || receive
                .iter()
                .map(|route| &route.input)
                .collect::<HashSet<_>>()
                .len()
                != receive.len()
        {
            return Err(form_error("wavecast-duplicate-plan"));
        }
        Ok(AudioPlan { send, receive })
    }

    fn start_session(self: &Rc<Self>) {
        if !self.start.is_sensitive() {
            return;
        }
        let result = (|| {
            let local = self.local.borrow();
            let Some(Ok(local)) = local.as_ref() else {
                return Err(form_error("wavecast-unavailable"));
            };
            let bind = self
                .bind
                .text()
                .trim()
                .parse::<SocketAddr>()
                .map_err(|_| form_error("wavecast-invalid-bind"))?;
            let connect = if self.listening() {
                None
            } else {
                let addr = self
                    .peer
                    .text()
                    .trim()
                    .parse::<SocketAddr>()
                    .map_err(|_| form_error("wavecast-invalid-peer"))?;
                if addr.port() == 0 || addr.ip().is_unspecified() {
                    return Err(form_error("wavecast-invalid-peer"));
                }
                Some(addr)
            };
            let code = self.peer_code.text();
            let peer_certificate = decode_share_code(code.trim())
                .map_err(|_| form_error("wavecast-invalid-peer-code"))?;
            if code.trim() == local.code {
                return Err(form_error("wavecast-own-code"));
            }
            let audio = self.collect_plan()?;
            Session::start(
                local.paths.clone(),
                self.handle.clone(),
                local.configuration.clone(),
                SessionConfig {
                    bind,
                    connect,
                    peer_certificate,
                    audio,
                    allow_remote_mixer: self.allow_remote_mixer.is_active(),
                },
            )
        })();
        match result {
            Ok(session) => {
                *self.session_status.borrow_mut() = Some(session.status());
                *self.form_error.borrow_mut() = None;
                *self.session.borrow_mut() = Some(session);
                self.stopping.set(false);
                let weak = Rc::downgrade(self);
                glib::timeout_add_local(Duration::from_millis(150), move || match weak.upgrade() {
                    Some(view) if view.poll_session() => glib::ControlFlow::Continue,
                    _ => glib::ControlFlow::Break,
                });
            }
            Err(error) => *self.form_error.borrow_mut() = Some(error),
        }
        self.buttons();
        self.render_status();
    }

    fn poll_session(&self) -> bool {
        let mut active = self.session.borrow_mut();
        let Some(session) = active.as_mut() else {
            return false;
        };
        let finished = session.is_finished();
        let status = if finished {
            session.join().unwrap_or_else(SessionStatus::Error)
        } else {
            session.status()
        };
        let changed = self.session_status.borrow().as_ref() != Some(&status);
        *self.session_status.borrow_mut() = Some(status);
        if finished {
            active.take();
            self.stopping.set(false);
        }
        drop(active);
        if finished {
            self.allow_remote_mixer.set_active(false);
            self.close_remote_mixer();
        }
        if finished || changed {
            self.buttons();
        }
        self.render_status();
        !finished
    }

    fn render_status(&self) {
        let message = if self.stopping.get() {
            tr("wavecast-stopping")
        } else if let Some(error) = self.form_error.borrow().as_ref() {
            error.message.clone()
        } else if let Some(status) = self.session_status.borrow().as_ref() {
            match status {
                SessionStatus::Preparing => tr("wavecast-preparing"),
                SessionStatus::Waiting { local_addr } => {
                    tr_args("wavecast-waiting", &[("address", &local_addr.to_string())])
                }
                SessionStatus::Connecting { peer_addr, .. } => tr_args(
                    "wavecast-connecting",
                    &[("address", &peer_addr.to_string())],
                ),
                SessionStatus::Running { peer_addr, .. } => {
                    tr_args("wavecast-streaming", &[("address", &peer_addr.to_string())])
                }
                SessionStatus::Stopped => tr("wavecast-stopped"),
                SessionStatus::Error(error) => {
                    tr_args("wavecast-error", &[("error", &error.message)])
                }
            }
        } else {
            match self.local.borrow().as_ref() {
                None => tr("wavecast-loading-code"),
                Some(Ok(_)) => tr("wavecast-idle"),
                Some(Err(error)) => tr_args("wavecast-code-error", &[("error", &error.message)]),
            }
        };
        if self.status.label() != message {
            self.status.set_label(&message);
        }
        let link = if self.running.get()
            && !self.stopping.get()
            && !self.closing.get()
            && matches!(
                self.session_status.borrow().as_ref(),
                Some(SessionStatus::Running { .. })
            ) {
            self.session
                .borrow()
                .as_ref()
                .and_then(Session::link_snapshot)
        } else {
            None
        };
        self.link_details.render(link);
    }

    pub(crate) fn shutdown(&self) {
        self.closing.set(true);
        self.link_details.render(None);
        self.close_remote_mixer();
        if let Some(mut session) = self.session.borrow_mut().take() {
            session.request_stop();
            match thread::Builder::new()
                .name("wavecast-shutdown".into())
                .spawn(move || {
                    if let Err(error) = session.join() {
                        log::warn!("Wave Cast shutdown: {error}");
                    }
                }) {
                Ok(worker) => self.remember_worker(worker),
                Err(error) => log::error!("Could not start the Wave Cast shutdown worker: {error}"),
            }
        }
        self.buttons();
    }
}

fn icon(name: &str, widget_name: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(name);
    button.set_widget_name(widget_name);
    button.set_valign(gtk::Align::Center);
    button
}

fn describe(button: &gtk::Button, text: &str) {
    button.set_tooltip_text(Some(text));
    accessible_label(button, text);
}

fn accessible_label(widget: &impl IsA<gtk::Widget>, text: &str) {
    widget
        .as_ref()
        .update_property(&[gtk::accessible::Property::Label(text)]);
}

fn entry_title(row: &adw::EntryRow, message: &str) {
    let text = tr(message);
    row.set_title(&text);
    if let Some(editor) = row.delegate()
        && let Ok(editor) = editor.dynamic_cast::<gtk::Widget>()
    {
        accessible_label(&editor, &text);
    }
}

fn form_error(key: &str) -> OperationError {
    OperationError::invalid(tr(key))
}

//! GTK owns presentation only. Runtime commands and completions delimit every mutation.
use crate::i18n::{self, tr, tr_args};
use crate::{
    Submit,
    actions::{ActionCallbacks, ActionRegistry},
    icons::Icons,
    tray::{Tray, TrayCallbacks},
    ui::{
        backup_history, dialogs, matrix::MatrixView, sidebar::Sidebar, uninstall::UninstallDialog,
    },
};
use adw::prelude::*;
use openwave_core::model::*;
use openwave_runtime::{
    backup::{InspectionPreview, RecoveryPreview, history},
    controller::{AppCommand, RuntimeEvent, RuntimeHandle},
    paths::{RuntimePaths, config_dir},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

pub fn run(args: Vec<String>) -> i32 {
    if let Err(error) = openwave_runtime::process::require_user() {
        eprintln!("openwave: {error}");
        return 1;
    }
    let paths = match RuntimePaths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("openwave: {error}");
            return 1;
        }
    };
    crate::logging::init();
    let application = adw::Application::builder()
        .application_id("com.github.openwave")
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    application.add_main_option(
        "hide",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Start hidden when a system tray host is available",
        None,
    );
    let state: Rc<RefCell<Option<Rc<AppUi>>>> = Rc::new(RefCell::new(None));
    let failed = Rc::new(Cell::new(false));
    let state_start = state.clone();
    let failed_start = failed.clone();
    application.connect_startup(move |application| {
        let owner = application
            .dbus_connection()
            .and_then(|connection| connection.unique_name())
            .map(|name| name.to_string());
        let (handle, events) = match RuntimeHandle::launch(paths.clone(), owner) {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!("openwave: {error}");
                failed_start.set(true);
                application.quit();
                return;
            }
        };
        let ui = AppUi::new(application.clone(), paths.clone(), handle);
        *state_start.borrow_mut() = Some(ui.clone());
        let weak = Rc::downgrade(&ui);
        glib::MainContext::default().spawn_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(ui) = weak.upgrade() else {
                    break;
                };
                ui.event(event);
            }
        });
    });
    let state_command = state.clone();
    application.connect_command_line(move |application, command| {
        if let Some(ui) = state_command.borrow().as_ref() {
            let hide = command
                .options_dict()
                .lookup::<bool>("hide")
                .ok()
                .flatten()
                .unwrap_or(false);
            ui.start_hidden.set(hide && !ui.activated.get());
        }
        application.activate();
        glib::ExitCode::SUCCESS
    });
    let state_activate = state.clone();
    application.connect_activate(move |_| {
        if let Some(ui) = state_activate.borrow().as_ref() {
            ui.activate();
        }
    });
    // Logout, `kill` and Ctrl+C must take the normal shutdown path below, or the
    // runtime's PipeWire sinks and routes outlive the process.
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        if let Err(error) = signal_hook::flag::register(signal, terminate.clone()) {
            eprintln!("openwave: cannot handle signal {signal}: {error}");
        }
    }
    {
        let application = application.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
            if terminate.load(std::sync::atomic::Ordering::Relaxed) {
                application.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
    let code: i32 = application.run_with_args(&args).into();
    // Application::shutdown must not join workers. Even unusual loop exits drain here,
    // after GTK has returned, and retain ownership of temporary inspection threads.
    if let Some(ui) = state.borrow_mut().take() {
        if let Some(obs) = ui.obs.borrow().as_ref() {
            obs.shutdown();
        }
        if let Some(wavecast) = ui.wavecast.borrow().as_ref() {
            wavecast.shutdown();
        }
        if let Some(tray) = ui.tray.borrow().as_ref() {
            tray.shutdown();
        }
        ui.tray_hold.borrow_mut().take();
        if ui.fatal.get() {
            failed.set(true);
        }
        if ui.handle.snapshot().lifecycle != Lifecycle::Stopped {
            let _ = ui.handle.submit(AppCommand::Shutdown);
        }
        // A failed graph cleanup freezes the controller and waits for another
        // shutdown request. Retry a few times, then exit instead of hanging.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut retries = 0;
        let stopped = loop {
            match ui.handle.snapshot().lifecycle {
                Lifecycle::Stopped => break ui.handle.wait_stopped(),
                Lifecycle::Frozen if retries < 3 => {
                    retries += 1;
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    let _ = ui.handle.submit(AppCommand::Shutdown);
                }
                _ if std::time::Instant::now() >= deadline => {
                    break Err(openwave_runtime::controller::ShutdownError {
                        message: "Shutdown did not finish; some OpenWave audio nodes may remain until the next start".into(),
                        issues: Vec::new(),
                    });
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        };
        for worker in ui.inspection_workers.borrow_mut().drain(..) {
            if worker.join().is_err() {
                eprintln!("openwave: background worker panicked");
                failed.set(true);
            }
        }
        if let Err(error) = stopped {
            eprintln!("openwave: {error}");
            failed.set(true);
        }
    }
    if failed.get() { 1 } else { code }
}

struct CompactMixerWindow {
    layout: MixerLayout,
    window: adw::Window,
    title: adw::WindowTitle,
    show_main: gtk::Button,
    body: gtk::Box,
    mixer: RefCell<MatrixView>,
}

impl CompactMixerWindow {
    fn new(ui: &Rc<AppUi>, layout: MixerLayout, saved: &CompactWindowPreferences) -> Self {
        let window = adw::Window::builder()
            .application(&ui.application)
            .default_width(saved.width)
            .default_height(saved.height)
            .hide_on_close(true)
            .build();
        window.set_widget_name("compact-mixer-window");
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let show_main = gtk::Button::new();
        let weak = Rc::downgrade(ui);
        show_main.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) {
                ui.present_main_window(false);
            }
        });
        header.pack_start(&show_main);

        let mixer = MatrixView::new_compact(ui.icons.clone(), ui.submit.clone(), layout);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&header);
        body.append(&mixer.widget);
        window.set_content(Some(&body));

        let weak = Rc::downgrade(ui);
        window.connect_close_request(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.close_compact_mixer(layout);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        let view = Self {
            layout,
            window,
            title,
            show_main,
            body,
            mixer: RefCell::new(mixer),
        };
        view.retranslate();
        view
    }

    fn retranslate(&self) {
        let title = tr(match self.layout {
            MixerLayout::CompactVertical => "app-compact-vertical-title",
            MixerLayout::CompactHorizontal => "app-compact-horizontal-title",
            MixerLayout::Matrix => unreachable!("a compact window has a fixed orientation"),
        });
        self.window.set_title(Some(&title));
        self.title.set_title(&title);
        self.show_main.set_label(&tr("app-main-mixer"));
        self.show_main
            .set_tooltip_text(Some(&tr("app-show-main-mixer")));
    }

    fn reload_interface(&self, icons: Rc<Icons>, submit: Submit) {
        self.retranslate();
        let mut current = self.mixer.borrow_mut();
        let positions = current.scroll_positions();
        let replacement = MatrixView::new_compact(icons, submit, self.layout);
        self.body.remove(&current.widget);
        self.body.append(&replacement.widget);
        replacement.restore_positions(positions);
        *current = replacement;
    }

    fn render(&self, snapshot: Arc<AppSnapshot>, active: bool) {
        let mixer = self.mixer.borrow();
        mixer.render(snapshot);
        mixer.widget.set_sensitive(active);
    }

    fn preferences(&self, open: bool) -> CompactWindowPreferences {
        let (width, height) = if self.window.is_maximized()
            || self.window.is_fullscreen()
            || self.window.width() <= 0
            || self.window.height() <= 0
        {
            self.window.default_size()
        } else {
            (self.window.width(), self.window.height())
        };
        CompactWindowPreferences {
            width,
            height,
            open,
        }
    }
}

struct AppUi {
    application: adw::Application,
    paths: RuntimePaths,
    handle: RuntimeHandle,
    window: adw::ApplicationWindow,
    icons: Rc<Icons>,
    matrix: RefCell<MatrixView>,
    compact_mixers: RefCell<Vec<Rc<CompactMixerWindow>>>,
    sidebar: RefCell<Sidebar>,
    split: adw::OverlaySplitView,
    title: adw::WindowTitle,
    warning: gtk::MenuButton,
    warning_text: gtk::Label,
    scene_button: gtk::MenuButton,
    audio_flow_button: gtk::Button,
    menu_button: gtk::MenuButton,
    reconnect: gtk::Button,
    mixer_view_button: gtk::Button,
    panel_toggle: gtk::ToggleButton,
    status: gtk::Label,
    submit: Submit,
    soundboard: RefCell<Option<Rc<crate::ui::soundboard::SoundboardWindow>>>,
    audio_flow: RefCell<Option<Rc<crate::ui::audio_flow::AudioFlowWindow>>>,
    obs: RefCell<Option<Rc<crate::ui::obs::ObsWindow>>>,
    wavecast: RefCell<Option<Rc<crate::ui::wavecast::WaveCastWindow>>>,
    obs_startup_checked: Cell<bool>,
    registry: RefCell<Option<ActionRegistry>>,
    tray: RefCell<Option<Tray>>,
    tray_hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    latest: RefCell<Arc<AppSnapshot>>,
    rendered_revision: Cell<Option<u64>>,
    render_pending: Cell<bool>,
    activated: Cell<bool>,
    main_presented: Cell<bool>,
    restore_compact_on_ready: Cell<bool>,
    start_hidden: Cell<bool>,
    shutdown_requested: Cell<bool>,
    stopped: Cell<bool>,
    fatal: Cell<bool>,
    geometry_restored: Cell<bool>,
    prepare_command: Cell<Option<CommandId>>,
    uninstall_command: Cell<Option<CommandId>>,
    backup_command: Cell<Option<CommandId>>,
    inspect_command: Cell<Option<CommandId>>,
    restore_command: Cell<Option<CommandId>>,
    backup_chooser_open: Cell<bool>,
    backup_history_dialog: RefCell<Option<adw::Dialog>>,
    uninstall_result: Cell<bool>,
    uninstall: RefCell<Option<Rc<UninstallDialog>>>,
    inspection_workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
    setup_phase: RefCell<Option<SetupPhase>>,
    setup_dialog: RefCell<Option<adw::AlertDialog>>,
    setup_generation: Cell<u64>,
    calibration: RefCell<Option<CalibrationSnapshot>>,
    calibration_dialog: RefCell<Option<adw::AlertDialog>>,
    calibration_generation: Cell<u64>,
}

impl AppUi {
    fn new(application: adw::Application, paths: RuntimePaths, handle: RuntimeHandle) -> Rc<Self> {
        if let Ok(css) = paths.data_file("style.css") {
            let provider = gtk::CssProvider::new();
            provider.load_from_path(css);
            if let Some(display) = gtk::gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
        }
        let icons = Rc::new(Icons::new(paths.clone()));
        let snapshot = handle.snapshot();
        apply_appearance(&application, snapshot.preferences.appearance);
        i18n::select(snapshot.preferences.language);
        let ui = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let target = weak.clone();
            let submit: Submit = Rc::new(move |command| {
                if let Some(ui) = target.upgrade() {
                    ui.submit_command(command);
                }
            });
            let window = adw::ApplicationWindow::builder()
                .application(&application)
                .title("OpenWave")
                .default_width(snapshot.preferences.width.max(820))
                .default_height(snapshot.preferences.height.max(480))
                .build();
            window.set_size_request(820, 480);
            if snapshot.preferences.maximized {
                window.maximize();
            }
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let header = adw::HeaderBar::new();
            let title = adw::WindowTitle::new("OpenWave", &tr("app-disconnected"));
            header.set_title_widget(Some(&title));
            let warning = gtk::MenuButton::builder()
                .icon_name("dialog-warning-symbolic")
                .visible(false)
                .tooltip_text(tr("app-status-tooltip"))
                .build();
            let warning_text = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .selectable(true)
                .max_width_chars(48)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .build();
            let popover = gtk::Popover::new();
            popover.set_child(Some(&warning_text));
            warning.set_popover(Some(&popover));
            header.pack_start(&warning);
            let scene_button = gtk::MenuButton::builder().label(tr("app-scenes")).build();
            header.pack_start(&scene_button);
            let audio_flow_button = gtk::Button::builder()
                .label(tr("app-audio-flow"))
                .action_name("win.audio-flow")
                .tooltip_text(tr("app-audio-flow-tooltip"))
                .build();
            header.pack_start(&audio_flow_button);
            let menu_button = gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&application_menu())
                .tooltip_text(tr("app-menu"))
                .build();
            header.pack_end(&menu_button);
            let reconnect = gtk::Button::builder()
                .icon_name("view-refresh-symbolic")
                .tooltip_text(tr("app-reconnect"))
                .build();
            let send = submit.clone();
            reconnect.connect_clicked(move |_| send(AppCommand::Reconnect));
            header.pack_end(&reconnect);
            let mixer_view_button = gtk::Button::builder()
                .name("mixer-view-toggle")
                .sensitive(false)
                .build();
            update_mixer_view_button(&mixer_view_button, snapshot.preferences.layout);
            let target = weak.clone();
            mixer_view_button.connect_clicked(move |button| {
                let Some(ui) = target
                    .upgrade()
                    .filter(|ui| button.is_sensitive() && !ui.shutdown_requested.get())
                else {
                    return;
                };
                let snapshot = ui.handle.snapshot();
                let layout = match snapshot.preferences.layout {
                    MixerLayout::Matrix if snapshot.preferences.compact_horizontal => {
                        MixerLayout::CompactHorizontal
                    }
                    MixerLayout::Matrix => MixerLayout::CompactVertical,
                    _ => MixerLayout::Matrix,
                };
                ui.submit_command(AppCommand::SetPreferences {
                    changes: PreferencesEdit {
                        layout: Some(layout),
                        ..PreferencesEdit::default()
                    },
                });
            });
            header.pack_end(&mixer_view_button);
            let toggle = gtk::ToggleButton::builder()
                .icon_name("sidebar-show-symbolic")
                .tooltip_text(tr("app-toggle-panel"))
                .build();
            header.pack_end(&toggle);
            content.append(&header);
            let status = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .visible(false)
                .margin_start(12)
                .margin_end(12)
                .build();
            status.add_css_class("dim-label");
            content.append(&status);
            let split = adw::OverlaySplitView::builder()
                .sidebar_position(gtk::PackType::End)
                .min_sidebar_width(320.0)
                .max_sidebar_width(420.0)
                .sidebar_width_fraction(0.30)
                .vexpand(true)
                .show_sidebar(false)
                .build();
            toggle
                .bind_property("active", &split, "show-sidebar")
                .bidirectional()
                .sync_create()
                .build();
            if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 900sp") {
                let breakpoint = adw::Breakpoint::new(condition);
                breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
                window.add_breakpoint(breakpoint);
            }
            let matrix = MatrixView::new(icons.clone(), submit.clone());
            let sidebar = Sidebar::new(icons.clone(), submit.clone());
            split.set_content(Some(&matrix.widget));
            split.set_sidebar(Some(&sidebar.widget));
            content.append(&split);
            window.set_content(Some(&content));
            Self {
                application: application.clone(),
                paths: paths.clone(),
                handle: handle.clone(),
                window,
                icons: icons.clone(),
                matrix: RefCell::new(matrix),
                compact_mixers: RefCell::new(Vec::new()),
                sidebar: RefCell::new(sidebar),
                split,
                title,
                warning,
                warning_text,
                scene_button,
                audio_flow_button,
                menu_button,
                reconnect,
                mixer_view_button,
                panel_toggle: toggle.clone(),
                status,
                submit,
                soundboard: RefCell::new(None),
                audio_flow: RefCell::new(None),
                obs: RefCell::new(None),
                wavecast: RefCell::new(None),
                obs_startup_checked: Cell::new(false),
                registry: RefCell::new(None),
                tray: RefCell::new(None),
                tray_hold: RefCell::new(None),
                latest: RefCell::new(snapshot.clone()),
                rendered_revision: Cell::new(None),
                render_pending: Cell::new(false),
                activated: Cell::new(false),
                main_presented: Cell::new(false),
                restore_compact_on_ready: Cell::new(false),
                start_hidden: Cell::new(false),
                shutdown_requested: Cell::new(false),
                stopped: Cell::new(false),
                prepare_command: Cell::new(None),
                fatal: Cell::new(false),
                geometry_restored: Cell::new(false),
                uninstall_command: Cell::new(None),
                backup_command: Cell::new(None),
                inspect_command: Cell::new(None),
                restore_command: Cell::new(None),
                backup_chooser_open: Cell::new(false),
                backup_history_dialog: RefCell::new(None),
                uninstall_result: Cell::new(false),
                uninstall: RefCell::new(None),
                inspection_workers: Rc::new(RefCell::new(Vec::new())),
                setup_phase: RefCell::new(None),
                setup_dialog: RefCell::new(None),
                setup_generation: Cell::new(0),
                calibration: RefCell::new(None),
                calibration_dialog: RefCell::new(None),
                calibration_generation: Cell::new(0),
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.window.connect_close_request(move |_| {
            if let Some(ui) = weak.upgrade() {
                if let Some(dialog) = ui
                    .uninstall
                    .borrow()
                    .as_ref()
                    .filter(|dialog| !dialog.is_closed())
                {
                    dialog.present();
                    return glib::Propagation::Stop;
                }
                if (ui.tray_active() || ui.compact_mixer_visible())
                    && ui.latest.borrow().setup_phase == SetupPhase::Ready
                    && !ui.shutdown_requested.get()
                    && matches!(
                        ui.handle.snapshot().lifecycle,
                        Lifecycle::Starting | Lifecycle::Running
                    )
                {
                    ui.save_geometry(false);
                    ui.window.set_visible(false);
                } else {
                    ui.request_quit();
                }
            }
            glib::Propagation::Stop
        });
        for (name, layout) in [
            ("compact-vertical", MixerLayout::CompactVertical),
            ("compact-horizontal", MixerLayout::CompactHorizontal),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(&ui);
            action.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.open_compact_mixer(layout, ui.handle.snapshot());
                }
            });
            ui.window.add_action(&action);
        }
        let settings = gio::SimpleAction::new("settings", None);
        let weak = Rc::downgrade(&ui);
        settings.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.present_main_window(false);
                ui.split.set_show_sidebar(true);
                let sidebar = ui.sidebar.borrow();
                sidebar.render(ui.handle.snapshot());
                sidebar.focus_settings();
            }
        });
        ui.window.add_action(&settings);
        let obs = gio::SimpleAction::new("obs", None);
        let weak = Rc::downgrade(&ui);
        obs.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            if ui.obs.borrow().is_none() {
                let snapshot = ui.handle.snapshot();
                let view = crate::ui::obs::ObsWindow::new_configured(
                    &ui.window,
                    snapshot.desired.mixes.clone(),
                    ui.inspection_workers.clone(),
                    snapshot.preferences.obs,
                    ui.submit.clone(),
                );
                *ui.obs.borrow_mut() = Some(view);
            }
            if let Some(view) = ui.obs.borrow().as_ref() {
                view.set_mixes(&ui.handle.snapshot().desired.mixes);
                view.window.present();
            }
        });
        ui.window.add_action(&obs);
        let wavecast = gio::SimpleAction::new("wavecast", None);
        let weak = Rc::downgrade(&ui);
        wavecast.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            if ui.wavecast.borrow().is_none() {
                let view = crate::ui::wavecast::WaveCastWindow::new(
                    &ui.window,
                    ui.handle.clone(),
                    ui.submit.clone(),
                    ui.inspection_workers.clone(),
                );
                *ui.wavecast.borrow_mut() = Some(view);
            }
            if let Some(view) = ui.wavecast.borrow().as_ref() {
                view.refresh(&ui.handle.snapshot());
                view.window.present();
            }
        });
        ui.window.add_action(&wavecast);
        let soundboard = gio::SimpleAction::new("soundboard", None);
        let weak = Rc::downgrade(&ui);
        soundboard.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            if ui.soundboard.borrow().is_none() {
                let view = crate::ui::soundboard::SoundboardWindow::new(
                    &ui.window,
                    ui.submit.clone(),
                    ui.handle.snapshot(),
                );
                *ui.soundboard.borrow_mut() = Some(view);
            }
            if let Some(view) = ui.soundboard.borrow().as_ref() {
                view.render(ui.handle.snapshot());
                view.window.present();
            }
        });
        ui.window.add_action(&soundboard);
        let audio_flow = gio::SimpleAction::new("audio-flow", None);
        let weak = Rc::downgrade(&ui);
        audio_flow.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            if ui.audio_flow.borrow().is_none() {
                let view =
                    crate::ui::audio_flow::AudioFlowWindow::new(&ui.window, ui.handle.snapshot());
                *ui.audio_flow.borrow_mut() = Some(view);
            }
            if let Some(view) = ui.audio_flow.borrow().as_ref() {
                view.render(ui.handle.snapshot());
                view.window.present();
            }
        });
        ui.window.add_action(&audio_flow);
        let export = gio::SimpleAction::new("export-backup", None);
        let weak = Rc::downgrade(&ui);
        export.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            if ui.backup_command.get().is_some()
                || ui.inspect_command.get().is_some()
                || ui.backup_chooser_open.replace(true)
            {
                return;
            }
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let chooser = gtk::FileDialog::builder()
                .title(tr("app-export-backup-title"))
                .initial_name(format!("openwave-backup-{stamp}.json"))
                .build();
            let weak = Rc::downgrade(&ui);
            chooser.save(Some(&ui.window), gio::Cancellable::NONE, move |result| {
                let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                    return;
                };
                ui.backup_chooser_open.set(false);
                match result {
                    Ok(file) => {
                        let Some(destination) = file.path() else {
                            ui.error(
                                &tr("app-backup-destination-unavailable"),
                                &tr("app-backup-destination-hint"),
                            );
                            return;
                        };
                        match ui.handle.submit(AppCommand::ExportBackup { destination }) {
                            Ok(id) => {
                                ui.backup_command.set(Some(id));
                                ui.set_status(&tr("app-backup-exporting"));
                            }
                            Err(error) => {
                                ui.error(&tr("app-backup-not-accepted"), &error.to_string())
                            }
                        }
                    }
                    Err(error)
                        if error.matches(gtk::DialogError::Dismissed)
                            || error.matches(gtk::DialogError::Cancelled) => {}
                    Err(error) => ui.error(&tr("app-backup-choose-failed"), &error.to_string()),
                }
            });
        });
        ui.window.add_action(&export);
        for (name, automatic) in [
            ("preview-backup", false),
            ("restore-automatic-backup", true),
        ] {
            let inspect = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(&ui);
            inspect.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.choose_backup_to_preview(automatic);
                }
            });
            ui.window.add_action(&inspect);
        }
        let backups = gio::SimpleAction::new("backups", None);
        let weak = Rc::downgrade(&ui);
        backups.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.open_backup_history();
            }
        });
        ui.window.add_action(&backups);
        let reload = gio::SimpleAction::new("reload-interface", None);
        let weak = Rc::downgrade(&ui);
        reload.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.reload_interface();
            }
        });
        ui.window.add_action(&reload);
        let save = gio::SimpleAction::new("save-scene-as", None);
        let weak = Rc::downgrade(&ui);
        save.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                if !ui.shutdown_requested.get() {
                    dialogs::save_scene(ui.window.upcast_ref(), ui.submit.clone());
                }
            }
        });
        ui.window.add_action(&save);
        let uninstall_target = Rc::downgrade(&ui);
        let prepare_target = Rc::downgrade(&ui);
        *ui.registry.borrow_mut() = Some(ActionRegistry::register(
            &application,
            handle,
            ActionCallbacks {
                uninstall: Rc::new(move || {
                    if let Some(ui) = uninstall_target.upgrade() {
                        ui.show_uninstall();
                    }
                }),
                prepare_uninstall: Rc::new(move |identity| {
                    if let Some(ui) = prepare_target.upgrade() {
                        ui.prepare_uninstall(identity);
                    }
                }),
            },
        ));
        if let Some(connection) = application.dbus_connection() {
            let open = Rc::downgrade(&ui);
            let toggle = Rc::downgrade(&ui);
            let quit = Rc::downgrade(&ui);
            let host = Rc::downgrade(&ui);
            match Tray::new(
                connection,
                icons,
                TrayCallbacks {
                    open: Rc::new(move || {
                        if let Some(ui) = open.upgrade() {
                            ui.activate();
                        }
                    }),
                    toggle_mute: Rc::new(move |unit| {
                        if let Some(ui) = toggle.upgrade() {
                            ui.submit_command(AppCommand::ToggleDeviceMute { unit });
                        }
                    }),
                    quit: Rc::new(move || {
                        if let Some(ui) = quit.upgrade() {
                            ui.request_quit();
                        }
                    }),
                    host_changed: Rc::new(move |active| {
                        if let Some(ui) = host.upgrade() {
                            ui.host_changed(active);
                        }
                    }),
                },
            ) {
                Ok(tray) => {
                    let active = tray.host_active();
                    *ui.tray.borrow_mut() = Some(tray);
                    ui.host_changed(active);
                }
                Err(error) => log::warn!("Tray unavailable: {error}"),
            }
        }
        ui
    }

    fn activate(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        if let Some(dialog) = self
            .uninstall
            .borrow()
            .as_ref()
            .filter(|dialog| !dialog.is_closed())
        {
            dialog.present();
            return;
        }
        let first = !self.activated.replace(true);
        if first {
            self.restore_compact_on_ready.set(!self.start_hidden.get());
        } else {
            self.start_hidden.set(false);
        }
        let snapshot = self.handle.snapshot();
        *self.latest.borrow_mut() = Arc::clone(&snapshot);
        if snapshot.setup_phase == SetupPhase::Ready {
            self.present_main_window(first && self.start_hidden.get());
        } else {
            self.window.present();
            self.render_setup(&snapshot.setup_phase);
        }
        self.refresh(snapshot);
    }

    /// Ordinary activation and first-run Continue converge here: no alternate window lifecycle.
    fn present_main_window(self: &Rc<Self>, hide_requested: bool) {
        if self.latest.borrow().setup_phase != SetupPhase::Ready {
            self.window.present();
            return;
        }
        self.main_presented.set(true);
        self.render_widgets();
        self.start_hidden.set(hide_requested);
        if hide_requested && self.tray_active() {
            self.window.set_visible(false);
            self.start_hidden.set(false);
        } else {
            self.window.present();
            if self.tray_known() {
                self.start_hidden.set(false);
            }
        }
    }

    fn compact_mixer(&self, layout: MixerLayout) -> Option<Rc<CompactMixerWindow>> {
        self.compact_mixers
            .borrow()
            .iter()
            .find(|window| window.layout == layout)
            .cloned()
    }

    fn compact_mixer_visible(&self) -> bool {
        self.compact_mixers
            .borrow()
            .iter()
            .any(|window| window.window.is_visible())
    }

    fn open_compact_mixer(self: &Rc<Self>, layout: MixerLayout, snapshot: Arc<AppSnapshot>) {
        if self.shutdown_requested.get()
            || snapshot.setup_phase != SetupPhase::Ready
            || !matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running)
        {
            return;
        }
        let saved = match layout {
            MixerLayout::CompactVertical => &snapshot.preferences.compact_vertical_window,
            MixerLayout::CompactHorizontal => &snapshot.preferences.compact_horizontal_window,
            MixerLayout::Matrix => return,
        };
        let view = self.compact_mixer(layout).unwrap_or_else(|| {
            let view = Rc::new(CompactMixerWindow::new(self, layout, saved));
            self.compact_mixers.borrow_mut().push(view.clone());
            view
        });
        view.window.present();
        view.render(snapshot, true);
    }

    fn close_compact_mixer(self: &Rc<Self>, layout: MixerLayout) {
        let Some(view) = self
            .compact_mixer(layout)
            .filter(|view| view.window.is_visible())
        else {
            return;
        };
        let saved = view.preferences(false);
        view.window.set_visible(false);
        view.window.set_default_size(saved.width, saved.height);
        if self.shutdown_requested.get() || self.stopped.get() {
            return;
        }
        let mut changes = PreferencesEdit::default();
        match layout {
            MixerLayout::CompactVertical => changes.compact_vertical_window = Some(saved),
            MixerLayout::CompactHorizontal => changes.compact_horizontal_window = Some(saved),
            MixerLayout::Matrix => return,
        }
        self.submit_command(AppCommand::SetPreferences { changes });
        if !self.window.is_visible() && !self.compact_mixer_visible() && !self.tray_active() {
            self.present_main_window(false);
        }
    }

    fn restore_compact_mixers(self: &Rc<Self>, snapshot: &Arc<AppSnapshot>) {
        if snapshot.revision == 0
            || snapshot.setup_phase != SetupPhase::Ready
            || !matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running)
            || !self.restore_compact_on_ready.replace(false)
        {
            return;
        }
        for (layout, open) in [
            (
                MixerLayout::CompactVertical,
                snapshot.preferences.compact_vertical_window.open,
            ),
            (
                MixerLayout::CompactHorizontal,
                snapshot.preferences.compact_horizontal_window.open,
            ),
        ] {
            if open {
                self.open_compact_mixer(layout, snapshot.clone());
            }
        }
    }

    fn tray_active(&self) -> bool {
        self.tray.borrow().as_ref().is_some_and(Tray::host_active)
    }
    fn tray_known(&self) -> bool {
        self.tray.borrow().as_ref().is_none_or(Tray::host_known)
    }
    fn host_changed(self: &Rc<Self>, active: bool) {
        if active && !self.stopped.get() {
            if self.tray_hold.borrow().is_none() {
                *self.tray_hold.borrow_mut() = Some(self.application.hold());
            }
            if self.start_hidden.get()
                && self.main_presented.get()
                && self.latest.borrow().setup_phase == SetupPhase::Ready
            {
                self.window.set_visible(false);
                self.start_hidden.set(false);
            }
        } else {
            self.start_hidden.set(false);
            // Present before releasing the last application hold.
            if self.activated.get()
                && !self.stopped.get()
                && !self.window.is_visible()
                && !self.compact_mixer_visible()
            {
                self.window.present();
                self.render_widgets();
            }
            self.tray_hold.borrow_mut().take();
        }
    }
    fn submit_command(self: &Rc<Self>, command: AppCommand) {
        if let Err(error) = self.handle.submit(command) {
            self.error(&tr("app-operation-not-accepted"), &error.to_string());
        }
    }
    fn save_geometry(&self, include_compact: bool) {
        let snapshot = self.handle.snapshot();
        if !matches!(snapshot.lifecycle, Lifecycle::Running | Lifecycle::Starting) {
            return;
        }
        let maximized = self.window.is_maximized();
        let mut changes = PreferencesEdit {
            width: (!maximized && self.window.width() > 0).then(|| self.window.width().max(820)),
            height: (!maximized && self.window.height() > 0).then(|| self.window.height().max(480)),
            maximized: (self.window.width() > 0 && self.window.height() > 0).then_some(maximized),
            ..Default::default()
        };
        if include_compact {
            for view in self.compact_mixers.borrow().iter() {
                let saved = view.preferences(view.window.is_visible());
                match view.layout {
                    MixerLayout::CompactVertical => changes.compact_vertical_window = Some(saved),
                    MixerLayout::CompactHorizontal => {
                        changes.compact_horizontal_window = Some(saved)
                    }
                    MixerLayout::Matrix => {}
                }
            }
        }
        if let Err(error) = self.handle.submit(AppCommand::SetPreferences { changes }) {
            log::warn!("Window geometry was not saved: {error}");
        }
    }
    fn request_quit(self: &Rc<Self>) {
        if let Some(obs) = self.obs.borrow().as_ref() {
            obs.shutdown();
        }
        if let Some(dialog) = self
            .uninstall
            .borrow()
            .as_ref()
            .filter(|dialog| dialog.is_busy())
        {
            dialog.present();
            return;
        }
        if self.stopped.get() {
            self.application.quit();
            return;
        }
        if self.shutdown_requested.replace(true) {
            return;
        }
        self.save_geometry(true);
        match self.handle.submit(AppCommand::Shutdown) {
            Ok(_) => self.set_status(&tr("app-stopping")),
            Err(error) => {
                self.shutdown_requested.set(false);
                self.error(&tr("app-cannot-stop"), &error.to_string());
            }
        }
    }
    fn prepare_uninstall(self: &Rc<Self>, identity: String) {
        if identity != self.paths.identity.to_string_lossy() {
            if let Some(registry) = self.registry.borrow().as_ref() {
                registry.set_uninstall_state(
                    "error:Installation identity does not match this running OpenWave",
                );
            }
            return;
        }
        if let Some(dialog) = self
            .uninstall
            .borrow()
            .as_ref()
            .filter(|dialog| !dialog.is_closed())
        {
            if let Some(registry) = self.registry.borrow().as_ref() {
                registry.set_uninstall_state(
                    "error:An interactive removal dialog is open; finish or cancel it before preparing removal",
                );
            }
            dialog.present();
            return;
        }
        self.save_geometry(true);
        match self.handle.submit(AppCommand::PrepareUninstall {
            canonical_identity: identity,
        }) {
            Ok(id) => {
                self.prepare_command.set(Some(id));
                self.shutdown_requested.set(true);
                if let Some(registry) = self.registry.borrow().as_ref() {
                    registry.set_uninstall_state("stopping");
                }
            }
            Err(error) => {
                if let Some(registry) = self.registry.borrow().as_ref() {
                    registry.set_uninstall_state(&format!("error:{error}"));
                }
            }
        }
    }
    fn show_uninstall(self: &Rc<Self>) {
        if let Some(dialog) = self
            .uninstall
            .borrow()
            .as_ref()
            .filter(|dialog| !dialog.is_closed())
        {
            dialog.present();
            return;
        }
        if self.shutdown_requested.get() {
            return;
        }
        self.setup_generation
            .set(self.setup_generation.get().wrapping_add(1));
        if let Some(dialog) = self.setup_dialog.borrow_mut().take() {
            dialog.close();
        }
        let confirm = Rc::downgrade(self);
        let closed = Rc::downgrade(self);
        let dialog = UninstallDialog::new(
            self.window.upcast_ref(),
            self.paths.clone(),
            Rc::new(move |plan, delete_settings| {
                let Some(ui) = confirm.upgrade() else {
                    return Err(tr("app-no-longer-available"));
                };
                ui.save_geometry(true);
                let id = ui
                    .handle
                    .submit(AppCommand::ConfirmUninstall {
                        plan,
                        delete_settings,
                    })
                    .map_err(|error| error.to_string())?;
                ui.uninstall_command.set(Some(id));
                ui.uninstall_result.set(false);
                ui.shutdown_requested.set(true);
                Ok(())
            }),
            Rc::new(move |confirmed| {
                if let Some(ui) = closed.upgrade() {
                    if ui.stopped.get() {
                        ui.application.quit();
                    } else if confirmed {
                        ui.shutdown_requested.set(false);
                        ui.request_quit();
                    } else {
                        *ui.setup_phase.borrow_mut() = None;
                        ui.render_setup(&ui.handle.snapshot().setup_phase);
                    }
                }
            }),
            self.inspection_workers.clone(),
        );
        *self.uninstall.borrow_mut() = Some(dialog);
    }

    fn event(self: &Rc<Self>, event: RuntimeEvent) {
        match event {
            RuntimeEvent::SnapshotChanged => self.refresh(self.handle.snapshot()),
            RuntimeEvent::BackupInspected { id, inspection } => {
                if self.inspect_command.get() == Some(id) && !self.shutdown_requested.get() {
                    self.inspect_command.set(None);
                    self.set_status(&tr("app-backup-preview-ready"));
                    let (heading, body, close, restore) = match &inspection.preview {
                        InspectionPreview::Compare(preview) => (
                            tr("app-backup-preview-title"),
                            backup_preview_text(preview),
                            tr("backup-recovery-close"),
                            tr("backup-recovery-restore"),
                        ),
                        InspectionPreview::Recover(preview) => (
                            tr("backup-recovery-title"),
                            backup_recovery_preview_text(preview),
                            tr("backup-recovery-close"),
                            tr("backup-recovery-restore"),
                        ),
                    };
                    let dialog = adw::AlertDialog::builder()
                        .heading(heading)
                        .body(body)
                        .build();
                    dialog.add_response("close", &close);
                    dialog.add_response("restore", &restore);
                    dialog.set_response_appearance("restore", adw::ResponseAppearance::Destructive);
                    dialog.set_default_response(Some("close"));
                    dialog.set_close_response("close");
                    let weak = Rc::downgrade(self);
                    dialog.connect_response(Some("restore"), move |_, _| {
                        let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get())
                        else {
                            return;
                        };
                        if ui.restore_command.get().is_some() {
                            return;
                        }
                        match ui.handle.submit(AppCommand::RestoreBackup {
                            inspection: inspection.clone(),
                        }) {
                            Ok(id) => {
                                ui.restore_command.set(Some(id));
                                ui.shutdown_requested.set(true);
                                ui.set_status(&tr("app-restoring"));
                            }
                            Err(error) => {
                                ui.error(&tr("app-restore-not-accepted"), &error.to_string())
                            }
                        }
                    });
                    dialog.present(Some(&self.window));
                }
            }
            RuntimeEvent::UninstallFinished(result) => {
                self.uninstall_result.set(true);
                if let Some(dialog) = self.uninstall.borrow().as_ref() {
                    dialog.completed(&result);
                }
            }
            RuntimeEvent::CommandFinished { id, result } => {
                if self.restore_command.get() == Some(id) {
                    self.restore_command.set(None);
                    match result {
                        CommandOutcome::Applied { .. } => self.set_status(&tr("app-restored")),
                        CommandOutcome::Rejected(error) => {
                            self.shutdown_requested.set(false);
                            self.set_status(&tr("app-restore-incomplete-status"));
                            self.error(&tr("app-restore-incomplete"), &error.to_string());
                        }
                        _ => {
                            self.shutdown_requested.set(false);
                            self.set_status(&tr("app-restore-cancelled"));
                        }
                    }
                } else if self.inspect_command.get() == Some(id) {
                    self.inspect_command.set(None);
                    self.set_status(&tr("app-backup-preview-unavailable-status"));
                    if let CommandOutcome::Rejected(error) = result {
                        self.error(&tr("app-backup-preview-failed"), &error.to_string());
                    }
                } else if self.backup_command.get() == Some(id) {
                    self.backup_command.set(None);
                    match result {
                        CommandOutcome::Applied { .. } => self.set_status(&tr("app-backup-saved")),
                        CommandOutcome::Rejected(error) => {
                            self.set_status(&tr("app-backup-not-saved"));
                            self.error(&tr("app-backup-export-failed"), &error.to_string());
                        }
                        _ => self.set_status(&tr("app-backup-cancelled")),
                    }
                } else if self.uninstall_command.get() == Some(id) {
                    if let CommandOutcome::Rejected(error) = &result {
                        if !self.uninstall_result.get() {
                            if let Some(dialog) = self.uninstall.borrow().as_ref() {
                                dialog.failed(&error.to_string());
                            }
                        }
                    }
                    self.uninstall_command.set(None);
                } else if self.prepare_command.get() == Some(id) {
                    if let CommandOutcome::Rejected(error) = &result {
                        if let Some(registry) = self.registry.borrow().as_ref() {
                            registry.set_uninstall_state(&format!("error:{error}"));
                        }
                    }
                } else {
                    match result {
                        CommandOutcome::Rejected(error) => {
                            if !self.handle.snapshot().scene_pending
                                && self.status.text() == tr("app-scene-applying")
                            {
                                self.set_status(&tr("app-scene-incomplete"));
                            }
                            self.error(&tr("app-operation-incomplete"), &error.to_string());
                        }
                        CommandOutcome::SceneFinished {
                            skipped, failed, ..
                        } => {
                            if skipped.is_empty() && failed.is_empty() {
                                self.set_status(&tr("app-scene-applied"));
                            } else {
                                self.set_status(&tr("app-scene-partial-status"));
                                let mut details = String::new();
                                for (label, issues) in [
                                    (tr("app-scene-skipped"), skipped),
                                    (tr("app-scene-failed"), failed),
                                ] {
                                    for issue in issues {
                                        details.push_str(&format!(
                                            "{label} — {}: {}\n",
                                            issue.target, issue.message
                                        ));
                                    }
                                }
                                self.error(&tr("app-scene-partial"), details.trim());
                            }
                        }
                        CommandOutcome::Applied { .. } | CommandOutcome::Cancelled => {}
                    }
                }
                self.refresh(self.handle.snapshot());
            }
            RuntimeEvent::ShutdownFinished(result) => match result {
                Ok(()) => {
                    self.stopped.set(true);
                    for window in self.compact_mixers.borrow().iter() {
                        window.window.set_visible(false);
                    }
                    if let Some(tray) = self.tray.borrow().as_ref() {
                        tray.shutdown();
                    }
                    self.tray_hold.borrow_mut().take();
                    if self
                        .uninstall
                        .borrow()
                        .as_ref()
                        .is_some_and(|dialog| !dialog.is_closed())
                    {
                        self.window.set_visible(false);
                    } else {
                        self.application.quit();
                    }
                }
                Err(error) => {
                    self.shutdown_requested.set(false);
                    if self.handle.snapshot().lifecycle == Lifecycle::Stopped {
                        self.fatal.set(true);
                        self.stopped.set(true);
                        self.setup_generation
                            .set(self.setup_generation.get().wrapping_add(1));
                        if let Some(dialog) = self.setup_dialog.borrow_mut().take() {
                            dialog.close();
                        }
                        self.error(&tr("app-start-failed"), &error.to_string());
                        return;
                    }
                    if let Some(registry) = self.registry.borrow().as_ref() {
                        if self.prepare_command.get().is_some() {
                            registry.set_uninstall_state(&format!("error:{error}"));
                        }
                    }
                    if let Some(dialog) = self
                        .uninstall
                        .borrow()
                        .as_ref()
                        .filter(|dialog| !dialog.is_closed())
                    {
                        dialog.failed(&error.to_string());
                    } else {
                        self.error("Shutdown incomplete", &format!("{error}\n\nMutations remain frozen. Move any stream named above to a non-OpenWave output, then close the window again to retry stopping owned workers."));
                    }
                }
            },
        }
    }
    fn refresh(self: &Rc<Self>, snapshot: Arc<AppSnapshot>) {
        apply_appearance(&self.application, snapshot.preferences.appearance);
        let language_changed = i18n::select(snapshot.preferences.language);
        if language_changed
            || self.latest.borrow().preferences.layout != snapshot.preferences.layout
        {
            update_mixer_view_button(&self.mixer_view_button, snapshot.preferences.layout);
        }
        if let Some(registry) = self.registry.borrow().as_ref() {
            registry.refresh(&snapshot);
        }
        if let Some(tray) = self.tray.borrow().as_ref() {
            tray.update(&snapshot);
        }
        *self.latest.borrow_mut() = snapshot.clone();
        self.refresh_obs(&snapshot);
        if let Some(wavecast) = self.wavecast.borrow().as_ref() {
            wavecast.refresh(&snapshot);
            if language_changed {
                wavecast.retranslate();
            }
        }
        if language_changed {
            self.scene_button.set_label(&tr("app-scenes"));
            self.audio_flow_button.set_label(&tr("app-audio-flow"));
            self.audio_flow_button
                .set_tooltip_text(Some(&tr("app-audio-flow-tooltip")));
            self.menu_button.set_menu_model(Some(&application_menu()));
            self.menu_button.set_tooltip_text(Some(&tr("app-menu")));
            self.reconnect.set_tooltip_text(Some(&tr("app-reconnect")));
            self.panel_toggle
                .set_tooltip_text(Some(&tr("app-toggle-panel")));
            self.warning
                .set_tooltip_text(Some(&tr("app-status-tooltip")));
            self.reload_interface();
            return;
        }
        if snapshot.revision > 0 && !self.geometry_restored.replace(true) {
            self.window.set_default_size(
                snapshot.preferences.width.max(820),
                snapshot.preferences.height.max(480),
            );
            if snapshot.preferences.maximized {
                self.window.maximize();
            } else {
                self.window.unmaximize();
            }
        }
        if self.activated.get() {
            self.render_setup(&snapshot.setup_phase);
            self.render_calibration(snapshot.calibration.as_ref());
            self.restore_compact_mixers(&snapshot);
        }
        if snapshot.scene_pending {
            self.set_status(&tr("app-scene-applying"));
        }
        if !self.render_pending.replace(true) {
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(Duration::from_millis(50), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.render_pending.set(false);
                    if ui.window.is_visible() || ui.compact_mixer_visible() {
                        ui.render_widgets();
                    }
                }
            });
        }
    }
    fn refresh_obs(&self, snapshot: &AppSnapshot) {
        // Revision zero contains provisional defaults. Startup must wait until
        // the controller has loaded the saved preferences, including when hidden.
        if snapshot.revision == 0 || self.shutdown_requested.get() {
            return;
        }
        if let Some(view) = self.obs.borrow().as_ref() {
            view.set_preferences(&snapshot.preferences.obs);
            view.set_mixes(&snapshot.desired.mixes);
        }
        if snapshot.lifecycle != Lifecycle::Running || self.obs_startup_checked.replace(true) {
            return;
        }
        if !snapshot.preferences.obs.auto_connect {
            return;
        }
        if self.obs.borrow().is_none() {
            *self.obs.borrow_mut() = Some(crate::ui::obs::ObsWindow::new_configured(
                &self.window,
                snapshot.desired.mixes.clone(),
                self.inspection_workers.clone(),
                snapshot.preferences.obs,
                self.submit.clone(),
            ));
        }
        if let Some(view) = self.obs.borrow().as_ref() {
            view.auto_start();
        }
    }
    /// Replace the presentation only. The controller, its workers and routing are untouched.
    fn reload_interface(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        let sidebar_position = self.sidebar.borrow().widget.vadjustment().value();
        let language_focused = self.sidebar.borrow().language_has_focus();
        let matrix_positions = self.matrix.borrow().scroll_positions();
        // Fresh views render under their own guards, so the first render submits nothing.
        // Replacing the old views drops their widgets together with every signal closure.
        let matrix = MatrixView::new(self.icons.clone(), self.submit.clone());
        let sidebar = Sidebar::new(self.icons.clone(), self.submit.clone());
        self.split.set_content(Some(&matrix.widget));
        self.split.set_sidebar(Some(&sidebar.widget));
        *self.matrix.borrow_mut() = matrix;
        *self.sidebar.borrow_mut() = sidebar;
        for window in self.compact_mixers.borrow().iter() {
            window.reload_interface(self.icons.clone(), self.submit.clone());
        }
        self.rendered_revision.set(None);
        // Setup and calibration dialogs are re-presented; generations fence the old responses.
        *self.setup_phase.borrow_mut() = None;
        *self.calibration.borrow_mut() = None;
        self.refresh(self.handle.snapshot());
        self.render_widgets();
        self.sidebar
            .borrow()
            .restore_position(sidebar_position, language_focused);
        self.matrix.borrow().restore_positions(matrix_positions);
    }
    fn render_widgets(&self) {
        let snapshot = self.latest.borrow().clone();
        let (matrix, sidebar) = (self.matrix.borrow(), self.sidebar.borrow());
        matrix.render(snapshot.clone());
        sidebar.render(snapshot.clone());
        if let Some(view) = self.soundboard.borrow().as_ref() {
            view.render(snapshot.clone());
        }
        if let Some(view) = self.audio_flow.borrow().as_ref() {
            view.render(snapshot.clone());
        }
        if let Some(view) = self.obs.borrow().as_ref() {
            view.set_mixes(&snapshot.desired.mixes);
        }
        let active = matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running)
            && snapshot.setup_phase == SetupPhase::Ready;
        for window in self.compact_mixers.borrow().iter() {
            if window.window.is_visible() {
                window.render(snapshot.clone(), active && !self.shutdown_requested.get());
            }
        }
        self.mixer_view_button.set_sensitive(active);
        matrix.widget.set_sensitive(active);
        sidebar.widget.set_sensitive(active);
        let subtitle = snapshot
            .selected_unit
            .and_then(|id| snapshot.units.iter().find(|unit| unit.id == id))
            .map(|unit| {
                let name = unit.id.profile.profile().display_name;
                if snapshot.units.len() > 1 {
                    tr_args(
                        "app-connected-devices",
                        &[("name", name), ("count", &snapshot.units.len().to_string())],
                    )
                } else {
                    tr_args("app-connected-device", &[("name", name)])
                }
            })
            .unwrap_or_else(|| tr("app-disconnected"));
        if self.title.subtitle() != subtitle {
            self.title.set_subtitle(&subtitle);
        }
        let mut warnings = snapshot.service_status.clone();
        for issue in snapshot
            .errors
            .iter()
            .chain(snapshot.units.iter().flat_map(|unit| unit.errors.iter()))
        {
            if !warnings.is_empty() {
                warnings.push_str("\n\n");
            }
            warnings.push_str(&format!("{}: {}", issue.target, issue.message));
        }
        let flow = openwave_core::audio_flow::AudioFlowGraph::analyze(&snapshot);
        for warning in &flow.double_monitoring_warnings {
            if !warnings.is_empty() {
                warnings.push_str("\n\n");
            }
            warnings.push_str(warning);
        }
        if self.warning_text.text() != warnings {
            self.warning_text.set_label(&warnings);
        }
        self.warning.set_visible(!warnings.is_empty());
        if self.rendered_revision.replace(Some(snapshot.revision)) != Some(snapshot.revision) {
            let menu = gio::Menu::new();
            let recall = gio::Menu::new();
            let delete = gio::Menu::new();
            let mut scenes: Vec<_> = snapshot.desired.scenes.iter().collect();
            scenes.sort_by_key(|(_, scene)| scene.name.to_lowercase());
            for (id, scene) in scenes {
                for (section, action) in
                    [(&recall, "app.apply-scene"), (&delete, "app.delete-scene")]
                {
                    let item = gio::MenuItem::new(Some(&scene.name), None);
                    item.set_action_and_target_value(Some(action), Some(&id.as_str().to_variant()));
                    section.append_item(&item);
                }
            }
            if recall.n_items() > 0 {
                menu.append_section(None, &recall);
            }
            let manage = gio::Menu::new();
            manage.append(Some(&tr("menu-save-scene")), Some("win.save-scene-as"));
            if delete.n_items() > 0 {
                manage.append_submenu(Some(&tr("menu-delete-scene")), &delete);
            }
            menu.append_section(None, &manage);
            self.scene_button.set_menu_model(Some(&menu));
        }
    }
    fn open_backup_history(self: &Rc<Self>) {
        if self.shutdown_requested.get()
            || self.backup_command.get().is_some()
            || self.inspect_command.get().is_some()
            || self.backup_chooser_open.get()
        {
            return;
        }
        if let Some(dialog) = self.backup_history_dialog.borrow().as_ref() {
            self.window.present();
            dialog.present(Some(&self.window));
            return;
        }
        let root = match config_dir() {
            Ok(root) => root,
            Err(error) => {
                self.error(&tr("backup-history-list-unavailable"), &error.to_string());
                return;
            }
        };
        let next = Rc::new(Cell::new(None));
        let weak = Rc::downgrade(self);
        let selected = next.clone();
        let dialog = backup_history::dialog(
            root,
            Rc::new(move |selection| {
                let Some(ui) = weak.upgrade() else { return };
                let dialog = ui.backup_history_dialog.borrow().clone();
                if let Some(dialog) = dialog {
                    selected.set(Some(selection));
                    dialog.close();
                }
            }),
        );
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.backup_history_dialog.borrow_mut().take();
            }
            if let Some(selection) = next.take() {
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                        return;
                    };
                    match selection {
                        backup_history::Selection::Export => {
                            if let Some(action) = ui.window.lookup_action("export-backup") {
                                action.activate(None);
                            }
                        }
                        backup_history::Selection::OpenFile => ui.choose_backup_to_preview(false),
                        backup_history::Selection::Preview(archive) => {
                            ui.request_backup_preview(archive)
                        }
                    }
                });
            }
        });
        *self.backup_history_dialog.borrow_mut() = Some(dialog.clone());
        self.window.present();
        dialog.present(Some(&self.window));
    }

    fn request_backup_preview(&self, archive: std::path::PathBuf) {
        if self.shutdown_requested.get()
            || self.backup_command.get().is_some()
            || self.inspect_command.get().is_some()
        {
            return;
        }
        match self.handle.submit(AppCommand::InspectBackup { archive }) {
            Ok(id) => {
                self.inspect_command.set(Some(id));
                self.set_status(&tr("app-backup-reading"));
            }
            Err(error) => self.error(&tr("app-backup-preview-unavailable"), &error.to_string()),
        }
    }

    fn choose_backup_to_preview(self: &Rc<Self>, automatic: bool) {
        if self.shutdown_requested.get()
            || self.backup_command.get().is_some()
            || self.inspect_command.get().is_some()
            || self.backup_chooser_open.get()
        {
            return;
        }
        let chooser = if automatic {
            let root = match config_dir() {
                Ok(root) => root,
                Err(error) => {
                    self.error(
                        &tr("automatic-backup-history-unavailable"),
                        &error.to_string(),
                    );
                    return;
                }
            };
            let folder = history::directory(&root);
            match std::fs::read_dir(&folder).and_then(|mut entries| entries.next().transpose()) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    self.set_status(&tr("automatic-backup-history-empty"));
                    return;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.set_status(&tr("automatic-backup-history-empty"));
                    return;
                }
                Err(error) => {
                    self.error(
                        &tr("automatic-backup-history-unavailable"),
                        &error.to_string(),
                    );
                    return;
                }
            }
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&tr("automatic-backup-files")));
            filter.add_pattern("*.json");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            gtk::FileDialog::builder()
                .title(tr("automatic-backup-choose"))
                .initial_folder(&gio::File::for_path(folder))
                .filters(&filters)
                .default_filter(&filter)
                .build()
        } else {
            gtk::FileDialog::builder()
                .title(tr("app-preview-backup-title"))
                .build()
        };
        self.backup_chooser_open.set(true);
        let weak = Rc::downgrade(self);
        chooser.open(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.shutdown_requested.get()) else {
                return;
            };
            ui.backup_chooser_open.set(false);
            match result {
                Ok(file) => {
                    let Some(archive) = file.path() else {
                        ui.error(
                            &tr("app-backup-unavailable"),
                            &tr("app-backup-choose-local"),
                        );
                        return;
                    };
                    ui.request_backup_preview(archive);
                }
                Err(error)
                    if error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gtk::DialogError::Cancelled) => {}
                Err(error) => ui.error(&tr("app-backup-choose-failed"), &error.to_string()),
            }
        });
    }

    fn set_status(&self, text: &str) {
        self.status.set_label(text);
        self.status.set_visible(!text.is_empty());
    }
    fn error(&self, heading: &str, message: &str) {
        self.window.present();
        dialogs::show_error(self.window.upcast_ref(), heading, message);
    }

    fn render_setup(self: &Rc<Self>, phase: &SetupPhase) {
        if self.stopped.get()
            || self.shutdown_requested.get()
            || self
                .uninstall
                .borrow()
                .as_ref()
                .is_some_and(|dialog| !dialog.is_closed())
        {
            return;
        }
        if self.setup_phase.borrow().as_ref() == Some(phase) {
            return;
        }
        *self.setup_phase.borrow_mut() = Some(phase.clone());
        let generation = self.setup_generation.get().wrapping_add(1);
        self.setup_generation.set(generation);
        if let Some(dialog) = self.setup_dialog.borrow_mut().take() {
            dialog.close();
        }
        if phase == &SetupPhase::Ready {
            if !self.main_presented.get() {
                self.present_main_window(self.start_hidden.get());
            }
            return;
        }
        let Some((heading, body)) = setup_text(phase) else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(&body)
            .build();
        dialog.add_response(
            "cancel",
            &tr(if matches!(phase, SetupPhase::Failed(_)) {
                "backup-recovery-close"
            } else {
                "obs-cancel"
            }),
        );
        dialog.set_close_response("cancel");
        if !matches!(
            phase,
            SetupPhase::Checking | SetupPhase::Running | SetupPhase::Starting
        ) {
            dialog.add_response("uninstall", &tr("menu-uninstall"));
        }
        match phase {
            SetupPhase::Required | SetupPhase::UsbUpdate | SetupPhase::Failed(_) => {
                dialog.add_response(
                    "setup",
                    &tr(match phase {
                        SetupPhase::Required => "setup-set-up",
                        SetupPhase::UsbUpdate => "setup-update",
                        _ => "setup-retry",
                    }),
                );
                dialog.set_response_appearance("setup", adw::ResponseAppearance::Suggested);
                dialog.set_default_response(Some("setup"));
            }
            SetupPhase::Replug(_) | SetupPhase::ActivationFailed(_) => {
                dialog.add_response(
                    "continue",
                    &tr(if matches!(phase, SetupPhase::ActivationFailed(_)) {
                        "app-retry"
                    } else {
                        "setup-continue"
                    }),
                );
                dialog.set_response_appearance("continue", adw::ResponseAppearance::Suggested);
                dialog.set_default_response(Some("continue"));
            }
            SetupPhase::Checking | SetupPhase::Running | SetupPhase::Starting => {
                let spinner = gtk::Spinner::new();
                spinner.start();
                dialog.set_extra_child(Some(&spinner));
            }
            SetupPhase::Ready => {}
        }
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.setup_generation.get() != generation {
                return;
            }
            match response {
                "setup" => ui.submit_command(AppCommand::RunSetup),
                "continue" => {
                    // Snapshot notifications may coalesce Starting and an identical failure.
                    // The dismissed dialog is no longer a presentation of that failure.
                    *ui.setup_phase.borrow_mut() = None;
                    ui.submit_command(AppCommand::ContinueSetup);
                }
                "uninstall" => ui.show_uninstall(),
                _ => ui.request_quit(),
            }
        });
        self.window.present();
        dialog.present(Some(&self.window));
        *self.setup_dialog.borrow_mut() = Some(dialog);
    }

    fn render_calibration(self: &Rc<Self>, calibration: Option<&CalibrationSnapshot>) {
        if self.calibration.borrow().as_ref() == calibration
            && (calibration.is_some() || self.calibration_dialog.borrow().is_none())
        {
            return;
        }
        *self.calibration.borrow_mut() = calibration.cloned();
        let generation = self.calibration_generation.get().wrapping_add(1);
        self.calibration_generation.set(generation);
        if let Some(dialog) = self.calibration_dialog.borrow_mut().take() {
            dialog.close();
        }
        let Some(calibration) = calibration else {
            return;
        };
        if self.shutdown_requested.get() {
            return;
        }
        let (heading, mut body) = match &calibration.phase {
            CalibrationPhase::NoiseReady => (
                tr("calibration-noise-ready-title"),
                tr("calibration-noise-ready-body"),
            ),
            CalibrationPhase::RecordingNoise => (
                tr("calibration-recording-noise-title"),
                tr("calibration-recording-noise-body"),
            ),
            CalibrationPhase::SpeechReady => (
                tr("calibration-speech-ready-title"),
                tr("calibration-speech-ready-body"),
            ),
            CalibrationPhase::RecordingSpeech => (
                tr("calibration-recording-speech-title"),
                tr("calibration-recording-speech-body"),
            ),
            CalibrationPhase::EqReview => (
                tr("calibration-eq-review-title"),
                tr("calibration-eq-review-body"),
            ),
            CalibrationPhase::DynamicsReview => (
                tr("calibration-dynamics-review-title"),
                tr("calibration-dynamics-review-body"),
            ),
            CalibrationPhase::GainReview => (
                tr("calibration-gain-review-title"),
                tr("calibration-gain-review-body"),
            ),
            CalibrationPhase::Review { summary, .. } => {
                (tr("calibration-review-title"), summary.clone())
            }
            CalibrationPhase::Expired(message) => (
                tr("calibration-expired-title"),
                format!("{message}\n\n{}", tr("calibration-expired-body")),
            ),
        };
        let gain_available = calibration.gain_proposal.is_some()
            && matches!(
                calibration.phase,
                CalibrationPhase::Review { .. } | CalibrationPhase::GainReview
            );
        if gain_available {
            let gain = calibration.gain_proposal.as_ref().expect("available gain");
            body.push_str(&format!(
                "\n\n{}\n{}\n{}\n\n{}",
                tr_args(
                    "calibration-gain-change",
                    &[
                        ("current", &gain.current_db.to_string()),
                        ("proposed", &gain.proposed_db.to_string()),
                    ],
                ),
                tr_args(
                    "calibration-predicted-loud",
                    &[("level", &format!("{:.1}", gain.predicted_loud_voice_dbfs))],
                ),
                tr_args(
                    "calibration-predicted-peak",
                    &[("level", &format!("{:.1}", gain.predicted_peak_dbfs))],
                ),
                tr("calibration-gain-apply-hint"),
            ));
            if gain.hardware_limited {
                body.push('\n');
                body.push_str(&tr("calibration-gain-limited"));
            }
        }
        let eq_available = calibration.eq_proposal.is_some();
        if matches!(calibration.phase, CalibrationPhase::EqReview) {
            if let Some(proposal) = &calibration.eq_proposal {
                for (index, band) in proposal.equalizer.bands.iter().enumerate() {
                    let filter = tr(match band.filter {
                        openwave_core::hardware_eq::Filter::HighPass => {
                            "hardware-eq-filter-high-pass"
                        }
                        openwave_core::hardware_eq::Filter::LowShelf => {
                            "hardware-eq-filter-low-shelf"
                        }
                        openwave_core::hardware_eq::Filter::Bell => "hardware-eq-filter-bell",
                        openwave_core::hardware_eq::Filter::Notch => "hardware-eq-filter-notch",
                        openwave_core::hardware_eq::Filter::HighShelf => {
                            "hardware-eq-filter-high-shelf"
                        }
                        openwave_core::hardware_eq::Filter::LowPass => {
                            "hardware-eq-filter-low-pass"
                        }
                    });
                    let state = tr(if band.enabled {
                        "calibration-eq-on"
                    } else {
                        "calibration-eq-off"
                    });
                    body.push_str(&format!(
                        "\n\n{}\n{:.0} Hz, {:+.2} dB, Q {:.3}",
                        tr_args(
                            "calibration-eq-band",
                            &[
                                ("number", &(index + 1).to_string()),
                                ("filter", &filter),
                                ("state", &state),
                            ],
                        ),
                        band.frequency_hz,
                        band.gain_db,
                        band.q
                    ));
                }
                if proposal.shelf_boost_limited {
                    body.push_str("\n\n");
                    body.push_str(&tr("calibration-shelf-limited"));
                }
            }
        }
        let dynamics_available = calibration.dynamics_proposal.is_some();
        if matches!(calibration.phase, CalibrationPhase::DynamicsReview) {
            if let Some(proposal) = &calibration.dynamics_proposal {
                body.push_str("\n");
                for parameter in openwave_core::hardware_dsp::DspParameter::ALL {
                    body.push_str(&format!(
                        "\n{}: {} {}",
                        crate::ui::sidebar::dsp_title(parameter),
                        proposal.parameters[&parameter],
                        parameter.suffix()
                    ));
                }
            }
        }
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(&body)
            .build();
        dialog.add_response(
            "cancel",
            if matches!(
                calibration.phase,
                CalibrationPhase::Review { .. }
                    | CalibrationPhase::GainReview
                    | CalibrationPhase::DynamicsReview
                    | CalibrationPhase::EqReview
            ) {
                tr("calibration-keep")
            } else {
                tr("obs-cancel")
            }
            .as_str(),
        );
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        match calibration.phase {
            CalibrationPhase::NoiseReady | CalibrationPhase::SpeechReady => {
                dialog.add_response("record", &tr("calibration-record"));
                dialog.set_response_appearance("record", adw::ResponseAppearance::Suggested);
            }
            CalibrationPhase::Review { .. } => {
                dialog.add_response("apply", &tr("calibration-apply-software"));
                dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
            }
            CalibrationPhase::RecordingNoise | CalibrationPhase::RecordingSpeech => {
                let spinner = gtk::Spinner::new();
                spinner.start();
                dialog.set_extra_child(Some(&spinner));
            }
            CalibrationPhase::EqReview => {
                if eq_available {
                    dialog.add_response("apply-eq", &tr("calibration-apply-eq"));
                    dialog.set_response_appearance("apply-eq", adw::ResponseAppearance::Suggested);
                }
            }
            CalibrationPhase::DynamicsReview => {
                if dynamics_available {
                    dialog.add_response("apply-dynamics", &tr("calibration-apply-dynamics"));
                    dialog.set_response_appearance(
                        "apply-dynamics",
                        adw::ResponseAppearance::Suggested,
                    );
                }
            }
            CalibrationPhase::Expired(_) | CalibrationPhase::GainReview => {}
        }
        if gain_available {
            dialog.add_response("apply-gain", &tr("calibration-apply-gain"));
            dialog.set_response_appearance("apply-gain", adw::ResponseAppearance::Suggested);
            if matches!(calibration.phase, CalibrationPhase::Review { .. }) {
                dialog.set_response_appearance("apply", adw::ResponseAppearance::Default);
            }
        }
        if dynamics_available
            && matches!(
                calibration.phase,
                CalibrationPhase::Review { .. } | CalibrationPhase::GainReview
            )
        {
            dialog.add_response("review-dynamics", &tr("calibration-dynamics-review-title"));
        }
        if eq_available
            && (matches!(calibration.phase, CalibrationPhase::DynamicsReview)
                || (!dynamics_available
                    && matches!(
                        calibration.phase,
                        CalibrationPhase::Review { .. } | CalibrationPhase::GainReview
                    )))
        {
            dialog.add_response("review-eq", &tr("calibration-eq-review-title"));
        }
        if dynamics_available && matches!(calibration.phase, CalibrationPhase::EqReview) {
            dialog.add_response("review-dynamics", &tr("calibration-review-dynamics"));
        }
        let token = calibration.token.clone();
        let phase = calibration.phase.clone();
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.calibration_generation.get() != generation {
                return;
            }
            let command = match (response, &phase) {
                ("review-eq", _) if eq_available => AppCommand::ReviewCalibrationEq {
                    token: token.clone(),
                },
                ("apply-eq", CalibrationPhase::EqReview) if eq_available => {
                    AppCommand::AcceptCalibrationEq {
                        token: token.clone(),
                    }
                }
                ("review-dynamics", _) if dynamics_available => {
                    AppCommand::ReviewCalibrationDynamics {
                        token: token.clone(),
                    }
                }
                ("apply-dynamics", CalibrationPhase::DynamicsReview) if dynamics_available => {
                    AppCommand::AcceptCalibrationDynamics {
                        token: token.clone(),
                    }
                }
                ("apply-gain", _) if gain_available => AppCommand::AcceptCalibrationGain {
                    token: token.clone(),
                },
                ("record", CalibrationPhase::NoiseReady) => AppCommand::RecordNoise {
                    token: token.clone(),
                },
                ("record", CalibrationPhase::SpeechReady) => AppCommand::RecordSpeech {
                    token: token.clone(),
                },
                ("apply", CalibrationPhase::Review { .. }) => AppCommand::AcceptCalibration {
                    token: token.clone(),
                },
                _ => AppCommand::CancelCalibration {
                    token: token.clone(),
                },
            };
            ui.submit_command(command);
        });
        // Libadwaita 1.5 opens a newly mapped dialog on its second frame.
        // A close before then can be followed by that delayed opening. Recheck
        // ownership after those frames so rapid phase changes cannot leave a
        // superseded dialog behind the current one. Response handlers already
        // reject the old generation, including this forced close's response.
        let weak = Rc::downgrade(self);
        let mapped_frames = Cell::new(0);
        dialog.add_tick_callback(move |dialog, _| {
            mapped_frames.set(mapped_frames.get() + 1);
            if mapped_frames.get() < 3 {
                return glib::ControlFlow::Continue;
            }
            if weak.upgrade().is_none_or(|ui| {
                ui.calibration_generation.get() != generation || ui.shutdown_requested.get()
            }) {
                dialog.force_close();
            }
            glib::ControlFlow::Break
        });
        self.window.present();
        dialog.present(Some(&self.window));
        *self.calibration_dialog.borrow_mut() = Some(dialog);
    }
}

fn backup_preview_text(preview: &openwave_core::backup::RestorePreview) -> String {
    use openwave_core::backup::RestoreAction;
    let mut text = tr("app-backup-preview-header");
    for (key, before, after) in [
        (
            "app-backup-preview-sources",
            preview.before.sources,
            preview.after.sources,
        ),
        (
            "app-backup-preview-mixes",
            preview.before.mixes,
            preview.after.mixes,
        ),
        (
            "app-backup-preview-scenes",
            preview.before.scenes,
            preview.after.scenes,
        ),
        (
            "app-backup-preview-plugins",
            preview.before.plugins,
            preview.after.plugins,
        ),
    ] {
        text.push('\n');
        text.push_str(&tr_args(
            key,
            &[
                ("before", &before.to_string()),
                ("after", &after.to_string()),
            ],
        ));
    }
    text.push('\n');
    for file in &preview.files {
        let label = match file.name {
            "sources.json" => tr("backup-recovery-file-sources"),
            "mixdefs.json" => tr("backup-recovery-file-definitions"),
            "mixes.json" => tr("backup-recovery-file-routing"),
            "ui-state.json" => tr("backup-recovery-file-preferences"),
            "scenes.json" => tr("backup-recovery-file-scenes"),
            "soundboard.json" => tr("app-backup-file-soundboard"),
            _ => file.name.to_owned(),
        };
        let action = tr(match file.action {
            RestoreAction::Unchanged => "app-backup-action-unchanged",
            RestoreAction::Create => "app-backup-action-create",
            RestoreAction::Replace => "app-backup-action-replace",
            RestoreAction::Remove => "app-backup-action-remove",
        });
        text.push_str(&format!("\n{label}: {action}"));
    }
    text.push_str("\n\n");
    text.push_str(&tr("app-backup-preview-footer"));
    text
}

fn backup_recovery_preview_text(preview: &RecoveryPreview) -> String {
    let damaged = preview
        .damaged
        .iter()
        .map(|&name| {
            let label = match name {
                "sources.json" => "backup-recovery-file-sources",
                "mixdefs.json" => "backup-recovery-file-definitions",
                "mixes.json" => "backup-recovery-file-routing",
                "ui-state.json" => "backup-recovery-file-preferences",
                "scenes.json" => "backup-recovery-file-scenes",
                "soundboard.json" => "backup-recovery-file-soundboard",
                ".openwave-config-version.json" => "backup-recovery-file-version",
                _ => return name.to_owned(),
            };
            format!("{} ({name})", tr(label))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let sources_and_mixes = tr_args(
        "backup-recovery-counts-mixer",
        &[
            ("sources", &preview.after.sources.to_string()),
            ("mixes", &preview.after.mixes.to_string()),
        ],
    );
    let scenes_and_plugins = tr_args(
        "backup-recovery-counts-scenes",
        &[
            ("scenes", &preview.after.scenes.to_string()),
            ("plugins", &preview.after.plugins.to_string()),
        ],
    );
    let soundboard = if preview.restores_soundboard {
        tr("backup-recovery-soundboard-restore")
    } else {
        tr("backup-recovery-soundboard-keep")
    };
    format!(
        "{}\n{damaged}\n\n{}\n{sources_and_mixes}\n{scenes_and_plugins}\n{soundboard}\n\n{}",
        tr("backup-recovery-damaged"),
        tr("backup-recovery-saved"),
        tr("backup-recovery-confirmation"),
    )
}

fn apply_appearance(application: &adw::Application, preference: AppearancePreference) {
    let scheme = match preference {
        AppearancePreference::Dark => adw::ColorScheme::ForceDark,
        AppearancePreference::System => adw::ColorScheme::Default,
        AppearancePreference::Light => adw::ColorScheme::ForceLight,
    };
    let style = application.style_manager();
    if style.color_scheme() != scheme {
        style.set_color_scheme(scheme);
    }
}

fn update_mixer_view_button(button: &gtk::Button, layout: MixerLayout) {
    let (icon, label) = match layout {
        MixerLayout::Matrix => ("view-restore-symbolic", "app-open-compact-mixer"),
        _ => ("view-fullscreen-symbolic", "app-expand-mixer"),
    };
    let label = tr(label);
    button.set_icon_name(icon);
    button.set_tooltip_text(Some(&label));
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
}

fn application_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some(&tr("app-audio-flow")), Some("win.audio-flow"));
    menu.append(
        Some(&tr("app-open-compact-vertical-window")),
        Some("win.compact-vertical"),
    );
    menu.append(
        Some(&tr("app-open-compact-horizontal-window")),
        Some("win.compact-horizontal"),
    );
    menu.append(Some(&tr("menu-soundboard")), Some("win.soundboard"));
    menu.append(Some(&tr("menu-wavecast")), Some("win.wavecast"));
    menu.append(Some(&tr("menu-settings")), Some("win.settings"));
    menu.append(Some("OBS Studio"), Some("win.obs"));
    menu.append(Some(&tr("backup-history-menu")), Some("win.backups"));
    menu.append(Some(&tr("menu-reload")), Some("win.reload-interface"));
    menu.append(Some(&tr("menu-uninstall")), Some("app.uninstall"));
    menu
}

/// Setup dialog heading and body; `None` once OpenWave is ready.
fn setup_text(phase: &SetupPhase) -> Option<(String, String)> {
    let paragraphs = |first: &str, second: &str| format!("{first}\n\n{second}");
    Some(match phase {
        SetupPhase::Checking => (tr("setup-checking-title"), tr("setup-checking-body")),
        SetupPhase::Required => (
            tr("setup-required-title"),
            paragraphs(&tr("setup-required-body"), &tr("setup-password-prompt")),
        ),
        SetupPhase::UsbUpdate => (
            tr("setup-usb-update-title"),
            paragraphs(&tr("setup-usb-update-body"), &tr("setup-password-once")),
        ),
        SetupPhase::Running => (tr("setup-running-title"), tr("setup-running-body")),
        SetupPhase::Replug(message) => (
            tr("setup-complete-title"),
            paragraphs(message, &tr("setup-replug-body")),
        ),
        SetupPhase::Failed(message) => (tr("setup-failed-title"), message.clone()),
        SetupPhase::Starting => (tr("setup-starting-title"), tr("setup-starting-body")),
        SetupPhase::ActivationFailed(message) => (
            tr("app-start-failed"),
            paragraphs(message, &tr("setup-activation-failed-body")),
        ),
        SetupPhase::Ready => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants};
    use std::time::Instant;

    fn fixture() -> (Rig, Rc<AppUi>) {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let application = adw::Application::builder()
            .application_id("com.github.openwave.WidgetTest")
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let ui = AppUi::new(application, rig.paths(), rig.handle());
        ui.window.present();
        (rig, ui)
    }

    #[track_caller]
    fn until(rig: &Rig, ui: &Rc<AppUi>, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for event in rig.events() {
                ui.event(event);
            }
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            rig.snapshot();
            if condition() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "GTK runtime observation deadline: lifecycle={:?}, dialogs={}, status={}, restore={:?}, stopped={}",
                ui.handle.snapshot().lifecycle,
                ui.window.dialogs().n_items(),
                ui.status.text(),
                ui.restore_command.get(),
                ui.stopped.get()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_for_dialog_open(rig: &Rig, ui: &Rc<AppUi>, dialog: &adw::AlertDialog) {
        // Mapping precedes libadwaita's second-frame sheet opening. Clicking
        // Close before that opening can leave the initially closed sheet alive.
        let frames = Rc::new(Cell::new(0));
        let observed = frames.clone();
        dialog.add_tick_callback(move |_, _| {
            observed.set(observed.get() + 1);
            if observed.get() >= 3 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        until(rig, ui, || frames.get() >= 3);
        assert!(dialog.is_mapped());
    }

    fn save_screenshot(window: &adw::ApplicationWindow, name: &str) {
        let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") else {
            return;
        };
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        let paintable = gtk::WidgetPaintable::new(Some(window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, window.width().into(), window.height().into());
        let node = snapshot.to_node().expect("mapped window render node");
        window
            .renderer()
            .expect("native window renderer")
            .render_texture(&node, None)
            .save_to_png(directory.join(name))
            .expect("GTK test screenshot");
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn calibration_gain_review_is_explicit_and_defaults_to_keep_settings() {
        let (rig, ui) = fixture();
        ui.activate();
        until(&rig, &ui, || {
            ui.main_presented.get() && !ui.render_pending.get()
        });
        let token = CalibrationToken {
            session: 55,
            source: SourceId::new("mic").unwrap(),
            node_name: "fixture_mic".into(),
            channels: 1,
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "test".into(),
            },
        };
        let gain = openwave_core::calibration::GainProposal {
            current_db: 30,
            proposed_db: 48,
            measured_peak_dbfs: -30.0,
            predicted_peak_dbfs: -12.0,
            predicted_loud_voice_dbfs: -12.0,
            hardware_limited: false,
        };
        let mut snapshot = CalibrationSnapshot {
            token,
            phase: CalibrationPhase::GainReview,
            gain_proposal: Some(gain),
            dynamics_proposal: None,
            eq_proposal: None,
        };
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert_eq!(dialog.response_label("apply-gain"), "Apply microphone gain");
        assert!(!dialog.has_response("apply"));
        assert!(dialog.body().contains("30 \u{2192} 48 dB"));
        snapshot.phase = CalibrationPhase::Review {
            proposal: openwave_core::effects::FxSettings::default(),
            summary: "Measured speech".into(),
        };
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert_eq!(dialog.response_label("apply"), "Apply software effects");
        assert!(dialog.has_response("apply-gain"));
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                ui.window.dialogs().n_items(),
                1,
                "superseded calibration dialog remained open"
            );
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/mk2-calibration-gain.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        snapshot.dynamics_proposal = Some(
            openwave_core::calibration::propose_mk2_dynamics(&[-65.0; 180], &[-20.0; 300]).unwrap(),
        );
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert!(dialog.has_response("review-dynamics"));
        assert!(!dialog.has_response("apply-dynamics"));
        snapshot.phase = CalibrationPhase::DynamicsReview;
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(dialog.has_response("apply-dynamics"));
        assert!(!dialog.has_response("apply") && !dialog.has_response("apply-gain"));
        assert!(dialog.body().contains("Expander Threshold: -57 dB"));
        assert!(dialog.body().contains("Compressor Makeup: 0 dB"));
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                ui.window.dialogs().n_items(),
                1,
                "rapid dynamics review stacked dialogs"
            );
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/mk2-calibration-dynamics.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let measured = |peak| openwave_core::calibration::Metrics {
            peaks_db: vec![peak; 60],
            balance: 1.0,
            sub_db: -2.0,
            voice_low_db: -20.0,
            tilt_db: -30.0,
        };
        snapshot.eq_proposal = Some(
            openwave_core::calibration::propose_mk2_eq(&measured(-65.0), &measured(-20.0)).unwrap(),
        );
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert!(dialog.has_response("review-eq"));
        assert!(!dialog.has_response("apply-eq"));
        snapshot.phase = CalibrationPhase::EqReview;
        ui.render_calibration(Some(&snapshot));
        let dialog = ui.calibration_dialog.borrow().as_ref().unwrap().clone();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(dialog.has_response("apply-eq") && dialog.has_response("review-dynamics"));
        assert!(!dialog.has_response("apply-gain") && !dialog.has_response("apply-dynamics"));
        assert!(dialog.body().contains("Replace all four"));
        assert!(dialog.body().contains("Band 1: High pass (on)"));
        assert!(dialog.body().contains("Band 2: Bell (off)"));
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(ui.window.dialogs().n_items(), 1);
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/mk2-calibration-eq.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        ui.render_calibration(None);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn backup_feedback_waits_for_its_own_controller_completion() {
        let (_rig, ui) = fixture();
        ui.backup_command.set(Some(CommandId(900)));
        ui.set_status("Exporting configuration backup...");
        ui.event(RuntimeEvent::CommandFinished {
            id: CommandId(899),
            result: CommandOutcome::Applied { revision: 1 },
        });
        assert_eq!(ui.backup_command.get(), Some(CommandId(900)));
        assert_eq!(ui.status.text(), "Exporting configuration backup...");
        ui.event(RuntimeEvent::CommandFinished {
            id: CommandId(900),
            result: CommandOutcome::Applied { revision: 1 },
        });
        assert_eq!(ui.backup_command.get(), None);
        assert_eq!(ui.status.text(), "Configuration backup saved.");
        ui.backup_command.set(Some(CommandId(901)));
        ui.event(RuntimeEvent::CommandFinished {
            id: CommandId(901),
            result: CommandOutcome::Rejected(OperationError::unavailable("Disk full")),
        });
        assert_eq!(ui.backup_command.get(), None);
        assert_eq!(ui.status.text(), "Configuration backup was not saved.");
        ui.window.destroy();
    }

    #[test]
    fn application_menu_offers_interface_reload() {
        let menu = application_menu();
        let actions: Vec<_> = (0..menu.n_items())
            .filter_map(|index| {
                menu.item_attribute_value(index, "action", None)
                    .and_then(|value| value.get::<String>())
            })
            .collect();
        assert_eq!(
            actions,
            [
                "win.audio-flow",
                "win.compact-vertical",
                "win.compact-horizontal",
                "win.soundboard",
                "win.wavecast",
                "win.settings",
                "win.obs",
                "win.backups",
                "win.reload-interface",
                "app.uninstall"
            ]
        );
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn obs_startup_waits_for_loaded_preferences_and_checks_only_once() {
        let (rig, ui) = fixture();
        // A provisional snapshot must neither create a service nor consume the
        // one startup attempt. This also covers a hidden main window.
        ui.obs_startup_checked.set(false);
        let mut snapshot = (*rig.snapshot()).clone();
        snapshot.revision = 0;
        snapshot.lifecycle = Lifecycle::Running;
        Arc::make_mut(&mut snapshot.preferences).obs.auto_connect = true;
        ui.refresh_obs(&snapshot);
        assert!(!ui.obs_startup_checked.get());
        assert!(ui.obs.borrow().is_none());
        snapshot.revision = 1;
        Arc::make_mut(&mut snapshot.preferences).obs.auto_connect = false;
        ui.refresh_obs(&snapshot);
        assert!(ui.obs_startup_checked.get());
        assert!(ui.obs.borrow().is_none());
        // A later preference refresh is not another startup attempt. Explicit
        // connection remains with the OBS window and its authenticated worker.
        Arc::make_mut(&mut snapshot.preferences).obs.auto_connect = true;
        ui.refresh_obs(&snapshot);
        assert!(ui.obs.borrow().is_none());
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn backup_preview_only_presents_the_requested_validated_result() {
        use openwave_core::backup::{CONFIG_FILES, ConfigurationBackup};
        let (_rig, ui) = fixture();
        let current = ConfigurationBackup {
            schema: 1,
            soundboard: None,
            application_version: "test".into(),
            created_unix_seconds: 0,
            files: CONFIG_FILES
                .into_iter()
                .map(|name| (name.into(), None))
                .collect(),
        };
        let mut target = current.clone();
        target.files.insert(
            "sources.json".into(),
            Some(serde_json::json!({"music":{"kind":"app","name":"Music"}})),
        );
        let inspection = Arc::new(
            openwave_runtime::backup::RestoreInspection::compare(current, target).unwrap(),
        );
        ui.inspect_command.set(Some(CommandId(910)));
        ui.event(RuntimeEvent::BackupInspected {
            id: CommandId(909),
            inspection: inspection.clone(),
        });
        assert_eq!(ui.inspect_command.get(), Some(CommandId(910)));
        assert_eq!(ui.window.dialogs().n_items(), 0);
        ui.event(RuntimeEvent::BackupInspected {
            id: CommandId(910),
            inspection: inspection.clone(),
        });
        assert_eq!(ui.inspect_command.get(), None);
        assert_eq!(ui.window.dialogs().n_items(), 1);
        let dialog = ui
            .window
            .dialogs()
            .item(0)
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        assert_eq!(dialog.heading().as_deref(), Some("Backup preview"));
        assert!(dialog.body().contains("Sources: 0 → 1"));
        assert!(
            dialog
                .body()
                .contains("Sources and effects: Add saved configuration")
        );
        assert!(dialog.body().contains("Routing and levels: Unchanged"));
        assert_eq!(dialog.default_response().as_deref(), Some("close"));
        assert_eq!(
            dialog.response_label("restore"),
            "Restore and close OpenWave"
        );
        ui.event(RuntimeEvent::CommandFinished {
            id: CommandId(910),
            result: CommandOutcome::Applied { revision: 1 },
        });
        assert_eq!(
            ui.status.text(),
            "Backup preview ready. Configuration unchanged."
        );
        ui.event(RuntimeEvent::BackupInspected {
            id: CommandId(910),
            inspection,
        });
        assert_eq!(ui.window.dialogs().n_items(), 1);
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/backup-preview.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        ui.window.destroy();
    }

    #[test]
    fn outdated_usb_rule_is_not_presented_as_first_time_setup() {
        let (heading, body) = setup_text(&SetupPhase::UsbUpdate).unwrap();
        assert_eq!(heading, "Update USB Permissions");
        assert!(body.contains("supports more devices"));
        assert_eq!(
            setup_text(&SetupPhase::Required).unwrap().0,
            "First-Time Setup"
        );
        assert!(setup_text(&SetupPhase::Ready).is_none());
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn backup_restore_dialog_requires_confirmation_and_stops_after_commit() {
        let (rig, ui) = fixture();
        let root = rig.paths().identity;
        let current = openwave_runtime::backup::capture_configuration(&root, 0).unwrap();
        let mut target = current.clone();
        target.files.insert(
            "sources.json".into(),
            Some(serde_json::json!({"restored":{"kind":"app","name":"Restored"}})),
        );
        let inspection = Arc::new(
            openwave_runtime::backup::RestoreInspection::compare(current.clone(), target.clone())
                .unwrap(),
        );
        ui.inspect_command.set(Some(CommandId(920)));
        ui.event(RuntimeEvent::BackupInspected {
            id: CommandId(920),
            inspection: inspection.clone(),
        });
        let dialog = ui
            .window
            .dialogs()
            .item(0)
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        wait_for_dialog_open(&rig, &ui, &dialog);
        let close = descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Close"))
            .expect("Close response button");
        close.emit_clicked();
        until(&rig, &ui, || ui.window.dialogs().n_items() == 0);
        assert!(ui.restore_command.get().is_none());
        assert_eq!(
            openwave_runtime::backup::capture_configuration(&root, 0).unwrap(),
            current
        );
        ui.inspect_command.set(Some(CommandId(921)));
        ui.event(RuntimeEvent::BackupInspected {
            id: CommandId(921),
            inspection,
        });
        let dialog = ui
            .window
            .dialogs()
            .item(0)
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        wait_for_dialog_open(&rig, &ui, &dialog);
        let restore = descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Restore and close OpenWave"))
            .expect("Restore response button");
        restore.emit_clicked();
        until(&rig, &ui, || ui.stopped.get());
        assert!(ui.shutdown_requested.get());
        assert!(ui.restore_command.get().is_none());
        assert_eq!(
            openwave_runtime::backup::capture_configuration(&root, 0)
                .unwrap()
                .files,
            target.files
        );
        let saved = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("openwave-before-restore-")
            })
            .unwrap();
        assert_eq!(
            openwave_runtime::backup::read_archive(&saved)
                .unwrap()
                .files,
            current.files
        );
        assert_eq!(rig.shutdown_attempts(), 1);
        ui.window.destroy();
    }

    #[test]
    fn backup_recovery_preview_localizes_damage_and_reports_saved_counts() {
        let preview = RecoveryPreview {
            damaged: vec!["sources.json", ".openwave-config-version.json"],
            after: openwave_core::backup::ConfigurationSummary {
                sources: 2,
                mixes: 3,
                scenes: 4,
                plugins: 5,
            },
            restores_soundboard: false,
        };
        let previous = i18n::current();
        i18n::set_language(UiLanguage::English);
        let english = backup_recovery_preview_text(&preview);
        i18n::set_language(UiLanguage::German);
        let german = backup_recovery_preview_text(&preview);
        i18n::set_language(previous);

        assert!(english.contains("Sources and effects (sources.json)"));
        assert!(english.contains("Configuration version (.openwave-config-version.json)"));
        assert!(english.contains("Sources 2 · Mixes 3\nScenes 4 · Plug-ins 5"));
        assert!(english.contains("Soundboard library and media stay in place"));
        assert!(german.contains("Quellen und Effekte (sources.json)"));
        assert!(german.contains("Konfigurationsversion (.openwave-config-version.json)"));
        assert!(german.contains("Quellen 2 · Mischungen 3\nSzenen 4 · Plug-ins 5"));
        assert!(german.contains("unveränderte Kopien"));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn damaged_backup_restore_dialog_preserves_original_until_confirmed() {
        use openwave_runtime::backup::capture_configuration;
        use std::fs;

        let (rig, ui) = fixture();
        let root = rig.paths().identity;
        let archive = root.join("recovery-target.json");
        let sources = root.join("sources.json");
        let mut target = capture_configuration(&root, 0).unwrap();
        target.files.insert(
            "sources.json".into(),
            Some(serde_json::json!({"player":{"kind":"app","name":"Player"}})),
        );
        fs::write(&archive, target.encode().unwrap()).unwrap();
        let damaged = b"{ invalid JSON \xff";
        fs::write(&sources, damaged).unwrap();
        let recoveries = || {
            fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("openwave-before-recovery-")
                })
                .collect::<Vec<_>>()
        };
        let open_preview = || {
            ui.request_backup_preview(archive.clone());
            until(&rig, &ui, || ui.window.dialogs().n_items() == 1);
            let dialog = ui
                .window
                .dialogs()
                .item(0)
                .unwrap()
                .downcast::<adw::AlertDialog>()
                .unwrap();
            wait_for_dialog_open(&rig, &ui, &dialog);
            dialog
        };

        let dialog = open_preview();
        assert_eq!(dialog.heading().as_deref(), Some("Recover configuration"));
        assert_eq!(dialog.default_response().as_deref(), Some("close"));
        assert!(dialog.body().contains("Sources and effects (sources.json)"));
        assert!(dialog.body().contains("Sources 1"));
        assert!(dialog.body().contains("exact copies"));
        descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Close"))
            .unwrap()
            .emit_clicked();
        until(&rig, &ui, || ui.window.dialogs().n_items() == 0);
        assert_eq!(fs::read(&sources).unwrap(), damaged);
        assert!(recoveries().is_empty());
        assert_eq!(rig.shutdown_attempts(), 0);

        let dialog = open_preview();
        descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Restore and close OpenWave"))
            .unwrap()
            .emit_clicked();
        until(&rig, &ui, || ui.stopped.get());
        assert_eq!(rig.shutdown_attempts(), 1);
        assert_eq!(capture_configuration(&root, 0).unwrap().files, target.files);
        let paths = recoveries();
        assert_eq!(paths.len(), 1);
        assert_eq!(fs::read(paths[0].join("sources.json")).unwrap(), damaged);
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn header_mixer_view_button_restores_the_last_compact_orientation() {
        let (rig, ui) = fixture();
        ui.activate();
        until(&rig, &ui, || ui.mixer_view_button.is_sensitive());
        let listening = rig.snapshot().desired.matrix.smart_switch().unwrap();
        assert_eq!(
            ui.mixer_view_button.tooltip_text().as_deref(),
            Some(tr("app-open-compact-mixer").as_str())
        );

        ui.mixer_view_button.emit_clicked();
        until(&rig, &ui, || {
            ui.latest.borrow().preferences.layout == MixerLayout::CompactVertical
        });
        assert_eq!(
            ui.mixer_view_button.tooltip_text().as_deref(),
            Some(tr("app-expand-mixer").as_str())
        );

        ui.submit_command(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                layout: Some(MixerLayout::CompactHorizontal),
                ..PreferencesEdit::default()
            },
        });
        until(&rig, &ui, || {
            ui.latest.borrow().preferences.layout == MixerLayout::CompactHorizontal
        });
        ui.mixer_view_button.emit_clicked();
        until(&rig, &ui, || {
            ui.latest.borrow().preferences.layout == MixerLayout::Matrix
        });
        ui.mixer_view_button.emit_clicked();
        until(&rig, &ui, || {
            ui.latest.borrow().preferences.layout == MixerLayout::CompactHorizontal
        });
        assert_eq!(
            rig.snapshot().desired.matrix.smart_switch().unwrap(),
            listening
        );
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn detached_compact_mixers_share_updates_and_keep_main_layout() {
        let (rig, ui) = fixture();
        let saved_vertical = CompactWindowPreferences {
            width: 540,
            height: 592,
            open: true,
        };
        ui.submit_command(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                compact_view: Some(CompactMixerView::AllChannels),
                compact_vertical_window: Some(saved_vertical),
                ..PreferencesEdit::default()
            },
        });
        let source = Source::new("Player".into(), SourceKind::App);
        let id = source.id.clone();
        ui.submit_command(AppCommand::AddSource { source });
        until(&rig, &ui, || {
            let snapshot = rig.snapshot();
            snapshot.preferences.compact_vertical_window == saved_vertical
                && snapshot.desired.sources.contains_key(&id)
        });

        ui.activate();
        until(&rig, &ui, || {
            ui.compact_mixer(MixerLayout::CompactVertical)
                .is_some_and(|view| view.window.is_mapped())
        });
        let listening = rig.snapshot().desired.matrix.smart_switch().unwrap();
        gtk::prelude::WidgetExt::activate_action(&ui.window, "win.compact-horizontal", None)
            .unwrap();
        let vertical = ui.compact_mixer(MixerLayout::CompactVertical).unwrap();
        let horizontal = ui.compact_mixer(MixerLayout::CompactHorizontal).unwrap();
        until(&rig, &ui, || horizontal.window.is_mapped());
        assert!(ui.window.is_visible());
        assert_eq!(vertical.window.default_size(), (540, 592));
        assert_eq!(rig.snapshot().preferences.layout, MixerLayout::Matrix);
        gtk::prelude::WidgetExt::activate_action(&ui.window, "win.compact-vertical", None).unwrap();
        assert_eq!(ui.compact_mixers.borrow().len(), 2);
        let fader_name = format!("compact-input-{id}");
        let vertical_scale = descendants::<gtk::Scale>(&vertical.window)
            .into_iter()
            .find(|scale| scale.widget_name() == fader_name)
            .unwrap();
        let horizontal_scale = descendants::<gtk::Scale>(&horizontal.window)
            .into_iter()
            .find(|scale| scale.widget_name() == fader_name)
            .unwrap();
        assert_eq!(vertical_scale.orientation(), gtk::Orientation::Horizontal);
        assert_eq!(horizontal_scale.orientation(), gtk::Orientation::Vertical);

        ui.window.close();
        assert!(!ui.window.is_visible());
        ui.host_changed(false);
        assert!(!ui.window.is_visible());
        vertical_scale.set_value(0.42);
        until(&rig, &ui, || {
            (rig.snapshot().desired.sources[&id].level - 0.42).abs() < 1e-6
                && (horizontal_scale.value() - 0.42).abs() < 1e-6
        });
        vertical.show_main.emit_clicked();
        assert!(ui.window.is_visible());
        vertical.window.close();
        until(&rig, &ui, || {
            !vertical.window.is_visible()
                && !rig.snapshot().preferences.compact_vertical_window.open
        });
        assert!(horizontal.window.is_visible());
        assert_eq!(rig.snapshot().preferences.layout, MixerLayout::Matrix);
        assert_eq!(
            rig.snapshot().desired.matrix.smart_switch().unwrap(),
            listening
        );

        ui.save_geometry(true);
        until(&rig, &ui, || {
            let snapshot = rig.snapshot();
            !snapshot.preferences.compact_vertical_window.open
                && snapshot.preferences.compact_horizontal_window.open
        });
        vertical.window.destroy();
        horizontal.window.destroy();
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn appearance_selector_applies_to_open_windows_and_persists_without_audio_changes() {
        let (rig, ui) = fixture();
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        ui.activate();
        until(&rig, &ui, || {
            ui.main_presented.get() && !ui.render_pending.get()
        });
        WidgetExt::activate_action(&ui.window, "win.compact-vertical", None).unwrap();
        let compact = ui.compact_mixer(MixerLayout::CompactVertical).unwrap();
        until(&rig, &ui, || compact.window.is_mapped());
        WidgetExt::activate_action(&ui.window, "win.settings", None).unwrap();
        let row = descendants::<adw::ComboRow>(&ui.sidebar.borrow().widget)
            .into_iter()
            .find(|row| row.widget_name() == "application-appearance")
            .expect("appearance preference row");
        until(&rig, &ui, || {
            row.is_mapped()
                && row.is_sensitive()
                && ui
                    .sidebar
                    .borrow()
                    .widget
                    .compute_bounds(&ui.window)
                    .is_some_and(|bounds| {
                        bounds.width() > 0.0
                            && bounds.x() >= 0.0
                            && bounds.x() + bounds.width() <= ui.window.width() as f32 + 1.0
                    })
        });
        assert!(row.grab_focus());
        assert_eq!(row.title(), tr("settings-appearance"));
        assert_eq!(row.selected(), 0);

        let before = rig.snapshot();
        assert_eq!(before.preferences.appearance, AppearancePreference::Dark);
        let style = ui.application.style_manager();
        let display_style = adw::StyleManager::for_display(&WidgetExt::display(&ui.window));
        assert_eq!(style.color_scheme(), adw::ColorScheme::ForceDark);
        assert!(display_style.is_dark());
        for (index, preference, scheme, dark, filename) in [
            (
                2,
                AppearancePreference::Light,
                adw::ColorScheme::ForceLight,
                Some(false),
                "appearance-light.png",
            ),
            (
                1,
                AppearancePreference::System,
                adw::ColorScheme::Default,
                None,
                "appearance-system.png",
            ),
            (
                0,
                AppearancePreference::Dark,
                adw::ColorScheme::ForceDark,
                Some(true),
                "appearance-dark.png",
            ),
        ] {
            row.set_selected(index);
            until(&rig, &ui, || {
                ui.latest.borrow().preferences.appearance == preference
                    && style.color_scheme() == scheme
                    && !ui.render_pending.get()
                    && dark.is_none_or(|dark| {
                        display_style.is_dark() == dark
                            && (ui.window.color().red() > 0.5) == dark
                            && (compact.window.color().red() > 0.5) == dark
                    })
            });
            assert_eq!(row.selected(), index);
            assert!(compact.window.is_mapped());
            let saved = std::fs::read(rig.paths().identity.join("ui-state.json")).unwrap();
            let preferences = Preferences::from_value(serde_json::from_slice(&saved).unwrap());
            assert_eq!(preferences.unwrap().appearance, preference);
            save_screenshot(&ui.window, filename);
        }
        let after = rig.snapshot();
        assert!(Arc::ptr_eq(&before.desired, &after.desired));
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.lifecycle, Lifecycle::Running);
        assert_eq!(rig.shutdown_attempts(), 0);
        compact.window.destroy();
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn language_selector_rebuilds_english_german_english_without_restarting_runtime() {
        let (rig, ui) = fixture();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        // Inspect settled layout rather than an intermediate split reveal frame.
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        ui.activate();
        until(&rig, &ui, || {
            ui.main_presented.get() && !ui.render_pending.get()
        });
        // Establish an explicit preference, independent of the test host's locale.
        ui.submit_command(AppCommand::SetPreferences {
            changes: PreferencesEdit {
                language: Some(LanguagePreference::English),
                ..PreferencesEdit::default()
            },
        });
        until(&rig, &ui, || {
            ui.latest.borrow().preferences.language == LanguagePreference::English
                && !ui.render_pending.get()
        });
        WidgetExt::activate_action(&ui.window, "win.settings", None).unwrap();
        until(&rig, &ui, || ui.sidebar.borrow().widget.is_mapped());
        let before = rig.snapshot();
        let desired = before.desired.clone();
        let language_row = || {
            descendants::<adw::ComboRow>(&ui.sidebar.borrow().widget)
                .into_iter()
                .find(|row| row.widget_name() == "application-language")
                .expect("language preference row")
        };
        assert_eq!(language_row().title(), "Language");
        for (index, preference, title, scenes, layout) in [
            (
                2,
                LanguagePreference::German,
                "Sprache",
                "Szenen",
                "+ Kanal erstellen",
            ),
            (
                1,
                LanguagePreference::English,
                "Language",
                "Scenes",
                "+ Create channel",
            ),
        ] {
            let old = ui.matrix.borrow().widget.downgrade();
            let row = language_row();
            assert!(row.grab_focus());
            until(&rig, &ui, || {
                ui.sidebar.borrow().language_has_focus()
                    && ui.sidebar.borrow().widget.vadjustment().value() > 0.0
            });
            row.set_selected(index);
            drop(row);
            until(&rig, &ui, || {
                ui.latest.borrow().preferences.language == preference
                    && language_row().title() == title
                    && !ui.render_pending.get()
                    && ui.sidebar.borrow().language_has_focus()
                    && ui.sidebar.borrow().widget.vadjustment().value() > 0.0
            });
            assert!(
                old.upgrade().is_none(),
                "old view callbacks must be released"
            );
            assert_eq!(language_row().selected(), index);
            assert_eq!(ui.scene_button.label().as_deref(), Some(scenes));
            let (add_mix, automatic, no_sources) = if preference == LanguagePreference::German {
                (
                    "+ Mischung hinzufügen",
                    "Automatisch",
                    "Keine Quellen zugewiesen",
                )
            } else {
                ("+ Add Mix", "Automatic", "No sources routed")
            };
            for (class, expected) in [
                ("openwave-add-source", layout),
                ("openwave-add-mix", add_mix),
            ] {
                let button = descendants::<gtk::Button>(&ui.matrix.borrow().widget)
                    .into_iter()
                    .find(|button| button.is_mapped() && button.has_css_class(class))
                    .expect("visible matrix add control");
                assert_eq!(button.label().as_deref(), Some(expected));
            }
            let output = descendants::<gtk::DropDown>(&ui.matrix.borrow().widget)
                .into_iter()
                .find(|dropdown| dropdown.widget_name() == "listening-output")
                .unwrap();
            assert_eq!(
                output
                    .selected_item()
                    .unwrap()
                    .downcast::<gtk::StringObject>()
                    .unwrap()
                    .string(),
                automatic
            );
            assert!(
                descendants::<gtk::Label>(&ui.matrix.borrow().widget)
                    .iter()
                    .any(|label| label.is_mapped() && label.text() == no_sources)
            );
            for row in descendants::<adw::ActionRow>(&ui.sidebar.borrow().widget)
                .into_iter()
                .filter(|row| row.is_mapped())
            {
                let bounds = row
                    .compute_bounds(&ui.window)
                    .expect("mapped sidebar row bounds");
                assert!(
                    bounds.x() >= 0.0
                        && bounds.x() + bounds.width() <= ui.window.width() as f32 + 1.0,
                    "sidebar row {} exceeds window: x={}, width={}, window={}, sidebar={}",
                    row.title(),
                    bounds.x(),
                    bounds.width(),
                    ui.window.width(),
                    ui.sidebar.borrow().widget.width()
                );
            }
            let after = rig.snapshot();
            assert!(Arc::ptr_eq(&desired, &after.desired));
            assert_eq!(after.captures, before.captures);
            assert_eq!(after.lifecycle, Lifecycle::Running);
            assert_eq!(after.revision, before.revision);
            assert_eq!(rig.shutdown_attempts(), 0);
            assert!(ui.window.visible_dialog().is_none());
            save_screenshot(
                &ui.window,
                &format!("language-{}.png", i18n::current().tag()),
            );
        }
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn reload_interface_replaces_views_without_commands() {
        let (rig, ui) = fixture();
        ui.activate();
        until(&rig, &ui, || ui.main_presented.get());
        until(&rig, &ui, || !ui.render_pending.get());
        let before = rig.snapshot();
        // A coalesced calibration-end snapshot must retire the old dialog even
        // when reload has already reset its cached calibration to None.
        let calibration_dialog = adw::AlertDialog::new(Some("Calibration fixture"), None);
        calibration_dialog.present(Some(&ui.window));
        *ui.calibration_dialog.borrow_mut() = Some(calibration_dialog);
        until(&rig, &ui, || ui.window.dialogs().n_items() == 1);
        let calibration_generation = ui.calibration_generation.get();
        let old: Vec<_> = [
            ui.matrix.borrow().widget.clone().upcast::<gtk::Widget>(),
            ui.sidebar.borrow().widget.clone().upcast(),
        ]
        .iter()
        .flat_map(descendants::<gtk::Widget>)
        .map(|widget| widget.downgrade())
        .collect();
        WidgetExt::activate_action(&ui.window, "win.reload-interface", None).unwrap();
        until(&rig, &ui, || !ui.render_pending.get());
        assert_eq!(
            ui.split.content(),
            Some(ui.matrix.borrow().widget.clone().upcast())
        );
        assert_eq!(
            ui.split.sidebar(),
            Some(ui.sidebar.borrow().widget.clone().upcast())
        );
        assert_eq!(ui.rendered_revision.get(), Some(before.revision));
        // Finalized widgets take every signal closure, so no old control can double-submit.
        assert!(old.iter().all(|widget| widget.upgrade().is_none()));
        // Rebuilding renders the snapshot under the new views' guards and submits nothing.
        assert_eq!(rig.snapshot().revision, before.revision);
        assert!(ui.window.visible_dialog().is_none());
        assert!(ui.calibration_dialog.borrow().is_none());
        assert!(ui.calibration_generation.get() > calibration_generation);
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn open_removal_dialog_reports_immediate_prepare_conflict() {
        let (rig, ui) = fixture();
        ui.application.activate_action("uninstall", None);
        let dialog = ui.uninstall.borrow().as_ref().unwrap().clone();
        assert!(!dialog.is_closed() && !dialog.is_busy());
        let identity = ui.paths.identity.to_string_lossy().to_string().to_variant();
        ui.application
            .activate_action("prepare-uninstall", Some(&identity));
        let state = ui
            .application
            .action_state("prepare-uninstall")
            .unwrap()
            .get::<String>()
            .unwrap();
        assert!(
            state.starts_with("error:"),
            "public caller needs an immediate conflict, got {state}"
        );
        assert!(!ui.shutdown_requested.get());
        assert_eq!(
            rig.shutdown_attempts(),
            0,
            "read-only confirmation must not freeze the runtime"
        );
        assert!(dialog.window.is_visible());
        dialog.window.close();
        until(&rig, &ui, || dialog.is_closed());
        // Cancellation resolves the conflict; the same public request can then finish.
        ui.application
            .activate_action("prepare-uninstall", Some(&identity));
        until(&rig, &ui, || ui.stopped.get());
        assert_eq!(rig.shutdown_attempts(), 1);
        until(&rig, &ui, || {
            ui.inspection_workers
                .borrow()
                .iter()
                .all(JoinHandle::is_finished)
        });
        for worker in ui.inspection_workers.borrow_mut().drain(..) {
            worker.join().expect("read-only inspection worker");
        }
        ui.window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn close_retries_failed_shutdown_with_active_tray_host() {
        let (rig, ui) = fixture();
        let bus = ui
            .application
            .dbus_connection()
            .expect("private session bus");
        let xml = gio::DBusNodeInfo::for_xml(
            r#"<node>
            <interface name="org.kde.StatusNotifierWatcher">
                <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
                <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
                <property name="ProtocolVersion" type="i" access="read"/>
            </interface>
        </node>"#,
        )
        .unwrap();
        let interface = xml
            .lookup_interface("org.kde.StatusNotifierWatcher")
            .unwrap();
        let registration = bus
            .register_object("/StatusNotifierWatcher", &interface)
            .method_call(|_, _, _, _, method, parameters, invocation| {
                if method == "RegisterStatusNotifierItem" && parameters.get::<(String,)>().is_some()
                {
                    invocation.return_value(None);
                } else {
                    invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "Unexpected fixture request",
                    );
                }
            })
            .property(|_, _, _, _, name| match name {
                "IsStatusNotifierHostRegistered" => true.to_variant(),
                "ProtocolVersion" => 0_i32.to_variant(),
                _ => unreachable!("declared watcher properties only"),
            })
            .build()
            .unwrap();
        let owner = gio::bus_own_name_on_connection(
            &bus,
            "org.kde.StatusNotifierWatcher",
            gio::BusNameOwnerFlags::DO_NOT_QUEUE,
            |_, _| {},
            |_, _| {},
        );
        until(&rig, &ui, || ui.tray_active());
        assert_eq!(ui.latest.borrow().setup_phase, SetupPhase::Ready);
        rig.fail_first_shutdown();
        ui.request_quit();
        until(&rig, &ui, || {
            rig.shutdown_attempts() == 1
                && !ui.shutdown_requested.get()
                && ui.window.visible_dialog().is_some()
        });
        assert!(!ui.stopped.get());
        until(&rig, &ui, || {
            if let Some(error) = ui.window.visible_dialog() {
                error.close();
                false
            } else {
                true
            }
        });
        assert!(!matches!(
            rig.snapshot().lifecycle,
            Lifecycle::Starting | Lifecycle::Running
        ));
        assert!(
            ui.tray_active(),
            "the tray host must remain present across the failure"
        );
        ui.window.close();
        until(&rig, &ui, || ui.stopped.get());
        assert_eq!(
            rig.shutdown_attempts(),
            2,
            "Close must retry rather than hide frozen ownership"
        );
        ui.window.destroy();
        gio::bus_unown_name(owner);
        bus.unregister_object(registration).unwrap();
    }
}

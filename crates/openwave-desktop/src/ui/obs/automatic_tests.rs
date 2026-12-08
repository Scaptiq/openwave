use super::*;
use openwave_core::obs_backup::{MonitorType, ObsAudioArchive, ObsAudioInput, SCHEMA};
use std::path::PathBuf;

fn archive() -> ObsAudioArchive {
    ObsAudioArchive {
        schema: SCHEMA,
        created_unix_seconds: 1,
        obs_version: "33.0".into(),
        websocket_version: "5.7".into(),
        platform: "arch".into(),
        scene_collection: "Private GTK fixture".into(),
        inputs: vec![ObsAudioInput {
            name: "Private GTK media source".into(),
            uuid: None,
            kind: "ffmpeg_source".into(),
            muted: false,
            volume_mul: 0.5,
            tracks: [true, false, false, false, false, false],
            balance: 0.5,
            sync_offset_ms: 0,
            monitor_type: MonitorType::None,
            device: None,
        }],
    }
}
fn preview() -> Arc<RestorePreview> {
    let archive = Arc::new(archive());
    Arc::new(RestorePreview {
        inputs: vec![obs::audio::RestoreInput {
            name: archive.inputs[0].name.clone(),
            current_name: Some(archive.inputs[0].name.clone()),
            devices: Vec::new(),
            suggested_device: None,
            issue: None,
        }],
        before: (*archive).clone(),
        archive,
    })
}
fn entry(id: &str) -> Entry {
    Entry {
        id: id.into(),
        path: PathBuf::from(format!("/private/obs-auto-{id}.json")),
        created_unix_seconds: 1,
        reason: Reason::Changed,
        app_version: "1.0.0".into(),
        scene_collection: "Private GTK fixture".into(),
        input_count: 2,
    }
}

#[test]
#[ignore = "requires the isolated installed GTK test runner"]
fn automatic_preferences_require_keyring_ack_and_history_never_completes_manual_work() {
    adw::init().unwrap();
    crate::i18n::set_language(openwave_core::model::UiLanguage::English);
    let parent = adw::Window::new();
    let workers = Rc::new(RefCell::new(Vec::new()));
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let observed = submitted.clone();
    let preferences = ObsPreferences::default();
    let view = ObsWindow::new_configured(
        &parent,
        Mixes::new(),
        workers.clone(),
        preferences,
        Rc::new(move |command| match command {
            AppCommand::SetPreferences { changes } => {
                observed.borrow_mut().push(changes.obs.unwrap())
            }
            _ => panic!("OBS settings only submit preferences"),
        }),
    );
    assert!(workers.borrow().is_empty());
    assert!(submitted.borrow().is_empty());
    view.auto_connect.set_active(true);
    view.set_preferences(&preferences);
    assert!(
        view.auto_connect.is_active(),
        "an unchanged render preserves the pending opt-in"
    );
    assert!(
        submitted.borrow().is_empty(),
        "the opt-in must not persist before secure storage succeeds"
    );
    view.auto_start();
    assert!(
        workers.borrow().is_empty(),
        "an unacknowledged opt-in cannot initiate startup lookup"
    );
    view.event(Event::CredentialsSaved { port: 4455 });
    assert!(
        submitted.borrow().is_empty(),
        "a late or unrelated save cannot acknowledge this session"
    );
    view.session_port.set(Some(4455));
    view.event(Event::CredentialsSaved { port: 4456 });
    assert!(submitted.borrow().is_empty());
    view.event(Event::CredentialsSaved { port: 4455 });
    assert_eq!(
        &*submitted.borrow(),
        &[ObsPreferences {
            auto_connect: true,
            ..preferences
        }]
    );
    view.event(Event::CredentialsSaved { port: 4455 });
    assert_eq!(
        submitted.borrow().len(),
        1,
        "duplicate acknowledgements are idempotent"
    );
    view.event(Event::CredentialSaveFailed(OperationError::unavailable(
        "Private keyring unavailable",
    )));
    assert!(!view.auto_connect.is_active());
    assert!(!view.preferences.get().auto_connect);
    assert_eq!(submitted.borrow().len(), 2);
    assert!(!submitted.borrow()[1].auto_connect);
    submitted.borrow_mut().clear();

    let rendered = ObsPreferences {
        port: 4457,
        auto_connect: true,
        automatic_backups: false,
    };
    view.set_preferences(&rendered);
    assert_eq!(view.port.value() as u16, 4457);
    assert!(view.auto_connect.is_active());
    assert!(!view.automatic_backups.is_active());
    assert!(
        submitted.borrow().is_empty(),
        "rendering persisted preferences must not submit changes"
    );
    view.port.set_value(4458.0);
    assert_eq!(submitted.borrow().len(), 1);
    assert_eq!(submitted.borrow()[0].port, 4458);
    assert!(
        !submitted.borrow()[0].auto_connect,
        "another port requires its own acknowledged credential"
    );
    assert!(!view.auto_connect.is_active());
    view.automatic_backups.set_active(true);
    assert_eq!(submitted.borrow().len(), 2);
    assert!(submitted.borrow()[1].automatic_backups);

    view.event(Event::Connected(archive()));
    view.event(Event::History(vec![entry("one")]));
    assert_eq!(view.history.selected(), 0);
    assert!(
        !view.history_preview.is_sensitive(),
        "an archive is never implicitly selected"
    );
    view.history.set_selected(1);
    assert!(view.history_preview.is_sensitive());
    view.event(Event::History(vec![entry("two"), entry("one")]));
    assert_eq!(view.history.selected(), 2);
    assert_eq!(
        view.selected_history().unwrap().id,
        "one",
        "history refresh retains the selected archive identity"
    );

    view.busy.set(true);
    view.status.set_label("Manual export is still pending");
    view.event(Event::History(vec![
        entry("three"),
        entry("two"),
        entry("one"),
    ]));
    view.event(Event::AutomaticFailed(OperationError::unavailable(
        "Private history failed",
    )));
    view.event(Event::SnapshotSaved);
    assert!(
        view.busy.get(),
        "automatic results cannot complete another queued operation"
    );
    assert_eq!(view.status.text(), "Manual export is still pending");
    view.snapshot_pending.set(true);
    view.event(Event::SnapshotSaved);
    assert!(
        !view.busy.get(),
        "explicit snapshots have their own completion"
    );

    view.event(Event::Preview(preview()));
    assert!(view.restore.is_sensitive());
    view.snapshot_pending.set(true);
    view.busy.set(true);
    let manual_result = view.status.text().to_string();
    view.event(Event::OperationFailed(OperationError::unavailable(
        "Private snapshot failed",
    )));
    assert!(!view.busy.get());
    assert!(
        view.preview.borrow().is_none(),
        "snapshot errors invalidate the worker's old preview"
    );
    assert!(view.preview_box.first_child().is_none());
    assert!(!view.restore.is_sensitive());
    assert!(
        view.connected.get(),
        "a local snapshot error does not imply a disconnected session"
    );
    assert_eq!(
        view.status.text(),
        manual_result,
        "snapshot errors keep the main result and use the separate history status"
    );

    view.event(Event::Preview(preview()));
    assert!(view.preview.borrow().is_some());
    view.event(Event::Waiting(OperationError::unavailable(
        "Private server closed",
    )));
    assert!(!view.connected.get());
    assert!(view.preview.borrow().is_none());
    assert!(!view.restore.is_sensitive() && !view.export.is_sensitive());
    assert_eq!(view.status.text(), tr("obs-reconnecting"));
    view.event(Event::Disconnected);
    assert_eq!(view.status.text(), tr("obs-disconnected"));
    assert!(
        workers.borrow().is_empty(),
        "rendering and simulated events never initiate any worker"
    );
    view.window.destroy();
    parent.destroy();

    if let Some(directory) = std::env::var_os("OPENWAVE_TEST_SCREENSHOT_DIR") {
        let directory = PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        for language in [
            openwave_core::model::UiLanguage::English,
            openwave_core::model::UiLanguage::German,
        ] {
            crate::i18n::set_language(language);
            let parent = adw::Window::new();
            let view = ObsWindow::new_configured(
                &parent,
                Mixes::new(),
                workers.clone(),
                ObsPreferences {
                    auto_connect: true,
                    ..ObsPreferences::default()
                },
                Rc::new(|_| {}),
            );
            view.window.set_default_size(700, 900);
            view.event(Event::Connected(archive()));
            view.event(Event::History(vec![entry("shown")]));
            view.history.set_selected(1);
            view.automatic_status.set_label(&tr("obs-history-saved"));
            view.window.present();
            capture_test_window(
                &view.window,
                &directory.join(format!("obs-automatic-{}.png", language.tag())),
            );
            assert!(workers.borrow().is_empty());
            view.window.destroy();
            parent.destroy();
        }
        crate::i18n::set_language(openwave_core::model::UiLanguage::English);
    }
}

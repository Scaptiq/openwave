//! Actual GTK → owned worker → OBS acceptance. The native file chooser itself
//! is outside this test; Export/Inspect use its exact completion commands.
use super::*;
use openwave_core::{
    model::{Mix, MixId, UiLanguage},
    obs_backup::{ObsAudioArchive, ObsAudioInput},
};
use openwave_runtime::obs::{
    audio,
    client::{ObsClient, ObsRequest},
};
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn private_connection() -> (ObsClient, u16, String, String, PathBuf) {
    assert!(
        std::env::var("OPENWAVE_OBS_DISPOSABLE").as_deref() == Ok("1")
            && std::env::var("HOME").as_deref() == Ok("/work/home")
            && std::env::var("XDG_CONFIG_HOME").as_deref() == Ok("/work/config")
            && std::env::var("XDG_STATE_HOME").as_deref() == Ok("/work/state")
            && std::env::var("XDG_RUNTIME_DIR").as_deref() == Ok("/work/run")
            && std::env::var("PULSE_SERVER").as_deref() == Ok("unix:/work/run/pulse/native")
            && !Path::new("/dev/snd").exists()
            && !Path::new("/dev/bus/usb").exists(),
        "live OBS GTK test requires packaging/smoke-obs.sh's disposable sandbox"
    );
    let collection = std::env::var("OPENWAVE_OBS_COLLECTION").expect("private collection name");
    assert!(collection.starts_with("OpenWave OBS Smoke "));
    assert_eq!(
        fs::read_to_string("/work/disposable-proof")
            .expect("private collection proof")
            .trim(),
        collection
    );
    let port = std::env::var("OPENWAVE_OBS_PORT")
        .expect("private port")
        .parse::<u16>()
        .expect("valid private port");
    assert_ne!(port, 0);
    let password = std::env::var("OPENWAVE_OBS_PASSWORD").expect("private authentication");
    assert!(
        !password.is_empty(),
        "the private OBS server requires authentication"
    );
    let mut client = ObsClient::connect(port, &password, Arc::new(AtomicBool::new(false)))
        .expect("read-only private OBS connection");
    let identity = client
        .request("GetSceneCollectionList", json!({}))
        .expect("read-only collection identity");
    assert_eq!(identity["currentSceneCollectionName"], collection);
    let evidence = Path::new("/work/evidence")
        .canonicalize()
        .expect("private evidence directory");
    assert_eq!(evidence, Path::new("/work/evidence"));
    // Nothing above changes OBS. Mutations below require every namespace,
    // configuration and live-collection proof to have succeeded.
    (client, port, password, collection, evidence)
}

fn wait(view: &ObsWindow, phase: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        if condition() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "live OBS GTK {phase} deadline: connected={}, busy={}, status={}",
            view.connected.get(),
            view.busy.get(),
            view.status.text()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn same_input(saved: &ObsAudioInput, current: &ObsAudioInput) -> bool {
    saved.name == current.name
        && saved.uuid == current.uuid
        && saved.kind == current.kind
        && saved.muted == current.muted
        && saved.volume_mul as f32 == current.volume_mul as f32
        && saved.balance as f32 == current.balance as f32
        && saved.tracks == current.tracks
        && saved.sync_offset_ms == current.sync_offset_ms
        && saved.monitor_type == current.monitor_type
        && saved.device.as_ref().map(|device| &device.value)
            == current.device.as_ref().map(|device| &device.value)
}

fn same_audio(saved: &ObsAudioArchive, current: &ObsAudioArchive) -> bool {
    saved.scene_collection == current.scene_collection
        && saved.inputs.len() == current.inputs.len()
        && saved.inputs.iter().all(|saved| {
            current
                .inputs
                .iter()
                .find(|current| current.name == saved.name)
                .is_some_and(|current| same_input(saved, current))
        })
}

fn recovery_files(directory: &Path) -> BTreeSet<PathBuf> {
    match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(|entry| {
                let entry = entry.expect("private recovery entry");
                if !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("before-restore-")
                {
                    return None;
                }
                assert!(entry.file_type().unwrap().is_file());
                Some(entry.path())
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(error) => panic!("private recovery inventory: {error}"),
    }
}

struct Windows {
    view: Rc<ObsWindow>,
    parent: adw::Window,
    workers: Rc<RefCell<Vec<JoinHandle<()>>>>,
}
impl Drop for Windows {
    fn drop(&mut self) {
        // Panic cleanup also retains ownership: the private launcher must never
        // inherit an unjoined connection worker from this GTK test.
        self.view.shutdown();
        for worker in self.workers.borrow_mut().drain(..) {
            let _ = worker.join();
        }
        self.view.window.destroy();
        self.parent.destroy();
    }
}

#[test]
#[ignore = "requires packaging/smoke-obs.sh actual disposable OBS"]
fn live_obs_connection_export_preview_and_confirmed_restore() {
    let (mut probe, port, password, collection, evidence) = private_connection();
    adw::init().expect("private GTK display");
    crate::logging::init();
    crate::i18n::set_language(UiLanguage::English);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    gtk::Settings::default()
        .unwrap()
        .set_gtk_enable_animations(false);
    let mut mix = Mix::new("OBS private GTK mix".into());
    mix.id = MixId::new("obsfixture").unwrap();
    mix.sink = "openwave_obsfixture_mix".into();
    let mixes: Mixes = [(mix.id.clone(), mix)].into_iter().collect();
    let parent = adw::Window::builder()
        .title("OpenWave private GTK fixture")
        .default_width(820)
        .default_height(480)
        .build();
    parent.present();
    let workers = Rc::new(RefCell::new(Vec::new()));
    let private_keyring = std::env::var("OPENWAVE_OBS_PRIVATE_KEYRING").as_deref() == Ok("1");
    let submitted_preferences = Rc::new(RefCell::new(Vec::new()));
    let observed_preferences = submitted_preferences.clone();
    let view = ObsWindow::new_configured(
        &parent,
        mixes.clone(),
        workers.clone(),
        ObsPreferences {
            port,
            auto_connect: false,
            automatic_backups: true,
        },
        Rc::new(move |command| match command {
            AppCommand::SetPreferences { changes } => {
                observed_preferences.borrow_mut().push(changes.obs.unwrap())
            }
            _ => panic!("OBS settings only submit preferences"),
        }),
    );
    let windows = Windows {
        view: view.clone(),
        parent,
        workers: workers.clone(),
    };
    assert!(
        workers.borrow().is_empty(),
        "opening OBS settings must not connect"
    );
    assert!(!view.export.is_sensitive() && !view.restore.is_sensitive());
    view.window.present();
    wait(&view, "window mapping", || view.window.is_mapped());
    view.port.set_value(port.into());
    if private_keyring {
        view.auto_connect.set_active(true);
        assert!(
            submitted_preferences.borrow().is_empty(),
            "startup opt-in waits for secure persistence"
        );
    }
    view.password.set_text(&password);
    view.connect.emit_clicked();
    assert!(
        view.password.text().is_empty(),
        "the password is cleared after submission"
    );
    wait(&view, "authenticated connection", || {
        view.connected.get() && !view.busy.get()
    });
    assert_eq!(
        workers.borrow().len(),
        1,
        "the caller owns the session worker"
    );
    assert!(view.export.is_sensitive() && view.inspect.is_sensitive());
    assert!(!view.status.text().contains(&password));
    assert!(view.status.text().contains(&collection));
    if private_keyring {
        wait(&view, "verified keyring acknowledgement", || {
            submitted_preferences
                .borrow()
                .iter()
                .any(|preferences| preferences.auto_connect)
        });
        assert!(view.preferences.get().auto_connect);
        assert!(view.auto_connect.is_active());
    } else {
        assert!(
            submitted_preferences.borrow().is_empty(),
            "manual connection never persists a credential opt-in"
        );
    }
    wait(&view, "connected automatic archive", || {
        !view.history_entries.borrow().is_empty()
    });
    let connected_history = view.history_entries.borrow()[0].clone();
    assert_eq!(connected_history.reason, Reason::Connected);
    assert_eq!(connected_history.scene_collection, collection);
    assert_eq!(
        fs::metadata(&connected_history.path).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(
        view.history.selected(),
        0,
        "history requires an explicit selection"
    );
    assert!(!view.history_preview.is_sensitive());

    let export = evidence.join("gtk-audio-backup.json");
    assert!(!export.exists(), "fresh private evidence filename");
    view.send(
        Command::Export {
            destination: export.clone(),
            mixes: mixes.clone(),
        },
        &tr("obs-exporting"),
    );
    wait(&view, "export", || !view.busy.get() && export.is_file());
    let saved = audio::read_archive(&export).expect("actual GTK worker archive");
    assert_eq!(saved.scene_collection, collection);
    assert!(
        !saved.inputs.is_empty(),
        "the driver must leave audio sources for GTK acceptance"
    );
    assert_eq!(fs::metadata(&export).unwrap().mode() & 0o777, 0o600);
    let target = saved.inputs.first().unwrap().clone();
    let export_status = view.status.text().to_string();
    probe
        .request(
            "SetInputMute",
            json!({"inputName":target.name,"inputMuted":!target.muted}),
        )
        .expect("mutate only the proven private fixture after export");
    let mutated = audio::capture(&mut probe).expect("actual changed OBS state");
    assert_eq!(
        mutated
            .inputs
            .iter()
            .find(|input| input.name == target.name)
            .unwrap()
            .muted,
        !target.muted
    );
    wait(&view, "debounced external audio snapshot", || {
        view.history_entries
            .borrow()
            .iter()
            .any(|entry| entry.id != connected_history.id)
    });
    assert_eq!(
        view.status.text(),
        export_status,
        "automatic history must retain the manual export result"
    );
    assert!(!view.busy.get());
    let changed_history = view
        .history_entries
        .borrow()
        .iter()
        .find(|entry| entry.id != connected_history.id)
        .unwrap()
        .clone();
    assert_eq!(changed_history.reason, Reason::Changed);
    assert!(same_audio(
        &mutated,
        &audio::read_archive(&changed_history.path).unwrap()
    ));
    let connected_index = view
        .history_entries
        .borrow()
        .iter()
        .position(|entry| entry.id == connected_history.id)
        .unwrap();
    view.history.set_selected(connected_index as u32 + 1);
    assert!(view.history_preview.is_sensitive());
    view.history_preview.emit_clicked();
    wait(&view, "selected automatic history preview", || {
        !view.busy.get() && view.preview.borrow().is_some()
    });
    assert!(same_audio(
        &saved,
        &view.preview.borrow().as_ref().unwrap().archive
    ));
    assert!(
        view.mappings().is_some(),
        "available device IDs are resolved for history previews"
    );
    assert!(
        same_audio(&mutated, &audio::capture(&mut probe).unwrap()),
        "history preview never mutates OBS"
    );
    let recovery_directory = Path::new("/work/state/openwave/obs-backups");
    let previous_recovery = recovery_files(recovery_directory);
    view.send(
        Command::Inspect {
            archive: export,
            mixes: mixes.clone(),
        },
        &tr("obs-inspecting"),
    );
    wait(&view, "preview", || {
        !view.busy.get() && view.preview.borrow().is_some()
    });
    assert!(
        same_audio(&mutated, &audio::capture(&mut probe).unwrap()),
        "preview does not change OBS"
    );
    assert!(
        view.preview
            .borrow()
            .as_ref()
            .unwrap()
            .inputs
            .iter()
            .all(|input| input.issue.is_none()),
        "existing sources should have a restorable preview"
    );
    for (name, (values, row)) in view.devices.borrow().iter() {
        let value = values
            .get(row.selected() as usize)
            .and_then(Option::as_ref)
            .expect("only an exact available saved device is preselected");
        let expected = saved
            .inputs
            .iter()
            .find(|input| &input.name == name)
            .and_then(|input| input.device.as_ref())
            .unwrap();
        assert_eq!(value, &expected.value);
    }
    assert!(view.restore.is_sensitive());
    assert_eq!(
        recovery_files(recovery_directory),
        previous_recovery,
        "preview does not create or remove before-images"
    );
    view.restore.emit_clicked();
    wait(&view, "confirmation", || {
        view.window.visible_dialog().is_some()
    });
    let dialog = view
        .window
        .visible_dialog()
        .unwrap()
        .downcast::<adw::AlertDialog>()
        .unwrap();
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    assert!(
        same_audio(&mutated, &audio::capture(&mut probe).unwrap()),
        "opening confirmation does not restore OBS"
    );
    dialog.emit_by_name::<()>("response", &[&"restore"]);
    dialog.close();
    wait(&view, "verified restoration", || {
        !view.busy.get()
            && view.preview.borrow().is_none()
            && view.status.text().contains(&tr("obs-restored"))
    });
    assert!(
        view.connected.get(),
        "successful restoration keeps the owned session available"
    );
    assert!(
        !view.restore.is_sensitive(),
        "a completed preview cannot be reused"
    );
    let restored = audio::capture(&mut probe).expect("actual post-restore readback");
    assert!(
        same_audio(&saved, &restored),
        "the actual GTK-confirmed restoration must match every archived audio field"
    );
    let current_recovery = recovery_files(recovery_directory);
    let created: Vec<_> = current_recovery.difference(&previous_recovery).collect();
    assert_eq!(
        created.len(),
        1,
        "exactly one private before-image per restore"
    );
    let beforeimage = created[0];
    assert_eq!(
        fs::metadata(recovery_directory).unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::metadata(beforeimage).unwrap().mode() & 0o777, 0o600);
    assert!(
        same_audio(&mutated, &audio::read_archive(beforeimage).unwrap()),
        "the before-image contains the actual changed state"
    );
    assert!(view.status.text().contains(beforeimage.to_str().unwrap()));
    assert!(!view.status.text().contains(&password));
    assert_eq!(
        *view.mixes.borrow(),
        mixes,
        "OBS operations never rewrite OpenWave mix definitions"
    );
    // A private automatic snapshot may deduplicate; its explicit completion
    // still has to release only this manual operation's busy state.
    view.snapshot.emit_clicked();
    wait(&view, "explicit automatic snapshot completion", || {
        !view.busy.get() && !view.snapshot_pending.get()
    });
    let connected_index = view
        .history_entries
        .borrow()
        .iter()
        .position(|entry| entry.id == connected_history.id)
        .unwrap();
    view.history.set_selected(connected_index as u32 + 1);
    view.history_preview.emit_clicked();
    wait(&view, "preview before disconnect", || {
        !view.busy.get() && view.preview.borrow().is_some()
    });
    view.disconnect.emit_clicked();
    wait(&view, "session shutdown", || {
        !view.connected.get() && workers.borrow().iter().all(JoinHandle::is_finished)
    });
    for worker in workers.borrow_mut().drain(..) {
        worker
            .join()
            .expect("owned OBS worker completed without panic");
    }
    assert!(workers.borrow().is_empty());
    assert!(
        view.preview.borrow().is_none(),
        "disconnect invalidates any retained restore preview"
    );
    assert!(!view.restore.is_sensitive() && !view.export.is_sensitive());
    assert_eq!(*view.mixes.borrow(), mixes);
    if private_keyring {
        let persisted = *submitted_preferences
            .borrow()
            .iter()
            .rev()
            .find(|preferences| preferences.auto_connect)
            .expect("acknowledged private startup preference");
        assert_eq!(persisted.port, port);
        let startup_parent = adw::Window::new();
        let startup_workers = Rc::new(RefCell::new(Vec::new()));
        let startup_view = ObsWindow::new_configured(
            &startup_parent,
            mixes.clone(),
            startup_workers.clone(),
            persisted,
            Rc::new(|_| {}),
        );
        let startup_windows = Windows {
            view: startup_view.clone(),
            parent: startup_parent,
            workers: startup_workers.clone(),
        };
        assert!(startup_view.password.text().is_empty());
        assert!(!startup_view.window.is_visible());
        startup_view.auto_start();
        startup_view.auto_start();
        wait(
            &startup_view,
            "saved keyring startup connection and history",
            || {
                startup_view.connected.get()
                    && !startup_view.busy.get()
                    && !startup_view.history_entries.borrow().is_empty()
            },
        );
        assert_eq!(
            startup_workers.borrow().len(),
            1,
            "startup runs once per application lifecycle"
        );
        assert!(
            !startup_view.window.is_visible(),
            "background startup never presents the settings window"
        );
        assert!(startup_view.password.text().is_empty());
        assert!(!startup_view.status.text().contains(&password));
        assert!(
            same_audio(&saved, &audio::capture(&mut probe).unwrap()),
            "startup is read-only"
        );
        startup_view.shutdown();
        wait(&startup_view, "saved startup session joined", || {
            !startup_view.connected.get()
                && startup_workers.borrow().iter().all(JoinHandle::is_finished)
        });
        drop(startup_windows);
        fs::write(evidence.join("gtk-keyring-startup-result.txt"), "PASS: explicit UI opt-in acknowledged only after native private keyring persistence; a fresh hidden GTK view connected once with the saved credential and loaded automatic history without changing OBS.\n").unwrap();
    }
    fs::write(
        evidence.join("gtk-result.txt"),
        "PASS: actual OBS GTK connect, automatic connected/change snapshots, explicit history selection and device mapping, owned worker export/preview, explicit native confirmation, verified audio restoration, private before-image, manual snapshot completion and preview-invalidating joined shutdown. Native file chooser interaction and physical audio recording are outside this test.\n",
    ).unwrap();
    println!(
        "OPENWAVE_OBS_GTK_LIVE_PASSED {} audio inputs",
        saved.inputs.len()
    );
    drop(windows);
}

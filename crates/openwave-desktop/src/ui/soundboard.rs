use super::components::scale::SnapshotScale;
use crate::Submit;
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::{
    model::*,
    soundboard::{PlaybackMode, library::Library},
};
use openwave_runtime::controller::{AppCommand, EditTiming};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

pub(crate) struct SoundboardWindow {
    pub window: adw::Window,
    body: gtk::Box,
    status: gtk::Label,
    progress_rows: RefCell<HashMap<String, (adw::ActionRow, String)>>,
    play_controls: RefCell<Vec<gtk::Button>>,
    active_rows: RefCell<HashSet<String>>,
    import: gtk::Button,
    artwork: super::soundboard_artwork::Images,
    undo: gtk::Button,
    redo: gtk::Button,
    gain: SnapshotScale<()>,
    multiple: gtk::CheckButton,
    background: gtk::CheckButton,
    background_status: gtk::Label,
    rendered_multiple: Cell<Option<bool>>,
    rendered_background: Cell<Option<bool>>,
    updating: Rc<Cell<bool>>,
    chooser_open: Cell<bool>,
    latest: RefCell<Arc<AppSnapshot>>,
    key: RefCell<
        Option<(
            Arc<Library>,
            Vec<(SourceId, String)>,
            Option<CommandId>,
            Option<CommandId>,
        )>,
    >,
    submit: Submit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::descendants;
    use openwave_core::soundboard::{Playback, library::Sound};
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn soundboard_renders_without_mutation_and_dispatches_play_mode_and_stop() {
        adw::init().unwrap();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let source = Source::new("Sound effects".into(), SourceKind::App);
        let mut library = Library::default();
        library.categories = vec![
            openwave_core::soundboard::library::Category {
                id: "effects".into(),
                name: "Effects".into(),
            },
            openwave_core::soundboard::library::Category {
                id: "music".into(),
                name: "Music".into(),
            },
        ];
        library.output_source = Some(source.id.clone());
        library.sounds.push(Sound {
            id: "applause".into(),
            name: "Applause".into(),
            category: None,
            asset: "a".repeat(64),
            image: None,
            frames: 48000,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 0,
                end: 48000,
                fade_in: 0,
                fade_out: 0,
                gain: 1.0,
            },
            shortcut: None,
        });
        let mut snapshot = AppSnapshot::default();
        snapshot.lifecycle = Lifecycle::Running;
        snapshot.soundboard = Observation::Known(Arc::new(library));
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .insert(source.id.clone(), source);
        let parent = adw::Window::new();
        let view = SoundboardWindow::new(
            &parent,
            Rc::new(move |command| collected.borrow_mut().push(command)),
            Arc::new(snapshot.clone()),
        );
        assert!(commands.borrow().is_empty());
        let play = || {
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-play-applause")
                .unwrap()
        };
        assert!(!view.undo.is_sensitive() && !view.redo.is_sensitive());
        snapshot.soundboard_can_undo = true;
        snapshot.soundboard_can_redo = true;
        view.render(Arc::new(snapshot.clone()));
        assert!(
            commands.borrow().is_empty(),
            "history rendering must not submit changes"
        );
        assert!(view.undo.is_sensitive() && view.redo.is_sensitive());
        for (button, direction) in [(&view.undo, false), (&view.redo, true)] {
            button.emit_clicked();
            assert!(matches!(commands.borrow_mut().remove(0),
                AppCommand::RestoreSoundboardHistory { expected, redo }
                if redo == direction && Some(&expected) == snapshot.soundboard.known()));
        }
        snapshot.soundboard_can_undo = false;
        snapshot.soundboard_can_redo = false;
        view.render(Arc::new(snapshot.clone()));
        assert!(!view.undo.is_sensitive() && !view.redo.is_sensitive());
        let image_menu = || {
            descendants::<gtk::MenuButton>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-arrange-applause")
                .unwrap()
        };
        let _ = gtk::prelude::WidgetExt::activate_action(&image_menu(), "sound.clear-image", None);
        assert!(
            commands.borrow().is_empty(),
            "no image means no remove action"
        );
        let mut pictured = snapshot.clone();
        let mut pictured_library = (**pictured.soundboard.known().unwrap()).clone();
        pictured_library.sounds[0].image = Some("b".repeat(64));
        pictured.soundboard = Observation::Known(Arc::new(pictured_library));
        view.render(Arc::new(pictured.clone()));
        gtk::prelude::WidgetExt::activate_action(&image_menu(), "sound.clear-image", None).unwrap();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::ClearSoundArtwork { expected }
            if expected.id == "applause" && expected.image == Some("b".repeat(64)))
        );
        pictured.soundboard_artwork_import = Some(CommandId(123));
        view.render(Arc::new(pictured));
        let _ = gtk::prelude::WidgetExt::activate_action(&image_menu(), "sound.clear-image", None);
        assert!(
            commands.borrow().is_empty(),
            "image edits are disabled while importing"
        );
        assert!(view.status.text().contains("Importing sound image"));
        descendants::<gtk::Button>(&view.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-cancel-image")
            .unwrap()
            .emit_clicked();
        assert!(matches!(
            commands.borrow_mut().remove(0),
            AppCommand::CancelSoundArtwork {
                import: CommandId(123)
            }
        ));
        view.render(Arc::new(snapshot.clone()));
        assert!(!play().is_sensitive());
        snapshot.soundboard_output = Some(NodeIdentity {
            server_cookie: 7,
            object_serial: "901".into(),
        });
        view.render(Arc::new(snapshot));
        assert!(commands.borrow().is_empty());
        view.window.present();
        let category_button = |name: &str| {
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == name)
                .unwrap()
        };
        assert!(!category_button("soundboard-category-up-effects").is_sensitive());
        assert!(!category_button("soundboard-category-down-music").is_sensitive());
        category_button("soundboard-category-down-effects").emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::PlaceSoundCategory { category, before: None } if category == "effects")
        );
        category_button("soundboard-category-up-music").emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::PlaceSoundCategory { category, before: Some(before) } if category == "music" && before == "effects")
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if std::path::Path::new("/work/evidence").is_dir() {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/soundboard.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        play().emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::PlaySound { sound } if sound == "applause")
        );
        descendants::<gtk::Button>(&view.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-stop-applause")
            .unwrap()
            .emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::StopSound { sound } if sound == "applause")
        );
        view.gain.widget.set_value(35.0);
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::SetSoundboardGain { gain, timing: EditTiming::Debounced } if (gain - 0.35).abs() < 0.001)
        );
        view.multiple.set_active(true);
        assert!(matches!(
            commands.borrow_mut().remove(0),
            AppCommand::SetSoundboardMultiple { enabled: true }
        ));
        let unchanged = view.latest.borrow().clone();
        view.render(unchanged);
        assert_eq!(
            view.gain.widget.value(),
            35.0,
            "an unchanged snapshot must not undo an in-flight adjustment"
        );
        assert!(view.multiple.is_active());
        assert!(commands.borrow().is_empty(), "render must not submit edits");
        let mode = descendants::<gtk::DropDown>(&view.window)
            .into_iter()
            .find(|dropdown| dropdown.widget_name() != "soundboard-output")
            .unwrap();
        mode.set_selected(1);
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::UpdateSoundboard { library, .. } if library.sounds[0].playback.mode == PlaybackMode::Restart)
        );
        descendants::<gtk::Button>(&view.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-stop-all")
            .unwrap()
            .emit_clicked();
        assert!(matches!(
            commands.borrow_mut().remove(0),
            AppCommand::StopSoundboard
        ));
        let mut loading = (*view.latest.borrow().clone()).clone();
        let mut pictured_library = (**loading.soundboard.known().unwrap()).clone();
        pictured_library.sounds[0].image = Some("b".repeat(64));
        loading.soundboard = Observation::Known(Arc::new(pictured_library));
        view.render(Arc::new(loading.clone()));
        let retained_play = play();
        let retained_row = view.progress_rows.borrow()["applause"].0.clone();
        let thumbnail = || {
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-image-applause")
                .unwrap()
        };
        let retained_thumbnail = thumbnail();
        let retained_image = retained_thumbnail.child().unwrap();
        let shuffle = || {
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-shuffle-uncategorized")
                .unwrap()
        };
        let retained_shuffle = shuffle();
        let assert_retained = || {
            assert_eq!(play(), retained_play, "loading must not replace Play");
            assert_eq!(
                view.progress_rows.borrow()["applause"].0,
                retained_row,
                "loading must not replace the row"
            );
            assert_eq!(
                thumbnail(),
                retained_thumbnail,
                "loading must not replace the artwork control"
            );
            assert_eq!(
                thumbnail().child().unwrap(),
                retained_image,
                "loading must not replace the thumbnail image"
            );
            assert_eq!(
                shuffle(),
                retained_shuffle,
                "loading must not replace category Shuffle"
            );
        };
        loading.soundboard_loading = Some("applause".into());
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(view.status.text().contains("Loading Applause"));
        assert!(!play().is_sensitive());
        assert!(!shuffle().is_sensitive());
        assert!(
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-stop-all")
                .unwrap()
                .is_sensitive()
        );
        loading.soundboard_loading = None;
        loading.soundboard_voices = 2;
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(play().is_sensitive());
        assert!(shuffle().is_sensitive());
        assert!(view.status.text().contains("Active sounds: 2"));
        let output = loading.soundboard_output.take();
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(!play().is_sensitive() && !shuffle().is_sensitive());
        loading.soundboard_output = output;
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(play().is_sensitive() && shuffle().is_sensitive());
        loading.lifecycle = Lifecycle::Draining;
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(!view.body.is_sensitive() && !play().is_sensitive() && !shuffle().is_sensitive());
        loading.lifecycle = Lifecycle::Running;
        view.render(Arc::new(loading.clone()));
        assert_retained();
        assert!(play().is_sensitive() && shuffle().is_sensitive());
        // The metadata edit deliberately rebuilds once; remove this fixture
        // artwork before later event-loop pumps start real preview requests.
        let mut library = (**loading.soundboard.known().unwrap()).clone();
        library.sounds[0].image = None;
        loading.soundboard = Observation::Known(Arc::new(library));
        view.render(Arc::new(loading));
        assert!(commands.borrow().is_empty());
        let normal = view.latest.borrow().clone();
        let mut rejected = (*normal).clone();
        rejected.errors = Arc::new(vec![openwave_core::model::OperationIssue {
            target: "soundboard-command".into(),
            message: "Sound changed; review it before removing".into(),
        }]);
        view.render(Arc::new(rejected));
        assert_eq!(
            view.status.text(),
            "Sound changed; review it before removing"
        );
        assert!(commands.borrow().is_empty());
        view.render(normal);
        assert!(view.status.text().contains("Active sounds: 2"));
        let normal = view.latest.borrow().clone();
        let mut playing = (*normal).clone();
        playing.soundboard_progress = Arc::new(vec![
            openwave_core::soundboard::VoiceProgress {
                sound: "applause".into(),
                position: 36000,
                start: 0,
                end: 48000,
            },
            openwave_core::soundboard::VoiceProgress {
                sound: "applause".into(),
                position: 24000,
                start: 0,
                end: 48000,
            },
        ]);
        let row = view.progress_rows.borrow()["applause"].0.clone();
        view.render(Arc::new(playing));
        assert_eq!(
            row.subtitle().as_deref(),
            Some("0.5 / 1.0 seconds · 2 voices")
        );
        assert_eq!(
            view.progress_rows.borrow()["applause"].0,
            row,
            "progress must not rebuild controls"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if std::path::Path::new("/work/evidence").is_dir() {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/soundboard-progress.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        view.render(normal);
        assert_eq!(row.subtitle().as_deref(), Some("1.0 seconds"));
        assert!(commands.borrow().is_empty());
        let mut grouped = (*view.latest.borrow().clone()).clone();
        let mut library = (**grouped.soundboard.known().unwrap()).clone();
        library.sounds[0].category = Some("effects".into());
        let mut second = library.sounds[0].clone();
        second.id = "intro".into();
        second.name = "Intro".into();
        second.category = Some("music".into());
        library.sounds.push(second);
        let mut third = library.sounds[0].clone();
        third.id = "another-effect".into();
        third.name = "Another effect".into();
        library.sounds.push(third);
        grouped.soundboard = Observation::Known(Arc::new(library.clone()));
        view.render(Arc::new(grouped.clone()));
        let group_names = || {
            // descendants traverses siblings with a LIFO stack; reverse its
            // result to inspect the actual top-to-bottom presentation order.
            descendants::<adw::PreferencesGroup>(&view.window)
                .into_iter()
                .rev()
                .filter(|group| group.widget_name().starts_with("soundboard-group-"))
                .map(|group| group.title().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(group_names(), vec!["Effects", "Music"]);
        descendants::<gtk::Button>(&view.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-shuffle-effects")
            .unwrap()
            .emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::ShuffleSoundCategory { category: Some(category) } if category == "effects")
        );
        let arrange = descendants::<gtk::MenuButton>(&view.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-arrange-another-effect")
            .unwrap();
        gtk::prelude::WidgetExt::activate_action(&arrange, "sound.up", None).unwrap();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::PlaceSound { sound, category: Some(category), before: Some(before) }
            if sound == "another-effect" && category == "effects" && before == "applause")
        );
        library.categories.swap(0, 1);
        grouped.soundboard = Observation::Known(Arc::new(library.clone()));
        view.render(Arc::new(grouped.clone()));
        assert_eq!(group_names(), vec!["Music", "Effects"]);
        library.remove_category("effects");
        grouped.soundboard = Observation::Known(Arc::new(library));
        view.render(Arc::new(grouped));
        assert_eq!(group_names(), vec!["Music", "Uncategorized"]);
        assert!(
            play().is_sensitive(),
            "removing the category keeps its sound playable"
        );
        assert!(
            commands.borrow().is_empty(),
            "group rendering must not mutate metadata"
        );
        descendants::<adw::ExpanderRow>(&view.window)
            .into_iter()
            .find(|row| row.title() == "Manage categories")
            .unwrap()
            .set_expanded(true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if std::path::Path::new("/work/evidence").is_dir() {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/soundboard-category-management.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        descendants::<gtk::Button>(&view.window)
            .into_iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Remove Music"))
            .unwrap()
            .emit_clicked();
        let dialog = view
            .window
            .visible_dialog()
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert_eq!(dialog.close_response(), "cancel");
        assert!(dialog.body().contains("stay in your library"));
        assert!(commands.borrow().is_empty());
        dialog.emit_by_name::<()>("response", &[&"cancel"]);
        assert!(
            commands.borrow().is_empty(),
            "cancellation must not remove the category"
        );
        dialog.emit_by_name::<()>("response", &[&"remove"]);
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::RemoveSoundCategory { expected } if expected.id == "music" && expected.name == "Music")
        );
        view.window.destroy();
        let collected = commands.clone();
        let removal = SoundboardWindow::new(
            &parent,
            Rc::new(move |command| collected.borrow_mut().push(command)),
            view.latest.borrow().clone(),
        );
        removal.window.present();
        let menu = descendants::<gtk::MenuButton>(&removal.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-arrange-applause")
            .unwrap();
        gtk::prelude::WidgetExt::activate_action(&menu, "sound.remove", None).unwrap();
        let dialog = removal
            .window
            .visible_dialog()
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(commands.borrow().is_empty());
        dialog.emit_by_name::<()>("response", &[&"cancel"]);
        assert!(commands.borrow().is_empty());
        dialog.emit_by_name::<()>("response", &[&"remove"]);
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::RemoveSound { expected } if expected.id == "applause" && expected.name == "Applause")
        );
        // Cover both invalid markup and valid markup/entities: either must be
        // displayed verbatim, including while creating the native widgets.
        for (sound_name, category_name) in [
            ("<b>Applause</b> & echo", "<Music> & effects"),
            ("<b>Applause</b> &amp; echo", "<b>Music</b> &amp; effects"),
        ] {
            let mut literal = (*removal.latest.borrow().clone()).clone();
            let mut library = (**literal.soundboard.known().unwrap()).clone();
            library.sounds[0].name = sound_name.into();
            library.categories[0].name = category_name.into();
            let expected = Arc::new(library);
            literal.soundboard = Observation::Known(expected.clone());
            removal.render(Arc::new(literal));
            for title in [sound_name, category_name] {
                let row = descendants::<adw::ActionRow>(&removal.window)
                    .into_iter()
                    .find(|row| row.title() == title)
                    .unwrap();
                assert!(
                    descendants::<gtk::Label>(&row)
                        .iter()
                        .any(|label| label.text() == title),
                    "user-provided names must render literally, including markup characters"
                );
            }
            let group = descendants::<adw::PreferencesGroup>(&removal.window)
                .into_iter()
                .find(|group| group.widget_name() == "soundboard-group-music")
                .unwrap();
            assert!(
                descendants::<gtk::Label>(&group)
                    .iter()
                    .any(|label| label.has_css_class("heading") && label.text() == category_name),
                "the category group heading must display the original name, not parse its markup"
            );
            assert!(Arc::ptr_eq(
                removal.latest.borrow().soundboard.known().unwrap(),
                &expected
            ));
            assert_eq!(expected.sounds[0].name, sound_name);
            assert_eq!(expected.categories[0].name, category_name);
            assert!(
                commands.borrow().is_empty(),
                "escaping presentation must not edit names or IDs"
            );
        }
        descendants::<gtk::Button>(&removal.window)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-play-applause")
            .unwrap()
            .emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::PlaySound { sound } if sound == "applause")
        );
        assert!(commands.borrow().is_empty());
        removal.window.destroy();
    }
}
impl SoundboardWindow {
    pub fn new(
        parent: &impl IsA<gtk::Window>,
        submit: Submit,
        snapshot: Arc<AppSnapshot>,
    ) -> Rc<Self> {
        let window = adw::Window::builder()
            .title(tr("soundboard-window-title"))
            .transient_for(parent)
            .default_width(620)
            .default_height(520)
            .hide_on_close(true)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        if let Some(app) = parent.as_ref().application() {
            window.set_application(Some(&app));
        }
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(&tr("soundboard-title"), "")));
        let import = gtk::Button::with_label(&tr("soundboard-import"));
        import.add_css_class("suggested-action");
        import.set_widget_name("soundboard-import");
        header.pack_start(&import);
        let stop = gtk::Button::with_label(&tr("soundboard-stop-all"));
        stop.set_widget_name("soundboard-stop-all");
        header.pack_end(&stop);
        let reload = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text(tr("soundboard-reload"))
            .build();
        let reload_submit = submit.clone();
        reload.connect_clicked(move |_| reload_submit(AppCommand::ReloadSoundboard));
        header.pack_end(&reload);
        let stop_submit = submit.clone();
        stop.connect_clicked(move |_| stop_submit(AppCommand::StopSoundboard));
        content.append(&header);
        let status = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .margin_start(20)
            .margin_end(20)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        content.append(&status);
        let settings = gtk::Box::new(gtk::Orientation::Vertical, 8);
        settings.set_margin_start(20);
        settings.set_margin_end(20);
        settings.set_margin_bottom(16);
        let history = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let undo = gtk::Button::with_label(&tr("soundboard-undo"));
        undo.set_widget_name("soundboard-undo");
        undo.set_tooltip_text(Some(&tr("soundboard-undo-tooltip")));
        let redo = gtk::Button::with_label(&tr("soundboard-redo"));
        redo.set_widget_name("soundboard-redo");
        redo.set_tooltip_text(Some(&tr("soundboard-redo-tooltip")));
        history.append(&undo);
        history.append(&redo);
        settings.append(&history);
        let volume_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        volume_row.append(&gtk::Label::new(Some(&tr("soundboard-volume"))));
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        scale.set_hexpand(true);
        scale.set_draw_value(true);
        scale.set_digits(0);
        scale.set_widget_name("soundboard-volume");
        scale.update_property(&[gtk::accessible::Property::Label(&tr(
            "soundboard-volume-accessible",
        ))]);
        volume_row.append(&scale);
        settings.append(&volume_row);
        let gain = SnapshotScale::new(scale);
        let gain_submit = submit.clone();
        gain.connect_changed(move |value| {
            gain_submit(AppCommand::SetSoundboardGain {
                gain: value as f32 / 100.0,
                timing: EditTiming::Debounced,
            })
        });
        let multiple = gtk::CheckButton::with_label(&tr("soundboard-multiple"));
        multiple.set_widget_name("soundboard-multiple");
        let updating = Rc::new(Cell::new(false));
        let guard = updating.clone();
        let multiple_submit = submit.clone();
        multiple.connect_toggled(move |check| {
            if !guard.get() {
                multiple_submit(AppCommand::SetSoundboardMultiple {
                    enabled: check.is_active(),
                });
            }
        });
        settings.append(&multiple);
        let background = gtk::CheckButton::with_label(&tr("soundboard-background-shortcuts"));
        background.set_widget_name("soundboard-background-shortcuts");
        let background_status = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .build();
        settings.append(&background);
        settings.append(&background_status);
        content.append(&settings);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
        body.set_margin_start(20);
        body.set_margin_end(20);
        body.set_margin_bottom(20);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&body)
            .build();
        content.append(&scroll);
        window.set_content(Some(&content));
        let view = Rc::new(Self {
            artwork: super::soundboard_artwork::Images::new(submit.clone()),
            window,
            body,
            status,
            import,
            undo,
            redo,
            gain,
            multiple,
            background,
            background_status,
            rendered_multiple: Cell::new(None),
            rendered_background: Cell::new(None),
            updating,
            chooser_open: Cell::new(false),
            latest: RefCell::new(snapshot.clone()),
            key: RefCell::new(None),
            progress_rows: RefCell::new(HashMap::new()),
            play_controls: RefCell::new(Vec::new()),
            active_rows: RefCell::new(HashSet::new()),
            submit,
        });
        let weak = Rc::downgrade(&view);
        if let Some(action) = view
            .window
            .application()
            .and_then(|app| app.lookup_action("background-shortcuts-status"))
            .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
        {
            action.connect_notify_local(Some("state"), move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.refresh_background_status();
                }
            });
        }
        view.refresh_background_status();
        let weak = Rc::downgrade(&view);
        view.background.connect_toggled(move |check| {
            let Some(view) = weak.upgrade() else { return };
            if view.updating.get() {
                return;
            }
            let Some(library) = view.latest.borrow().soundboard.known().cloned() else {
                return;
            };
            let mut next = (*library).clone();
            next.background_shortcuts = check.is_active();
            (view.submit)(AppCommand::UpdateSoundboard {
                expected: library,
                library: Arc::new(next),
            });
        });
        let weak = Rc::downgrade(&view);
        view.import.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.choose_sound();
            }
        });
        view.render(snapshot);
        let owner = Rc::downgrade(&view);
        view.artwork.start(
            &scroll,
            Rc::new(move || owner.upgrade().map(|view| view.latest.borrow().clone())),
        );
        for (button, redo) in [(&view.undo, false), (&view.redo, true)] {
            let weak = Rc::downgrade(&view);
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    let snapshot = view.latest.borrow().clone();
                    if let Some(library) = snapshot.soundboard.known() {
                        (view.submit)(AppCommand::RestoreSoundboardHistory {
                            expected: library.clone(),
                            redo,
                        });
                    }
                }
            });
        }
        view
    }
    fn refresh_background_status(&self) {
        let status = self
            .window
            .application()
            .and_then(|app| app.lookup_action("background-shortcuts-status"))
            .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
            .and_then(|action| action.state())
            .and_then(|state| state.get::<String>())
            .unwrap_or_default();
        self.background_status.set_text(&status);
        self.background_status.set_visible(!status.is_empty());
    }

    fn choose_sound(self: &Rc<Self>) {
        if self.chooser_open.replace(true) {
            return;
        }
        let chooser = gtk::FileDialog::builder()
            .title(tr("soundboard-import-title"))
            .build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&tr("soundboard-audio-filter")));
        for suffix in ["wav", "mp3", "ogg", "m4a", "aac", "flac", "wma"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        chooser.set_filters(Some(&filters));
        chooser.set_default_filter(Some(&filter));
        let weak = Rc::downgrade(self);
        chooser.open(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.chooser_open.set(false);
            if !matches!(
                view.latest.borrow().lifecycle,
                Lifecycle::Starting | Lifecycle::Running
            ) {
                return;
            }
            match result {
                Ok(file) => {
                    let Some(source) = file.path() else {
                        view.status.set_text(&tr("soundboard-choose-local-audio"));
                        return;
                    };
                    let name = source
                        .file_stem()
                        .and_then(|value| value.to_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| tr("soundboard-imported-sound"))
                        .chars()
                        .take(256)
                        .collect();
                    (view.submit)(AppCommand::ImportSound {
                        source,
                        name,
                        category: None,
                    });
                }
                Err(error)
                    if error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gtk::DialogError::Cancelled) => {}
                Err(error) => view.status.set_text(&tr_args(
                    "soundboard-file-chooser-failed",
                    &[("error", &error.to_string())],
                )),
            }
        });
    }
    fn choose_artwork(self: &Rc<Self>, expected: openwave_core::soundboard::library::Sound) {
        if self.chooser_open.replace(true) {
            return;
        }
        let chooser = gtk::FileDialog::builder()
            .title(tr_args(
                "soundboard-image-title",
                &[("name", &expected.name)],
            ))
            .build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&tr("soundboard-image-filter")));
        for suffix in ["png", "jpg", "jpeg", "webp", "gif"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        chooser.set_filters(Some(&filters));
        chooser.set_default_filter(Some(&filter));
        let weak = Rc::downgrade(self);
        chooser.open(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.chooser_open.set(false);
            if view.latest.borrow().lifecycle != Lifecycle::Running {
                return;
            }
            match result {
                Ok(file) => {
                    let Some(source) = file.path() else {
                        view.status.set_text(&tr("soundboard-choose-local-image"));
                        return;
                    };
                    (view.submit)(AppCommand::SetSoundArtwork { expected, source });
                }
                Err(error)
                    if error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gtk::DialogError::Cancelled) => {}
                Err(error) => view.status.set_text(&tr_args(
                    "soundboard-image-chooser-failed",
                    &[("error", &error.to_string())],
                )),
            }
        });
    }
    pub fn render(self: &Rc<Self>, snapshot: Arc<AppSnapshot>) {
        *self.latest.borrow_mut() = snapshot.clone();
        self.render_progress(&snapshot);
        let active = matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        let editable = active && snapshot.soundboard.known().is_some();
        self.undo
            .set_sensitive(editable && snapshot.soundboard_can_undo);
        self.redo
            .set_sensitive(editable && snapshot.soundboard_can_redo);
        self.gain.widget.set_sensitive(editable);
        self.multiple.set_sensitive(editable);
        self.background.set_sensitive(editable);
        self.gain.render(snapshot.soundboard.known().map(|library| {
            (
                (),
                snapshot.pending_soundboard_gain.unwrap_or(library.gain) as f64 * 100.0,
            )
        }));
        if let Some(library) = snapshot.soundboard.known() {
            if self.rendered_multiple.replace(Some(library.multiple)) != Some(library.multiple) {
                self.updating.set(true);
                self.multiple.set_active(library.multiple);
                self.updating.set(false);
            }
            if self
                .rendered_background
                .replace(Some(library.background_shortcuts))
                != Some(library.background_shortcuts)
            {
                self.updating.set(true);
                self.background.set_active(library.background_shortcuts);
                self.updating.set(false);
            }
        }
        self.import.set_sensitive(
            active && snapshot.soundboard_import.is_none() && snapshot.soundboard.known().is_some(),
        );
        self.body.set_sensitive(active);
        let Some(library) = snapshot.soundboard.known() else {
            self.status.set_text(&tr("soundboard-library-unavailable"));
            self.body.set_sensitive(false);
            return;
        };
        let sources: Vec<_> = snapshot
            .desired
            .sources
            .values()
            .filter(|source| source.accepts_soundboard())
            .map(|source| (source.id.clone(), source.name.clone()))
            .collect();
        let available = snapshot.soundboard_output.is_some();
        let issue = snapshot.soundboard_issues().next_back();
        let message = if let Some(id) = &snapshot.soundboard_loading {
            let name = library
                .sounds
                .iter()
                .find(|sound| &sound.id == id)
                .map_or_else(
                    || tr("soundboard-sound-fallback"),
                    |sound| sound.name.clone(),
                );
            tr_args("soundboard-loading", &[("name", &name)])
        } else if let Some(issue) = issue {
            issue.message.clone()
        } else if snapshot.soundboard_import.is_some() {
            tr("soundboard-importing")
        } else if snapshot.soundboard_artwork_import.is_some() {
            tr("soundboard-importing-image")
        } else if !available {
            tr("soundboard-no-output")
        } else if snapshot.soundboard_voices > 0 {
            tr_args(
                "soundboard-active",
                &[("count", &snapshot.soundboard_voices.to_string())],
            )
        } else {
            tr("soundboard-idle")
        };
        self.status.set_text(&message);
        let can_play = available && snapshot.soundboard_loading.is_none();
        // Loading and output availability affect actions, not the library
        // structure. Keep the existing rows, thumbnails, focus and scroll.
        for control in self.play_controls.borrow().iter() {
            control.set_sensitive(can_play);
        }
        let key = (
            library.clone(),
            sources.clone(),
            snapshot.soundboard_import,
            snapshot.soundboard_artwork_import,
        );
        if self.key.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.key.borrow_mut() = Some(key);
        self.play_controls.borrow_mut().clear();
        self.progress_rows.borrow_mut().clear();
        self.artwork.clear_rows();
        self.active_rows.borrow_mut().clear();
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        let output_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        output_row.append(&gtk::Label::new(Some(&tr("soundboard-output"))));
        let none = tr("soundboard-output-none");
        let names: Vec<_> = std::iter::once(none.as_str())
            .chain(sources.iter().map(|(_, name)| name.as_str()))
            .collect();
        let output = gtk::DropDown::from_strings(&names);
        output.set_hexpand(true);
        output.set_widget_name("soundboard-output");
        output.set_selected(
            library
                .output_source
                .as_ref()
                .and_then(|id| sources.iter().position(|(candidate, _)| candidate == id))
                .map_or(0, |index| index as u32 + 1),
        );
        let (submit, expected) = (self.submit.clone(), library.clone());
        output.connect_selected_notify(move |dropdown| {
            let mut next = (*expected).clone();
            next.output_source = dropdown
                .selected()
                .checked_sub(1)
                .and_then(|index| sources.get(index as usize))
                .map(|(id, _)| id.clone());
            submit(AppCommand::UpdateSoundboard {
                expected: expected.clone(),
                library: Arc::new(next),
            });
        });
        output_row.append(&output);
        self.body.append(&output_row);
        let new_category = gtk::Button::with_label(&tr("soundboard-new-category"));
        new_category.set_halign(gtk::Align::Start);
        new_category.set_widget_name("soundboard-new-category");
        let (submit, parent) = (self.submit.clone(), self.window.downgrade());
        new_category.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                super::soundboard_editor::create_category(&parent, submit.clone());
            }
        });
        self.body.append(&new_category);
        if !library.categories.is_empty() {
            let group = adw::PreferencesGroup::new();
            let categories = adw::ExpanderRow::builder()
                .title(tr("soundboard-manage-categories"))
                .build();
            for (index, category) in library.categories.iter().enumerate() {
                // Apply the label mode before the user text. Builder property
                // notifications can otherwise publish the title to a label
                // that still has the native markup default enabled.
                let row = adw::ActionRow::new();
                row.set_use_markup(false);
                row.set_title(&category.name);
                for (direction, label, icon, enabled, before) in [
                    (
                        "up",
                        "soundboard-category-move-up",
                        "go-up-symbolic",
                        index > 0,
                        index
                            .checked_sub(1)
                            .map(|i| library.categories[i].id.clone()),
                    ),
                    (
                        "down",
                        "soundboard-category-move-down",
                        "go-down-symbolic",
                        index + 1 < library.categories.len(),
                        library.categories.get(index + 2).map(|c| c.id.clone()),
                    ),
                ] {
                    let button = gtk::Button::builder()
                        .icon_name(icon)
                        .valign(gtk::Align::Center)
                        .sensitive(enabled)
                        .tooltip_text(tr_args(label, &[("name", &category.name)]))
                        .build();
                    button.set_widget_name(&format!(
                        "soundboard-category-{direction}-{}",
                        category.id
                    ));
                    button.update_property(&[gtk::accessible::Property::Label(&tr_args(
                        label,
                        &[("name", &category.name)],
                    ))]);
                    let (submit, id) = (self.submit.clone(), category.id.clone());
                    button.connect_clicked(move |_| {
                        submit(AppCommand::PlaceSoundCategory {
                            category: id.clone(),
                            before: before.clone(),
                        })
                    });
                    row.add_suffix(&button);
                }
                let rename = gtk::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .valign(gtk::Align::Center)
                    .tooltip_text(tr_args(
                        "soundboard-category-rename",
                        &[("name", &category.name)],
                    ))
                    .build();
                rename.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-category-rename",
                    &[("name", &category.name)],
                ))]);
                let (submit, expected, parent) = (
                    self.submit.clone(),
                    category.clone(),
                    self.window.downgrade(),
                );
                rename.connect_clicked(move |_| {
                    if let Some(parent) = parent.upgrade() {
                        super::soundboard_editor::edit_category(
                            &parent,
                            Some(expected.clone()),
                            submit.clone(),
                        );
                    }
                });
                row.add_suffix(&rename);
                let remove = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .valign(gtk::Align::Center)
                    .tooltip_text(tr_args(
                        "soundboard-category-remove",
                        &[("name", &category.name)],
                    ))
                    .build();
                remove.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-category-remove",
                    &[("name", &category.name)],
                ))]);
                let (submit, expected, parent) = (
                    self.submit.clone(),
                    category.clone(),
                    self.window.downgrade(),
                );
                remove.connect_clicked(move |_| {
                    let Some(parent) = parent.upgrade() else {
                        return;
                    };
                    let dialog = adw::AlertDialog::builder()
                        .heading(tr_args(
                            "soundboard-remove-heading",
                            &[("name", &expected.name)],
                        ))
                        .body(tr("soundboard-category-remove-body"))
                        .build();
                    dialog.add_response("cancel", &tr("soundboard-cancel"));
                    dialog.add_response("remove", &tr("soundboard-category-remove-confirm"));
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                    let (submit, expected) = (submit.clone(), expected.clone());
                    dialog.connect_response(None, move |_, response| {
                        if response == "remove" {
                            submit(AppCommand::RemoveSoundCategory {
                                expected: expected.clone(),
                            });
                        }
                    });
                    dialog.present(Some(&parent));
                });
                row.add_suffix(&remove);
                categories.add_row(&row);
            }
            group.add(&categories);
            self.body.append(&group);
        }
        if let Some(import) = snapshot.soundboard_import {
            let cancel = gtk::Button::with_label(&tr("soundboard-cancel-import"));
            let submit = self.submit.clone();
            cancel.connect_clicked(move |_| submit(AppCommand::CancelSoundImport { import }));
            self.body.append(&cancel);
        }
        if let Some(import) = snapshot.soundboard_artwork_import {
            let cancel = gtk::Button::with_label(&tr("soundboard-cancel-image-import"));
            cancel.set_widget_name("soundboard-cancel-image");
            let submit = self.submit.clone();
            cancel.connect_clicked(move |_| submit(AppCommand::CancelSoundArtwork { import }));
            self.body.append(&cancel);
        }
        if library.sounds.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("audio-x-generic-symbolic")
                .title(tr("soundboard-empty-title"))
                .description(tr("soundboard-empty-description"))
                .build();
            self.body.append(&empty);
        }
        let mut members = std::collections::BTreeMap::<_, Vec<_>>::new();
        for sound in &library.sounds {
            members
                .entry(sound.category.as_deref())
                .or_default()
                .push(sound);
        }
        for category in library
            .categories
            .iter()
            .map(Some)
            .chain(std::iter::once(None))
        {
            let id = category.map(|category| category.id.as_str());
            let category_name = category.map_or_else(
                || tr("soundboard-uncategorized"),
                |category| category.name.clone(),
            );
            let Some(sounds) = members.remove(&id) else {
                continue;
            };
            let group = adw::PreferencesGroup::builder()
                // PreferencesGroup always interprets its heading as markup.
                // Escape only this presentation boundary, never library names.
                .title(glib::markup_escape_text(&category_name))
                .build();
            group.set_widget_name(&format!(
                "soundboard-group-{}",
                id.unwrap_or("uncategorized")
            ));
            let shuffle = gtk::Button::builder()
                .icon_name("media-playlist-shuffle-symbolic")
                .tooltip_text(tr("soundboard-shuffle-tooltip"))
                .sensitive(can_play)
                .build();
            self.play_controls.borrow_mut().push(shuffle.clone());
            shuffle.set_widget_name(&format!(
                "soundboard-shuffle-{}",
                id.unwrap_or("uncategorized")
            ));
            shuffle.update_property(&[gtk::accessible::Property::Label(&tr_args(
                "soundboard-shuffle",
                &[("name", &category_name)],
            ))]);
            let (submit, category_id) = (self.submit.clone(), id.map(str::to_owned));
            shuffle.connect_clicked(move |_| {
                submit(AppCommand::ShuffleSoundCategory {
                    category: category_id.clone(),
                })
            });
            group.set_header_suffix(Some(&shuffle));
            let list = gtk::ListBox::new();
            list.set_selection_mode(gtk::SelectionMode::None);
            list.add_css_class("boxed-list");
            for (index, &sound) in sounds.iter().enumerate() {
                let row = adw::ActionRow::new();
                row.set_use_markup(false);
                row.set_title(&sound.name);
                row.set_subtitle(&tr_args(
                    "soundboard-duration",
                    &[(
                        "seconds",
                        &format!(
                            "{:.1}",
                            (sound.playback.end - sound.playback.start) as f64 / 48000.0
                        ),
                    )],
                ));
                row.set_widget_name(&format!("soundboard-row-{}", sound.id));
                self.artwork.add(&row, sound);
                self.progress_rows.borrow_mut().insert(
                    sound.id.clone(),
                    (row.clone(), row.subtitle().unwrap().to_string()),
                );
                let mode_labels = [
                    tr("soundboard-mode-play-stop"),
                    tr("soundboard-mode-restart"),
                    tr("soundboard-mode-overlap"),
                    tr("soundboard-mode-loop"),
                ];
                let modes =
                    gtk::DropDown::from_strings(&mode_labels.each_ref().map(String::as_str));
                modes.set_valign(gtk::Align::Center);
                let options = [
                    PlaybackMode::PlayStop,
                    PlaybackMode::Restart,
                    PlaybackMode::Overlap,
                    PlaybackMode::Loop,
                ];
                modes.set_selected(
                    options
                        .iter()
                        .position(|mode| *mode == sound.playback.mode)
                        .unwrap() as u32,
                );
                modes.set_tooltip_text(Some(&tr("soundboard-mode-tooltip")));
                let (submit, expected, id) =
                    (self.submit.clone(), library.clone(), sound.id.clone());
                modes.connect_selected_notify(move |dropdown| {
                    let Some(mode) = options.get(dropdown.selected() as usize) else {
                        return;
                    };
                    let mut next = (*expected).clone();
                    if let Some(sound) = next.sounds.iter_mut().find(|sound| sound.id == id) {
                        sound.playback.mode = *mode;
                    }
                    submit(AppCommand::UpdateSoundboard {
                        expected: expected.clone(),
                        library: Arc::new(next),
                    });
                });
                row.add_suffix(&modes);
                let edit = gtk::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .valign(gtk::Align::Center)
                    .tooltip_text(tr_args("soundboard-sound-edit", &[("name", &sound.name)]))
                    .build();
                edit.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-sound-edit",
                    &[("name", &sound.name)],
                ))]);
                edit.set_widget_name(&format!("soundboard-edit-{}", sound.id));
                let (submit, edit_sound, parent) =
                    (self.submit.clone(), sound.clone(), self.window.downgrade());
                let edit_library = library.clone();
                let owner = Rc::downgrade(self);
                edit.connect_clicked(move |_| {
                    if let Some(parent) = parent.upgrade() {
                        super::soundboard_editor::edit(
                            &parent,
                            edit_sound.clone(),
                            &edit_library.categories,
                            &edit_library.sounds,
                            submit.clone(),
                            Some(Rc::new({
                                let owner = owner.clone();
                                move || owner.upgrade().map(|view| view.latest.borrow().clone())
                            })),
                        );
                    }
                });
                row.add_suffix(&edit);
                let play = gtk::Button::builder()
                    .icon_name("media-playback-start-symbolic")
                    .valign(gtk::Align::Center)
                    .sensitive(can_play)
                    .tooltip_text(tr_args("soundboard-sound-play", &[("name", &sound.name)]))
                    .build();
                self.play_controls.borrow_mut().push(play.clone());
                play.set_widget_name(&format!("soundboard-play-{}", sound.id));
                play.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-sound-play",
                    &[("name", &sound.name)],
                ))]);
                let (submit, id) = (self.submit.clone(), sound.id.clone());
                play.connect_clicked(move |_| submit(AppCommand::PlaySound { sound: id.clone() }));
                row.add_suffix(&play);
                let stop = gtk::Button::builder()
                    .icon_name("media-playback-stop-symbolic")
                    .valign(gtk::Align::Center)
                    .tooltip_text(tr_args("soundboard-sound-stop", &[("name", &sound.name)]))
                    .build();
                stop.set_widget_name(&format!("soundboard-stop-{}", sound.id));
                stop.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-sound-stop",
                    &[("name", &sound.name)],
                ))]);
                let (submit, id) = (self.submit.clone(), sound.id.clone());
                stop.connect_clicked(move |_| submit(AppCommand::StopSound { sound: id.clone() }));
                row.add_suffix(&stop);
                let actions = gio::SimpleActionGroup::new();
                let menu = gio::Menu::new();
                let choose_image = gio::SimpleAction::new("choose-image", None);
                choose_image.set_enabled(snapshot.soundboard_artwork_import.is_none());
                let (owner, expected) = (Rc::downgrade(self), sound.clone());
                choose_image.connect_activate(move |_, _| {
                    if let Some(view) = owner.upgrade() {
                        view.choose_artwork(expected.clone());
                    }
                });
                actions.add_action(&choose_image);
                menu.append(
                    Some(&tr(if sound.image.is_some() {
                        "soundboard-image-change"
                    } else {
                        "soundboard-image-choose"
                    })),
                    Some("sound.choose-image"),
                );
                let clear_image = gio::SimpleAction::new("clear-image", None);
                clear_image.set_enabled(
                    sound.image.is_some() && snapshot.soundboard_artwork_import.is_none(),
                );
                let (submit, expected) = (self.submit.clone(), sound.clone());
                clear_image.connect_activate(move |_, _| {
                    submit(AppCommand::ClearSoundArtwork {
                        expected: expected.clone(),
                    })
                });
                actions.add_action(&clear_image);
                menu.append(
                    Some(&tr("soundboard-image-remove")),
                    Some("sound.clear-image"),
                );
                for (name, label, enabled, before) in [
                    (
                        "up",
                        "soundboard-sound-move-up",
                        index > 0,
                        index.checked_sub(1).map(|i| sounds[i].id.clone()),
                    ),
                    (
                        "down",
                        "soundboard-sound-move-down",
                        index + 1 < sounds.len(),
                        sounds.get(index + 2).map(|sound| sound.id.clone()),
                    ),
                ] {
                    let action = gio::SimpleAction::new(name, None);
                    action.set_enabled(enabled);
                    let (submit, id, category) = (
                        self.submit.clone(),
                        sound.id.clone(),
                        sound.category.clone(),
                    );
                    action.connect_activate(move |_, _| {
                        submit(AppCommand::PlaceSound {
                            sound: id.clone(),
                            category: category.clone(),
                            before: before.clone(),
                        })
                    });
                    actions.add_action(&action);
                    menu.append(Some(&tr(label)), Some(&format!("sound.{name}")));
                }
                let more = gtk::MenuButton::builder()
                    .icon_name("view-more-symbolic")
                    .menu_model(&menu)
                    .valign(gtk::Align::Center)
                    .tooltip_text(tr_args("soundboard-sound-more", &[("name", &sound.name)]))
                    .build();
                more.set_widget_name(&format!("soundboard-arrange-{}", sound.id));
                let remove = gio::SimpleAction::new("remove", None);
                let (submit, expected, parent) =
                    (self.submit.clone(), sound.clone(), self.window.downgrade());
                remove.connect_activate(move |_, _| {
                    let Some(parent) = parent.upgrade() else {
                        return;
                    };
                    let dialog = adw::AlertDialog::builder()
                        .heading(tr_args(
                            "soundboard-remove-heading",
                            &[("name", &expected.name)],
                        ))
                        .body(tr("soundboard-sound-remove-body"))
                        .build();
                    dialog.add_response("cancel", &tr("soundboard-cancel"));
                    dialog.add_response("remove", &tr("soundboard-sound-remove-confirm"));
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                    let (submit, expected) = (submit.clone(), expected.clone());
                    dialog.connect_response(None, move |_, response| {
                        if response == "remove" {
                            submit(AppCommand::RemoveSound {
                                expected: expected.clone(),
                            });
                        }
                    });
                    dialog.present(Some(&parent));
                });
                actions.add_action(&remove);
                menu.append(Some(&tr("soundboard-sound-remove")), Some("sound.remove"));
                more.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "soundboard-sound-more",
                    &[("name", &sound.name)],
                ))]);
                more.insert_action_group("sound", Some(&actions));
                row.add_suffix(&more);
                list.append(&row);
            }
            group.add(&list);
            self.body.append(&group);
        }
        self.render_progress(&snapshot);
    }

    fn render_progress(&self, snapshot: &AppSnapshot) {
        let mut playing = HashMap::new();
        for voice in snapshot.soundboard_progress.iter() {
            let entry = playing
                .entry(voice.sound.as_str())
                .or_insert((voice, 0usize));
            entry.0 = voice; // The newest overlap is the visible playhead.
            entry.1 += 1;
        }
        let rows = self.progress_rows.borrow();
        let mut active = self.active_rows.borrow_mut();
        for id in active.drain() {
            if !playing.contains_key(id.as_str()) {
                if let Some((row, idle)) = rows.get(&id) {
                    row.set_subtitle(idle);
                }
            }
        }
        for (id, (voice, count)) in playing {
            if let Some((row, _)) = rows.get(id) {
                let elapsed = voice.position.saturating_sub(voice.start) as f64 / 48000.0;
                let duration = voice.end.saturating_sub(voice.start) as f64 / 48000.0;
                let text = if count > 1 {
                    tr_args(
                        "soundboard-progress-voices",
                        &[
                            ("elapsed", &format!("{elapsed:.1}")),
                            ("duration", &format!("{duration:.1}")),
                            ("count", &count.to_string()),
                        ],
                    )
                } else {
                    tr_args(
                        "soundboard-progress",
                        &[
                            ("elapsed", &format!("{elapsed:.1}")),
                            ("duration", &format!("{duration:.1}")),
                        ],
                    )
                };
                if row.subtitle().as_deref() != Some(text.as_str()) {
                    row.set_subtitle(&text);
                }
                active.insert(id.to_owned());
            }
        }
    }
}

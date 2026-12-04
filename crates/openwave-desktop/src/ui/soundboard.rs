use super::components::scale::SnapshotScale;
use crate::Submit;
use adw::prelude::*;
use openwave_core::{
    model::*,
    soundboard::{PlaybackMode, library::Library},
};
use openwave_runtime::controller::{AppCommand, EditTiming};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

pub(crate) struct SoundboardWindow {
    pub window: adw::Window,
    body: gtk::Box,
    status: gtk::Label,
    import: gtk::Button,
    gain: SnapshotScale<()>,
    multiple: gtk::CheckButton,
    rendered_multiple: Cell<Option<bool>>,
    updating: Rc<Cell<bool>>,
    chooser_open: Cell<bool>,
    latest: RefCell<Arc<AppSnapshot>>,
    key: RefCell<
        Option<(
            Arc<Library>,
            Vec<(SourceId, String)>,
            bool,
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
        assert!(!play().is_sensitive());
        snapshot.soundboard_output = Some(NodeIdentity {
            server_cookie: 7,
            object_serial: "901".into(),
        });
        view.render(Arc::new(snapshot));
        assert!(commands.borrow().is_empty());
        view.window.present();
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
        loading.soundboard_loading = Some("applause".into());
        view.render(Arc::new(loading.clone()));
        assert!(view.status.text().contains("Loading Applause"));
        assert!(!play().is_sensitive());
        assert!(
            descendants::<gtk::Button>(&view.window)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-stop-all")
                .unwrap()
                .is_sensitive()
        );
        loading.soundboard_loading = None;
        loading.soundboard_voices = 2;
        view.render(Arc::new(loading));
        assert!(play().is_sensitive());
        assert!(view.status.text().contains("Active sounds: 2"));
        assert!(commands.borrow().is_empty());
        view.window.destroy();
    }
}
impl SoundboardWindow {
    pub fn new(
        parent: &impl IsA<gtk::Window>,
        submit: Submit,
        snapshot: Arc<AppSnapshot>,
    ) -> Rc<Self> {
        let window = adw::Window::builder()
            .title("Soundboard — OpenWave")
            .transient_for(parent)
            .default_width(620)
            .default_height(520)
            .hide_on_close(true)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new("Soundboard", "")));
        let import = gtk::Button::with_label("Import sound…");
        import.add_css_class("suggested-action");
        import.set_widget_name("soundboard-import");
        header.pack_start(&import);
        let stop = gtk::Button::with_label("Stop all");
        stop.set_widget_name("soundboard-stop-all");
        header.pack_end(&stop);
        let reload = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Reload sound library")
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
        let volume_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        volume_row.append(&gtk::Label::new(Some("Soundboard volume")));
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        scale.set_hexpand(true);
        scale.set_draw_value(true);
        scale.set_digits(0);
        scale.set_widget_name("soundboard-volume");
        scale.update_property(&[gtk::accessible::Property::Label(
            "Soundboard volume, percent",
        )]);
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
        let multiple = gtk::CheckButton::with_label("Play different sounds at the same time");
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
            window,
            body,
            status,
            import,
            gain,
            multiple,
            rendered_multiple: Cell::new(None),
            updating,
            chooser_open: Cell::new(false),
            latest: RefCell::new(snapshot.clone()),
            key: RefCell::new(None),
            submit,
        });
        let weak = Rc::downgrade(&view);
        view.import.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.choose_sound();
            }
        });
        view.render(snapshot);
        view
    }
    fn choose_sound(self: &Rc<Self>) {
        if self.chooser_open.replace(true) {
            return;
        }
        let chooser = gtk::FileDialog::builder().title("Import sound").build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Audio files (up to 50 MB)"));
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
                        view.status
                            .set_text("Choose an audio file stored on this computer.");
                        return;
                    };
                    let name = source
                        .file_stem()
                        .and_then(|value| value.to_str())
                        .unwrap_or("Imported sound")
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
                Err(error) => view
                    .status
                    .set_text(&format!("Could not open the file chooser: {error}")),
            }
        });
    }
    pub fn render(&self, snapshot: Arc<AppSnapshot>) {
        *self.latest.borrow_mut() = snapshot.clone();
        let active = matches!(snapshot.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        let editable = active && snapshot.soundboard.known().is_some();
        self.gain.widget.set_sensitive(editable);
        self.multiple.set_sensitive(editable);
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
        }
        self.import.set_sensitive(
            active && snapshot.soundboard_import.is_none() && snapshot.soundboard.known().is_some(),
        );
        self.body.set_sensitive(active);
        let Some(library) = snapshot.soundboard.known() else {
            self.status.set_text("The sound library could not be loaded. Repair the library file, then use Reload sound library.");
            self.body.set_sensitive(false);
            return;
        };
        let sources: Vec<_> = snapshot
            .desired
            .sources
            .values()
            .filter(|source| source.kind == SourceKind::App)
            .map(|source| (source.id.clone(), source.name.clone()))
            .collect();
        let available = snapshot.soundboard_output.is_some();
        let issue =
            snapshot.errors.iter().rev().find(|issue| {
                issue.target == "soundboard-playback" || issue.target == "soundboard"
            });
        let message = if let Some(id) = &snapshot.soundboard_loading {
            let name = library
                .sounds
                .iter()
                .find(|sound| &sound.id == id)
                .map_or("sound", |sound| sound.name.as_str());
            format!("Loading {name}? Stop all cancels this load.")
        } else if let Some(issue) = issue {
            issue.message.clone()
        } else if snapshot.soundboard_import.is_some() {
            "Importing sound?".into()
        } else if !available {
            "Choose an available app channel for playback. Add an app source in the mixer if needed.".into()
        } else if snapshot.soundboard_voices > 0 {
            format!(
                "Active sounds: {}. Use the mixer to choose which mixes hear them.",
                snapshot.soundboard_voices
            )
        } else {
            "Sounds play through the selected channel. Use the mixer to choose which mixes hear them.".into()
        };
        self.status.set_text(&message);
        let can_play = available && snapshot.soundboard_loading.is_none();
        let key = (
            library.clone(),
            sources.clone(),
            can_play,
            snapshot.soundboard_import,
        );
        if self.key.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.key.borrow_mut() = Some(key);
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        let output_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        output_row.append(&gtk::Label::new(Some("Output channel")));
        let names: Vec<_> = std::iter::once("Choose a channel")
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
        let new_category = gtk::Button::with_label("New category");
        new_category.set_halign(gtk::Align::Start);
        new_category.set_widget_name("soundboard-new-category");
        let (submit, parent) = (self.submit.clone(), self.window.downgrade());
        new_category.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                super::soundboard_editor::create_category(&parent, submit.clone());
            }
        });
        self.body.append(&new_category);
        if let Some(import) = snapshot.soundboard_import {
            let cancel = gtk::Button::with_label("Cancel import");
            let submit = self.submit.clone();
            cancel.connect_clicked(move |_| submit(AppCommand::CancelSoundImport { import }));
            self.body.append(&cancel);
        }
        if library.sounds.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("audio-x-generic-symbolic")
                .title("Your sounds, ready to play")
                .description("Import WAV, MP3, OGG, M4A, AAC, FLAC or WMA files up to 50 MB each.")
                .build();
            self.body.append(&empty);
        }
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        for sound in &library.sounds {
            let row = adw::ActionRow::builder()
                .title(&sound.name)
                .subtitle(format!("{:.1} seconds", sound.frames as f64 / 48000.0))
                .build();
            let modes = gtk::DropDown::from_strings(&["Play / stop", "Restart", "Overlap", "Loop"]);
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
            modes.set_tooltip_text(Some("Playback behavior"));
            let (submit, expected, id) = (self.submit.clone(), library.clone(), sound.id.clone());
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
                .tooltip_text(format!("Edit {}", sound.name))
                .build();
            edit.update_property(&[gtk::accessible::Property::Label(&format!(
                "Edit {}",
                sound.name
            ))]);
            edit.set_widget_name(&format!("soundboard-edit-{}", sound.id));
            let (submit, edit_sound, parent) =
                (self.submit.clone(), sound.clone(), self.window.downgrade());
            let categories = library.categories.clone();
            edit.connect_clicked(move |_| {
                if let Some(parent) = parent.upgrade() {
                    super::soundboard_editor::edit(
                        &parent,
                        edit_sound.clone(),
                        &categories,
                        submit.clone(),
                    );
                }
            });
            row.add_suffix(&edit);
            let play = gtk::Button::builder()
                .icon_name("media-playback-start-symbolic")
                .valign(gtk::Align::Center)
                .sensitive(can_play)
                .tooltip_text(format!("Play {}", sound.name))
                .build();
            play.set_widget_name(&format!("soundboard-play-{}", sound.id));
            play.update_property(&[gtk::accessible::Property::Label(&format!(
                "Play {}",
                sound.name
            ))]);
            let (submit, id) = (self.submit.clone(), sound.id.clone());
            play.connect_clicked(move |_| submit(AppCommand::PlaySound { sound: id.clone() }));
            row.add_suffix(&play);
            let stop = gtk::Button::builder()
                .icon_name("media-playback-stop-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text(format!("Stop {}", sound.name))
                .build();
            stop.set_widget_name(&format!("soundboard-stop-{}", sound.id));
            stop.update_property(&[gtk::accessible::Property::Label(&format!(
                "Stop {}",
                sound.name
            ))]);
            let (submit, id) = (self.submit.clone(), sound.id.clone());
            stop.connect_clicked(move |_| submit(AppCommand::StopSound { sound: id.clone() }));
            row.add_suffix(&stop);
            list.append(&row);
        }
        if !library.sounds.is_empty() {
            self.body.append(&list);
        }
    }
}

use super::components::editor::{action, cancel, navigation_dialog, page};
use crate::Submit;
use crate::i18n::tr;
use adw::prelude::*;
use openwave_core::{
    model::{OperationError, Result},
    soundboard::library::{Category, Sound},
};
use openwave_runtime::controller::AppCommand;
use std::{cell::Cell, rc::Rc};

struct Number {
    widget: gtk::SpinButton,
    changed: Rc<Cell<bool>>,
    original: f64,
}

pub(super) fn create_category(parent: &impl IsA<gtk::Widget>, submit: Submit) -> adw::Dialog {
    edit_category(parent, None, submit)
}
pub(super) fn edit_category(
    parent: &impl IsA<gtk::Widget>,
    expected: Option<Category>,
    submit: Submit,
) -> adw::Dialog {
    let title = tr(if expected.is_some() {
        "soundboard-rename-category"
    } else {
        "soundboard-new-category"
    });
    let (dialog, navigation) = navigation_dialog(&title, 420, 240);
    let (page, header, body) = page(&title);
    cancel(&header, &dialog);
    let create = action(
        &header,
        &tr(if expected.is_some() {
            "soundboard-save"
        } else {
            "soundboard-create"
        }),
    );
    create.set_widget_name("soundboard-create-category");
    create.set_sensitive(expected.is_some());
    let group = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder()
        .title(tr("soundboard-name"))
        .build();
    if let Some(category) = &expected {
        name.set_text(&category.name);
    }
    name.set_widget_name("soundboard-category-name");
    group.add(&name);
    body.append(&group);
    let feedback = gtk::Label::builder().wrap(true).xalign(0.0).build();
    feedback.set_visible(false);
    body.append(&feedback);
    let weak_create = create.downgrade();
    name.connect_changed(move |entry| {
        let text = entry.text();
        let text = text.trim();
        let valid = !text.is_empty() && text.len() <= 256 && !text.contains('\0');
        if let Some(create) = weak_create.upgrade() {
            create.set_sensitive(valid);
        }
        feedback.set_text(&tr("soundboard-category-name-too-long"));
        feedback.set_visible(text.len() > 256);
    });
    let weak = dialog.downgrade();
    create.connect_clicked(move |_| {
        let name = name.text().trim().to_owned();
        if name.is_empty() || name.len() > 256 || name.contains('\0') {
            return;
        }
        submit(match &expected {
            Some(expected) => AppCommand::RenameSoundCategory {
                expected: expected.clone(),
                name,
            },
            None => AppCommand::CreateSoundCategory { name },
        });
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    navigation.push(&page);
    dialog.present(Some(parent));
    dialog
}
impl Number {
    fn value(&self) -> f64 {
        if self.changed.get() {
            self.widget.value()
        } else {
            self.original
        }
    }
}
struct Form {
    original: Sound,
    name: adw::EntryRow,
    shortcut: adw::EntryRow,
    other_shortcuts: Vec<String>,
    category: adw::ComboRow,
    category_ids: Vec<Option<String>>,
    start: Number,
    end: Number,
    fade_in: Number,
    fade_out: Number,
    gain: Number,
}
impl Form {
    fn read(&self) -> Result<Sound> {
        let mut sound = self.original.clone();
        sound.name = self.name.text().trim().to_owned();
        sound.shortcut = crate::sound_shortcuts::normalize(&self.shortcut.text())?;
        if sound
            .shortcut
            .as_ref()
            .is_some_and(|shortcut| self.other_shortcuts.contains(shortcut))
        {
            return Err(OperationError::invalid(tr("soundboard-shortcut-taken")));
        }
        sound.category = self
            .category_ids
            .get(self.category.selected() as usize)
            .ok_or_else(|| OperationError::invalid(tr("soundboard-choose-category")))?
            .clone();
        if sound.name.is_empty() || sound.name.len() > 256 || sound.name.contains('\0') {
            return Err(OperationError::invalid(tr("soundboard-name-invalid")));
        }
        sound.playback.start = (self.start.value() * 48000.0).round() as usize;
        sound.playback.end = (self.end.value() * 48000.0).round() as usize;
        sound.playback.fade_in = (self.fade_in.value() * 48000.0).round() as usize;
        sound.playback.fade_out = (self.fade_out.value() * 48000.0).round() as usize;
        // Keep untouched metadata bit-for-bit. Casting the percentage before
        // dividing introduces a second f32 rounding even without an edit.
        if self.gain.changed.get() {
            sound.playback.gain = (self.gain.value() / 100.0) as f32;
        }
        sound
            .playback
            .validate_frames(sound.frames)
            .map_err(|_| OperationError::invalid(tr("soundboard-range-invalid")))?;
        Ok(sound)
    }
}
fn number(
    group: &adw::PreferencesGroup,
    title: &str,
    name: &str,
    value: f64,
    maximum: f64,
    step: f64,
    digits: u32,
) -> Number {
    let row = adw::ActionRow::builder().title(title).build();
    let spin = gtk::SpinButton::with_range(0.0, maximum, step);
    spin.set_digits(digits);
    spin.set_numeric(true);
    spin.set_value(value);
    spin.set_valign(gtk::Align::Center);
    spin.set_widget_name(name);
    spin.update_property(&[gtk::accessible::Property::Label(title)]);
    row.add_suffix(&spin);
    group.add(&row);
    let changed = Rc::new(Cell::new(false));
    let edited = changed.clone();
    let initial_text = spin.text();
    spin.connect_changed(move |spin| {
        if spin.text() != initial_text {
            edited.set(true);
        }
    });
    Number {
        widget: spin,
        changed,
        original: value,
    }
}
pub(super) fn edit(
    parent: &impl IsA<gtk::Widget>,
    sound: Sound,
    categories: &[Category],
    sounds: &[Sound],
    submit: Submit,
    snapshots: Option<super::soundboard_waveform::SnapshotReader>,
) -> adw::Dialog {
    let title = tr("soundboard-edit-sound");
    let (dialog, navigation) = navigation_dialog(&title, 480, 620);
    let (page, header, body) = page(&title);
    cancel(&header, &dialog);
    let save = action(&header, &tr("soundboard-save"));
    save.set_widget_name("soundboard-save-edit");
    let details = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder()
        .title(tr("soundboard-name"))
        .text(&sound.name)
        .build();
    name.set_widget_name("soundboard-edit-name");
    details.add(&name);
    let mut category_ids = vec![None];
    let mut labels = vec![tr("soundboard-uncategorized")];
    for category in categories {
        category_ids.push(Some(category.id.clone()));
        labels.push(category.name.clone());
    }
    // Preserve a stale assignment rather than silently clearing it. The
    // controller validates it against the current library when Save is used.
    if !category_ids.contains(&sound.category) {
        category_ids.push(sound.category.clone());
        labels.push(tr("soundboard-category-unavailable"));
    }
    let category = adw::ComboRow::builder()
        .title(tr("soundboard-category"))
        .model(&gtk::StringList::new(
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
        .selected(
            category_ids
                .iter()
                .position(|id| id == &sound.category)
                .unwrap() as u32,
        )
        .build();
    category.set_widget_name("soundboard-edit-category");
    details.add(&category);
    let shortcut = adw::EntryRow::builder()
        .title(tr("soundboard-shortcut"))
        .text(sound.shortcut.as_deref().unwrap_or(""))
        .build();
    shortcut.set_widget_name("soundboard-edit-shortcut");
    details.add(&shortcut);
    details.set_description(Some(&tr("soundboard-shortcut-help")));
    let other_shortcuts = sounds
        .iter()
        .filter(|other| other.id != sound.id)
        .filter_map(|other| other.shortcut.as_deref())
        .filter_map(|shortcut| crate::sound_shortcuts::normalize(shortcut).ok().flatten())
        .collect();
    body.append(&details);
    let level = adw::PreferencesGroup::builder()
        .title(tr("soundboard-volume-group"))
        .build();
    let gain = number(
        &level,
        &tr("soundboard-volume-percent"),
        "soundboard-edit-gain",
        sound.playback.gain as f64 * 100.0,
        100.0,
        1.0,
        0,
    );
    body.append(&level);
    let trim = adw::PreferencesGroup::builder()
        .title(tr("soundboard-range"))
        .description(tr("soundboard-range-description"))
        .build();
    let duration = sound.frames as f64 / 48000.0;
    let start = number(
        &trim,
        &tr("soundboard-start"),
        "soundboard-edit-start",
        sound.playback.start as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    let end = number(
        &trim,
        &tr("soundboard-end"),
        "soundboard-edit-end",
        sound.playback.end as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    body.append(&trim);
    let fades = adw::PreferencesGroup::builder()
        .title(tr("soundboard-fades"))
        .description(tr("soundboard-fades-description"))
        .build();
    let fade_in = number(
        &fades,
        &tr("soundboard-fade-in"),
        "soundboard-edit-fade-in",
        sound.playback.fade_in as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    let fade_out = number(
        &fades,
        &tr("soundboard-fade-out"),
        "soundboard-edit-fade-out",
        sound.playback.fade_out as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    body.append(&fades);
    let feedback = gtk::Label::builder().wrap(true).xalign(0.0).build();
    body.append(&feedback);
    let hint = gtk::Label::builder()
        .label(tr("soundboard-edit-hint"))
        .wrap(true)
        .xalign(0.0)
        .build();
    hint.add_css_class("dim-label");
    body.append(&hint);
    let form = Rc::new(Form {
        original: sound,
        name,
        shortcut,
        other_shortcuts,
        category,
        category_ids,
        start,
        end,
        fade_in,
        fade_out,
        gain,
    });
    if let Some(snapshots) = snapshots {
        let weak_form = Rc::downgrade(&form);
        let range = Rc::new(move || {
            weak_form
                .upgrade()
                .map_or((0.0, 0.0), |form| (form.start.value(), form.end.value()))
        });
        let weak_form = Rc::downgrade(&form);
        let set_edge = Rc::new(move |is_start: bool, value: f64| {
            if let Some(form) = weak_form.upgrade() {
                let number = if is_start { &form.start } else { &form.end };
                // Five decimal places survive SpinButton::update at 48 kHz,
                // including a selection only one frame long.
                number.widget.set_digits(5);
                number.changed.set(true);
                number.widget.set_value(value);
            }
        });
        let (preview, drawing) = super::soundboard_waveform::create(
            &dialog,
            &form.original,
            submit.clone(),
            snapshots,
            range,
            set_edge,
        );
        body.insert_child_after(&preview, Some(&details));
        for number in [&form.start, &form.end] {
            let drawing = drawing.downgrade();
            number.widget.connect_value_changed(move |_| {
                if let Some(drawing) = drawing.upgrade() {
                    drawing.queue_draw();
                }
            });
        }
    }
    let weak_form = Rc::downgrade(&form);
    let weak_save = save.downgrade();
    let weak_feedback = feedback.downgrade();
    let validate: Rc<dyn Fn()> = Rc::new(move || {
        let (Some(form), Some(save), Some(feedback)) = (
            weak_form.upgrade(),
            weak_save.upgrade(),
            weak_feedback.upgrade(),
        ) else {
            return;
        };
        match form.read() {
            Ok(_) => {
                save.set_sensitive(true);
                feedback.set_text("");
                feedback.set_visible(false);
            }
            Err(error) => {
                save.set_sensitive(false);
                feedback.set_text(&error.message);
                feedback.set_visible(true);
            }
        }
    });
    for spin in [
        &form.start,
        &form.end,
        &form.fade_in,
        &form.fade_out,
        &form.gain,
    ] {
        let validate = validate.clone();
        spin.widget.connect_value_changed(move |_| validate());
    }
    let changed = validate.clone();
    form.name.connect_changed(move |_| changed());
    let changed = validate.clone();
    form.shortcut.connect_changed(move |_| changed());
    validate();
    let weak = dialog.downgrade();
    save.connect_clicked(move |_| {
        for spin in [
            &form.start,
            &form.end,
            &form.fade_in,
            &form.fade_out,
            &form.gain,
        ] {
            spin.widget.update();
        }
        let Ok(sound) = form.read() else {
            return;
        };
        submit(AppCommand::EditSound {
            expected: form.original.clone(),
            sound,
        });
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    navigation.push(&page);
    dialog.present(Some(parent));
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::descendants;
    use openwave_core::soundboard::{Playback, PlaybackMode};
    use std::cell::RefCell;
    fn pump() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn waveform_editor_matches_requests_retries_and_cancels_without_editing_sound() {
        use openwave_core::{
            model::{AppSnapshot, Lifecycle, SoundWaveformPreview},
            soundboard::{Waveform, WaveformPeak},
        };
        use std::sync::Arc;
        adw::init().unwrap();
        let window = adw::Window::builder()
            .title("OpenWave waveform drag test")
            .decorated(false)
            .default_width(620)
            .default_height(800)
            .build();
        window.present();
        let sound = Sound {
            id: "wave".into(),
            name: "Reaction".into(),
            category: None,
            asset: "a".repeat(64),
            image: None,
            frames: 96000,
            shortcut: None,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 12000,
                end: 72000,
                fade_in: 0,
                fade_out: 0,
                gain: 1.0,
            },
        };
        let snapshot = Rc::new(RefCell::new(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            ..AppSnapshot::default()
        })));
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let current = snapshot.clone();
        let dialog = edit(
            &window,
            sound,
            &[],
            &[],
            Rc::new(move |command| collected.borrow_mut().push(command)),
            Some(Rc::new(move || Some(current.borrow().clone()))),
        );
        mapped(&dialog);
        let request = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundWaveform { request, sound } => {
                assert_eq!(sound, "wave");
                request
            }
            _ => panic!("expected waveform request"),
        };
        let status = descendants::<gtk::Label>(&dialog)
            .into_iter()
            .find(|widget| widget.widget_name() == "soundboard-waveform-status")
            .unwrap();
        let retry = descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|widget| widget.widget_name() == "soundboard-waveform-retry")
            .unwrap();
        assert!(status.text().contains("Loading"));
        let peaks = Arc::new(Waveform {
            frames: 96000,
            peaks: (0..256)
                .map(|i| {
                    let amplitude = 0.1 + ((i as f32 * 0.075).sin().abs() * 0.7);
                    WaveformPeak {
                        min: -amplitude,
                        max: amplitude,
                    }
                })
                .collect(),
        });
        let publish = |token: String, result| {
            let mut next = (**snapshot.borrow()).clone();
            next.soundboard_waveform = Some(Arc::new(SoundWaveformPreview {
                request: token,
                sound: "wave".into(),
                result: Some(result),
            }));
            *snapshot.borrow_mut() = Arc::new(next);
            pump();
        };
        publish("obsolete".into(), Ok(peaks.clone()));
        assert!(status.text().contains("Loading"));
        publish(
            request.clone(),
            Err(OperationError::unavailable("Fixture decoder error.")),
        );
        assert!(status.text().contains("Fixture decoder error"));
        assert!(retry.is_visible());
        retry.emit_clicked();
        let replacement = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundWaveform { request, .. } => request,
            _ => panic!("expected retry"),
        };
        assert_ne!(replacement, request);
        publish(request, Ok(peaks.clone()));
        assert!(status.text().contains("Loading"));
        publish(replacement.clone(), Ok(peaks));
        assert!(status.text().contains("Full sound"));
        assert!(!retry.is_visible());
        assert!(commands.borrow().is_empty());
        if std::path::Path::new("/work/evidence").is_dir() {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/soundboard-waveform.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        // Exercise the gesture callbacks on the mapped editor. This is a
        // signal-level regression, not a physical pointer test.
        let drawing = descendants::<gtk::DrawingArea>(&dialog)
            .into_iter()
            .find(|widget| widget.widget_name() == "soundboard-waveform")
            .unwrap();
        let controllers = drawing.observe_controllers();
        let drag = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index)?.downcast::<gtk::GestureDrag>().ok())
            .next()
            .unwrap();
        let spin = |name| {
            descendants::<gtk::SpinButton>(&dialog)
                .into_iter()
                .find(|widget| widget.widget_name() == name)
                .unwrap()
        };
        let start = spin("soundboard-edit-start");
        let end = spin("soundboard-edit-end");
        let width = f64::from(drawing.width());
        assert!(width > 0.0);
        let bounds = drawing.compute_bounds(&window).expect("mapped waveform");
        let found = std::process::Command::new("timeout")
            .args([
                "5",
                "xdotool",
                "search",
                "--onlyvisible",
                "--name",
                "^OpenWave waveform drag test$",
            ])
            .output()
            .expect("private X11 tooling");
        assert!(found.status.success());
        let ids = String::from_utf8(found.stdout).unwrap();
        let ids: Vec<_> = ids.lines().collect();
        assert_eq!(ids.len(), 1, "unique waveform test window");
        let x = (f64::from(bounds.x()) + width * 0.125).round() as i32;
        let y = (bounds.y() + bounds.height() / 2.0).round() as i32;
        let distance = (width * 0.125).round() as i32;
        let mut input = std::process::Command::new("timeout");
        input.args([
            "5",
            "xdotool",
            "mousemove",
            "--window",
            ids[0],
            &x.to_string(),
            &y.to_string(),
            "mousedown",
            "1",
            "sleep",
            "0.1",
        ]);
        for step in 1..=8 {
            input.args([
                "mousemove",
                "--window",
                ids[0],
                &(x + distance * step / 8).to_string(),
                &y.to_string(),
                "sleep",
                "0.05",
            ]);
        }
        input.args(["mouseup", "1"]);
        let mut mouse = input.spawn().expect("pointer injection");
        loop {
            pump();
            if let Some(status) = mouse.try_wait().unwrap() {
                assert!(status.success(), "bounded pointer injection");
                break;
            }
        }
        pump();
        assert!(
            (start.value() - (0.25 + 2.0 * f64::from(distance) / width)).abs() < 1.0 / 48000.0,
            "real pointer must move the selected start edge: {}",
            start.value()
        );
        assert_eq!(end.value(), 1.5);
        assert!(
            commands.borrow().is_empty(),
            "pointer editing must not submit or play"
        );
        start.set_value(0.25);
        let gesture = |x: f64, dx: f64| {
            drag.emit_by_name::<()>("drag-begin", &[&x, &60.0f64]);
            drag.emit_by_name::<()>("drag-update", &[&dx, &0.0f64]);
            drag.emit_by_name::<()>("drag-end", &[&dx, &0.0f64]);
        };
        gesture(width * 0.5, width);
        assert_eq!(start.value(), 0.25, "dragging away from edges does nothing");
        gesture(width * 0.125, width * 0.125);
        assert_eq!(start.value(), 0.5);
        assert_eq!(end.value(), 1.5);
        gesture(width * 0.25, width * 2.0);
        start.update();
        assert_eq!((start.value() * 48000.0).round() as usize, 71999);
        gesture(start.value() / 2.0 * width, -width * 2.0);
        assert_eq!(start.value(), 0.0);
        gesture(width * 0.75, -width * 2.0);
        end.update();
        assert_eq!((end.value() * 48000.0).round() as usize, 1);
        assert!(
            descendants::<gtk::Button>(&dialog)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-save-edit")
                .unwrap()
                .is_sensitive(),
            "one frame remains saveable"
        );
        assert!(
            commands.borrow().is_empty(),
            "dragging only edits the local form"
        );
        descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Cancel"))
            .unwrap()
            .emit_clicked();
        pump();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::CancelSoundWaveform { request } if request == replacement)
        );
        assert!(
            commands.borrow().is_empty(),
            "preview and cancellation must not edit or play the sound"
        );
        window.destroy();
    }
    fn mapped(dialog: &adw::Dialog) {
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while frames.get() < 3 {
            assert!(std::time::Instant::now() < deadline);
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(dialog.is_mapped());
    }
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn category_creation_validates_name_and_submits_only_on_confirmation() {
        adw::init().unwrap();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let parent = adw::Window::new();
        parent.present();
        let dialog = create_category(
            &parent,
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        mapped(&dialog);
        let create = descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-create-category")
            .unwrap();
        let name = descendants::<adw::EntryRow>(&dialog)
            .into_iter()
            .find(|entry| entry.widget_name() == "soundboard-category-name")
            .unwrap();
        assert!(!create.is_sensitive());
        name.set_text("  ");
        assert!(!create.is_sensitive());
        name.set_text(&"ä".repeat(129));
        assert!(!create.is_sensitive());
        name.set_text(" Effects ");
        assert!(create.is_sensitive());
        assert!(commands.borrow().is_empty());
        create.emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::CreateSoundCategory { name } if name == "Effects")
        );
        let expected = Category {
            id: "effects".into(),
            name: "Effects".into(),
        };
        let collected = commands.clone();
        let dialog = edit_category(
            &parent,
            Some(expected.clone()),
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        mapped(&dialog);
        let name = descendants::<adw::EntryRow>(&dialog)
            .into_iter()
            .find(|entry| entry.widget_name() == "soundboard-category-name")
            .unwrap();
        assert_eq!(name.text(), "Effects");
        name.set_text("Reactions");
        assert!(commands.borrow().is_empty());
        descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.widget_name() == "soundboard-create-category")
            .unwrap()
            .emit_clicked();
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::RenameSoundCategory { expected: old, name } if old == expected && name == "Reactions")
        );
        parent.close();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn editor_preserves_unedited_precision_and_checks_trim_before_saving() {
        adw::init().unwrap();
        let sound = Sound {
            id: "sound".into(),
            name: "<b>Applause</b> &amp; echo".into(),
            category: None,
            asset: "a".repeat(64),
            image: None,
            frames: 96001,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 1,
                end: 96001,
                fade_in: 1,
                fade_out: 7,
                gain: 0.33333334,
            },
            shortcut: None,
        };
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let submit: Submit = Rc::new(move |command| collected.borrow_mut().push(command));
        let window = adw::Window::builder()
            .default_width(620)
            .default_height(720)
            .build();
        window.present();
        let categories = vec![Category {
            id: "effects".into(),
            name: "<Music> & effects".into(),
        }];
        let dialog = edit(
            &window,
            sound.clone(),
            &categories,
            &[],
            submit.clone(),
            None,
        );
        mapped(&dialog);
        assert_eq!(
            descendants::<adw::EntryRow>(&dialog)
                .into_iter()
                .find(|row| row.widget_name() == "soundboard-edit-name")
                .unwrap()
                .text(),
            sound.name,
            "editable sound names are literal text"
        );
        let button = |dialog: &adw::Dialog| {
            descendants::<gtk::Button>(dialog)
                .into_iter()
                .find(|button| button.widget_name() == "soundboard-save-edit")
                .unwrap()
        };
        assert!(commands.borrow().is_empty());
        button(&dialog).emit_clicked();
        let AppCommand::EditSound {
            expected,
            sound: unchanged,
        } = commands.borrow_mut().remove(0)
        else {
            panic!("expected sound edit");
        };
        assert_eq!(expected, sound);
        assert_eq!(
            unchanged, sound,
            "formatting must not quantize untouched metadata"
        );
        let dialog = edit(&window, sound.clone(), &categories, &[], submit, None);
        mapped(&dialog);
        let shortcut_help = descendants::<gtk::Label>(&dialog)
            .into_iter()
            .find(|label| {
                label
                    .text()
                    .starts_with("Shortcuts work while OpenWave is active.")
            })
            .expect("shortcut instructions must render as text, not invalid markup");
        assert!(shortcut_help.is_mapped());
        assert!(shortcut_help.text().contains("<Control>F8"));
        let shortcut = descendants::<adw::EntryRow>(&dialog)
            .into_iter()
            .find(|row| row.widget_name() == "soundboard-edit-shortcut")
            .unwrap();
        shortcut.set_text("a");
        assert!(!button(&dialog).is_sensitive());
        shortcut.set_text("F8");
        assert!(button(&dialog).is_sensitive());
        let category = descendants::<adw::ComboRow>(&dialog)
            .into_iter()
            .find(|row| row.widget_name() == "soundboard-edit-category")
            .unwrap();
        category.set_selected(1);
        assert!(
            descendants::<gtk::Label>(&category)
                .iter()
                .any(|label| label.text() == categories[0].name),
            "selected category names are literal text"
        );
        let spin = |name: &str| {
            descendants::<gtk::SpinButton>(&dialog)
                .into_iter()
                .find(|spin| spin.widget_name() == name)
                .unwrap()
        };
        spin("soundboard-edit-start").set_value(1.0);
        spin("soundboard-edit-end").set_value(0.5);
        assert!(!button(&dialog).is_sensitive());
        spin("soundboard-edit-end").set_value(1.5);
        spin("soundboard-edit-fade-in").set_value(0.6);
        assert!(!button(&dialog).is_sensitive());
        spin("soundboard-edit-fade-in").set_value(0.1);
        spin("soundboard-edit-gain").set_value(50.0);
        assert!(button(&dialog).is_sensitive());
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
                        "/work/evidence/soundboard-editor.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        button(&dialog).emit_clicked();
        let AppCommand::EditSound { sound: changed, .. } = commands.borrow_mut().remove(0) else {
            panic!("expected sound edit");
        };
        assert_eq!(changed.category.as_deref(), Some("effects"));
        assert_eq!(
            changed.name, sound.name,
            "presentation must not escape the stored name"
        );
        assert_eq!(changed.shortcut.as_deref(), Some("F8"));
        assert_eq!(
            (
                changed.playback.start,
                changed.playback.end,
                changed.playback.fade_in
            ),
            (48000, 72000, 4800)
        );
        assert_eq!(changed.playback.fade_out, 7);
        assert_eq!(changed.playback.gain, 0.5);
        window.destroy();
    }
}

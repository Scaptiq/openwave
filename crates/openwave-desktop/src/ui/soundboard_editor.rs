use super::components::editor::{action, cancel, navigation_dialog, page};
use crate::Submit;
use adw::prelude::*;
use openwave_core::{
    model::{OperationError, Result},
    soundboard::library::Sound,
};
use openwave_runtime::controller::AppCommand;
use std::{cell::Cell, rc::Rc};

struct Number {
    widget: gtk::SpinButton,
    changed: Rc<Cell<bool>>,
    original: f64,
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
        if sound.name.is_empty() || sound.name.len() > 256 || sound.name.contains('\0') {
            return Err(OperationError::invalid(
                "Enter a name. If the name is long, shorten it.",
            ));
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
        sound.playback.validate_frames(sound.frames).map_err(|_| OperationError::invalid(
            "End must be after start, within the sound. Each fade must fit inside the selected range."
        ))?;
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
pub(super) fn edit(parent: &impl IsA<gtk::Widget>, sound: Sound, submit: Submit) -> adw::Dialog {
    let (dialog, navigation) = navigation_dialog("Edit sound", 480, 620);
    let (page, header, body) = page("Edit sound");
    cancel(&header, &dialog);
    let save = action(&header, "Save");
    save.set_widget_name("soundboard-save-edit");
    let details = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder()
        .title("Name")
        .text(&sound.name)
        .build();
    name.set_widget_name("soundboard-edit-name");
    details.add(&name);
    body.append(&details);
    let level = adw::PreferencesGroup::builder().title("Volume").build();
    let gain = number(
        &level,
        "Volume (%)",
        "soundboard-edit-gain",
        sound.playback.gain as f64 * 100.0,
        100.0,
        1.0,
        0,
    );
    body.append(&level);
    let trim = adw::PreferencesGroup::builder()
        .title("Playback range")
        .description("Times are measured from the beginning of the sound.")
        .build();
    let duration = sound.frames as f64 / 48000.0;
    let start = number(
        &trim,
        "Start (seconds)",
        "soundboard-edit-start",
        sound.playback.start as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    let end = number(
        &trim,
        "End (seconds)",
        "soundboard-edit-end",
        sound.playback.end as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    body.append(&trim);
    let fades = adw::PreferencesGroup::builder()
        .title("Fades")
        .description(
            "Fade from silence at the start and to silence at the end of the selected range.",
        )
        .build();
    let fade_in = number(
        &fades,
        "Fade in (seconds)",
        "soundboard-edit-fade-in",
        sound.playback.fade_in as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    let fade_out = number(
        &fades,
        "Fade out (seconds)",
        "soundboard-edit-fade-out",
        sound.playback.fade_out as f64 / 48000.0,
        duration,
        0.001,
        3,
    );
    body.append(&fades);
    let feedback = gtk::Label::builder().wrap(true).xalign(0.0).build();
    body.append(&feedback);
    let hint = gtk::Label::builder().label("Changes apply the next time this sound starts. The original audio file stays unchanged.").wrap(true).xalign(0.0).build();
    hint.add_css_class("dim-label");
    body.append(&hint);
    let form = Rc::new(Form {
        original: sound,
        name,
        start,
        end,
        fade_in,
        fade_out,
        gain,
    });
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
    fn editor_preserves_unedited_precision_and_checks_trim_before_saving() {
        adw::init().unwrap();
        let sound = Sound {
            id: "sound".into(),
            name: "Applause".into(),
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
        let dialog = edit(&window, sound.clone(), submit.clone());
        mapped(&dialog);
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
        let dialog = edit(&window, sound.clone(), submit);
        mapped(&dialog);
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

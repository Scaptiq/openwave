use adw::prelude::*;
use glib::variant::ToVariant;
use openwave_core::model::{AppSnapshot, Lifecycle, OperationError, Result};
use openwave_core::soundboard::library::Library;
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

pub(crate) fn normalize(text: &str) -> Result<Option<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (key, modifiers) = gtk::accelerator_parse(text)
        .ok_or_else(|| OperationError::invalid("Use a shortcut such as <Control>F8 or F8."))?;
    let function_key = key
        .name()
        .and_then(|name| name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()))
        .is_some_and(|number| (1..=35).contains(&number));
    let modified = modifiers.intersects(
        gtk::gdk::ModifierType::CONTROL_MASK
            | gtk::gdk::ModifierType::ALT_MASK
            | gtk::gdk::ModifierType::SUPER_MASK
            | gtk::gdk::ModifierType::META_MASK,
    );
    if !gtk::accelerator_valid(key, modifiers) || (!modified && !function_key) {
        return Err(OperationError::invalid(
            "Use Ctrl, Alt or Super with a key, or a function key.",
        ));
    }
    let normalized = gtk::accelerator_name(key, modifiers).to_string();
    if normalized.len() > 128 {
        return Err(OperationError::invalid("Shortcut is too long."));
    }
    Ok(Some(normalized))
}

type Bindings = BTreeMap<String, String>;

fn prepare(library: &Library) -> Bindings {
    let mut candidates = BTreeMap::<String, Vec<String>>::new();
    for sound in &library.sounds {
        if let Some(shortcut) = &sound.shortcut {
            if let Ok(Some(shortcut)) = normalize(shortcut) {
                candidates
                    .entry(shortcut)
                    .or_default()
                    .push(sound.id.clone());
            }
        }
    }
    // Aliases in externally edited libraries must never dispatch two sounds.
    candidates
        .into_iter()
        .filter(|(_, sounds)| sounds.len() == 1)
        .map(|(shortcut, sounds)| {
            (
                gio::Action::print_detailed_name("app.play-sound", Some(&sounds[0].to_variant()))
                    .to_string(),
                shortcut,
            )
        })
        .collect()
}

pub(crate) struct SoundShortcuts {
    app: adw::Application,
    installed: RefCell<Bindings>,
    prepared: RefCell<Option<(Arc<Library>, Bindings)>>,
}
impl SoundShortcuts {
    pub fn new(app: &adw::Application) -> Self {
        Self {
            app: app.clone(),
            installed: RefCell::new(BTreeMap::new()),
            prepared: RefCell::new(None),
        }
    }
    pub fn refresh(&self, snapshot: &AppSnapshot) {
        let enabled = matches!(snapshot.lifecycle, Lifecycle::Running)
            && snapshot.soundboard_output.is_some()
            && snapshot.soundboard_loading.is_none();
        let mut prepared = self.prepared.borrow_mut();
        if let Some(library) = snapshot.soundboard.known().filter(|_| enabled) {
            // Meter and playhead snapshots share the immutable library. Avoid
            // parsing/allocating every accelerator again at their update rate.
            if prepared
                .as_ref()
                .is_none_or(|(previous, _)| !Arc::ptr_eq(previous, library))
            {
                *prepared = Some((library.clone(), prepare(library)));
            }
        } else {
            *prepared = None;
        }
        let empty = Bindings::new();
        let next = prepared.as_ref().map_or(&empty, |(_, bindings)| bindings);
        if *self.installed.borrow() == *next {
            return;
        }
        for action in self.installed.borrow().keys() {
            self.app.set_accels_for_action(action, &[]);
        }
        let mut installed = BTreeMap::new();
        for (action, shortcut) in next {
            if self.app.actions_for_accel(shortcut).is_empty() {
                self.app.set_accels_for_action(action, &[shortcut]);
                installed.insert(action.clone(), shortcut.clone());
            } else {
                log::warn!("Soundboard shortcut {shortcut} conflicts with an application action");
            }
        }
        *self.installed.borrow_mut() = installed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        model::{NodeIdentity, Observation},
        soundboard::{
            Playback, PlaybackMode,
            library::{Library, Sound},
        },
    };
    use std::sync::Arc;
    fn pump() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    fn press(key: &str) {
        let found = std::process::Command::new("timeout")
            .args([
                "5",
                "xdotool",
                "search",
                "--onlyvisible",
                "--name",
                "^OpenWave shortcut test$",
            ])
            .output()
            .unwrap();
        assert!(found.status.success());
        let id = String::from_utf8(found.stdout).unwrap();
        let ids: Vec<_> = id.lines().collect();
        assert_eq!(ids.len(), 1);
        assert!(
            std::process::Command::new("timeout")
                .args([
                    "5",
                    "xdotool",
                    "windowfocus",
                    "--sync",
                    ids[0],
                    "key",
                    "--clearmodifiers",
                    key
                ])
                .status()
                .unwrap()
                .success()
        );
        pump();
    }
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn shortcuts_normalize_rebind_and_disable_conflicts_and_unavailable_targets() {
        adw::init().unwrap();
        assert_eq!(normalize(" ").unwrap(), None);
        assert!(normalize("a").is_err());
        assert!(normalize("not a shortcut").is_err());
        assert_eq!(
            normalize("<Ctrl>F8").unwrap(),
            normalize("<Control>F8").unwrap()
        );
        let app = adw::Application::builder()
            .application_id("com.github.openwave.ShortcutTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let seen = std::rc::Rc::new(RefCell::new(Vec::<String>::new()));
        let received = seen.clone();
        let play = gio::SimpleAction::new("play-sound", Some(glib::VariantTy::STRING));
        play.connect_activate(move |_, parameter| {
            received
                .borrow_mut()
                .push(parameter.unwrap().get::<String>().unwrap())
        });
        app.add_action(&play);
        let window = adw::ApplicationWindow::builder()
            .application(&app)
            .title("OpenWave shortcut test")
            .default_width(420)
            .default_height(240)
            .build();
        window.present();
        pump();
        let shortcuts = SoundShortcuts::new(&app);
        let mut library = Library::default();
        library.sounds.push(Sound {
            id: "first".into(),
            name: "First".into(),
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
            shortcut: Some("F8".into()),
        });
        let mut snapshot = AppSnapshot::default();
        snapshot.lifecycle = Lifecycle::Running;
        snapshot.soundboard_output = Some(NodeIdentity {
            server_cookie: 1,
            object_serial: "2".into(),
        });
        snapshot.soundboard = Observation::Known(Arc::new(library.clone()));
        shortcuts.refresh(&snapshot);
        assert_eq!(app.actions_for_accel("F8").len(), 1);
        assert!(app.actions_for_accel("F8")[0].contains("first"));
        press("F8");
        assert_eq!(seen.borrow().as_slice(), ["first"]);
        seen.borrow_mut().clear();
        library.sounds[0].shortcut = Some("F9".into());
        snapshot.soundboard = Observation::Known(Arc::new(library.clone()));
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("F8").is_empty());
        assert_eq!(app.actions_for_accel("F9").len(), 1);
        press("F8");
        assert!(seen.borrow().is_empty());
        press("F9");
        assert_eq!(seen.borrow().as_slice(), ["first"]);
        seen.borrow_mut().clear();
        let mut duplicate = library.sounds[0].clone();
        duplicate.id = "second".into();
        duplicate.shortcut = Some("<Ctrl>F8".into());
        library.sounds[0].shortcut = Some("<Control>F8".into());
        library.sounds.push(duplicate);
        snapshot.soundboard = Observation::Known(Arc::new(library.clone()));
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("F9").is_empty());
        assert!(app.actions_for_accel("<Control>F8").is_empty());
        press("ctrl+F8");
        assert!(seen.borrow().is_empty());
        library.sounds.pop();
        snapshot.soundboard = Observation::Known(Arc::new(library));
        shortcuts.refresh(&snapshot);
        assert_eq!(app.actions_for_accel("<Control>F8").len(), 1);
        press("ctrl+F8");
        assert_eq!(seen.borrow().as_slice(), ["first"]);
        seen.borrow_mut().clear();
        snapshot.soundboard_output = None;
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("<Control>F8").is_empty());
        press("ctrl+F8");
        assert!(seen.borrow().is_empty());
        window.destroy();
    }
}

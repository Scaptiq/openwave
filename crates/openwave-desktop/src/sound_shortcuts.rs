use adw::prelude::*;
use glib::variant::ToVariant;
use openwave_core::model::{AppSnapshot, Lifecycle, OperationError, Result};
use std::{cell::RefCell, collections::BTreeMap};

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

pub(crate) struct SoundShortcuts {
    app: adw::Application,
    installed: RefCell<BTreeMap<String, String>>,
}
impl SoundShortcuts {
    pub fn new(app: &adw::Application) -> Self {
        Self {
            app: app.clone(),
            installed: RefCell::new(BTreeMap::new()),
        }
    }
    pub fn refresh(&self, snapshot: &AppSnapshot) {
        let mut candidates = BTreeMap::<String, Vec<String>>::new();
        if matches!(snapshot.lifecycle, Lifecycle::Running)
            && snapshot.soundboard_output.is_some()
            && snapshot.soundboard_loading.is_none()
        {
            if let Some(library) = snapshot.soundboard.known() {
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
            }
        }
        // Aliases in externally edited libraries must never dispatch two sounds.
        let next: BTreeMap<_, _> = candidates
            .into_iter()
            .filter(|(_, sounds)| sounds.len() == 1)
            .map(|(shortcut, sounds)| {
                (
                    gio::Action::print_detailed_name(
                        "app.play-sound",
                        Some(&sounds[0].to_variant()),
                    )
                    .to_string(),
                    shortcut,
                )
            })
            .collect();
        if *self.installed.borrow() == next {
            return;
        }
        for action in self.installed.borrow().keys() {
            self.app.set_accels_for_action(action, &[]);
        }
        let mut installed = BTreeMap::new();
        for (action, shortcut) in next {
            if self.app.actions_for_accel(&shortcut).is_empty() {
                self.app.set_accels_for_action(&action, &[&shortcut]);
                installed.insert(action, shortcut);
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
        library.sounds[0].shortcut = Some("F9".into());
        snapshot.soundboard = Observation::Known(Arc::new(library.clone()));
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("F8").is_empty());
        assert_eq!(app.actions_for_accel("F9").len(), 1);
        let mut duplicate = library.sounds[0].clone();
        duplicate.id = "second".into();
        duplicate.shortcut = Some("<Ctrl>F8".into());
        library.sounds[0].shortcut = Some("<Control>F8".into());
        library.sounds.push(duplicate);
        snapshot.soundboard = Observation::Known(Arc::new(library.clone()));
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("F9").is_empty());
        assert!(app.actions_for_accel("<Control>F8").is_empty());
        library.sounds.pop();
        snapshot.soundboard = Observation::Known(Arc::new(library));
        shortcuts.refresh(&snapshot);
        assert_eq!(app.actions_for_accel("<Control>F8").len(), 1);
        snapshot.soundboard_output = None;
        shortcuts.refresh(&snapshot);
        assert!(app.actions_for_accel("<Control>F8").is_empty());
    }
}

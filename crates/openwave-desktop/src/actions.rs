use gio::prelude::*;
use glib::{
    Variant,
    variant::{StaticVariantType, ToVariant},
};
use openwave_core::{
    model::{AppSnapshot, MixId, OperationError, Result, SourceId},
    routing::source_groups,
    scenes::SceneId,
};
use openwave_runtime::controller::{AppCommand, RuntimeHandle};
use std::{cell::Cell, rc::Rc};

pub struct ActionCallbacks {
    pub uninstall: Rc<dyn Fn()>,
    pub prepare_uninstall: Rc<dyn Fn(String)>,
}

pub struct ActionRegistry {
    shortcuts: crate::sound_shortcuts::SoundShortcuts,
    background_shortcuts: Rc<crate::global_shortcuts::BackgroundShortcuts>,
    snapshot: gio::SimpleAction,
    control_sources: gio::SimpleAction,
    groups: gio::SimpleAction,
    prepare: gio::SimpleAction,
    revision: Cell<Option<u64>>,
}

impl ActionRegistry {
    pub fn register(
        app: &adw::Application,
        handle: RuntimeHandle,
        callbacks: ActionCallbacks,
    ) -> Self {
        for (name, signature) in [
            ("play-sound", String::static_variant_type()),
            ("stop-sound", String::static_variant_type()),
            ("shuffle-sound-category", String::static_variant_type()),
            (
                "place-sound",
                <(String, String, String)>::static_variant_type(),
            ),
            ("create-sound-category", String::static_variant_type()),
            (
                "rename-sound-category",
                <(String, String, String)>::static_variant_type(),
            ),
            (
                "remove-sound-category",
                <(String, String)>::static_variant_type(),
            ),
            (
                "place-sound-category",
                <(String, String)>::static_variant_type(),
            ),
            ("import-sound", <(String, String)>::static_variant_type()),
            ("set-soundboard-output", String::static_variant_type()),
            ("set-soundboard-volume", f64::static_variant_type()),
            ("set-soundboard-multiple", bool::static_variant_type()),
            ("switch-group", String::static_variant_type()),
            ("set-listening-mix", String::static_variant_type()),
            ("set-listening-output", String::static_variant_type()),
            ("set-source-level", <(String, f64)>::static_variant_type()),
            (
                "adjust-source-level",
                <(String, f64)>::static_variant_type(),
            ),
            (
                "adjust-headphone-level",
                <(String, u64, f64)>::static_variant_type(),
            ),
            (
                "adjust-monitor-mix",
                <(String, u64, i32)>::static_variant_type(),
            ),
            (
                "adjust-mic-gain",
                <(String, u64, i32)>::static_variant_type(),
            ),
            ("toggle-mic-mute", <(String, u64)>::static_variant_type()),
            ("toggle-clipguard", <(String, u64)>::static_variant_type()),
            ("toggle-source-mute", String::static_variant_type()),
            ("adjust-mix-level", <(String, f64)>::static_variant_type()),
            ("toggle-mix-mute", String::static_variant_type()),
            (
                "set-cell-level",
                <(String, String, f64)>::static_variant_type(),
            ),
            (
                "toggle-cell-mute",
                <(String, String)>::static_variant_type(),
            ),
            ("apply-scene", String::static_variant_type()),
            ("save-scene", String::static_variant_type()),
            ("delete-scene", String::static_variant_type()),
            ("toggle-fx", <(String, String)>::static_variant_type()),
        ] {
            let action = gio::SimpleAction::new(name, Some(&signature));
            let runtime = handle.clone();
            action.connect_activate(move |_, parameter| {
                let result = parameter
                    .ok_or_else(|| OperationError::invalid("Missing action parameter"))
                    .and_then(|parameter| command(name, parameter));
                match result {
                    Ok(command) => {
                        if let Err(error) = runtime.submit(command) {
                            log::warn!("Remote {name}: {error}");
                        }
                    }
                    Err(error) => log::warn!("Remote {name}: {error}"),
                }
            });
            app.add_action(&action);
        }
        let snapshot = read_action(app, "snapshot", "{}".to_variant(), &handle);
        let control_sources = read_action(
            app,
            "control-sources",
            r#"{"sources":[]}"#.to_variant(),
            &handle,
        );
        read_action(
            app,
            "control-mixes",
            r#"{"mixes":[]}"#.to_variant(),
            &handle,
        );
        read_action(
            app,
            "control-devices",
            r#"{"devices":[]}"#.to_variant(),
            &handle,
        );
        read_action(app, "soundboard", "{}".to_variant(), &handle);
        let stop = gio::SimpleAction::new("stop-soundboard", None);
        let runtime = handle.clone();
        stop.connect_activate(move |_, _| {
            if let Err(error) = runtime.submit(AppCommand::StopSoundboard) {
                log::warn!("Remote stop-soundboard: {error}");
            }
        });
        app.add_action(&stop);
        for (name, redo) in [("undo-soundboard", false), ("redo-soundboard", true)] {
            let action = gio::SimpleAction::new(name, None);
            let runtime = handle.clone();
            action.connect_activate(move |_, _| {
                let snapshot = runtime.snapshot();
                if let Some(library) = snapshot.soundboard.known() {
                    if let Err(error) = runtime.submit(AppCommand::RestoreSoundboardHistory {
                        expected: library.clone(),
                        redo,
                    }) {
                        log::warn!("Remote {name}: {error}");
                    }
                }
            });
            app.add_action(&action);
        }
        let groups = read_action(
            app,
            "source-groups",
            Vec::<String>::new().to_variant(),
            &handle,
        );
        read_action(app, "scenes", "{}".to_variant(), &handle);
        read_action(app, "levels", "{}".to_variant(), &handle);
        let uninstall = gio::SimpleAction::new("uninstall", None);
        uninstall.connect_activate(move |_, _| (callbacks.uninstall)());
        app.add_action(&uninstall);
        let prepare = gio::SimpleAction::new_stateful(
            "prepare-uninstall",
            Some(&String::static_variant_type()),
            &"idle".to_variant(),
        );
        prepare.connect_change_state(|_, _| {});
        prepare.connect_activate(move |_, parameter| {
            if let Some(identity) = parameter.and_then(|value| value.get::<String>()) {
                (callbacks.prepare_uninstall)(identity);
            }
        });
        app.add_action(&prepare);
        let registry = Self {
            shortcuts: crate::sound_shortcuts::SoundShortcuts::new(app),
            background_shortcuts: crate::global_shortcuts::BackgroundShortcuts::new(app),
            snapshot,
            control_sources,
            groups,
            prepare,
            revision: Cell::new(None),
        };
        registry.refresh(&handle.snapshot());
        registry
    }

    pub fn refresh(&self, snapshot: &AppSnapshot) {
        self.shortcuts.refresh(snapshot);
        self.background_shortcuts.refresh(snapshot);
        if self.revision.get() == Some(snapshot.revision) {
            return;
        }
        match snapshot.action_control_sources() {
            Ok(json) => self.control_sources.set_state(&json.to_variant()),
            Err(error) => log::warn!("Publishing remote source controls: {error}"),
        }
        match snapshot.action_snapshot() {
            Ok(json) => {
                self.snapshot.set_state(&json.to_variant());
                self.groups
                    .set_state(&source_groups(&snapshot.desired.sources).to_variant());
                self.revision.set(Some(snapshot.revision));
            }
            Err(error) => log::warn!("Publishing remote snapshot: {error}"),
        }
    }

    pub fn set_uninstall_state(&self, state: &str) {
        self.prepare.set_state(&state.to_variant());
    }
}

fn read_action(
    app: &adw::Application,
    name: &'static str,
    initial: Variant,
    handle: &RuntimeHandle,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(name, None, &initial);
    action.connect_change_state(|_, _| {});
    let handle = handle.clone();
    action.connect_activate(move |action, _| {
        let snapshot = handle.snapshot();
        if name == "source-groups" {
            action.set_state(&source_groups(&snapshot.desired.sources).to_variant());
            return;
        }
        let result = match name {
            "snapshot" => snapshot.action_snapshot(),
            "control-sources" => snapshot.action_control_sources(),
            "control-mixes" => snapshot.action_control_mixes(),
            "control-devices" => snapshot.action_control_devices(),
            "soundboard" => snapshot.action_soundboard(),
            "scenes" => snapshot.action_scenes(),
            "levels" => snapshot.action_levels(),
            _ => return,
        };
        match result {
            Ok(json) => action.set_state(&json.to_variant()),
            Err(error) => log::warn!("Reading remote {name}: {error}"),
        }
    });
    app.add_action(&action);
    action
}

fn parameter<T: glib::variant::FromVariant>(value: &Variant) -> Result<T> {
    value
        .get()
        .ok_or_else(|| OperationError::invalid("Wrong action parameter type"))
}

fn command(name: &str, value: &Variant) -> Result<AppCommand> {
    Ok(match name {
        "shuffle-sound-category" => {
            let category: String = parameter(value)?;
            AppCommand::ShuffleSoundCategory {
                category: (!category.is_empty()).then_some(category),
            }
        }
        "place-sound" => {
            let (sound, category, before): (String, String, String) = parameter(value)?;
            AppCommand::PlaceSound {
                sound,
                category: (!category.is_empty()).then_some(category),
                before: (!before.is_empty()).then_some(before),
            }
        }
        "create-sound-category" => AppCommand::CreateSoundCategory {
            name: parameter(value)?,
        },
        "rename-sound-category" => {
            let (id, previous, name): (String, String, String) = parameter(value)?;
            AppCommand::RenameSoundCategory {
                expected: openwave_core::soundboard::library::Category { id, name: previous },
                name,
            }
        }
        "remove-sound-category" => {
            let (id, name): (String, String) = parameter(value)?;
            AppCommand::RemoveSoundCategory {
                expected: openwave_core::soundboard::library::Category { id, name },
            }
        }
        "place-sound-category" => {
            let (category, before): (String, String) = parameter(value)?;
            AppCommand::PlaceSoundCategory {
                category,
                before: (!before.is_empty()).then_some(before),
            }
        }
        "play-sound" => AppCommand::PlaySound {
            sound: parameter(value)?,
        },
        "stop-sound" => AppCommand::StopSound {
            sound: parameter(value)?,
        },
        "import-sound" => {
            let (path, name): (String, String) = parameter(value)?;
            if !std::path::Path::new(&path).is_absolute() {
                return Err(OperationError::invalid(
                    "Sound import requires an absolute local path",
                ));
            }
            AppCommand::ImportSound {
                source: path.into(),
                name,
                category: None,
            }
        }
        "set-soundboard-output" => {
            let source: String = parameter(value)?;
            AppCommand::SetSoundboardOutput {
                source: if source.is_empty() {
                    None
                } else {
                    Some(SourceId::new(source)?)
                },
            }
        }
        "set-soundboard-volume" => {
            let gain: f64 = parameter(value)?;
            if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
                return Err(OperationError::invalid(
                    "Soundboard volume must be between 0 and 1",
                ));
            }
            AppCommand::SetSoundboardGain {
                gain: gain as f32,
                timing: openwave_runtime::controller::EditTiming::Immediate,
            }
        }
        "set-soundboard-multiple" => AppCommand::SetSoundboardMultiple {
            enabled: parameter(value)?,
        },
        "switch-group" => AppCommand::SwitchGroup {
            group: parameter(value)?,
        },
        "set-listening-mix" => AppCommand::SetListeningMix {
            mix: MixId::new(parameter::<String>(value)?)?,
        },
        "set-listening-output" => AppCommand::SetListeningOutput {
            choice: parameter(value)?,
        },
        "toggle-source-mute" => AppCommand::ToggleSourceMute {
            source: SourceId::new(parameter::<String>(value)?)?,
        },
        "set-source-level" => {
            let (source, level): (String, f64) = parameter(value)?;
            AppCommand::SetSourceLevel {
                source: SourceId::new(source)?,
                level,
            }
        }
        "adjust-source-level" => {
            let (source, delta): (String, f64) = parameter(value)?;
            if !(-1.0..=1.0).contains(&delta) {
                return Err(OperationError::invalid(
                    "Source level delta must be in -1..1",
                ));
            }
            AppCommand::AdjustSourceLevel {
                source: SourceId::new(source)?,
                delta,
            }
        }
        "adjust-mix-level" => {
            let (mix, delta): (String, f64) = parameter(value)?;
            if !(-1.0..=1.0).contains(&delta) {
                return Err(OperationError::invalid("Mix level delta must be in -1..1"));
            }
            AppCommand::AdjustMixLevel {
                mix: MixId::new(mix)?,
                delta,
            }
        }
        "toggle-mix-mute" => AppCommand::ToggleMixMute {
            mix: MixId::new(parameter::<String>(value)?)?,
        },
        "adjust-headphone-level" => {
            let (device, incarnation, delta_db): (String, u64, f64) = parameter(value)?;
            AppCommand::AdjustHeadphoneLevel {
                device,
                incarnation,
                delta_db,
            }
        }
        "adjust-monitor-mix" => {
            let (device, incarnation, delta_raw): (String, u64, i32) = parameter(value)?;
            AppCommand::AdjustMonitorMix {
                device,
                incarnation,
                delta_raw,
            }
        }
        "adjust-mic-gain" => {
            let (device, incarnation, delta_db): (String, u64, i32) = parameter(value)?;
            AppCommand::AdjustMicGain {
                device,
                incarnation,
                delta_db,
            }
        }
        "toggle-mic-mute" => {
            let (device, incarnation): (String, u64) = parameter(value)?;
            AppCommand::ToggleMicMute {
                device,
                incarnation,
            }
        }
        "toggle-clipguard" => {
            let (device, incarnation): (String, u64) = parameter(value)?;
            AppCommand::ToggleClipguard {
                device,
                incarnation,
            }
        }
        "set-cell-level" => {
            let (source, mix, level): (String, String, f64) = parameter(value)?;
            let source = SourceId::new(source)?;
            let mix = MixId::new(mix)?;
            // Resolve the current mute inside the controller, after any queued toggle.
            AppCommand::SetCellLevel { source, mix, level }
        }
        "toggle-cell-mute" => {
            let (source, mix): (String, String) = parameter(value)?;
            AppCommand::ToggleCellMute {
                source: SourceId::new(source)?,
                mix: MixId::new(mix)?,
            }
        }
        "toggle-fx" => {
            let (source, effect): (String, String) = parameter(value)?;
            AppCommand::ToggleFx {
                source: SourceId::new(source)?,
                effect,
            }
        }
        "save-scene" => AppCommand::SaveScene {
            name: parameter(value)?,
        },
        "apply-scene" => AppCommand::ApplyScene {
            scene: SceneId::new(parameter::<String>(value)?)?,
        },
        "delete-scene" => AppCommand::DeleteScene {
            scene: SceneId::new(parameter::<String>(value)?)?,
        },
        _ => return Err(OperationError::invalid("Unknown remote action")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_level_and_mute_actions_require_typed_stable_mix_ids() {
        assert!(matches!(
            command("adjust-mix-level", &("record", -0.02_f64).to_variant()).unwrap(),
            AppCommand::AdjustMixLevel { mix, delta } if mix.as_str() == "record" && delta == -0.02
        ));
        assert!(matches!(
            command("toggle-mix-mute", &"record".to_variant()).unwrap(),
            AppCommand::ToggleMixMute { mix } if mix.as_str() == "record"
        ));
        for invalid in [f64::NAN, f64::INFINITY, -1.01, 1.01] {
            assert!(command("adjust-mix-level", &("record", invalid).to_variant()).is_err());
        }
        assert!(command("adjust-mix-level", &("record", 1_i32).to_variant()).is_err());
        assert!(command("adjust-mix-level", &("", 0.02_f64).to_variant()).is_err());
        assert!(command("toggle-mix-mute", &"Record Mix".to_variant()).is_err());
        assert!(command("toggle-mix-mute", &42_u32.to_variant()).is_err());
    }

    #[test]
    fn soundboard_actions_validate_types_paths_and_levels() {
        assert!(matches!(
            command("shuffle-sound-category", &"".to_variant()).unwrap(),
            AppCommand::ShuffleSoundCategory { category: None }
        ));
        assert!(
            matches!(command("place-sound", &("sound", "", "next").to_variant()).unwrap(), AppCommand::PlaceSound { sound, category: None, before: Some(before) } if sound == "sound" && before == "next")
        );
        assert!(
            matches!(command("create-sound-category", &"Effects".to_variant()).unwrap(), AppCommand::CreateSoundCategory { name } if name == "Effects")
        );
        assert!(
            matches!(command("rename-sound-category", &("id", "Old", "New").to_variant()).unwrap(), AppCommand::RenameSoundCategory { expected, name } if expected.id == "id" && expected.name == "Old" && name == "New")
        );
        assert!(
            matches!(command("remove-sound-category", &("id", "Old").to_variant()).unwrap(), AppCommand::RemoveSoundCategory { expected } if expected.id == "id" && expected.name == "Old")
        );
        assert!(
            matches!(command("place-sound-category", &("id", "").to_variant()).unwrap(), AppCommand::PlaceSoundCategory { category, before: None } if category == "id")
        );
        assert!(command("rename-sound-category", &("id", "New").to_variant()).is_err());
        assert!(
            matches!(command("play-sound", &"sound".to_variant()).unwrap(), AppCommand::PlaySound { sound } if sound == "sound")
        );
        assert!(matches!(
            command("set-soundboard-output", &"".to_variant()).unwrap(),
            AppCommand::SetSoundboardOutput { source: None }
        ));
        assert!(matches!(
            command("set-soundboard-multiple", &true.to_variant()).unwrap(),
            AppCommand::SetSoundboardMultiple { enabled: true }
        ));
        assert!(matches!(
            command("import-sound", &("/tmp/sound.wav", "Sound").to_variant()).unwrap(),
            AppCommand::ImportSound { .. }
        ));
        assert!(command("import-sound", &("relative.wav", "Sound").to_variant()).is_err());
        assert!(command("play-sound", &42u32.to_variant()).is_err());
        assert!(
            matches!(command("stop-sound", &"sound".to_variant()).unwrap(), AppCommand::StopSound { sound } if sound == "sound")
        );
        assert!(command("stop-sound", &42u32.to_variant()).is_err());
        for gain in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            assert!(command("set-soundboard-volume", &gain.to_variant()).is_err());
        }
        assert!(matches!(
            command("set-soundboard-volume", &0.5f64.to_variant()).unwrap(),
            AppCommand::SetSoundboardGain { gain: 0.5, .. }
        ));
        assert!(matches!(
            command("set-listening-mix", &"stream".to_variant()).unwrap(),
            AppCommand::SetListeningMix { mix } if mix.as_str() == "stream"
        ));
        assert!(command("set-listening-mix", &"".to_variant()).is_err());
        assert!(matches!(
            command("set-listening-output", &"headphones".to_variant()).unwrap(),
            AppCommand::SetListeningOutput { choice } if choice == "headphones"
        ));
        assert!(matches!(
            command("adjust-headphone-level", &("wave_xlr_mk2:test", 42_u64, 1.0_f64).to_variant()).unwrap(),
            AppCommand::AdjustHeadphoneLevel { device, incarnation: 42, delta_db: 1.0 } if device == "wave_xlr_mk2:test"
        ));
        assert!(matches!(
            command("adjust-monitor-mix", &("wave_xlr_mk2:test", 42_u64, -2_i32).to_variant()).unwrap(),
            AppCommand::AdjustMonitorMix { device, incarnation: 42, delta_raw: -2 } if device == "wave_xlr_mk2:test"
        ));
        assert!(matches!(
            command("adjust-mic-gain", &("wave_xlr_mk2:test", 42_u64, -1_i32).to_variant()).unwrap(),
            AppCommand::AdjustMicGain { device, incarnation: 42, delta_db: -1 } if device == "wave_xlr_mk2:test"
        ));
        assert!(matches!(
            command("toggle-mic-mute", &("wave_xlr_mk2:test", 42_u64).to_variant()).unwrap(),
            AppCommand::ToggleMicMute { device, incarnation: 42 } if device == "wave_xlr_mk2:test"
        ));
        assert!(command("toggle-mic-mute", &"wave_xlr_mk2:test".to_variant()).is_err());
        assert!(matches!(
            command("toggle-clipguard", &("wave_xlr_mk2:test", 42_u64).to_variant()).unwrap(),
            AppCommand::ToggleClipguard { device, incarnation: 42 } if device == "wave_xlr_mk2:test"
        ));
        assert!(command("toggle-clipguard", &"wave_xlr_mk2:test".to_variant()).is_err());
        assert!(
            command(
                "adjust-mic-gain",
                &("wave_xlr_mk2:test", 42_u64, -1.0_f64).to_variant()
            )
            .is_err()
        );
        assert!(
            command(
                "adjust-monitor-mix",
                &("wave_xlr_mk2:test", 42_u64, -2.0_f64).to_variant()
            )
            .is_err()
        );
        assert!(
            command(
                "adjust-headphone-level",
                &("wave_xlr_mk2:test", 1.0_f64).to_variant()
            )
            .is_err()
        );
    }
}

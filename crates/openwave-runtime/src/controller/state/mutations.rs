use super::*;
use openwave_core::{effects, model::SourceKind};

impl Controller {
    pub(super) fn apply(&mut self, id: CommandId, command: AppCommand) {
        if self.frozen
            && !matches!(
                command,
                AppCommand::Shutdown
                    | AppCommand::PrepareUninstall { .. }
                    | AppCommand::ConfirmUninstall { .. }
            )
        {
            self.finish(id, CommandOutcome::Cancelled);
            return;
        }
        let soundboard_command = matches!(
            &command,
            AppCommand::RemoveSound { .. }
                | AppCommand::ShuffleSoundCategory { .. }
                | AppCommand::PlaceSound { .. }
                | AppCommand::CreateSoundCategory { .. }
                | AppCommand::RenameSoundCategory { .. }
                | AppCommand::RemoveSoundCategory { .. }
                | AppCommand::PlaceSoundCategory { .. }
                | AppCommand::SetSoundboardOutput { .. }
                | AppCommand::EditSound { .. }
                | AppCommand::SetSoundboardGain { .. }
                | AppCommand::SetSoundboardMultiple { .. }
                | AppCommand::PlaySound { .. }
                | AppCommand::StopSound { .. }
                | AppCommand::StopSoundboard
                | AppCommand::ImportSound { .. }
                | AppCommand::CancelSoundImport { .. }
                | AppCommand::ReloadSoundboard
                | AppCommand::SetSoundArtwork { .. }
                | AppCommand::ClearSoundArtwork { .. }
                | AppCommand::CancelSoundArtwork { .. }
                | AppCommand::RestoreSoundboardHistory { .. }
                | AppCommand::UpdateSoundboard { .. }
        );
        // Admission failures (stale edits, unavailable output, queue pressure)
        // must reach the same surface as later decoding/transport failures.
        // A new Soundboard attempt replaces only its previous command error.
        let target = if soundboard_command {
            self.clear_issue("soundboard-command");
            "soundboard-command"
        } else {
            "command"
        };
        if let Err(error) = self.execute(id, command) {
            if let Some(request) = self.requests.get_mut(&id) {
                request.waiting = false;
            }
            self.operation_failure(Some(id), target.into(), error);
        }
        self.advance_handovers();
        self.finish_if_ready(id);
    }
    fn execute(&mut self, id: CommandId, command: AppCommand) -> Result<()> {
        match command {
            AppCommand::RequestSoundArtwork {
                request,
                sound,
                image,
            } => self.start_sound_artwork_preview(id, request, sound, image)?,
            AppCommand::CancelSoundArtworkPreview { request } => {
                if self
                    .view
                    .soundboard_artwork
                    .as_ref()
                    .is_some_and(|preview| preview.request == request)
                {
                    self.drain_sound_artwork_preview();
                }
            }
            AppCommand::SetSoundArtwork { expected, source } => {
                self.start_sound_artwork(id, expected, source)?
            }
            AppCommand::CancelSoundArtwork { import } => self.cancel_sound_artwork(import)?,
            AppCommand::ClearSoundArtwork { expected } => {
                self.store.preferences.require_writable()?;
                let store = self.soundboard.as_mut().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                store.clear_artwork(&expected)?;
                self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
            AppCommand::RestoreSoundboardHistory { expected, redo } => {
                self.store.preferences.require_writable()?;
                let store = self.soundboard.as_ref().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                if store.current() != expected.as_ref() {
                    return Err(OperationError::new(
                        ErrorCode::Busy,
                        "Soundboard changed; review the current library before restoring",
                    ));
                }
                if !(if redo {
                    store.can_redo()
                } else {
                    store.can_undo()
                }) {
                    return Err(OperationError::unavailable(
                        "No soundboard change can be restored",
                    ));
                }
                let candidate = store.history_candidate(redo)?;
                if candidate.output_source.as_ref().is_some_and(|id| {
                    !self
                        .store
                        .sources
                        .value()
                        .get(id)
                        .is_some_and(Source::accepts_soundboard)
                }) {
                    return Err(OperationError::invalid(
                        "The restored soundboard output channel no longer exists",
                    ));
                }
                self.cancel_pending(|key| *key == PendingKey::SoundboardGain);
                self.drain_sound_import();
                self.drain_sound_artwork();
                self.stop_sound_playback()?;
                let store = self.soundboard.as_mut().expect("validated store");
                if redo {
                    store.redo()?;
                } else {
                    store.undo()?;
                }
                self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
                self.view.soundboard_output = None;
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
            AppCommand::RequestSoundWaveform { request, sound } => {
                self.start_sound_waveform(id, request, sound)?
            }
            AppCommand::CancelSoundWaveform { request } => {
                if self
                    .view
                    .soundboard_waveform
                    .as_ref()
                    .is_some_and(|preview| preview.request == request)
                {
                    self.drain_sound_waveform();
                }
            }
            AppCommand::RemoveSound { expected } => {
                self.store.preferences.require_writable()?;
                let library = self
                    .soundboard
                    .as_ref()
                    .ok_or_else(|| {
                        OperationError::unavailable("Soundboard library is unavailable")
                    })?
                    .current();
                let current = library
                    .sounds
                    .iter()
                    .find(|sound| sound.id == expected.id)
                    .ok_or_else(|| OperationError::unavailable("Sound was already removed"))?;
                if current != &expected {
                    return Err(OperationError::new(
                        ErrorCode::Busy,
                        "Sound changed; review it before removing",
                    ));
                }
                // Stop admission can reject before metadata changes. If saving
                // subsequently fails, the entry remains available for retry but
                // its playback may already have stopped. Never delete its asset.
                self.stop_one_sound(id, &expected.id)?;
                self.edit_soundboard_library(|library| {
                    library.sounds.retain(|sound| sound.id != expected.id);
                    Ok(())
                })?;
            }
            AppCommand::ShuffleSoundCategory { category } => {
                self.shuffle_sound_category(id, category)?
            }
            AppCommand::PlaceSound {
                sound,
                category,
                before,
            } => {
                self.edit_soundboard_library(|library| {
                    library.place_sound(&sound, category.as_deref(), before.as_deref())
                })?;
            }
            AppCommand::CreateSoundCategory { name } => {
                self.edit_soundboard_library(|library| {
                    library
                        .categories
                        .push(openwave_core::soundboard::library::Category {
                            id: uuid::Uuid::new_v4().to_string(),
                            name: name.trim().to_owned(),
                        });
                    Ok(())
                })?;
            }
            AppCommand::RenameSoundCategory { expected, name } => {
                self.edit_soundboard_library(|library| {
                    let category = library
                        .categories
                        .iter_mut()
                        .find(|category| category.id == expected.id)
                        .ok_or_else(|| OperationError::unavailable("Category was removed"))?;
                    if *category != expected {
                        return Err(OperationError::new(
                            ErrorCode::Busy,
                            "Category changed while editing; reopen its editor",
                        ));
                    }
                    category.name = name.trim().to_owned();
                    Ok(())
                })?;
            }
            AppCommand::RemoveSoundCategory { expected } => {
                self.edit_soundboard_library(|library| {
                    let category = library
                        .categories
                        .iter()
                        .find(|category| category.id == expected.id)
                        .ok_or_else(|| OperationError::unavailable("Category was removed"))?;
                    if *category != expected {
                        return Err(OperationError::new(
                            ErrorCode::Busy,
                            "Category changed; review it before removing",
                        ));
                    }
                    library.remove_category(&expected.id);
                    Ok(())
                })?;
            }
            AppCommand::PlaceSoundCategory { category, before } => {
                self.edit_soundboard_library(|library| {
                    let index = library
                        .categories
                        .iter()
                        .position(|entry| entry.id == category)
                        .ok_or_else(|| OperationError::unavailable("Category was removed"))?;
                    if before
                        .as_ref()
                        .is_some_and(|id| !library.categories.iter().any(|entry| &entry.id == id))
                    {
                        return Err(OperationError::unavailable(
                            "Destination category was removed",
                        ));
                    }
                    if before.as_deref() == Some(&category) {
                        return Ok(());
                    }
                    let entry = library.categories.remove(index);
                    let target = before
                        .and_then(|id| library.categories.iter().position(|entry| entry.id == id))
                        .unwrap_or(library.categories.len());
                    library.categories.insert(target, entry);
                    Ok(())
                })?;
            }
            AppCommand::SetSoundboardOutput { source } => {
                self.store.preferences.require_writable()?;
                if source.as_ref().is_some_and(|id| {
                    !self
                        .store
                        .sources
                        .value()
                        .get(id)
                        .is_some_and(Source::accepts_soundboard)
                }) {
                    return Err(OperationError::invalid(
                        "Select an existing app channel for soundboard playback",
                    ));
                }
                let store = self.soundboard.as_mut().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                if store.current().output_source != source {
                    let mut next = store.current().clone();
                    next.output_source = source;
                    store.save_metadata(next)?;
                    self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
                    self.view.soundboard_output = None;
                    self.view.revision = self.view.revision.saturating_add(1);
                    self.dirty = true;
                }
            }
            AppCommand::EditSound { expected, sound } => {
                self.store.preferences.require_writable()?;
                let store = self.soundboard.as_mut().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                let mut next = store.current().clone();
                let current = next
                    .sounds
                    .iter_mut()
                    .find(|entry| entry.id == expected.id)
                    .ok_or_else(|| {
                        OperationError::unavailable("Sound was removed while editing")
                    })?;
                if *current != expected {
                    return Err(OperationError::new(
                        ErrorCode::Busy,
                        "Sound changed while editing; reopen its editor",
                    ));
                }
                if sound.id != expected.id {
                    return Err(OperationError::invalid(
                        "Editing cannot change a sound's identity",
                    ));
                }
                *current = sound;
                store.save_metadata(next)?;
                self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
            AppCommand::SetSoundboardGain { gain, timing } => {
                self.store.preferences.require_writable()?;
                if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
                    return Err(OperationError::invalid(
                        "Soundboard volume must be between 0 and 100 percent",
                    ));
                }
                if self.soundboard.is_none() {
                    return Err(OperationError::unavailable(
                        "Soundboard library is unavailable",
                    ));
                }
                if timing == EditTiming::Debounced {
                    self.defer(
                        PendingKey::SoundboardGain,
                        id,
                        AppCommand::SetSoundboardGain {
                            gain,
                            timing: EditTiming::Immediate,
                        },
                        Duration::from_millis(150),
                    );
                } else {
                    self.cancel_pending(|key| *key == PendingKey::SoundboardGain);
                    self.edit_soundboard_settings(Some(gain), None)?;
                }
            }
            AppCommand::SetSoundboardMultiple { enabled } => {
                self.edit_soundboard_settings(None, Some(enabled))?
            }
            AppCommand::PlaySound { sound } => self.start_sound_playback(id, sound)?,
            AppCommand::StopSound { sound } => self.stop_one_sound(id, &sound)?,
            AppCommand::StopSoundboard => self.stop_sound_playback()?,
            AppCommand::ImportSound {
                source,
                name,
                category,
            } => {
                self.start_sound_import(id, source, name, category)?;
            }
            AppCommand::CancelSoundImport { import } => {
                self.cancel_sound_import(import)?;
            }
            AppCommand::ReloadSoundboard => {
                self.drain_sound_artwork_preview();
                self.drain_sound_artwork();
                self.cancel_pending(|key| *key == PendingKey::SoundboardGain);
                self.view.soundboard_output = None;
                let root = self.store.matrix.path().parent().ok_or_else(|| {
                    OperationError::invalid("Configuration directory is unavailable")
                })?;
                match crate::soundboard::LibraryStore::open(root) {
                    Ok(store) => {
                        self.view.soundboard =
                            Observation::Known(Arc::new(store.current().clone()));
                        self.soundboard = Some(store);
                        self.clear_issue("soundboard");
                    }
                    Err(error) => {
                        self.view.soundboard = Observation::Unknown(error.clone());
                        self.soundboard = None;
                        self.view.revision = self.view.revision.saturating_add(1);
                        self.dirty = true;
                        return Err(error);
                    }
                }
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
            AppCommand::UpdateSoundboard { expected, library } => {
                // Includes the read-only guard after a failed version backup.
                self.store.preferences.require_writable()?;
                let store = self.soundboard.as_mut().ok_or_else(|| {
                    OperationError::unavailable(
                        "Soundboard library is unavailable; repair it before editing",
                    )
                })?;
                if store.current() != expected.as_ref() {
                    return Err(OperationError::new(
                        ErrorCode::Busy,
                        "Soundboard changed after this edit was prepared",
                    ));
                }
                if library.output_source != expected.output_source
                    && library.output_source.as_ref().is_some_and(|id| {
                        !self
                            .store
                            .sources
                            .value()
                            .get(id)
                            .is_some_and(Source::accepts_soundboard)
                    })
                {
                    return Err(OperationError::invalid(
                        "Selected soundboard channel no longer exists",
                    ));
                }
                store.save_metadata((*library).clone())?;
                if library.output_source != expected.output_source {
                    self.view.soundboard_output = None;
                }
                self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
            AppCommand::RestoreBackup { inspection } => {
                self.start_backup(id, backup::Operation::Restore { inspection })?;
            }
            AppCommand::InspectBackup { archive } => {
                self.start_backup(id, backup::Operation::Inspect { archive })?;
            }
            AppCommand::ExportBackup { destination } => {
                let created = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| OperationError::invalid("System clock is before the Unix epoch"))?
                    .as_secs();
                self.start_backup(
                    id,
                    backup::Operation::Export {
                        destination,
                        created,
                    },
                )?;
            }
            AppCommand::AddSource { source } => {
                self.add_source(source, id)?;
            }
            AppCommand::CreateWaveCastInput { name } => {
                let name = name.trim();
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    return Err(OperationError::invalid(
                        "Enter a valid Wave Cast input name",
                    ));
                }
                self.add_source(Source::wavecast_input(name.into()), id)?;
            }
            AppCommand::EditSource { source, changes } => {
                let before = self.store.sources.value().clone();
                let mut candidate = before.clone();
                let old = before
                    .get(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown source"))?;
                if old.is_wavecast_input()
                    && (changes.match_app_names.is_some() || changes.catch_all == Some(true))
                {
                    return Err(OperationError::invalid(
                        "A Wave Cast receive channel cannot claim applications",
                    ));
                }
                let group = changes.group.as_ref().map(|group| group.trim().to_owned());
                let joining_live_group = group.as_ref().is_some_and(|group| {
                    !group.is_empty()
                        && *group != old.group
                        && before.iter().any(|(peer, record)| {
                            peer != &source && record.group == *group && !record.muted
                        })
                });
                let record = candidate
                    .get_mut(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown source"))?;
                if let Some(name) = changes.name {
                    if name.trim().is_empty() {
                        return Err(OperationError::invalid("Source needs a name"));
                    }
                    record.name = name;
                }
                if let Some(icon) = changes.icon_name {
                    if icon != record.icon_name {
                        record
                            .extra
                            .insert("icon_chosen".into(), serde_json::Value::Bool(true));
                    }
                    record.icon_name = icon;
                }
                if let Some(bindings) = changes.match_app_names {
                    if record.kind != SourceKind::App {
                        return Err(OperationError::invalid(
                            "Capture sources cannot have application bindings",
                        ));
                    }
                    record.match_app_names = normalize_bindings(bindings);
                }
                if let Some(node) = changes.node_name {
                    if record.kind != SourceKind::Device {
                        return Err(OperationError::invalid(
                            "Application sources cannot have capture bindings",
                        ));
                    }
                    record.node_name = node;
                }
                if let Some(catch_all) = changes.catch_all {
                    record.extra.insert("catch_all".into(), catch_all.into());
                }
                if let Some(group) = group {
                    record.group = group;
                }
                if joining_live_group {
                    record.muted = true;
                }
                self.cancel_pending(
                    |key| matches!(key, PendingKey::Fx(target) if *target == source),
                );
                self.commit_sources(candidate)?;
                self.sync_mutes(&before, &Origin::User, Some(id));
            }
            AppCommand::RemoveSource { source } => self.remove_source(&source)?,
            AppCommand::OrderSources { order } => {
                let mut remaining = self.store.sources.value().clone();
                let mut ordered = Sources::new();
                for id in order {
                    if let Some(source) = remaining.shift_remove(&id) {
                        ordered.insert(id, source);
                    }
                }
                ordered.extend(remaining);
                self.commit_sources(ordered)?;
            }
            AppCommand::AddMix { mix } => {
                if self.store.mixes.value().contains_key(&mix.id) {
                    return Err(OperationError::invalid("Mix identity already exists"));
                }
                if mix.name.trim().is_empty() {
                    return Err(OperationError::invalid("Mix needs a name"));
                }
                let mut mixes = self.store.mixes.value().clone();
                mixes.insert(mix.id.clone(), mix);
                self.store.mixes.replace(mixes)?;
                self.refresh_desired();
                self.route();
            }
            AppCommand::EditMix { mix, changes } => {
                let mut mixes = self.store.mixes.value().clone();
                let record = mixes
                    .get_mut(&mix)
                    .ok_or_else(|| OperationError::invalid("Unknown mix"))?;
                if let Some(name) = changes.name {
                    if name.trim().is_empty() {
                        return Err(OperationError::invalid("Mix needs a name"));
                    }
                    record.name = name;
                }
                if let Some(description) = changes.description {
                    record.description = description;
                }
                if let Some(subtitle) = changes.subtitle {
                    record.subtitle = subtitle;
                }
                if let Some(icon) = changes.icon_name {
                    record.icon_name = icon;
                }
                self.store.mixes.replace(mixes)?;
                self.refresh_desired();
                self.route();
            }
            AppCommand::RemoveMix { mix } => self.remove_mix(&mix)?,
            AppCommand::OrderMixes { order } => {
                let mut remaining = self.store.mixes.value().clone();
                let mut ordered = Mixes::new();
                for id in order {
                    if let Some(mix) = remaining.shift_remove(&id) {
                        ordered.insert(id, mix);
                    }
                }
                ordered.extend(remaining);
                self.store.mixes.replace(ordered)?;
                self.refresh_desired();
                self.route();
            }
            AppCommand::SetSourceLevel { source, level } => {
                self.set_source_level(&source, command_level(level)?)?;
            }
            AppCommand::AdjustSourceLevel { source, delta } => {
                if !(-1.0..=1.0).contains(&delta) {
                    return Err(OperationError::invalid(
                        "Source level delta must be in -1..1",
                    ));
                }
                let current = self
                    .store
                    .sources
                    .value()
                    .get(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown source"))?
                    .level;
                let next = (current + delta).clamp(0.0, 1.0);
                if next != current {
                    self.set_source_level(&source, next)?;
                }
            }
            AppCommand::SetSourceMute { source, muted } => {
                self.set_source_mute(&source, muted, Origin::User, Some(id))?
            }
            AppCommand::ToggleSourceMute { source } => {
                let muted = !self
                    .store
                    .sources
                    .value()
                    .get(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown source"))?
                    .muted;
                self.set_source_mute(&source, muted, Origin::User, Some(id))?;
            }
            AppCommand::SetCell {
                source,
                mix,
                level,
                muted,
                timing,
            } => {
                self.require_cell(&source, &mix)?;
                let level = send_level(level)?;
                self.check_wavecast_loop(&source, &mix, level)?;
                let key = PendingKey::Cell(source.clone(), mix.clone());
                if timing == EditTiming::Debounced {
                    self.defer(
                        key,
                        id,
                        AppCommand::SetCell {
                            source,
                            mix,
                            level,
                            muted,
                            timing: EditTiming::Immediate,
                        },
                        Duration::from_millis(150),
                    );
                } else {
                    self.cancel_pending(|old| *old == key);
                    let mut matrix = self.store.matrix.value().clone();
                    let cell = matrix.cells.entry(format!("{source}.{mix}")).or_default();
                    cell.volume = level;
                    cell.muted = muted;
                    self.commit_matrix(matrix)?;
                }
            }
            AppCommand::SetCellLevel { source, mix, level } => {
                self.require_cell(&source, &mix)?;
                let level = send_level(level)?;
                self.check_wavecast_loop(&source, &mix, level)?;
                self.cancel_pending(
                    |key| matches!(key, PendingKey::Cell(s, m) if *s == source && *m == mix),
                );
                let mut matrix = self.store.matrix.value().clone();
                matrix
                    .cells
                    .entry(format!("{source}.{mix}"))
                    .or_default()
                    .volume = level;
                self.commit_matrix(matrix)?;
            }
            AppCommand::AddMixSend { source, mix } => {
                self.require_cell(&source, &mix)?;
                self.check_wavecast_loop(&source, &mix, 1.0)?;
                let key = format!("{source}.{mix}");
                let absent = !self.store.matrix.value().cells.contains_key(&key)
                    && !self
                        .pending
                        .contains_key(&PendingKey::Cell(source.clone(), mix.clone()));
                let mut cell = self.effective_cell(&source, &mix);
                if absent || cell.volume == 0.0 {
                    // Like Wave Link, a re-added send gets back the level and
                    // mute it had when it was removed during this session.
                    match self.removed_cells.remove(&key) {
                        Some(previous) if absent && previous.volume > 0.0 => cell = previous,
                        _ => {
                            cell.volume = 1.0;
                            cell.muted = false;
                        }
                    }
                    let mut matrix = self.store.matrix.value().clone();
                    matrix.cells.insert(key, cell);
                    self.commit_matrix(matrix)?;
                    self.cancel_pending(
                        |key| matches!(key, PendingKey::Cell(s, m) if *s == source && *m == mix),
                    );
                }
            }
            AppCommand::RemoveMixSend {
                source,
                mix,
                expected_level,
                expected_muted,
            } => {
                self.require_cell(&source, &mix)?;
                let current = self.effective_cell(&source, &mix);
                if current.volume != expected_level || current.muted != expected_muted {
                    return Err(OperationError::unavailable(
                        "The send has changed. Open the mix source list again.",
                    ));
                }
                let mut matrix = self.store.matrix.value().clone();
                if matrix
                    .cells
                    .shift_remove(&format!("{source}.{mix}"))
                    .is_some()
                {
                    self.removed_cells
                        .insert(format!("{source}.{mix}"), current.clone());
                    self.commit_matrix(matrix)?;
                }
                self.cancel_pending(
                    |key| matches!(key, PendingKey::Cell(s, m) if *s == source && *m == mix),
                );
            }
            AppCommand::SetCellMute { source, mix, muted } => {
                self.edit_cell_mute(source, mix, Some(muted))?;
            }
            AppCommand::ToggleCellMute { source, mix } => self.edit_cell_mute(source, mix, None)?,
            AppCommand::SetOutput { mix, choice } => {
                self.require_mix(&mix)?;
                routing::validate_output_choice(&choice)?;
                let mut matrix = self.store.matrix.value().clone();
                matrix.assign_manual_outputs(mix, choice.into())?;
                self.commit_matrix(matrix)?;
            }
            AppCommand::SetOutputs { mix, choices } => {
                self.require_mix(&mix)?;
                let selection = openwave_core::outputs::OutputSelection::Multiple(choices);
                selection.validate()?;
                for choice in selection.choices() {
                    routing::validate_output_choice(choice)?;
                }
                let mut matrix = self.store.matrix.value().clone();
                matrix.assign_manual_outputs(
                    mix,
                    openwave_core::outputs::OutputSelection::from_choices(
                        selection.choices().to_vec(),
                    ),
                )?;
                self.commit_matrix(matrix)?;
            }
            AppCommand::SetListeningMix { mix } => {
                self.set_listening_mix(mix, false)?;
            }
            AppCommand::ListenToMix { mix } => {
                self.set_listening_mix(mix, true)?;
            }
            AppCommand::SetListeningOutput { choice } => {
                routing::validate_output_choice(&choice)?;
                let mut matrix = self.store.matrix.value().clone();
                let listening_mix = matrix.smart_switch()?.listening_mix;
                self.require_mix(&listening_mix)?;
                matrix.set_listening_output(choice)?;
                self.commit_matrix(matrix)?;
            }
            AppCommand::SetSmartSwitch { policy } => {
                self.require_mix(&policy.listening_mix)?;
                let mut matrix = self.store.matrix.value().clone();
                matrix.set_smart_switch(&policy)?;
                if self.graph_revision == Some(self.routing_revision) {
                    policy.reconcile_observation(&mut matrix, Some(&self.view.outputs))?;
                }
                if &matrix != self.store.matrix.value() {
                    self.commit_matrix(matrix)?;
                }
            }
            AppCommand::EditSmartSwitch { edit } => {
                let mut policy = self.store.matrix.value().smart_switch()?;
                // Like Wave Link, turning Smart Switch on with an empty list
                // starts the list with the device the mix plays to now.
                if let openwave_core::smart_switch::SmartSwitchEdit::SetEnabled {
                    mix,
                    enabled: true,
                } = &edit
                    && policy.priority.is_empty()
                {
                    let current = self.store.matrix.value().output(mix).to_owned();
                    if !matches!(current.as_str(), "auto" | "none") {
                        policy.priority.push(current);
                    }
                }
                edit.apply(&mut policy)?;
                self.execute(id, AppCommand::SetSmartSwitch { policy })?;
            }
            AppCommand::SetMaster { mix, level, muted } => {
                self.require_mix(&mix)?;
                let level = command_level(level)?;
                let mut matrix = self.store.matrix.value().clone();
                let master = matrix.volumes.entry(mix).or_insert_with(|| LevelState {
                    volume: 1.0,
                    ..LevelState::default()
                });
                master.volume = level;
                master.muted = muted;
                self.commit_matrix(matrix)?;
            }
            AppCommand::AdjustMixLevel { mix, delta } => {
                self.require_mix(&mix)?;
                if !(-1.0..=1.0).contains(&delta) {
                    return Err(OperationError::invalid("Mix level delta must be in -1..1"));
                }
                let (current, muted) = self.store.matrix.value().master(&mix);
                let level = (current + delta).clamp(0.0, 1.0);
                if level != current {
                    self.execute(id, AppCommand::SetMaster { mix, level, muted })?;
                }
            }
            AppCommand::ToggleMixMute { mix } => {
                let (level, muted) = self.store.matrix.value().master(&mix);
                self.execute(
                    id,
                    AppCommand::SetMaster {
                        mix,
                        level,
                        muted: !muted,
                    },
                )?;
            }
            AppCommand::SetFx {
                source,
                settings,
                timing,
            } => {
                self.require_fx_source(&source)?;
                let settings = settings.validated()?;
                let key = PendingKey::Fx(source.clone());
                if timing == EditTiming::Debounced {
                    self.defer(
                        key,
                        id,
                        AppCommand::SetFx {
                            source,
                            settings,
                            timing: EditTiming::Immediate,
                        },
                        Duration::from_millis(400),
                    );
                } else {
                    self.cancel_pending(|old| *old == key);
                    self.set_source_fx(&source, settings)?;
                }
            }
            AppCommand::ToggleFx { source, effect } => {
                self.require_fx_source(&source)?;
                let settings = effects::toggle_fx(&self.store.sources.value()[&source], &effect)?;
                self.cancel_pending(
                    |key| matches!(key, PendingKey::Fx(target) if *target == source),
                );
                self.set_source_fx(&source, settings)?;
            }
            AppCommand::SetPlugins { source, plugins } => {
                self.require_fx_source(&source)?;
                openwave_core::plugins::validate_chain(&plugins)?;
                let mut sources = self.store.sources.value().clone();
                sources.get_mut(&source).expect("validated source").plugins = plugins;
                self.commit_sources(sources)?;
            }
            AppCommand::EditPlugins {
                source,
                expected,
                plugins,
            } => {
                self.require_fx_source(&source)?;
                if self.store.sources.value()[&source].plugins != expected {
                    return Err(OperationError::invalid(
                        "Plugin chain changed while editing; reopen Plugins to use the current settings",
                    ));
                }
                openwave_core::plugins::validate_chain(&plugins)?;
                let mut sources = self.store.sources.value().clone();
                sources.get_mut(&source).expect("validated source").plugins = plugins;
                self.commit_sources(sources)?;
            }
            AppCommand::OpenPluginEditor {
                source,
                expected,
                entry,
            } => {
                self.require_fx_source(&source)?;
                self.start_plugin_editor(id, source, expected, entry)?;
            }
            AppCommand::JoinGroup { source, target } => {
                if source == target {
                    return Err(OperationError::invalid("Cannot group a source with itself"));
                }
                let before = self.store.sources.value().clone();
                let target_source = before
                    .get(&target)
                    .ok_or_else(|| OperationError::invalid("Unknown target source"))?;
                let group = if !target_source.group.is_empty() {
                    target_source.group.clone()
                } else if !target_source.name.trim().is_empty() {
                    target_source.name.trim().to_owned()
                } else {
                    target.to_string()
                };
                let dragged = before
                    .get(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown dragged source"))?;
                if dragged.kind != SourceKind::Device || target_source.kind != SourceKind::Device {
                    return Err(OperationError::invalid(
                        "Only microphone channels can share a group",
                    ));
                }
                let mut candidate = before.clone();
                candidate
                    .get_mut(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown dragged source"))?
                    .group = group.clone();
                candidate
                    .get_mut(&target)
                    .ok_or_else(|| OperationError::invalid("Unknown target source"))?
                    .group = group;
                routing::set_source_muted(&mut candidate, &target, false)?;
                self.commit_sources(candidate)?;
                self.sync_mutes(&before, &Origin::User, Some(id));
            }
            AppCommand::LeaveGroup { source } => {
                let mut sources = self.store.sources.value().clone();
                sources
                    .get_mut(&source)
                    .ok_or_else(|| OperationError::invalid("Unknown source"))?
                    .group
                    .clear();
                self.commit_sources(sources)?;
            }
            AppCommand::SwitchGroup { group } => {
                let before = self.store.sources.value().clone();
                let mut candidate = before.clone();
                if routing::switch_group(&mut candidate, &group)?.is_some() {
                    self.commit_sources(candidate)?;
                    self.sync_mutes(&before, &Origin::User, Some(id));
                }
            }
            AppCommand::SelectUnit { unit } => {
                if unit.is_some_and(|unit| !self.units.contains_key(&unit)) {
                    return Err(OperationError::unavailable(
                        "Selected unit has disconnected",
                    ));
                }
                self.cancel_pending(|key| matches!(key, PendingKey::Device(..)));
                self.view.selected_unit = unit;
                self.dirty = true;
            }
            AppCommand::SetDeviceSetting {
                unit,
                setting,
                timing,
            } => self.device_setting(id, unit, setting, timing)?,
            AppCommand::AdjustHeadphoneLevel {
                device,
                incarnation,
                delta_db,
            } => self.adjust_headphone_level(id, &device, incarnation, delta_db)?,
            AppCommand::AdjustMonitorMix {
                device,
                incarnation,
                delta_raw,
            } => self.adjust_monitor_mix(id, &device, incarnation, delta_raw)?,
            AppCommand::AdjustMicGain {
                device,
                incarnation,
                delta_db,
            } => self.adjust_mic_gain(id, &device, incarnation, delta_db)?,
            AppCommand::ToggleMicMute {
                device,
                incarnation,
            } => {
                let target = self.mk2_control_unit(&device, incarnation)?;
                let observed = target
                    .state
                    .known()
                    .ok_or_else(|| OperationError::unavailable("Device mute is unknown"))?
                    .muted;
                let unit = target.id;
                // Remote controls display hardware readback. A queued mute or
                // held handover still governs the next press in that sequence.
                let muted = match self.intents.get(&(unit, SettingField::Mute)) {
                    Some((_, DeviceSetting::Mute(muted))) => *muted,
                    _ => observed,
                };
                self.device_setting(id, unit, DeviceSetting::Mute(!muted), EditTiming::Immediate)?;
            }
            AppCommand::ToggleClipguard {
                device,
                incarnation,
            } => {
                let target = self.mk2_control_unit(&device, incarnation)?;
                let observed = target
                    .state
                    .known()
                    .and_then(|state| state.hardware_clipguard)
                    .ok_or_else(|| {
                        OperationError::unavailable("Hardware Clipguard is unavailable")
                    })?;
                let unit = target.id;
                let enabled = match self.intents.get(&(unit, SettingField::HardwareClipGuard)) {
                    Some((_, DeviceSetting::HardwareClipGuard(enabled))) => *enabled,
                    _ => observed,
                };
                self.device_setting(
                    id,
                    unit,
                    DeviceSetting::HardwareClipGuard(!enabled),
                    EditTiming::Immediate,
                )?;
            }
            AppCommand::ToggleDeviceMute { unit } => self.toggle_device_mute(id, unit)?,
            AppCommand::SetGainLock { locked } => {
                let mut preferences = self.store.preferences.value().clone();
                preferences.gain_locked = locked;
                self.store.preferences.replace(preferences)?;
                if locked {
                    let selected = self.view.selected_unit;
                    self.cancel_pending(|key| matches!(key, PendingKey::Device(unit, SettingField::Gain) if Some(*unit) == selected));
                }
                self.view.preferences = Arc::new(self.store.preferences.value().clone());
                self.dirty = true;
            }
            AppCommand::SetPreferences { changes } => {
                let mut preferences = self.store.preferences.value().clone();
                if let Some(width) = changes.width {
                    preferences.width = width.max(820);
                }
                if let Some(height) = changes.height {
                    preferences.height = height.max(480);
                }
                if let Some(maximized) = changes.maximized {
                    preferences.maximized = maximized;
                }
                if let Some(offered) = changes.offered_capture_nodes {
                    preferences.offered_capture_nodes = offered;
                }
                if let Some(color) = changes.tray_icon_color {
                    preferences.tray_icon_color = color;
                }
                if let Some(layout) = changes.layout {
                    preferences.layout = layout;
                    if layout.is_compact() {
                        preferences.compact_horizontal = layout == MixerLayout::CompactHorizontal;
                    }
                }
                for view in [&changes.compact_view, &changes.compact_view_horizontal]
                    .into_iter()
                    .flatten()
                {
                    if let CompactMixerView::Mix(mix) = view
                        && !self.view.desired.mixes.contains_key(mix)
                    {
                        return Err(OperationError::invalid("Unknown compact mixer mix"));
                    }
                }
                if let Some(view) = changes.compact_view {
                    preferences.compact_view = view;
                }
                if let Some(view) = changes.compact_view_horizontal {
                    preferences.compact_view_horizontal = Some(view);
                }
                if let Some((mix, hidden)) = changes.matrix_hide_faders {
                    self.require_mix(&mix)?;
                    if hidden {
                        preferences.matrix_hidden_faders.insert(mix);
                    } else {
                        preferences.matrix_hidden_faders.remove(&mix);
                    }
                }
                if let Some(window) = changes.compact_vertical_window {
                    preferences.compact_vertical_window = window.normalized();
                }
                if let Some(window) = changes.compact_horizontal_window {
                    preferences.compact_horizontal_window = window.normalized();
                }
                if let Some(appearance) = changes.appearance {
                    preferences.appearance = appearance;
                }
                if let Some(language) = changes.language {
                    preferences.language = language;
                }
                if let Some(obs) = changes.obs {
                    obs.validate()?;
                    preferences.obs = obs;
                }
                for (change, slot) in [
                    (
                        changes.locked_default_output,
                        &mut preferences.locked_default_output,
                    ),
                    (
                        changes.locked_default_input,
                        &mut preferences.locked_default_input,
                    ),
                ] {
                    if let Some(lock) = change {
                        if lock
                            .as_deref()
                            .is_some_and(|name| name.is_empty() || name.starts_with("openwave_"))
                        {
                            return Err(OperationError::invalid(
                                "Only a hardware device can be locked as the default",
                            ));
                        }
                        *slot = lock;
                    }
                }
                self.store.preferences.replace(preferences)?;
                self.sync_default_lock();
                self.view.preferences = Arc::new(self.store.preferences.value().clone());
                self.dirty = true;
            }
            AppCommand::SetAutostart { enabled, hidden } => {
                self.backend.dispatch(BackendCommand::Autostart {
                    job: id.0,
                    enabled,
                    hidden,
                })?;
                if let Some(request) = self.requests.get_mut(&id) {
                    request.waiting = true;
                }
            }
            AppCommand::SaveScene { name } => self.save_scene(&name)?,
            AppCommand::ApplyScene { scene } => self.apply_scene(id, &scene)?,
            AppCommand::DeleteScene { scene } => self.delete_scene(&scene)?,
            AppCommand::StartCalibration { source } => self.start_calibration(&source, None)?,
            AppCommand::StartDeviceCalibration {
                source,
                unit,
                capture,
            } => self.start_calibration(&source, Some((unit, &capture)))?,
            AppCommand::RecordNoise { token } => self.record_calibration(id, &token, false)?,
            AppCommand::RecordSpeech { token } => self.record_calibration(id, &token, true)?,
            AppCommand::ReviewCalibrationEq { token } => self.review_calibration_eq(&token)?,
            AppCommand::AcceptCalibrationEq { token } => self.accept_calibration_eq(id, &token)?,
            AppCommand::ReviewCalibrationDynamics { token } => {
                self.review_calibration_dynamics(&token)?
            }
            AppCommand::AcceptCalibrationDynamics { token } => {
                self.accept_calibration_dynamics(id, &token)?
            }
            AppCommand::AcceptCalibrationGain { token } => {
                self.accept_calibration_gain(id, &token)?
            }
            AppCommand::AcceptCalibration { token } => self.accept_calibration(&token)?,
            AppCommand::CancelCalibration { token } => self.cancel_calibration_token(&token)?,
            AppCommand::RunSetup => {
                self.store.mixes.require_writable()?;
                self.backend.dispatch(BackendCommand::Setup {
                    job: id.0,
                    mixes: self.store.mixes.value().clone(),
                })?;
                if let Some(request) = self.requests.get_mut(&id) {
                    request.waiting = true;
                }
                self.view.setup_phase = SetupPhase::Running;
                self.dirty = true;
            }
            AppCommand::ContinueSetup => {
                self.view.setup_phase = SetupPhase::Starting;
                self.dirty = true;
                self.publish();
                if let Err(error) = self.backend.dispatch(BackendCommand::Activate) {
                    self.view.setup_phase = SetupPhase::ActivationFailed(error.to_string());
                    self.dirty = true;
                    return Err(error);
                }
                self.view.setup_phase = SetupPhase::Ready;
                self.view.setup_required = false;
                self.dirty = true;
            }
            AppCommand::Reconnect => self.backend.dispatch(BackendCommand::Rescan)?,
            AppCommand::Shutdown => self.shutdown(id, None, None),
            AppCommand::PrepareUninstall { canonical_identity } => {
                if self.backend.identity().as_os_str() != std::ffi::OsStr::new(&canonical_identity)
                {
                    return Err(OperationError::new(
                        ErrorCode::Identity,
                        "Uninstall request targets a different installation",
                    ));
                }
                self.shutdown(id, None, None);
            }
            AppCommand::ConfirmUninstall {
                plan,
                delete_settings,
            } => {
                if plan.installation.canonical_identity != self.backend.identity() {
                    return Err(OperationError::new(
                        ErrorCode::Identity,
                        "Removal plan targets a different installation",
                    ));
                }
                if !plan.can_execute() {
                    return Err(OperationError::invalid(plan.blockers.join("\n")));
                }
                if let Err(error) = self.backend.prepare_removal(&plan, delete_settings) {
                    self.events.uninstall(UninstallResult {
                        success: false, removed: Vec::new(), error: Some(error.to_string()),
                        guidance: "Preparation failed before shutdown or removal; the running application was not frozen.".into(),
                        app_removed: false,
                    });
                    return Err(error);
                }
                self.shutdown(id, Some((plan, delete_settings)), None);
            }
        }
        Ok(())
    }

    fn set_listening_mix(&mut self, mix: MixId, transfer_output: bool) -> Result<()> {
        self.require_mix(&mix)?;
        let mut matrix = self.store.matrix.value().clone();
        let mut policy = matrix.smart_switch()?;
        let previous = &policy.listening_mix;
        if previous == &mix {
            return Ok(());
        }
        if transfer_output && !policy.enabled && self.store.mixes.value().contains_key(previous) {
            let primary = matrix.output(previous).to_owned();
            match primary.as_str() {
                "none" => {}
                "auto" => {
                    // Automatic selection has no exclusive device claim; it can
                    // only move to a mix that has no outputs of its own.
                    if matrix.output(&mix) == "none" {
                        matrix.assign_outputs(previous.clone(), "none".into())?;
                        matrix.assign_outputs(mix.clone(), "auto".into())?;
                    }
                }
                _ => {
                    // Like Wave Link, the main device joins the target mix in
                    // front of its existing outputs and leaves the previous one.
                    let mut choices = vec![primary.clone()];
                    if let Some(current) = matrix.outputs.get(&mix) {
                        choices.extend(
                            current
                                .choices()
                                .iter()
                                .filter(|c| {
                                    !matches!(c.as_str(), "auto" | "none") && **c != primary
                                })
                                .cloned(),
                        );
                    }
                    matrix.assign_outputs(
                        mix.clone(),
                        openwave_core::outputs::OutputSelection::from_choices(choices),
                    )?;
                }
            }
        }
        policy.listening_mix = mix;
        matrix.set_smart_switch(&policy)?;
        if policy.enabled && self.graph_revision == Some(self.routing_revision) {
            policy.reconcile_observation(&mut matrix, Some(&self.view.outputs))?;
        }
        self.commit_matrix(matrix)
    }

    pub(super) fn require_mix(&self, mix: &MixId) -> Result<()> {
        self.store.mixes.require_writable()?;
        self.store.matrix.require_writable()?;
        if !self.store.mixes.value().contains_key(mix) {
            return Err(OperationError::invalid("Unknown mix"));
        }
        Ok(())
    }
    /// Like Wave Link's blocked "+": a channel received over Wave Cast must not
    /// be routed into a mix sent to the same peer, or the link would end.
    fn check_wavecast_loop(&self, source: &SourceId, mix: &MixId, level: f64) -> Result<()> {
        if level <= 0.0 {
            return Ok(());
        }
        let guards = self
            .shared
            .loop_guards
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guards
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|guard| guard.receives.contains(source) && guard.sends.contains(mix))
        {
            return Err(OperationError::invalid(
                "A received Wave Cast channel cannot be routed back to the same peer",
            ));
        }
        Ok(())
    }
    fn require_cell(&self, source: &SourceId, mix: &MixId) -> Result<()> {
        self.store.sources.require_writable()?;
        self.require_mix(mix)?;
        if !self.store.sources.value().contains_key(source) {
            return Err(OperationError::invalid("Unknown source"));
        }
        Ok(())
    }
    pub(super) fn effective_cell(&self, source: &SourceId, mix: &MixId) -> LevelState {
        let mut cell = self.store.matrix.value().cell(source, mix);
        let key = PendingKey::Cell(source.clone(), mix.clone());
        if let Some(PendingEdit {
            command: AppCommand::SetCell { level, muted, .. },
            ..
        }) = self.pending.get(&key)
        {
            cell.volume = *level;
            cell.muted = *muted;
        }
        cell
    }
    fn edit_cell_mute(&mut self, source: SourceId, mix: MixId, muted: Option<bool>) -> Result<()> {
        self.require_cell(&source, &mix)?;
        let key = format!("{source}.{mix}");
        if !self.store.matrix.value().cells.contains_key(&key)
            && !self
                .pending
                .contains_key(&PendingKey::Cell(source.clone(), mix.clone()))
        {
            // Muting a send that is not in the mix must not create a 0 % send.
            return Ok(());
        }
        let mut cell = self.effective_cell(&source, &mix);
        cell.muted = muted.unwrap_or(!cell.muted);
        self.cancel_pending(
            |key| matches!(key, PendingKey::Cell(s, m) if *s == source && *m == mix),
        );
        let mut matrix = self.store.matrix.value().clone();
        matrix.cells.insert(format!("{source}.{mix}"), cell);
        self.commit_matrix(matrix)
    }
    fn require_fx_source(&self, source: &SourceId) -> Result<()> {
        self.store.sources.require_writable()?;
        if self.store.sources.value().get(source).is_none() {
            return Err(OperationError::invalid("Unknown effects source"));
        }
        Ok(())
    }
    fn add_source(&mut self, source: Source, id: CommandId) -> Result<()> {
        self.store.sources.require_writable()?;
        if self.store.sources.value().contains_key(&source.id) {
            return Err(OperationError::invalid("Source identity already exists"));
        }
        if source.name.trim().is_empty() {
            return Err(OperationError::invalid("Source needs a name"));
        }
        let before = self.store.sources.value().clone();
        let mut candidate = before.clone();
        candidate.insert(source.id.clone(), source);
        self.commit_sources(candidate)?;
        self.sync_mutes(&before, &Origin::User, Some(id));
        Ok(())
    }

    fn set_source_level(&mut self, source: &SourceId, level: f64) -> Result<()> {
        let mut sources = self.store.sources.value().clone();
        sources
            .get_mut(source)
            .ok_or_else(|| OperationError::invalid("Unknown source"))?
            .level = level;
        self.commit_sources(sources)
    }

    pub(super) fn set_source_fx(
        &mut self,
        source: &SourceId,
        settings: effects::FxSettings,
    ) -> Result<()> {
        self.require_fx_source(source)?;
        let settings = settings.validated()?;
        let mut sources = self.store.sources.value().clone();
        sources
            .get_mut(source)
            .ok_or_else(|| OperationError::invalid("Unknown source"))?
            .fx = Some(settings);
        self.commit_sources(sources)
    }
    pub(super) fn set_source_mute(
        &mut self,
        source: &SourceId,
        muted: bool,
        origin: Origin,
        owner: Option<CommandId>,
    ) -> Result<()> {
        let before = self.store.sources.value().clone();
        let mut candidate = before.clone();
        let changes = routing::set_source_muted(&mut candidate, source, muted)?;
        if !changes.is_empty() {
            self.commit_sources(candidate)?;
            self.sync_mutes(&before, &origin, owner);
        }
        Ok(())
    }
    pub(super) fn device_setting(
        &mut self,
        id: CommandId,
        unit: UnitId,
        setting: DeviceSetting,
        timing: EditTiming,
    ) -> Result<()> {
        if !self.units.contains_key(&unit) {
            return Err(OperationError::unavailable("Captured unit is disconnected"));
        }
        let setting = validate_setting(unit.profile, setting)?;
        if matches!(
            setting,
            DeviceSetting::GainRaw(_)
                | DeviceSetting::AdjustGainIfUnlocked(_)
                | DeviceSetting::CalibrationGain { .. }
        ) && self.view.preferences.gain_locked
            && (self.view.selected_unit == Some(unit)
                || matches!(setting, DeviceSetting::CalibrationGain { .. }))
        {
            return Err(OperationError::invalid("Selected device gain is locked"));
        }
        let key = PendingKey::Device(unit, setting_field(setting));
        if timing == EditTiming::Debounced
            && matches!(
                setting,
                DeviceSetting::GainRaw(_)
                    | DeviceSetting::HeadphoneDb(_)
                    | DeviceSetting::MonitorMix(_)
                    | DeviceSetting::VoiceTuneStrength(_)
                    | DeviceSetting::HardwareDsp(_, _)
                    | DeviceSetting::HardwareEqBand(_, _)
                    | DeviceSetting::HardwareLed(_)
            )
        {
            self.defer(
                key,
                id,
                AppCommand::SetDeviceSetting {
                    unit,
                    setting,
                    timing: EditTiming::Immediate,
                },
                Duration::from_millis(200),
            );
            return Ok(());
        }
        self.cancel_pending(|old| {
            *old == key
                || (matches!(setting, DeviceSetting::CalibrationEq { .. })
                    && matches!(old, PendingKey::Device(target,
                        SettingField::HardwareEqEnabled | SettingField::HardwareEqBand(_) | SettingField::LowCut
                    ) if *target == unit))
                || (matches!(setting, DeviceSetting::CalibrationDynamics { .. })
                    && matches!(old, PendingKey::Device(target,
                        SettingField::HardwareDsp(_) | SettingField::Expander | SettingField::Compressor
                    ) if *target == unit))
        });
        if let DeviceSetting::Mute(muted) = setting {
            let sources = self.mute_sources_for_unit(unit);
            if !sources.is_empty() {
                let mut before = self.store.sources.value().clone();
                let mut candidate = before.clone();
                for source in &sources {
                    routing::set_source_muted(&mut candidate, source, muted)?;
                }
                self.commit_sources(candidate)?;
                // This captured unit is written explicitly below. Do not fall
                // back to a graph capture write for its rows while discovery is
                // unknown; only mirror the other members changed by the group.
                for source in &sources {
                    before.get_mut(source).expect("captured source").muted =
                        self.store.sources.value()[source].muted;
                }
                self.sync_mutes_excluding(&before, &Origin::User, Some(id), &HashSet::from([unit]));
                let muted = sources
                    .iter()
                    .all(|source| self.store.sources.value()[source].muted);
                return self.queue_device(Some(id), unit, vec![DeviceSetting::Mute(muted)]);
            }
        }
        self.queue_device(Some(id), unit, vec![setting])
    }

    fn toggle_device_mute(&mut self, command: CommandId, unit: UnitId) -> Result<()> {
        let snapshot = self
            .units
            .get(&unit)
            .ok_or_else(|| OperationError::unavailable("Selected unit has disconnected"))?;
        let sources = self.mute_sources_for_unit(unit);
        let muted = if sources.is_empty() {
            snapshot
                .effective_mute()
                .ok_or_else(|| OperationError::unavailable("Device mute is unknown"))?
        } else {
            sources
                .iter()
                .all(|source| self.store.sources.value()[source].muted)
        };
        self.device_setting(
            command,
            unit,
            DeviceSetting::Mute(!muted),
            EditTiming::Immediate,
        )
    }

    fn adjust_headphone_level(
        &mut self,
        command: CommandId,
        device: &str,
        incarnation: u64,
        delta_db: f64,
    ) -> Result<()> {
        if !(-60.0..=60.0).contains(&delta_db) || (delta_db * 4.0).fract() != 0.0 {
            return Err(OperationError::invalid(
                "Headphone level delta must use 0.25 dB steps within ±60 dB",
            ));
        }
        let target = self.mk2_control_unit(device, incarnation)?;
        let observed = target
            .state
            .known()
            .ok_or_else(|| OperationError::unavailable("Headphone level is unavailable"))?
            .hp_volume_db;
        let range = target.id.profile.profile().hp_min_db()..=0.0;
        if !range.contains(&observed) {
            return Err(OperationError::unavailable(
                "Headphone level is outside its supported range",
            ));
        }
        let level = match self.intents.get(&(target.id, SettingField::Headphones)) {
            Some((_, DeviceSetting::HeadphoneDb(level))) => *level,
            _ => observed,
        };
        // The MK.2 stores integer quarter-dB steps. Resolve turns against the
        // latest queued level while the previous write awaits device readback.
        let next = (((level + delta_db) * 4.0).round() / 4.0).clamp(*range.start(), *range.end());
        if next == level {
            return Ok(());
        }
        self.device_setting(
            command,
            target.id,
            DeviceSetting::HeadphoneDb(next),
            EditTiming::Immediate,
        )
    }

    fn adjust_monitor_mix(
        &mut self,
        command: CommandId,
        device: &str,
        incarnation: u64,
        delta_raw: i32,
    ) -> Result<()> {
        let target = self.mk2_control_unit(device, incarnation)?;
        let max_raw = target.id.profile.profile().mix_max;
        let max_delta = i32::from(max_raw);
        if !(-max_delta..=max_delta).contains(&delta_raw) {
            return Err(OperationError::invalid(
                "Monitor mix delta exceeds its supported range",
            ));
        }
        let observed = target
            .state
            .known()
            .and_then(|state| state.monitor_mix)
            .filter(|level| *level <= max_raw)
            .ok_or_else(|| OperationError::unavailable("Monitor mix level is unavailable"))?;
        let level = match self.intents.get(&(target.id, SettingField::Monitor)) {
            Some((_, DeviceSetting::MonitorMix(level))) => *level,
            _ => observed,
        };
        let next = (i32::from(level) + delta_raw).clamp(0, max_delta) as u16;
        if next == level {
            return Ok(());
        }
        self.device_setting(
            command,
            target.id,
            DeviceSetting::MonitorMix(next),
            EditTiming::Immediate,
        )
    }

    fn adjust_mic_gain(
        &mut self,
        command: CommandId,
        device: &str,
        incarnation: u64,
        delta_db: i32,
    ) -> Result<()> {
        let target = self.mk2_control_unit(device, incarnation)?;
        let max_gain = target.id.profile.profile().gain_max;
        let observed = target
            .state
            .known()
            .filter(|state| state.gain_raw <= max_gain)
            .ok_or_else(|| OperationError::unavailable("Microphone gain is unavailable"))?;
        if observed.hardware_gain_lock != Some(false)
            || matches!(
                self.intents
                    .get(&(target.id, SettingField::HardwareGainLock)),
                Some((_, DeviceSetting::HardwareGainLock(true)))
            )
        {
            return Err(OperationError::invalid("Device gain lock is on or unknown"));
        }
        if delta_db == 0 {
            return Ok(());
        }
        self.device_setting(
            command,
            target.id,
            DeviceSetting::AdjustGainIfUnlocked(delta_db),
            EditTiming::Immediate,
        )
    }

    fn mk2_control_unit(&self, device: &str, incarnation: u64) -> Result<&UnitSnapshot> {
        let mut matches = self
            .units
            .values()
            .filter(|unit| unit.mk2_control_id().as_deref() == Some(device));
        let target = matches
            .next()
            .ok_or_else(|| OperationError::unavailable("Wave XLR MK.2 is disconnected"))?;
        if matches.next().is_some() || target.id.incarnation != incarnation {
            return Err(OperationError::new(
                ErrorCode::Identity,
                "Wave XLR MK.2 identity changed or is ambiguous",
            ));
        }
        Ok(target)
    }

    fn remove_source(&mut self, source: &SourceId) -> Result<()> {
        let row = self
            .store
            .sources
            .value()
            .get(source)
            .ok_or_else(|| OperationError::invalid("Unknown source"))?;
        let before = Arc::clone(&self.view.desired);
        let mut sources = self.store.sources.value().clone();
        sources.shift_remove(source);
        let prepared_preferences = if !row.node_name.is_empty()
            && !sources
                .values()
                .any(|owner| owner.node_name == row.node_name)
            && !self
                .store
                .preferences
                .value()
                .offered_capture_nodes
                .contains(&row.node_name)
        {
            let mut preferences = (*self.view.preferences).clone();
            preferences
                .offered_capture_nodes
                .push(row.node_name.clone());
            Some(self.store.preferences.prepare(preferences)?)
        } else {
            None
        };
        let mut matrix = self.store.matrix.value().clone();
        matrix
            .cells
            .retain(|key, _| parse_cell_key(key).is_ok_and(|(id, _)| id != *source));
        let prepared_sources = self.store.sources.prepare(sources)?;
        let prepared_matrix = self.store.matrix.prepare(matrix)?;
        // Record the user's dismissal before removing its last row, otherwise
        // a preference write failure could immediately recreate that row.
        if let Some(prepared) = prepared_preferences {
            self.store.preferences.publish(prepared)?;
            self.view.preferences = Arc::new(self.store.preferences.value().clone());
        }
        self.store.sources.publish(prepared_sources)?;
        let matrix_result = self.store.matrix.publish(prepared_matrix);
        self.invalidate_meters(&before.sources);
        self.cancel_pending(
            |key| matches!(key, PendingKey::Cell(id, _) | PendingKey::Fx(id) if id == source),
        );
        self.refresh_desired();
        self.refresh_bindings();
        self.refresh_calibration_validity();
        self.route();
        matrix_result
    }
    fn remove_mix(&mut self, mix: &MixId) -> Result<()> {
        self.require_mix(mix)?;
        if self.store.mixes.value().len() <= 1 {
            return Err(OperationError::invalid("At least one mix must remain"));
        }
        let before = Arc::clone(&self.view.desired);
        let mut mixes = self.store.mixes.value().clone();
        mixes.shift_remove(mix);
        let mut matrix = self.store.matrix.value().clone();
        matrix
            .cells
            .retain(|key, _| parse_cell_key(key).is_ok_and(|(_, id)| id != *mix));
        matrix.outputs.shift_remove(mix);
        matrix.volumes.shift_remove(mix);
        let mut policy = matrix.smart_switch()?;
        if policy.listening_mix == *mix {
            policy.enabled = false;
            policy.listening_mix = mixes.keys().next().expect("remaining mix").clone();
            matrix.set_smart_switch(&policy)?;
        }
        let prepared_mixes = self.store.mixes.prepare(mixes)?;
        let prepared_matrix = self.store.matrix.prepare(matrix)?;
        self.store.mixes.publish(prepared_mixes)?;
        let matrix_result = self.store.matrix.publish(prepared_matrix);
        self.invalidate_meters(&before.sources);
        self.cancel_pending(|key| matches!(key, PendingKey::Cell(_, id) if id == mix));
        self.refresh_desired();
        self.route();
        matrix_result
    }
    pub(super) fn follow_capture_mutes(&mut self) {
        let captures = Arc::clone(&self.view.captures);
        let sources = self.store.sources.value().clone();
        for (id, source) in sources {
            if source.kind != SourceKind::Device || self.bound_unit(&source).is_some() {
                continue;
            }
            let mut matching = captures
                .iter()
                .filter(|capture| capture.node_name == source.node_name);
            let Some(capture) = matching.next() else {
                continue;
            };
            if matching.next().is_some() {
                continue;
            }
            if let Some(muted) = capture.muted.known() {
                let Some(binding) = self.bindings.get(&source.node_name).cloned() else {
                    continue;
                };
                let previous = self.capture_baselines.insert(
                    id.clone(),
                    (binding.clone(), capture.identity.clone(), *muted),
                );
                // A first observation establishes the external baseline, not a
                // request to discard a saved software mute. Rebinding/recreation
                // establishes a new baseline for the same reason.
                let changed = previous.is_some_and(|(old_binding, identity, previous)| {
                    old_binding == binding && identity == capture.identity && previous != *muted
                });
                if changed
                    && self
                        .store
                        .sources
                        .value()
                        .get(&id)
                        .is_some_and(|source| source.muted != *muted)
                {
                    if let Err(error) = self.set_source_mute(
                        &id,
                        *muted,
                        Origin::Capture(capture.identity.clone()),
                        None,
                    ) {
                        self.issue("sources", error);
                    }
                }
            }
        }
    }
    pub(super) fn auto_add_captures(&mut self) {
        if !self.store.routing_available() {
            return;
        }
        let captures: Vec<_> = self
            .view
            .captures
            .iter()
            .filter(|capture| {
                capture
                    .node_name
                    .starts_with("alsa_input.usb-Elgato_Systems_Elgato_Wave_")
                    || capture
                        .node_name
                        .starts_with("alsa_input.usb-Elgato_Systems_Elgato_XLR_Dock_")
                    || capture
                        .node_name
                        .strip_prefix("alsa_input.usb-")
                        .is_some_and(|name| {
                            openwave_core::profiles::PROFILES
                                .iter()
                                .any(|profile| name.starts_with(profile.capture_serial_prefix))
                        })
            })
            .cloned()
            .collect();
        for capture in &captures {
            if self
                .store
                .sources
                .value()
                .values()
                .any(|source| source.node_name == capture.node_name)
                || self
                    .view
                    .preferences
                    .offered_capture_nodes
                    .contains(&capture.node_name)
            {
                continue;
            }
            // Name the channel after the model, as Wave Link does, rather
            // than after PipeWire's long card description.
            let model = capture
                .node_name
                .strip_prefix("alsa_input.usb-")
                .and_then(|name| {
                    openwave_core::profiles::PROFILES
                        .iter()
                        .find(|profile| name.starts_with(profile.capture_serial_prefix))
                })
                .map(|profile| profile.display_name.to_owned());
            let mut source = Source::new(
                model.unwrap_or_else(|| capture.name.clone()),
                SourceKind::Device,
            );
            source.node_name = capture.node_name.clone();
            source.protected = true;
            if let Some(channels) = capture.channels {
                source.extra.insert("channels".into(), channels.into());
            }
            let id = source.id.clone();
            let mut sources = self.store.sources.value().clone();
            // The microphone leads the channel list, ahead of application channels.
            let first_app = sources
                .values()
                .position(|source| source.kind != SourceKind::Device)
                .unwrap_or(sources.len());
            sources.shift_insert(first_app, id.clone(), source);
            if let Err(error) = self.commit_sources(sources) {
                self.issue("sources", error);
                continue;
            }
            if captures.len() == 1 && !self.store.sources.value().contains_key("mic") {
                let mut matrix = self.store.matrix.value().clone();
                let legacy: Vec<_> = matrix
                    .cells
                    .iter()
                    .filter_map(|(key, cell)| {
                        key.strip_prefix("mic.")
                            .map(|mix| (mix.to_owned(), cell.clone()))
                    })
                    .collect();
                for (mix, cell) in &legacy {
                    if self.store.mixes.value().contains_key(mix.as_str()) {
                        matrix.cells.insert(format!("{id}.{mix}"), cell.clone());
                    }
                }
                if !legacy.is_empty() {
                    matrix.cells.retain(|key, _| !key.starts_with("mic."));
                    if let Err(error) = self.commit_matrix(matrix) {
                        self.issue("matrix", error);
                    }
                }
            }
            // Like Wave Link's first run, a newly found Wave microphone feeds
            // every mix except the personal (self-monitoring) mix, unless
            // migrated legacy sends already route it.
            let routed = self
                .store
                .matrix
                .value()
                .cells
                .keys()
                .any(|key| key.starts_with(&format!("{id}.")));
            if !routed {
                let mut matrix = self.store.matrix.value().clone();
                for mix in self.store.mixes.value().keys() {
                    if mix.as_str() != "personal" {
                        matrix.cells.insert(
                            format!("{id}.{mix}"),
                            openwave_core::model::LevelState {
                                volume: 1.0,
                                ..Default::default()
                            },
                        );
                    }
                }
                if let Err(error) = self.commit_matrix(matrix) {
                    self.issue("matrix", error);
                }
            }
            let mut preferences = (*self.view.preferences).clone();
            preferences
                .offered_capture_nodes
                .push(capture.node_name.clone());
            if self.store.preferences.writable() {
                if let Err(error) = self.store.preferences.replace(preferences.clone()) {
                    self.issue("preferences", error);
                }
            }
            self.view.preferences = Arc::new(preferences);
            self.dirty = true;
        }
    }
    pub(super) fn freeze(&mut self, save_preferences: bool) {
        if self.frozen {
            return;
        }
        {
            let mut admission = self
                .shared
                .admission
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            admission.accepting = false;
        }
        self.frozen = true;
        self.cancel_backup();
        self.close_plugin_editor();
        self.view.lifecycle = Lifecycle::Frozen;
        self.view.soundboard_output = None;
        self.view.wavecast_routes = None;
        self.view.recording_clients = Arc::default();
        self.held_captures.clear();
        self.handovers.clear();
        self.cancel_pending(|_| true);
        self.cancel_calibration();
        self.drain_sound_import();
        self.drain_sound_artwork();
        self.drain_sound_artwork_preview();
        self.drain_sound_waveform();
        if let Err(error) = self.stop_sound_playback() {
            self.issue("soundboard-playback", error);
        }
        if save_preferences && self.store.preferences.writable() {
            if let Err(error) = self
                .store
                .preferences
                .replace((*self.view.preferences).clone())
            {
                self.issue("preferences", error);
            }
        }
        self.dirty = true;
        self.publish();
    }
    pub(super) fn shutdown(
        &mut self,
        id: CommandId,
        removal: Option<(Arc<UninstallPlan>, bool)>,
        restore: Option<Arc<crate::backup::RestoreInspection>>,
    ) {
        // A confirmed restore compares persisted state from the preview; do not
        // create/normalize preferences as a side effect of stopping workers.
        self.freeze(restore.is_none());
        self.view.lifecycle = Lifecycle::Draining;
        self.dirty = true;
        self.publish();
        if self.backup_job.is_some() || self.plugin_editor.is_some() {
            if self.pending_shutdown.is_some() {
                self.finish(
                    id,
                    CommandOutcome::Rejected(OperationError::new(
                        ErrorCode::Busy,
                        "Shutdown is waiting for an active backup or plugin editor to finish",
                    )),
                );
            } else {
                self.requests
                    .get_mut(&id)
                    .expect("accepted shutdown")
                    .waiting = true;
                self.pending_shutdown = Some(PendingShutdown {
                    id,
                    removal,
                    restore,
                });
            }
            return;
        }
        let stopped = self.backend.shutdown();
        while let Some(event) = self.backend.next_event() {
            self.observe(event);
        }
        let outstanding: Vec<_> = self
            .requests
            .keys()
            .copied()
            .filter(|request| *request != id)
            .collect();
        for pending in outstanding {
            if self
                .requests
                .get(&pending)
                .is_some_and(|request| request.scene)
            {
                if let Some(request) = self.requests.get_mut(&pending) {
                    request.failed.push(OperationIssue {
                        target: "shutdown".into(),
                        message: "Unfinished scene targets were cancelled".into(),
                    });
                    request.remaining.clear();
                    request.waiting = false;
                }
                self.finish_if_ready(pending);
            } else {
                self.finish(pending, CommandOutcome::Cancelled);
            }
        }
        if let Err(error) = stopped {
            self.view.lifecycle = Lifecycle::Frozen;
            self.issue("shutdown", &error);
            if removal.is_some() {
                self.events.uninstall(UninstallResult {
                    success: false, removed: Vec::new(), error: Some(error.to_string()),
                    guidance: "Worker drain failed; no integration, settings or application removal was attempted.".into(),
                    app_removed: false,
                });
            }
            self.finish(
                id,
                CommandOutcome::Rejected(OperationError::unavailable(if restore.is_some() {
                    format!("Workers could not stop; configuration was not restored. Close OpenWave to retry shutdown. {error}")
                } else { error.to_string() })),
            );
            if restore.is_none() {
                self.events.shutdown(Err(error));
            }
            return;
        }
        if let Some(inspection) = restore {
            let result = self
                .store
                .matrix
                .path()
                .parent()
                .ok_or_else(|| OperationError::invalid("Configuration directory is unavailable"))
                .and_then(|root| crate::backup::restore::restore_configuration(root, &inspection));
            match result {
                Ok(backup) => log::info!(
                    "Configuration restored; previous configuration retained at {}",
                    backup.display()
                ),
                Err(error) => {
                    self.view.lifecycle = Lifecycle::Frozen;
                    self.issue("restore", &error);
                    self.finish(id, CommandOutcome::Rejected(OperationError::unavailable(format!("Restore could not complete: {error}. Audio is stopped. Close OpenWave and reopen it to recover any pending restore."))));
                    self.publish();
                    return;
                }
            }
        }
        if let Some((plan, delete_settings)) = removal {
            let result = self.backend.remove(&plan, delete_settings).unwrap_or_else(|error| UninstallResult {
                success: false, removed: Vec::new(), error: Some(error.to_string()),
                guidance: "Removal could not complete; retain the prepared recovery record and inspect its retry command.".into(),
                app_removed: false,
            });
            let failure = (!result.success).then(|| {
                format!(
                    "{}\n{}",
                    result.error.as_deref().unwrap_or("Removal incomplete"),
                    result.guidance
                )
            });
            self.events.uninstall(result);
            if let Some(message) = failure {
                self.view.lifecycle = Lifecycle::Frozen;
                self.issue("uninstall", &message);
                self.finish(
                    id,
                    CommandOutcome::Rejected(OperationError::unavailable(message)),
                );
                return;
            }
        }
        self.view.lifecycle = Lifecycle::Stopped;
        self.stopped = true;
        self.dirty = true;
        self.finish(
            id,
            CommandOutcome::Applied {
                revision: self.view.revision,
            },
        );
        self.publish();
        self.events.shutdown(Ok(()));
    }
}

use super::components::editor::{action, cancel, navigation_dialog, page, require_name};
use crate::i18n::{tr, tr_args};
use crate::{Submit, icons::Icons};
use adw::prelude::*;
use openwave_core::{
    model::*,
    routing::{AppCategory, categorize_app, normalize_identity},
};
use openwave_runtime::controller::AppCommand;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

/// Icon names with the translation keys of their tooltips.
const SOURCE_ICONS: &[(&str, &str)] = &[
    ("applications-multimedia-symbolic", "dialog-icon-generic"),
    ("applications-games-symbolic", "source-app-category-game"),
    ("input-gaming-symbolic", "dialog-icon-controller"),
    ("audio-x-generic-symbolic", "dialog-icon-music"),
    ("multimedia-player-symbolic", "dialog-icon-player"),
    ("user-available-symbolic", "dialog-icon-voice"),
    ("system-users-symbolic", "dialog-icon-chat"),
    ("web-browser-symbolic", "dialog-icon-browser"),
    ("video-display-symbolic", "dialog-icon-video"),
    (
        "preferences-desktop-multimedia-symbolic",
        "dialog-icon-media",
    ),
    ("audio-headphones-symbolic", "device-headphones"),
    ("microphone-sensitivity-high-symbolic", "dialog-icon-mic"),
];
const MIX_ICONS: &[(&str, &str)] = &[
    ("audio-headphones-symbolic", "device-headphones"),
    ("audio-speakers-symbolic", "dialog-icon-speakers"),
    ("system-users-symbolic", "dialog-icon-chat"),
    ("media-record-symbolic", "dialog-icon-record"),
    ("camera-video-symbolic", "dialog-icon-stream"),
    ("applications-games-symbolic", "source-app-category-game"),
    ("audio-x-generic-symbolic", "dialog-icon-music"),
    ("microphone-sensitivity-high-symbolic", "dialog-icon-mic"),
    ("audio-card-symbolic", "dialog-icon-audio"),
    ("applications-multimedia-symbolic", "dialog-icon-media"),
    ("network-transmit-symbolic", "dialog-icon-send"),
    ("multimedia-player-symbolic", "dialog-icon-player"),
];

fn hint(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .build();
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    label
}
fn entry(body: &gtk::Box, title: &str, field: &str, value: &str) -> adw::EntryRow {
    let group = adw::PreferencesGroup::builder().title(title).build();
    let row = adw::EntryRow::builder().title(field).text(value).build();
    group.add(&row);
    body.append(&group);
    row
}
fn icon_picker(
    body: &gtk::Box,
    icons: &Icons,
    current: &str,
    choices: &[(&str, &str)],
) -> Rc<RefCell<String>> {
    let selected = Rc::new(RefCell::new(current.to_owned()));
    let group = adw::PreferencesGroup::builder()
        .title(tr("dialog-icon"))
        .build();
    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .max_children_per_line(6)
        .min_children_per_line(4)
        .column_spacing(6)
        .row_spacing(6)
        .homogeneous(true)
        .build();
    flow.add_css_class("openwave-icon-picker");
    let mut names: Vec<String> = choices.iter().map(|(name, _)| (*name).into()).collect();
    if !names.iter().any(|name| name == current) {
        names.push(current.into());
    }
    for (index, name) in names.iter().enumerate() {
        let child = gtk::FlowBoxChild::new();
        child.set_child(Some(&icons.image(name, 28)));
        child.set_tooltip_text(Some(&tr(choices
            .get(index)
            .map(|(_, tip)| *tip)
            .unwrap_or("dialog-icon-current"))));
        flow.insert(&child, -1);
        if name == current {
            flow.select_child(&child);
        }
    }
    let state = selected.clone();
    flow.connect_selected_children_changed(move |flow| {
        if let Some(child) = flow.selected_children().first() {
            if let Some(name) = names.get(child.index() as usize) {
                *state.borrow_mut() = name.clone();
            }
        }
    });
    group.add(&flow);
    body.append(&group);
    selected
}

pub fn show_error(parent: &gtk::Window, heading: &str, message: &str) {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(message)
        .build();
    dialog.add_response("ok", &tr("dialog-ok"));
    dialog.set_close_response("ok");
    dialog.present(Some(parent));
}
fn confirm(
    parent: &gtk::Window,
    heading: &str,
    body: &str,
    label: &str,
    command: AppCommand,
    submit: Submit,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dialog.add_response("cancel", &tr("obs-cancel"));
    dialog.add_response("confirm", label);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "confirm" {
            submit(command.clone());
        }
    });
    dialog.present(Some(parent));
}
pub fn remove_source(
    parent: &gtk::Window,
    id: &SourceId,
    snapshot: Arc<AppSnapshot>,
    submit: Submit,
) {
    let Some(source) = snapshot.desired.sources.get(id) else {
        return;
    };
    let consequence = if source.protected {
        "dialog-remove-source-protected"
    } else if source.kind == SourceKind::App {
        "dialog-remove-source-app"
    } else {
        "dialog-remove-source-device"
    };
    confirm(
        parent,
        &tr("dialog-remove-source-title"),
        &tr_args(
            "dialog-remove-source-body",
            &[
                ("name", source.name.as_str()),
                ("consequence", tr(consequence).as_str()),
            ],
        ),
        &tr("dialog-remove"),
        AppCommand::RemoveSource { source: id.clone() },
        submit,
    );
}
pub fn remove_mix(parent: &gtk::Window, id: &MixId, snapshot: Arc<AppSnapshot>, submit: Submit) {
    let Some(mix) = snapshot.desired.mixes.get(id) else {
        return;
    };
    if snapshot.desired.mixes.len() <= 1 {
        show_error(
            parent,
            &tr("dialog-last-mix-title"),
            &tr("dialog-last-mix-body"),
        );
        return;
    }
    confirm(
        parent,
        &tr("dialog-delete-mix-title"),
        &tr_args(
            "dialog-delete-mix-body",
            &[
                ("name", mix.name.as_str()),
                ("device", mix.description.as_str()),
            ],
        ),
        &tr("dialog-delete"),
        AppCommand::RemoveMix { mix: id.clone() },
        submit,
    );
}

pub fn add_mix(
    parent: &gtk::Window,
    _snapshot: Arc<AppSnapshot>,
    icons: Rc<Icons>,
    submit: Submit,
) {
    mix_dialog(parent, None, icons, submit);
}
pub fn edit_mix(
    parent: &gtk::Window,
    id: &MixId,
    snapshot: Arc<AppSnapshot>,
    icons: Rc<Icons>,
    submit: Submit,
) {
    if let Some(mix) = snapshot.desired.mixes.get(id) {
        mix_dialog(parent, Some(mix.clone()), icons, submit);
    }
}
fn mix_dialog(parent: &gtk::Window, mix: Option<Mix>, icons: Rc<Icons>, submit: Submit) {
    let title = tr(if mix.is_some() {
        "dialog-rename-mix"
    } else {
        "dialog-add-mix"
    });
    let (dialog, nav) = navigation_dialog(&title, 460, 430);
    let (page, header, body) = page(&title);
    cancel(&header, &dialog);
    let name = entry(
        &body,
        &tr("soundboard-name"),
        &tr("dialog-mix-name"),
        mix.as_ref().map(|m| m.name.as_str()).unwrap_or(""),
    );
    body.append(&hint(&tr("dialog-mix-name-hint")));
    let icon = icon_picker(
        &body,
        &icons,
        mix.as_ref()
            .map(|m| m.icon_name.as_str())
            .unwrap_or("audio-speakers-symbolic"),
        MIX_ICONS,
    );
    let save = action(
        &header,
        &tr(if mix.is_some() {
            "obs-save"
        } else {
            "dialog-add-mix"
        }),
    );
    require_name(&name, &save);
    let weak = save.downgrade();
    name.connect_entry_activated(move |_| {
        if let Some(save) = weak.upgrade() {
            if save.is_sensitive() {
                save.emit_clicked();
            }
        }
    });
    let weak = dialog.downgrade();
    let commit: Rc<dyn Fn()> = Rc::new(move || {
        let text = name.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(mix) = &mix {
            submit(AppCommand::EditMix {
                mix: mix.id.clone(),
                changes: MixEdit {
                    name: Some(text),
                    icon_name: Some(icon.borrow().clone()),
                    ..Default::default()
                },
            });
        } else {
            let mut mix = Mix::new(text);
            mix.icon_name = icon.borrow().clone();
            submit(AppCommand::AddMix { mix });
        }
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    save.connect_clicked(move |_| commit());
    nav.push(&page);
    dialog.present(Some(parent));
}

pub fn save_scene(parent: &gtk::Window, submit: Submit) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("dialog-save-scene-title"))
        .body(tr("dialog-save-scene-body"))
        .build();
    let name = adw::EntryRow::builder()
        .title(tr("dialog-scene-name"))
        .build();
    dialog.set_extra_child(Some(&name));
    dialog.add_response("cancel", &tr("obs-cancel"));
    dialog.add_response("save", &tr("obs-save"));
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("save", false);
    dialog.set_close_response("cancel");
    let weak = dialog.downgrade();
    name.connect_changed(move |name| {
        if let Some(dialog) = weak.upgrade() {
            dialog.set_response_enabled("save", !name.text().trim().is_empty());
        }
    });
    dialog.connect_response(None, move |_, response| {
        if response == "save" {
            let text = name.text().trim().to_owned();
            if !text.is_empty() {
                submit(AppCommand::SaveScene { name: text });
            }
        }
    });
    dialog.present(Some(parent));
}

/// Wave Link-style channel creation: one searchable list with an empty
/// channel, unused input devices, then active and installed applications.
/// Choosing a device or an app creates its channel straight away.
pub fn add_source(
    parent: &gtk::Window,
    snapshot: Arc<AppSnapshot>,
    icons: Rc<Icons>,
    submit: Submit,
) {
    #[derive(Clone, Copy, PartialEq)]
    enum Group {
        Start,
        Devices,
        Soundboard,
        ActiveApps,
        InstalledApps,
        Transfer,
    }
    enum Choice {
        Empty,
        Manual,
        Create(Box<Source>),
        /// A channel for the soundboard; it also becomes the soundboard output.
        Soundboard(Box<Source>),
    }
    let (dialog, nav) = navigation_dialog(&tr("channel-create-title"), 480, 620);
    let (page, header, body) = page(&tr("channel-create-title"));
    cancel(&header, &dialog);
    body.append(&hint(&tr("channel-create-hint")));
    let search = gtk::SearchEntry::builder()
        .placeholder_text(tr("channel-create-search"))
        .build();
    search.update_property(&[gtk::accessible::Property::Label(&tr(
        "channel-create-search",
    ))]);
    body.append(&search);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");
    body.append(&list);

    let mut rows: Vec<(Group, String, Choice)> = Vec::new();
    let mut add_row = |group: Group,
                       title: &str,
                       subtitle: &str,
                       image: gtk::Image,
                       search: String,
                       choice: Choice| {
        let row = adw::ActionRow::builder()
            .title(title)
            .use_markup(false)
            .activatable(true)
            .build();
        if !subtitle.is_empty() {
            row.set_subtitle(subtitle);
        }
        image.set_pixel_size(28);
        row.add_prefix(&image);
        list.append(&row);
        rows.push((group, search, choice));
    };
    add_row(
        Group::Start,
        &tr("channel-create-empty"),
        &tr("channel-create-empty-help"),
        icons.image("list-add-symbolic", 28),
        String::new(),
        Choice::Empty,
    );
    add_row(
        Group::Start,
        &tr("source-app-manual"),
        &tr("source-app-manual-help"),
        icons.image("document-edit-symbolic", 28),
        String::new(),
        Choice::Manual,
    );
    for capture in snapshot.captures.iter().filter(|c| {
        !c.node_name.starts_with("openwave_")
            && !c.node_name.ends_with(".monitor")
            && !snapshot
                .desired
                .sources
                .values()
                .any(|s| s.kind == SourceKind::Device && s.node_name == c.node_name)
    }) {
        let mut source = Source::new(capture.name.clone(), SourceKind::Device);
        source.node_name = capture.node_name.clone();
        source.icon_name = "microphone-sensitivity-high-symbolic".into();
        if let Some(channels) = capture.channels {
            source.extra.insert("channels".into(), channels.into());
        }
        add_row(
            Group::Devices,
            &capture.name,
            "",
            icons.image("audio-input-microphone-symbolic", 28),
            normalize_identity(&format!("{} {}", capture.name, capture.node_name)),
            Choice::Create(Box::new(source)),
        );
    }
    // Like Wave Link, the soundboard can get its own channel. When it already
    // plays through a channel, choosing it moves it to the new one.
    if let Observation::Known(library) = &snapshot.soundboard {
        let current = library
            .output_source
            .as_ref()
            .and_then(|id| snapshot.desired.sources.get(id))
            .map(|source| source.name.clone());
        let mut source = Source::new(tr("channel-create-soundboard"), SourceKind::App);
        source.icon_name = "audio-x-generic-symbolic".into();
        let subtitle = current
            .as_deref()
            .map(|channel| tr_args("channel-transfer-from", &[("channel", channel)]))
            .unwrap_or_default();
        add_row(
            Group::Soundboard,
            &tr("channel-create-soundboard"),
            &subtitle,
            icons.image("audio-x-generic-symbolic", 28),
            normalize_identity(&tr("channel-create-soundboard")),
            Choice::Soundboard(Box::new(source)),
        );
    }
    for choice in application_catalog(&snapshot, None) {
        let mut source = Source::new(choice.name.clone(), SourceKind::App);
        source.icon_name = choice.category.icon_name().into();
        source.match_app_names.push(choice.binding.clone());
        // Wrapper launchers start a differently named binary (google-chrome-stable
        // runs chrome), but the stream still reports the display name.
        if !choice.active
            && usable_application_rule(&choice.name)
            && normalize_identity(&choice.name) != normalize_identity(&choice.binding)
        {
            source.match_app_names.push(choice.name.clone());
        }
        let image = [choice.binding.as_str(), choice.name.as_str()]
            .into_iter()
            .find_map(|name| icons.application_icon(name))
            .map_or_else(
                || icons.image(choice.category.icon_name(), 28),
                |icon| gtk::Image::from_gicon(&icon),
            );
        let subtitle = choice
            .transfer_from
            .as_deref()
            .map(|channel| tr_args("channel-transfer-from", &[("channel", channel)]))
            .unwrap_or_default();
        add_row(
            if choice.transfer_from.is_some() {
                Group::Transfer
            } else if choice.active {
                Group::ActiveApps
            } else {
                Group::InstalledApps
            },
            &choice.name,
            &subtitle,
            image,
            choice.search.clone(),
            Choice::Create(Box::new(source)),
        );
    }

    let groups: Vec<Group> = rows.iter().map(|(group, _, _)| *group).collect();
    list.set_header_func(move |row, previous| {
        let group = |row: &gtk::ListBoxRow| groups.get(row.index() as usize).copied();
        let Some(current) = group(row) else { return };
        if previous.and_then(group) == Some(current) || current == Group::Start {
            row.set_header(None::<&gtk::Widget>);
            return;
        }
        let heading = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Heading)
            .label(tr(match current {
                Group::Devices => "channel-create-devices",
                Group::ActiveApps => "source-app-active-apps",
                Group::Transfer => "channel-create-transfer",
                Group::Soundboard => "channel-create-soundboard",
                _ => "channel-create-suggested-apps",
            }))
            .xalign(0.0)
            .margin_start(12)
            .margin_top(9)
            .margin_bottom(5)
            .build();
        heading.add_css_class("heading");
        row.set_header(Some(&heading));
    });
    let keys: Vec<(Group, String)> = rows
        .iter()
        .map(|(group, key, _)| (*group, key.clone()))
        .collect();
    let query = Rc::new(RefCell::new(String::new()));
    let filter = query.clone();
    list.set_filter_func(move |row| {
        let filter = filter.borrow();
        keys.get(row.index() as usize).is_none_or(|(group, key)| {
            filter.is_empty() || *group == Group::Start || key.contains(filter.as_str())
        })
    });
    let weak_list = list.downgrade();
    search.connect_search_changed(move |search| {
        if let Some(list) = weak_list.upgrade() {
            *query.borrow_mut() = normalize_identity(&search.text());
            list.invalidate_filter();
        }
    });
    let choices: Vec<Choice> = rows.into_iter().map(|(_, _, choice)| choice).collect();
    let weak_dialog = dialog.downgrade();
    let weak_nav = nav.downgrade();
    list.connect_row_activated(move |_, row| {
        let (Some(dialog), Some(nav)) = (weak_dialog.upgrade(), weak_nav.upgrade()) else {
            return;
        };
        match choices.get(row.index() as usize) {
            Some(Choice::Create(source)) => {
                submit(AppCommand::AddSource {
                    source: (**source).clone(),
                });
                dialog.close();
            }
            Some(Choice::Soundboard(source)) => {
                let id = source.id.clone();
                submit(AppCommand::AddSource {
                    source: (**source).clone(),
                });
                submit(AppCommand::SetSoundboardOutput { source: Some(id) });
                dialog.close();
            }
            Some(Choice::Empty) => {
                let mut source = Source::new(tr("channel-create-empty-name"), SourceKind::App);
                source.icon_name = "applications-multimedia-symbolic".into();
                source_config(
                    &dialog,
                    &nav,
                    source,
                    false,
                    snapshot.clone(),
                    icons.clone(),
                    submit.clone(),
                );
            }
            Some(Choice::Manual) => source_config(
                &dialog,
                &nav,
                Source::new(String::new(), SourceKind::App),
                false,
                snapshot.clone(),
                icons.clone(),
                submit.clone(),
            ),
            None => {}
        }
    });
    nav.push(&page);
    dialog.present(Some(parent));
}
pub fn edit_source(
    parent: &gtk::Window,
    id: &SourceId,
    snapshot: Arc<AppSnapshot>,
    icons: Rc<Icons>,
    submit: Submit,
) {
    let Some(source) = snapshot.desired.sources.get(id).cloned() else {
        return;
    };
    let (dialog, nav) = navigation_dialog(&tr("dialog-edit-source"), 480, 560);
    source_config(&dialog, &nav, source, true, snapshot, icons, submit);
    dialog.present(Some(parent));
}
struct ApplicationChoice {
    name: String,
    binding: String,
    search: String,
    category: AppCategory,
    active: bool,
    /// Name of the channel the app is bound to now; choosing it moves the app.
    transfer_from: Option<String>,
}

pub(crate) fn application_names(stream: &StreamSnapshot) -> [&str; 4] {
    [
        &stream.app_name,
        &stream.node_name,
        &stream.binary,
        stream.binary.rsplit('/').next().unwrap_or_default(),
    ]
}

pub(crate) fn usable_application_rule(value: &str) -> bool {
    let name = normalize_identity(value);
    !name.is_empty()
        && !value.chars().any(char::is_control)
        && !matches!(
            name.as_str(),
            "bash"
                | "bwrap"
                | "dash"
                | "electron"
                | "env"
                | "fish"
                | "flatpak"
                | "gio"
                | "java"
                | "node"
                | "perl"
                | "ruby"
                | "sh"
                | "snap"
                | "wine"
                | "wine64"
                | "xdg-open"
                | "zsh"
        )
        && !name.starts_with("python")
}

fn installed_application(
    name: &str,
    desktop_id: &str,
    executable: &std::path::Path,
) -> Option<ApplicationChoice> {
    let name = name.trim();
    let binary = executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let binding = if usable_application_rule(binary) {
        binary
    } else {
        name
    };
    if name.is_empty() || !usable_application_rule(binding) {
        return None;
    }
    Some(ApplicationChoice {
        name: name.into(),
        binding: binding.into(),
        search: normalize_identity(&format!("{name} {desktop_id} {binary}")),
        category: categorize_app(name, binary),
        active: false,
        transfer_from: None,
    })
}

fn blocked_app_bindings(snapshot: &AppSnapshot, editing: Option<&SourceId>) -> BTreeSet<String> {
    let explicit: BTreeSet<_> = snapshot
        .desired
        .sources
        .iter()
        .filter(|(id, source)| {
            Some(*id) != editing && source.kind == SourceKind::App && !source.is_wavecast_input()
        })
        .flat_map(|(_, source)| &source.match_app_names)
        .map(|name| normalize_identity(name))
        .collect();
    let mut blocked = explicit.clone();
    for stream in &*snapshot.streams {
        let aliases = application_names(stream).map(normalize_identity);
        if aliases.iter().any(|name| explicit.contains(name)) {
            blocked.extend(aliases.into_iter().filter(|name| !name.is_empty()));
        }
    }
    blocked
}

fn prefer_distinct_installed_bindings(choices: &mut Vec<ApplicationChoice>) {
    let mut seen = BTreeSet::new();
    let mut shared = BTreeSet::new();
    for choice in choices.iter() {
        let binding = normalize_identity(&choice.binding);
        if !seen.insert(binding.clone()) {
            shared.insert(binding);
        }
    }
    choices.retain_mut(|choice| {
        if !shared.contains(&normalize_identity(&choice.binding)) {
            return true;
        }
        if shared.contains(&normalize_identity(&choice.name))
            || !usable_application_rule(&choice.name)
        {
            return false;
        }
        choice.binding.clone_from(&choice.name);
        true
    });
}

fn application_catalog(
    snapshot: &AppSnapshot,
    editing: Option<&SourceId>,
) -> Vec<ApplicationChoice> {
    let active_names: BTreeSet<_> = snapshot
        .streams
        .iter()
        .flat_map(application_names)
        .map(normalize_identity)
        .collect();
    let mut choices = Vec::new();
    for stream in &*snapshot.streams {
        let aliases = application_names(stream);
        let binary = aliases[3];
        let binary_usable = usable_application_rule(binary);
        // The matcher accepts full executable paths. A generic interpreter
        // remains generic when PipeWire reports its absolute path.
        let candidates = if binary_usable {
            &aliases[..]
        } else {
            &aliases[..2]
        };
        let Some(name) = candidates
            .iter()
            .copied()
            .find(|name| usable_application_rule(name))
        else {
            continue;
        };
        let category = categorize_app(name, binary);
        let search = normalize_identity(&aliases.join(" "));
        choices.push(ApplicationChoice {
            name: name.into(),
            binding: name.into(),
            search: search.clone(),
            category,
            active: true,
            transfer_from: None,
        });
        if editing.is_some()
            && binary_usable
            && usable_application_rule(&stream.binary)
            && normalize_identity(name) != normalize_identity(&stream.binary)
        {
            choices.push(ApplicationChoice {
                name: stream.binary.clone(),
                binding: stream.binary.clone(),
                search,
                category,
                active: true,
                transfer_from: None,
            });
        }
    }
    let mut installed: Vec<_> = gio::AppInfo::all()
        .into_iter()
        .filter(|app| app.should_show())
        .filter_map(|app| {
            let id = app.id().unwrap_or_default();
            installed_application(&app.display_name(), &id, &app.executable())
        })
        .collect();
    prefer_distinct_installed_bindings(&mut installed);
    choices.extend(installed.into_iter().filter(|choice| {
        !active_names.contains(&normalize_identity(&choice.name))
            && !active_names.contains(&normalize_identity(&choice.binding))
    }));
    choices.sort_by_cached_key(|choice| {
        (
            !choice.active,
            choice.category,
            normalize_identity(&choice.name),
        )
    });
    let mut seen = blocked_app_bindings(snapshot, editing);
    choices.retain(|choice| seen.insert(normalize_identity(&choice.binding)));
    // Like Wave Link's "Transfer from other channel": apps bound to another
    // channel are offered last, and choosing one moves it.
    let mut moved = BTreeSet::new();
    for (id, source) in &snapshot.desired.sources {
        if Some(id) == editing || source.kind != SourceKind::App || source.is_wavecast_input() {
            continue;
        }
        for binding in &source.match_app_names {
            if !usable_application_rule(binding) || !moved.insert(normalize_identity(binding)) {
                continue;
            }
            choices.push(ApplicationChoice {
                name: binding.clone(),
                binding: binding.clone(),
                search: normalize_identity(&format!("{binding} {}", source.name)),
                category: categorize_app(binding, binding),
                active: false,
                transfer_from: Some(source.name.clone()),
            });
        }
    }
    choices
}

fn append_app_choices(
    body: &gtk::Box,
    list: &gtk::ListBox,
    choices: &[ApplicationChoice],
    manual: bool,
    icons: &Icons,
) {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(tr("source-app-search"))
        .build();
    search.update_property(&[gtk::accessible::Property::Label(&tr("source-app-search"))]);
    body.append(&search);

    if manual {
        let row = adw::ActionRow::builder()
            .title(tr("source-app-manual"))
            .subtitle(tr("source-app-manual-help"))
            .use_markup(false)
            .build();
        row.add_prefix(&icons.image("document-edit-symbolic", 24));
        list.append(&row);
    }
    for choice in choices {
        let category = tr(match choice.category {
            AppCategory::VoiceChat => "source-app-category-voice",
            AppCategory::Browser => "source-app-category-browser",
            AppCategory::MusicMedia => "source-app-category-media",
            AppCategory::Game => "source-app-category-game",
            AppCategory::Other => "source-app-category-other",
        });
        let subtitle = match &choice.transfer_from {
            Some(channel) => tr_args("channel-transfer-from", &[("channel", channel)]),
            None => category,
        };
        let row = adw::ActionRow::builder()
            .title(&choice.name)
            .subtitle(subtitle)
            .use_markup(false)
            .activatable(true)
            .build();
        row.add_prefix(&icons.image(choice.category.icon_name(), 24));
        list.append(&row);
    }

    let groups: Vec<_> = choices
        .iter()
        .map(|choice| match (&choice.transfer_from, choice.active) {
            (Some(_), _) => "channel-create-transfer",
            (None, true) => "source-app-active-apps",
            (None, false) => "source-app-installed-apps",
        })
        .collect();
    list.set_header_func(move |row, previous| {
        let group = |row: &gtk::ListBoxRow| groups.get((row.index() - i32::from(manual)) as usize);
        let Some(heading_key) = group(row) else {
            return;
        };
        if previous.and_then(group) == Some(heading_key) {
            row.set_header(None::<&gtk::Widget>);
        } else {
            let heading = gtk::Label::builder()
                .accessible_role(gtk::AccessibleRole::Heading)
                .label(tr(heading_key))
                .xalign(0.0)
                .margin_start(12)
                .margin_top(9)
                .margin_bottom(5)
                .build();
            heading.add_css_class("heading");
            row.set_header(Some(&heading));
        }
    });

    let keys: Vec<_> = choices.iter().map(|choice| choice.search.clone()).collect();
    let query = Rc::new(RefCell::new(String::new()));
    let filter = query.clone();
    list.set_filter_func(move |row| {
        let offset = row.index() - i32::from(manual);
        keys.get(offset as usize)
            .is_none_or(|key| key.contains(filter.borrow().as_str()))
    });
    let weak_list = list.downgrade();
    search.connect_search_changed(move |search| {
        if let Some(list) = weak_list.upgrade() {
            *query.borrow_mut() = normalize_identity(&search.text());
            list.unselect_all();
            list.invalidate_filter();
        }
    });
}

/// Typed text may name several applications at once, separated by commas.
fn typed_names(text: &str) -> Vec<&str> {
    text.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect()
}

struct Bindings {
    list: gtk::ListBox,
    names: RefCell<Vec<String>>,
    active_names: BTreeSet<String>,
    pending: adw::EntryRow,
    name: adw::EntryRow,
    confirm: gtk::glib::WeakRef<gtk::Button>,
}
/// A name alone is sufficient; otherwise the first binding supplies the name.
fn can_save_app_source(name: &str, names: &[String], pending: &str) -> bool {
    !name.trim().is_empty() || !names.is_empty() || !typed_names(pending).is_empty()
}
impl Bindings {
    fn valid(&self) {
        if let Some(confirm) = self.confirm.upgrade() {
            confirm.set_sensitive(can_save_app_source(
                &self.name.text(),
                &self.names.borrow(),
                &self.pending.text(),
            ));
        }
    }
    fn add(self: &Rc<Self>, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if !self
            .names
            .borrow()
            .iter()
            .any(|name| normalize_identity(name) == normalize_identity(text))
        {
            self.names.borrow_mut().push(text.into());
        }
        self.rebuild();
    }
    fn add_typed(self: &Rc<Self>, text: &str) {
        for name in typed_names(text) {
            self.add(name);
        }
    }
    fn rebuild(self: &Rc<Self>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for name in self.names.borrow().iter() {
            let status = if self.active_names.contains(&normalize_identity(name)) {
                "source-app-active"
            } else {
                "source-app-inactive"
            };
            let row = adw::ActionRow::builder()
                .title(name)
                .subtitle(tr(status))
                .use_markup(false)
                .build();
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text(tr_args("dialog-stop-matching", &[("name", name.as_str())]))
                .build();
            remove.add_css_class("flat");
            let name = name.clone();
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(bindings) = weak.upgrade() {
                    bindings.names.borrow_mut().retain(|item| item != &name);
                    bindings.rebuild();
                }
            });
            row.add_suffix(&remove);
            self.list.append(&row);
        }
        self.valid();
    }
}
fn source_config(
    dialog: &adw::Dialog,
    nav: &adw::NavigationView,
    source: Source,
    editing: bool,
    snapshot: Arc<AppSnapshot>,
    icons: Rc<Icons>,
    submit: Submit,
) {
    let (page, header, body) = page(&tr(if editing {
        "dialog-edit-source"
    } else {
        "dialog-name-and-icon"
    }));
    if editing {
        cancel(&header, dialog);
    }
    let name = entry(
        &body,
        &tr("soundboard-name"),
        &tr("dialog-source-name"),
        &source.name,
    );
    let save = action(
        &header,
        &tr(if editing {
            "obs-save"
        } else {
            "matrix-add-to-mix"
        }),
    );
    let bindings = if source.is_wavecast_input() {
        require_name(&name, &save);
        None
    } else if source.kind == SourceKind::App {
        let group = adw::PreferencesGroup::builder()
            .title(tr("dialog-applications"))
            .description(tr("dialog-applications-description"))
            .build();
        body.append(&group);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        group.add(&list);
        let pending = adw::EntryRow::builder()
            .title(tr("dialog-add-application"))
            .build();
        group.add(&pending);
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(tr("dialog-add-application-tooltip"))
            .build();
        add.add_css_class("flat");
        pending.add_suffix(&add);
        let bindings = Rc::new(Bindings {
            list,
            names: RefCell::new(source.match_app_names.clone()),
            active_names: snapshot
                .streams
                .iter()
                .flat_map(application_names)
                .map(normalize_identity)
                .collect(),
            pending: pending.clone(),
            name: name.clone(),
            confirm: save.downgrade(),
        });
        let weak = Rc::downgrade(&bindings);
        add.connect_clicked(move |_| {
            if let Some(b) = weak.upgrade() {
                let text = b.pending.text();
                b.add_typed(&text);
                b.pending.set_text("");
            }
        });
        let weak = Rc::downgrade(&bindings);
        pending.connect_entry_activated(move |_| {
            if let Some(b) = weak.upgrade() {
                let text = b.pending.text();
                b.add_typed(&text);
                b.pending.set_text("");
            }
        });
        for entry in [&pending, &name] {
            let weak = Rc::downgrade(&bindings);
            entry.connect_changed(move |_| {
                if let Some(b) = weak.upgrade() {
                    b.valid();
                }
            });
        }
        let browse = gtk::MenuButton::builder()
            .label(tr("source-app-browse"))
            .halign(gtk::Align::Start)
            .build();
        browse.add_css_class("flat");
        group.add(&browse);
        let pop = gtk::Popover::new();
        let picker = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .activate_on_single_click(true)
            .build();
        list.add_css_class("boxed-list");
        list.set_placeholder(Some(&hint(&tr("source-app-no-results"))));
        let choices = application_catalog(&snapshot, Some(&source.id));
        append_app_choices(&picker, &list, &choices, false, &icons);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_width(260)
            .max_content_height(280)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        picker.append(&scroll);
        pop.set_child(Some(&picker));
        browse.set_popover(Some(&pop));
        let weak = Rc::downgrade(&bindings);
        let pop = pop.downgrade();
        let focus = browse.downgrade();
        list.connect_row_activated(move |_, row| {
            if let (Some(bindings), Some(choice)) =
                (weak.upgrade(), choices.get(row.index() as usize))
            {
                bindings.add(&choice.binding);
                if let Some(pop) = pop.upgrade() {
                    pop.popdown();
                }
                if let Some(browse) = focus.upgrade() {
                    browse.grab_focus();
                }
            }
        });
        bindings.rebuild();
        Some(bindings)
    } else {
        let group = adw::PreferencesGroup::builder()
            .title(tr("dialog-capture-device"))
            .build();
        group.add(
            &adw::ActionRow::builder()
                .title(&source.node_name)
                .subtitle(tr("dialog-capture-device-description"))
                .build(),
        );
        body.append(&group);
        require_name(&name, &save);
        None
    };
    // Exclusive groups switch between microphones only.
    let group = (source.kind == SourceKind::Device).then(|| {
        let group = entry(
            &body,
            &tr("dialog-group"),
            &tr("dialog-group-name"),
            &source.group,
        );
        body.append(&hint(&tr("dialog-group-hint")));
        group
    });
    let icon = icon_picker(&body, &icons, &source.icon_name, SOURCE_ICONS);
    let weak = dialog.downgrade();
    save.connect_clicked(move |_| {
        let names = bindings.as_ref().map(|b| {
            let text = b.pending.text();
            b.add_typed(&text);
            b.names.borrow().clone()
        });
        let text = name.text().trim().to_owned();
        let text = if text.is_empty() {
            names
                .as_ref()
                .and_then(|names| names.first())
                .cloned()
                .unwrap_or_default()
        } else {
            text
        };
        if text.is_empty() {
            return;
        }
        if editing {
            submit(AppCommand::EditSource {
                source: source.id.clone(),
                changes: SourceEdit {
                    name: Some(text),
                    icon_name: Some(icon.borrow().clone()),
                    match_app_names: names,
                    group: group.as_ref().map(|group| group.text().trim().into()),
                    ..Default::default()
                },
            });
        } else {
            let mut source = source.clone();
            source.name = text;
            if *icon.borrow() != source.icon_name {
                source
                    .extra
                    .insert("icon_chosen".into(), serde_json::Value::Bool(true));
            }
            source.icon_name = icon.borrow().clone();
            if let Some(group) = &group {
                source.group = group.text().trim().into();
            }
            if let Some(names) = names {
                source.match_app_names = names;
            }
            submit(AppCommand::AddSource { source });
        }
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    nav.push(&page);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants, icons};

    #[test]
    fn typed_names_split_on_commas() {
        assert_eq!(typed_names("Player, player-bin"), ["Player", "player-bin"]);
        assert_eq!(typed_names("  Player  "), ["Player"]);
        assert_eq!(typed_names(" , a,,b , "), ["a", "b"]);
        assert!(typed_names(" , ").is_empty());
    }

    #[test]
    fn installed_choices_exclude_generic_launcher_rules() {
        use std::path::Path;

        let native = installed_application(
            "Music Player",
            "example.player.desktop",
            Path::new("/usr/bin/player"),
        )
        .unwrap();
        assert_eq!(native.binding, "player");
        assert!(native.search.contains("example.player.desktop"));
        let sandboxed = installed_application(
            "Voice Chat",
            "example.chat.desktop",
            Path::new("/usr/bin/flatpak"),
        )
        .unwrap();
        assert_eq!(sandboxed.binding, "Voice Chat");
        assert!(installed_application("Flatpak", "", Path::new("/usr/bin/flatpak")).is_none());
    }

    #[test]
    fn only_ordinary_app_rules_reserve_the_observed_application_aliases() {
        let mut snapshot = AppSnapshot::default();
        let mut source = Source::new("Music".into(), SourceKind::App);
        source.match_app_names.push("player-bin".into());
        let id = source.id.clone();
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .insert(id.clone(), source);
        snapshot.streams = Arc::new(vec![StreamSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "42".into(),
            },
            node_id: 42,
            node_name: "Player playback".into(),
            app_name: "Player".into(),
            binary: "/usr/bin/player-bin".into(),
            sink: None,
            pulse_index: None,
        }]);
        let blocked = blocked_app_bindings(&snapshot, None);
        assert!(blocked.contains("player"));
        assert!(blocked.contains("player playback"));
        assert!(blocked.contains("/usr/bin/player-bin"));
        assert!(blocked_app_bindings(&snapshot, Some(&id)).is_empty());

        for mut source in [
            Source::new("Microphone".into(), SourceKind::Device),
            Source::wavecast_input("Remote mix".into()),
        ] {
            source.id = id.clone();
            source.match_app_names.push("player-bin".into());
            Arc::make_mut(&mut snapshot.desired)
                .sources
                .insert(id.clone(), source);
            assert!(blocked_app_bindings(&snapshot, None).is_empty());
        }
    }

    #[test]
    fn apps_of_other_channels_are_offered_for_moving() {
        let mut snapshot = AppSnapshot::default();
        let mut chat = Source::new("Chat".into(), SourceKind::App);
        chat.match_app_names = vec!["discord".into()];
        let game = Source::new("Game".into(), SourceKind::App);
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.sources.insert(chat.id.clone(), chat.clone());
        desired.sources.insert(game.id.clone(), game.clone());
        let transfers = |editing| {
            application_catalog(&snapshot, editing)
                .into_iter()
                .filter_map(|choice| Some((choice.binding, choice.transfer_from?)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            transfers(Some(&game.id)),
            [("discord".to_string(), "Chat".to_string())]
        );
        assert!(transfers(Some(&chat.id)).is_empty());
    }

    #[test]
    fn active_application_choices_never_offer_generic_interpreter_paths() {
        let streams = [
            ("", "python3", "/usr/bin/python3"),
            ("", "node", "/usr/bin/python3"),
            ("Studio Chat", "python3", "/usr/bin/python3"),
            ("", "node", "/usr/bin/studio-player"),
        ];
        let snapshot = AppSnapshot {
            streams: Arc::new(
                streams
                    .into_iter()
                    .enumerate()
                    .map(|(index, (app, node, binary))| StreamSnapshot {
                        identity: NodeIdentity {
                            server_cookie: 1,
                            object_serial: (index + 42).to_string(),
                        },
                        node_id: index as u32 + 42,
                        node_name: node.into(),
                        app_name: app.into(),
                        binary: binary.into(),
                        sink: None,
                        pulse_index: None,
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        let editing = SourceId::new("existing").unwrap();
        for editing in [None, Some(&editing)] {
            let active_bindings = application_catalog(&snapshot, editing)
                .into_iter()
                .filter(|choice| choice.active)
                .map(|choice| choice.binding)
                .collect::<BTreeSet<_>>();
            assert_eq!(
                active_bindings,
                BTreeSet::from(["Studio Chat".into(), "/usr/bin/studio-player".into()])
            );
        }
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn app_picker_search_keeps_manual_and_original_candidate_indexes() {
        use std::path::Path;

        adw::init().expect("private GTK display");
        let computer = installed_application(
            "Computer Player",
            "test.player.desktop",
            Path::new("player"),
        )
        .unwrap();
        let radio = installed_application("Radio Player", "test.radio.desktop", Path::new("radio"))
            .unwrap();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let list = gtk::ListBox::new();
        append_app_choices(&body, &list, &[computer, radio], true, &icons());
        body.append(&list);
        let search = descendants::<gtk::SearchEntry>(&body).pop().unwrap();
        search.set_text("TEST.RADIO");
        search.emit_by_name::<()>("search-changed", &[]);
        assert!(list.row_at_index(0).unwrap().is_child_visible());
        assert!(!list.row_at_index(1).unwrap().is_child_visible());
        let radio = list.row_at_index(2).unwrap();
        assert!(radio.is_child_visible());
        list.select_row(Some(&radio));
        assert_eq!(list.selected_row().unwrap().index(), 2);
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn choosing_an_active_app_creates_its_channel_at_once() {
        adw::init().expect("private GTK display");
        let mut snapshot = AppSnapshot::default();
        snapshot.streams = Arc::new(vec![StreamSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "7".into(),
            },
            node_id: 7,
            node_name: String::new(),
            app_name: "Player".into(),
            binary: "/usr/bin/player-bin".into(),
            sink: None,
            pulse_index: None,
        }]);
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let submit: Submit = Rc::new(move |command| collected.borrow_mut().push(command));
        let window = adw::Window::new();
        window.present();
        add_source(window.upcast_ref(), Arc::new(snapshot), icons(), submit);
        let dialog = window.visible_dialog().unwrap();
        let list = descendants::<gtk::ListBox>(&dialog).pop().unwrap();
        let title = |index: i32| {
            list.row_at_index(index)
                .and_downcast::<adw::ActionRow>()
                .unwrap()
                .title()
                .to_string()
        };
        assert_eq!(title(0), "Add empty channel");
        assert_eq!(title(1), "Enter manually…");
        assert_eq!(title(2), "Player", "active apps lead the app groups");
        let player = list.row_at_index(2).unwrap();
        list.emit_by_name::<()>("row-activated", &[&player]);
        let commands = commands.borrow();
        let [AppCommand::AddSource { source }] = commands.as_slice() else {
            panic!("one channel is created: {commands:?}");
        };
        assert_eq!(source.name, "Player");
        assert_eq!(source.kind, SourceKind::App);
        assert_eq!(source.match_app_names, ["Player"]);
        assert!(window.visible_dialog().is_none());
        window.destroy();
    }

    #[test]
    fn app_source_save_rule_accepts_names_or_real_bindings() {
        let none: [String; 0] = [];
        assert!(can_save_app_source(" Work ", &none, ""));
        assert!(can_save_app_source("Work", &none, " , , "));
        assert!(can_save_app_source("", &["Player".into()], ""));
        assert!(can_save_app_source("", &none, " , Player, player-bin, "));
        for pending in ["", "  ", ",", " , , "] {
            assert!(!can_save_app_source(" \t ", &none, pending));
        }
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn manual_pending_binding_creates_named_application() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let window = adw::Window::new();
        window.present();
        add_source(
            window.upcast_ref(),
            rig.snapshot(),
            icons(),
            rig.submitter(),
        );
        let dialog = window.visible_dialog().expect("Add Source dialog");
        let nav = dialog
            .child()
            .unwrap()
            .downcast::<adw::NavigationView>()
            .unwrap();
        let page = nav.visible_page().unwrap();
        let manual = descendants::<adw::ActionRow>(&page)
            .into_iter()
            .find(|row| row.title() == "Enter manually…")
            .unwrap();
        let list = manual.parent().unwrap().downcast::<gtk::ListBox>().unwrap();
        list.emit_by_name::<()>("row-activated", &[manual.upcast_ref::<gtk::ListBoxRow>()]);
        let page = nav.visible_page().unwrap();
        let entries = descendants::<adw::EntryRow>(&page);
        let name = entries
            .iter()
            .find(|row| row.title() == "Source name")
            .unwrap();
        let pending = entries
            .iter()
            .find(|row| row.title() == "Add an application")
            .unwrap();
        assert!(name.text().is_empty());
        pending.set_text(" , Player, player-bin, Player, ");
        let save = descendants::<gtk::Button>(&page)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Add Source"))
            .unwrap();
        assert!(
            save.is_sensitive(),
            "a pending binding supplies the default name"
        );
        save.emit_clicked();
        rig.finish_submissions();
        let snapshot = rig.snapshot();
        let source = snapshot
            .desired
            .sources
            .values()
            .find(|source| source.name == "Player")
            .unwrap();
        assert_eq!(source.kind, SourceKind::App);
        assert_eq!(source.match_app_names, ["Player", "player-bin"]);
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn named_application_without_bindings_can_be_created() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let window = adw::Window::new();
        window.present();
        let (dialog, nav) = navigation_dialog("Add Source", 480, 560);
        source_config(
            &dialog,
            &nav,
            Source::new(String::new(), SourceKind::App),
            false,
            rig.snapshot(),
            icons(),
            rig.submitter(),
        );
        dialog.present(Some(&window));
        let page = nav.visible_page().unwrap();
        let entries = descendants::<adw::EntryRow>(&page);
        let name = entries
            .iter()
            .find(|row| row.title() == "Source name")
            .unwrap();
        let pending = entries
            .iter()
            .find(|row| row.title() == "Add an application")
            .unwrap();
        let save = descendants::<gtk::Button>(&page)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Add Source"))
            .unwrap();
        assert!(!save.is_sensitive());
        name.set_text(" \t ");
        pending.set_text(" , , ");
        assert!(!save.is_sensitive());
        // Even a directly emitted signal must retain the final empty-name guard.
        save.emit_clicked();
        rig.finish_submissions();
        assert!(rig.snapshot().desired.sources.is_empty());
        name.set_text("Player");
        assert!(save.is_sensitive(), "a name alone enables Add Source");
        name.set_text("");
        assert!(!save.is_sensitive(), "clearing the name revalidates");
        name.set_text(" Player ");
        assert!(save.is_sensitive());
        save.emit_clicked();
        rig.finish_submissions();
        let snapshot = rig.snapshot();
        assert_eq!(snapshot.desired.sources.len(), 1);
        let source = snapshot.desired.sources.values().next().unwrap();
        assert_eq!(source.name, "Player");
        assert!(source.match_app_names.is_empty());
        let persisted: Sources = serde_json::from_slice(
            &std::fs::read(rig.paths().identity.join("sources.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.get(&source.id), Some(source));
        window.destroy();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn named_application_can_remove_its_last_binding() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let mut source = Source::new("Player".into(), SourceKind::App);
        source.match_app_names.push("Player".into());
        let id = source.id.clone();
        rig.submitter()(AppCommand::AddSource { source });
        rig.finish_submissions();
        let window = adw::Window::new();
        window.present();
        edit_source(
            window.upcast_ref(),
            &id,
            rig.snapshot(),
            icons(),
            rig.submitter(),
        );
        let dialog = window.visible_dialog().expect("Edit Source dialog");
        let nav = dialog
            .child()
            .unwrap()
            .downcast::<adw::NavigationView>()
            .unwrap();
        let page = nav.visible_page().unwrap();
        let buttons = descendants::<gtk::Button>(&page);
        let remove = buttons
            .iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Stop matching Player"))
            .unwrap();
        let save = buttons
            .iter()
            .find(|button| button.label().as_deref() == Some("Save"))
            .unwrap();
        remove.emit_clicked();
        assert!(
            save.is_sensitive(),
            "the source name survives its last binding"
        );
        save.emit_clicked();
        rig.finish_submissions();
        let snapshot = rig.snapshot();
        assert_eq!(snapshot.desired.sources.len(), 1);
        let source = snapshot.desired.sources.get(&id).unwrap();
        assert_eq!(source.name, "Player");
        assert!(source.match_app_names.is_empty());
        let persisted: Sources = serde_json::from_slice(
            &std::fs::read(rig.paths().identity.join("sources.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.get(&id), Some(source));
        window.destroy();
    }
}

#[cfg(test)]
mod connected_capture_tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants, icons};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn connected_capture_removal_confirms_and_manual_picker_offers_it_again() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(serde_json::json!({}), vec![]);
        let mut snapshot = (*rig.snapshot()).clone();
        let mut source = Source::new("Connected microphone".into(), SourceKind::Device);
        source.node_name = "fixture_connected_capture".into();
        source.protected = true;
        let id = source.id.clone();
        Arc::make_mut(&mut snapshot.desired)
            .sources
            .insert(id.clone(), source.clone());
        snapshot.captures = Arc::new(vec![CaptureSnapshot {
            identity: NodeIdentity {
                server_cookie: 1,
                object_serial: "capture".into(),
            },
            node_id: 1,
            node_name: source.node_name.clone(),
            name: source.name.clone(),
            muted: Observation::Known(false),
            channels: Some(1),
            properties: Default::default(),
        }]);
        Arc::make_mut(&mut snapshot.preferences)
            .offered_capture_nodes
            .push(source.node_name.clone());
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let submit: Submit = Rc::new(move |command| collected.borrow_mut().push(command));
        let window = adw::Window::new();
        window.present();
        remove_source(
            window.upcast_ref(),
            &id,
            Arc::new(snapshot.clone()),
            submit.clone(),
        );
        let dialog = window
            .visible_dialog()
            .unwrap()
            .downcast::<adw::AlertDialog>()
            .unwrap();
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(dialog.has_response("confirm"));
        assert!(dialog.body().contains("stays removed"));
        assert!(commands.borrow().is_empty());
        dialog.emit_by_name::<()>("response", &[&"confirm"]);
        assert!(
            matches!(&commands.borrow()[0], AppCommand::RemoveSource { source } if source == &id)
        );
        window.destroy();

        Arc::make_mut(&mut snapshot.desired)
            .sources
            .shift_remove(&id);
        let window = adw::Window::new();
        window.present();
        add_source(window.upcast_ref(), Arc::new(snapshot), icons(), submit);
        let dialog = window.visible_dialog().unwrap();
        let nav = dialog
            .child()
            .unwrap()
            .downcast::<adw::NavigationView>()
            .unwrap();
        let page = nav.visible_page().unwrap();
        assert!(
            descendants::<adw::ActionRow>(&page)
                .iter()
                .any(|row| row.title() == "Connected microphone"),
            "unused input devices are offered directly in the channel list"
        );
        assert_eq!(
            commands.borrow().len(),
            1,
            "opening the picker must not restore a source"
        );
        window.destroy();
    }
}

use super::components::editor::{action, navigation_dialog, page};
use crate::{
    Submit,
    i18n::{tr, tr_args},
};
use adw::prelude::*;
use openwave_core::{
    model::{Source, SourceId},
    plugins::PluginEntry,
};
use openwave_runtime::{controller::AppCommand, plugins::InspectedModule};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
mod parameters;

thread_local! {
    // Shared by channel editors for this application session. Copying never
    // changes live audio or places opaque plugin state on the system clipboard.
    static COPIED_PLUGIN: RefCell<Option<PluginEntry>> = const { RefCell::new(None) };
}

struct Editor {
    dialog: glib::WeakRef<adw::Dialog>,
    source: SourceId,
    expected: Vec<PluginEntry>,
    draft: RefCell<Vec<PluginEntry>>,
    rows: gtk::Box,
    status: gtk::Label,
    apply: gtk::Button,
    native_editors: RefCell<Vec<gtk::Button>>,
    submit: Submit,
    browse: gtk::Button,
    paste: gtk::Button,
    picker: gtk::Box,
    choices: gtk::DropDown,
    inspected: RefCell<Option<InspectedModule>>,
    cancel: RefCell<Option<Arc<AtomicBool>>>,
    closed: Cell<bool>,
}

fn cancel(header: &adw::HeaderBar, dialog: &adw::Dialog) {
    let button = gtk::Button::with_label(&tr("vst3-cancel"));
    let weak = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    header.pack_start(&button);
}

pub(super) fn present(parent: &gtk::Window, source: Source, submit: Submit) {
    let (dialog, navigation) = navigation_dialog(
        &tr_args("vst3-dialog-title", &[("name", &source.name)]),
        600,
        540,
    );
    let (page, header, body) = page(&tr("vst3-heading"));
    cancel(&header, &dialog);
    let apply = action(&header, &tr("vst3-apply"));
    let hint = gtk::Label::builder()
        .label(tr("vst3-chain-description"))
        .wrap(true)
        .xalign(0.0)
        .build();
    body.append(&hint);
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.append(&rows);
    // Like Wave Link, installed plugins are offered in a list; choosing a
    // folder by hand stays available for plugins outside the standard paths.
    let installed_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let installed = gtk::DropDown::from_strings(&[]);
    installed.set_hexpand(true);
    installed.update_property(&[gtk::accessible::Property::Label(&tr("vst3-installed"))]);
    installed.set_tooltip_text(Some(&tr("vst3-installed")));
    let add_installed = gtk::Button::with_label(&tr("vst3-installed-add"));
    add_installed.set_sensitive(false);
    installed_row.append(&installed);
    installed_row.append(&add_installed);
    body.append(&installed_row);
    let bundles: Rc<RefCell<Vec<std::path::PathBuf>>> = Rc::default();
    {
        let (send, receive) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let roots = openwave_runtime::plugins::vst3_search_roots();
            let _ = send.send_blocking(openwave_runtime::plugins::installed_vst3_bundles(&roots));
        });
        let (bundles, installed, add_installed) = (
            bundles.clone(),
            installed.downgrade(),
            add_installed.downgrade(),
        );
        glib::MainContext::default().spawn_local(async move {
            let Ok(found) = receive.recv().await else {
                return;
            };
            let (Some(installed), Some(add_installed)) =
                (installed.upgrade(), add_installed.upgrade())
            else {
                return;
            };
            let names: Vec<String> = if found.is_empty() {
                vec![tr("vst3-installed-none")]
            } else {
                found
                    .iter()
                    .map(|path| {
                        path.file_stem()
                            .map(|stem| stem.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    })
                    .collect()
            };
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            installed.set_model(Some(&gtk::StringList::new(&names)));
            add_installed.set_sensitive(!found.is_empty());
            *bundles.borrow_mut() = found;
        });
    }
    let browse = gtk::Button::with_label(&tr("vst3-add-bundle"));
    body.append(&browse);
    let paste = gtk::Button::with_label(&tr("vst3-paste"));
    body.append(&paste);
    let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
    status.add_css_class("dim-label");
    body.append(&status);
    let picker = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let choices = gtk::DropDown::from_strings(&[]);
    choices.update_property(&[gtk::accessible::Property::Label(&tr("vst3-bundle-plugin"))]);
    picker.append(&choices);
    let add = gtk::Button::with_label(&tr("vst3-add-selected"));
    picker.append(&add);
    picker.set_visible(false);
    body.append(&picker);
    let state = Rc::new(Editor {
        dialog: dialog.downgrade(),
        source: source.id,
        expected: source.plugins.clone(),
        draft: RefCell::new(source.plugins),
        rows,
        status,
        apply: apply.clone(),
        native_editors: RefCell::new(Vec::new()),
        submit: submit.clone(),
        browse: browse.clone(),
        paste: paste.clone(),
        picker,
        choices,
        inspected: RefCell::new(None),
        cancel: RefCell::new(None),
        closed: Cell::new(false),
    });
    state.render();
    let weak = Rc::downgrade(&state);
    paste.connect_clicked(move |_| {
        let Some(state) = weak.upgrade() else { return };
        if !state.paste.is_sensitive() {
            return;
        }
        let Some(mut entry) = COPIED_PLUGIN.with(|copied| copied.borrow().clone()) else {
            state.status.set_text(&tr("vst3-copy-first"));
            return;
        };
        entry.id = SourceId::generate().to_string();
        if !entry.name.is_empty() {
            entry.name = unique_effect_name(&state.draft.borrow(), &entry.name);
        }
        let mut next = state.draft.borrow().clone();
        next.push(entry);
        if let Err(error) = openwave_core::plugins::validate_chain(&next) {
            state.status.set_text(&tr_args(
                "vst3-paste-failed",
                &[("detail", &error.to_string())],
            ));
            return;
        }
        *state.draft.borrow_mut() = next;
        state.status.set_text(&tr("vst3-pasted"));
        state.render();
    });
    let weak = Rc::downgrade(&state);
    apply.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            if !state.apply.is_sensitive() {
                return;
            }
            submit(AppCommand::EditPlugins {
                source: state.source.clone(),
                expected: state.expected.clone(),
                plugins: state.draft.borrow().clone(),
            });
            if let Some(dialog) = state.dialog.upgrade() {
                dialog.close();
            }
        }
    });
    let (weak, weak_parent) = (Rc::downgrade(&state), parent.downgrade());
    browse.connect_clicked(move |_| {
        let (Some(state), Some(parent)) = (weak.upgrade(), weak_parent.upgrade()) else {
            return;
        };
        let chooser = gtk::FileDialog::builder()
            .title(tr("vst3-bundle-chooser"))
            .build();
        let weak = Rc::downgrade(&state);
        chooser.select_folder(Some(&parent), gio::Cancellable::NONE, move |result| {
            let Some(state) = weak.upgrade().filter(|state| !state.closed.get()) else {
                return;
            };
            if let Ok(file) = result {
                match file.path() {
                    Some(path) => state.inspect(path),
                    None => state.status.set_text(&tr("vst3-local-bundle")),
                }
            }
        });
    });
    let (weak, chosen) = (Rc::downgrade(&state), installed.downgrade());
    add_installed.connect_clicked(move |_| {
        let (Some(state), Some(chosen)) = (weak.upgrade(), chosen.upgrade()) else {
            return;
        };
        if state.draft.borrow().len() >= 32 {
            return;
        }
        let path = bundles.borrow().get(chosen.selected() as usize).cloned();
        if let Some(path) = path {
            state.inspect(path);
        }
    });
    let weak = Rc::downgrade(&state);
    add.connect_clicked(move |_| {
        let Some(state) = weak.upgrade() else { return };
        if state.draft.borrow().len() >= 32 {
            return;
        }
        let inspected = state.inspected.borrow();
        let Some(module) = inspected.as_ref() else {
            return;
        };
        let Some(class) = module.classes.get(state.choices.selected() as usize) else {
            return;
        };
        let name = unique_effect_name(&state.draft.borrow(), &class.name);
        state.draft.borrow_mut().push(PluginEntry {
            id: SourceId::generate().to_string(),
            name,
            module: module.module.clone(),
            class_id: class.class_id.clone(),
            bypassed: false,
            parameters: Default::default(),
            state: None,
        });
        drop(inspected);
        state.picker.set_visible(false);
        state.status.set_text(&tr("vst3-added"));
        state.render();
    });
    // Keep the editor alive with its dialog; editor holds only a weak dialog.
    dialog.connect_closed(move |_| {
        state.closed.set(true);
        if let Some(cancel) = state.cancel.borrow_mut().take() {
            cancel.store(true, Ordering::Release);
        }
    });
    navigation.push(&page);
    dialog.present(Some(parent));
}

/// Like Wave Link, a second copy of an effect is named "Name (2)" and so on.
fn unique_effect_name(chain: &[PluginEntry], name: &str) -> String {
    let taken = |candidate: &str| chain.iter().any(|entry| entry.name == candidate);
    if !taken(name) {
        return name.to_owned();
    }
    (2..)
        .map(|number| format!("{name} ({number})"))
        .find(|candidate| !taken(candidate))
        .expect("an unused number exists")
}

impl Editor {
    fn render(self: &Rc<Self>) {
        self.native_editors.borrow_mut().clear();
        while let Some(child) = self.rows.first_child() {
            self.rows.remove(&child);
        }
        let draft = self.draft.borrow();
        if draft.is_empty() {
            let empty = gtk::Label::builder()
                .label(tr("vst3-empty"))
                .wrap(true)
                .xalign(0.0)
                .build();
            empty.add_css_class("dim-label");
            self.rows.append(&empty);
        }
        for (index, entry) in draft.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let name = if !entry.name.is_empty() {
                entry.name.clone()
            } else {
                entry
                    .state
                    .as_ref()
                    .map(|state| state.plugin_name.clone())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| {
                        entry
                            .module
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    })
            };
            let title = gtk::Entry::builder()
                .text(&entry.name)
                .placeholder_text(&name)
                .hexpand(true)
                .build();
            title.update_property(&[gtk::accessible::Property::Label(&tr("vst3-effect-name"))]);
            title.set_tooltip_text(Some(&entry.module.to_string_lossy()));
            let (weak, id) = (Rc::downgrade(self), entry.id.clone());
            title.connect_changed(move |widget| {
                if let Some(state) = weak.upgrade() {
                    if let Some(entry) = state
                        .draft
                        .borrow_mut()
                        .iter_mut()
                        .find(|entry| entry.id == id)
                    {
                        entry.name = widget.text().to_string();
                    }
                    state.status.set_text(&tr(if widget.text().len() > 1024 {
                        "vst3-name-too-long"
                    } else {
                        "vst3-name-edited"
                    }));
                    state.update_actions();
                }
            });
            row.append(&title);
            let enabled = gtk::Switch::builder()
                .active(!entry.bypassed)
                .valign(gtk::Align::Center)
                .build();
            enabled.set_tooltip_text(Some(&tr("vst3-enable")));
            enabled.update_property(&[gtk::accessible::Property::Label(&tr_args(
                "vst3-enable-accessible",
                &[("name", &name)],
            ))]);
            let (weak, id) = (Rc::downgrade(self), entry.id.clone());
            enabled.connect_active_notify(move |widget| {
                if let Some(state) = weak.upgrade() {
                    if let Some(entry) = state
                        .draft
                        .borrow_mut()
                        .iter_mut()
                        .find(|entry| entry.id == id)
                    {
                        entry.bypassed = !widget.is_active();
                    }
                    state.update_actions();
                }
            });
            row.append(&enabled);
            let parameters = gtk::Button::from_icon_name("preferences-system-symbolic");
            parameters.add_css_class("flat");
            parameters.set_tooltip_text(Some(&tr("vst3-parameters")));
            parameters.update_property(&[gtk::accessible::Property::Label(&tr_args(
                "vst3-parameters-accessible",
                &[("name", &name)],
            ))]);
            let (weak, id) = (Rc::downgrade(self), entry.id.clone());
            parameters.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.inspect_parameters(&id);
                }
            });
            row.append(&parameters);
            if !entry.bypassed {
                let native = gtk::Button::from_icon_name("window-new-symbolic");
                native.add_css_class("flat");
                native.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    "vst3-native-editor-accessible",
                    &[("name", &name)],
                ))]);
                let (weak, id) = (Rc::downgrade(self), entry.id.clone());
                native.connect_clicked(move |button| {
                    let Some(state) = weak.upgrade() else { return };
                    if button.is_sensitive() && *state.draft.borrow() == state.expected {
                        (state.submit)(AppCommand::OpenPluginEditor {
                            source: state.source.clone(),
                            expected: state.expected.clone(),
                            entry: id.clone(),
                        });
                        if let Some(dialog) = state.dialog.upgrade() {
                            dialog.close();
                        }
                    }
                });
                row.append(&native);
                self.native_editors.borrow_mut().push(native);
            }
            let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
            copy.add_css_class("flat");
            copy.set_tooltip_text(Some(&tr("vst3-copy")));
            copy.update_property(&[gtk::accessible::Property::Label(&tr_args(
                "vst3-copy-accessible",
                &[("name", &name)],
            ))]);
            let (weak, id) = (Rc::downgrade(self), entry.id.clone());
            copy.connect_clicked(move |_| {
                let Some(state) = weak.upgrade() else { return };
                let draft = state.draft.borrow();
                let Some(entry) = draft.iter().find(|entry| entry.id == id) else {
                    return;
                };
                if let Err(error) = entry.validate() {
                    state.status.set_text(&tr_args(
                        "vst3-copy-failed",
                        &[("detail", &error.to_string())],
                    ));
                    return;
                }
                COPIED_PLUGIN.with(|copied| *copied.borrow_mut() = Some(entry.clone()));
                state.status.set_text(&tr("vst3-copied"));
            });
            row.append(&copy);
            for (icon, label, accessible, delta) in [
                (
                    "go-up-symbolic",
                    "vst3-move-up",
                    "vst3-move-up-accessible",
                    -1isize,
                ),
                (
                    "go-down-symbolic",
                    "vst3-move-down",
                    "vst3-move-down-accessible",
                    1,
                ),
                (
                    "user-trash-symbolic",
                    "vst3-remove",
                    "vst3-remove-accessible",
                    0,
                ),
            ] {
                let button = gtk::Button::from_icon_name(icon);
                button.add_css_class("flat");
                button.set_tooltip_text(Some(&tr(label)));
                button.update_property(&[gtk::accessible::Property::Label(&tr_args(
                    accessible,
                    &[("name", &name)],
                ))]);
                button.set_sensitive(
                    delta == 0
                        || (delta < 0 && index > 0)
                        || (delta > 0 && index + 1 < draft.len()),
                );
                let (weak, id) = (Rc::downgrade(self), entry.id.clone());
                button.connect_clicked(move |_| {
                    let Some(state) = weak.upgrade() else { return };
                    {
                        let mut draft = state.draft.borrow_mut();
                        let Some(index) = draft.iter().position(|entry| entry.id == id) else {
                            return;
                        };
                        if delta == 0 {
                            draft.remove(index);
                        } else if let Some(target) = index
                            .checked_add_signed(delta)
                            .filter(|target| *target < draft.len())
                        {
                            draft.swap(index, target);
                        }
                    }
                    state.render();
                });
                row.append(&button);
            }
            self.rows.append(&row);
        }
        drop(draft);
        self.update_actions();
    }
    fn update_actions(&self) {
        let busy = self.cancel.borrow().is_some();
        let changed = *self.draft.borrow() != self.expected;
        self.apply.set_sensitive(
            !busy
                && changed
                && openwave_core::plugins::validate_chain(&self.draft.borrow()).is_ok(),
        );
        self.browse
            .set_sensitive(!busy && self.draft.borrow().len() < 32);
        self.paste
            .set_sensitive(!busy && self.draft.borrow().len() < 32);
        for button in self.native_editors.borrow().iter() {
            button.set_sensitive(!busy && !changed);
            button.set_tooltip_text(Some(&tr(if changed {
                "vst3-native-editor-apply-first"
            } else {
                "vst3-native-editor-tooltip"
            })));
        }
    }
    fn inspect(self: &Rc<Self>, path: std::path::PathBuf) {
        if self.cancel.borrow().is_some() {
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = Some(cancelled.clone());
        self.picker.set_visible(false);
        self.status.set_text(&tr("vst3-checking"));
        self.update_actions();
        let (send, receive) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = openwave_runtime::paths::RuntimePaths::discover().and_then(|paths| {
                openwave_runtime::plugins::inspect_module(&paths, &path, cancelled)
            });
            let _ = send.send_blocking(result);
        });
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = receive.recv().await;
            let Some(state) = weak.upgrade().filter(|state| !state.closed.get()) else {
                return;
            };
            state.cancel.borrow_mut().take();
            match result {
                Ok(Ok(module)) => {
                    let names: Vec<_> = module
                        .classes
                        .iter()
                        .map(|class| class.name.as_str())
                        .collect();
                    state.choices.set_model(Some(&gtk::StringList::new(&names)));
                    state.choices.set_selected(0);
                    *state.inspected.borrow_mut() = Some(module);
                    state.picker.set_visible(true);
                    state.status.set_text(&tr("vst3-choose-plugin"));
                }
                Ok(Err(error)) => state.status.set_text(&tr_args(
                    "vst3-inspection-failed",
                    &[("detail", &error.to_string())],
                )),
                Err(_) => state.status.set_text(&tr("vst3-inspection-stopped")),
            }
            state.update_actions();
        });
    }

    fn inspect_parameters(self: &Rc<Self>, id: &str) {
        if self.cancel.borrow().is_some() {
            return;
        }
        let Some(entry) = self
            .draft
            .borrow()
            .iter()
            .find(|entry| entry.id == id)
            .cloned()
        else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = Some(cancelled.clone());
        self.status.set_text(&tr("vst3-reading-parameters"));
        self.update_actions();
        let (send, receive) = async_channel::bounded(1);
        let inspected = entry.clone();
        std::thread::spawn(move || {
            let result = openwave_runtime::paths::RuntimePaths::discover().and_then(|paths| {
                openwave_runtime::plugins::inspect_parameters(&paths, &inspected, cancelled)
            });
            let _ = send.send_blocking(result);
        });
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = receive.recv().await;
            let Some(state) = weak.upgrade().filter(|state| !state.closed.get()) else {
                return;
            };
            state.cancel.borrow_mut().take();
            let unchanged = state.draft.borrow().iter().any(|current| current == &entry);
            match result {
                Ok(Ok(report)) if unchanged => {
                    state.status.set_text("");
                    parameters::present(&state, entry, report);
                }
                Ok(Ok(_)) => state.status.set_text(&tr("vst3-parameters-stale")),
                Ok(Err(error)) => state.status.set_text(&tr_args(
                    "vst3-parameters-failed",
                    &[("detail", &error.to_string())],
                )),
                Err(_) => state.status.set_text(&tr("vst3-parameters-stopped")),
            }
            state.update_actions();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::descendants;

    #[test]
    fn duplicate_effects_get_numbered_names() {
        let entry = |name: &str| PluginEntry {
            id: name.into(),
            name: name.into(),
            module: "/x.vst3".into(),
            class_id: "c".into(),
            bypassed: false,
            parameters: Default::default(),
            state: None,
        };
        let chain = [entry("Reverb"), entry("Reverb (2)")];
        assert_eq!(unique_effect_name(&chain, "Delay"), "Delay");
        assert_eq!(unique_effect_name(&chain, "Reverb"), "Reverb (3)");
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn plugin_copy_paste_crosses_inputs_without_reusing_identity() {
        adw::init().expect("private GTK display");
        COPIED_PLUGIN.with(|copied| copied.borrow_mut().take());
        let origin = adw::Window::new();
        let destination = adw::Window::new();
        origin.present();
        destination.present();
        let mut source = Source::new("Music".into(), openwave_core::model::SourceKind::App);
        let entry: PluginEntry = serde_json::from_value(serde_json::json!({
            "id":"original", "name":"Voice polish", "module":"/first.vst3",
            "class_id":"4F50454E574156454741494E00000001", "bypassed":true,
            "parameters":{"7":0.25},
            "state":{"uid":"4F50454E574156454741494E00000001", "plugin_name":"Gain", "state":[1,2,3]}
        })).unwrap();
        source.plugins.push(entry.clone());
        let target = Source::new("Chat".into(), openwave_core::model::SourceKind::App);
        let target_id = target.id.clone();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        present(
            destination.upcast_ref(),
            target,
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let target_dialog = destination.visible_dialog().unwrap();
        let button = |label: &str| {
            descendants::<gtk::Button>(&target_dialog)
                .into_iter()
                .find(|button| button.label().as_deref() == Some(label))
                .unwrap()
        };
        let paste = button("Paste copied plugin");
        let apply = button("Apply");
        paste.emit_clicked();
        assert!(
            !apply.is_sensitive(),
            "empty clipboard must not change the chain"
        );

        let received = commands.clone();
        present(
            origin.upcast_ref(),
            source,
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let source_dialog = origin.visible_dialog().unwrap();
        let copy = descendants::<gtk::Button>(&source_dialog)
            .into_iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Copy plugin"))
            .unwrap();
        copy.emit_clicked();
        // Copy is a snapshot, including parameters/state, not an alias to the draft.
        descendants::<gtk::Entry>(&source_dialog)[0].set_text("Changed after copying");
        source_dialog.close();
        assert!(commands.borrow().is_empty());
        // An already-open destination must see the newly copied effect.
        for _ in 0..32 {
            paste.emit_clicked();
        }
        assert!(!paste.is_sensitive(), "respect the per-input chain limit");
        paste.emit_clicked();
        assert!(
            commands.borrow().is_empty(),
            "pasting must remain draft-only"
        );
        apply.emit_clicked();
        let commands = commands.borrow();
        assert_eq!(commands.len(), 1);
        let AppCommand::EditPlugins {
            source,
            expected,
            plugins,
        } = &commands[0]
        else {
            panic!("expected plugin edit")
        };
        assert_eq!(source, &target_id);
        assert!(expected.is_empty());
        assert_eq!(plugins.len(), 32);
        openwave_core::plugins::validate_chain(plugins).unwrap();
        let mut names = std::collections::BTreeSet::new();
        for copied in plugins {
            assert_ne!(copied.id, entry.id);
            // Like Wave Link, pasted copies are numbered "Name (2)" and so on.
            assert!(copied.name.starts_with(&entry.name));
            assert!(names.insert(copied.name.clone()));
            let mut original = entry.clone();
            original.id = copied.id.clone();
            original.name = copied.name.clone();
            assert_eq!(copied, &original);
        }
        origin.close();
        destination.close();
        COPIED_PLUGIN.with(|copied| copied.borrow_mut().take());
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn plugin_edits_are_drafts_and_keep_instance_identity() {
        adw::init().expect("private GTK display");
        let window = adw::Window::new();
        window.set_default_size(900, 700);
        window.present();
        let mut source = Source::new("Music".into(), openwave_core::model::SourceKind::App);
        source.plugins = serde_json::from_value(serde_json::json!([
            {"id":"first","name":"First gain","module":"/first.vst3","class_id":"4F50454E574156454741494E00000001"},
            {"id":"second","name":"Second gain","module":"/second.vst3","class_id":"4F50454E574156454741494E00000001"}
        ])).unwrap();
        let expected = source.plugins.clone();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let received = commands.clone();
        present(
            window.upcast_ref(),
            source,
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let dialog = window.visible_dialog().unwrap();
        let apply = descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Apply"))
            .unwrap();
        assert!(!apply.is_sensitive());
        assert!(
            commands.borrow().is_empty(),
            "render must never write settings"
        );
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/plugin-editor.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        // The helper traverses descendants in reverse sibling order. Identify
        // the intended row explicitly rather than treating traversal as order.
        let row_named = |name: &str| {
            descendants::<gtk::Entry>(&dialog)
                .into_iter()
                .find(|label| label.text() == name)
                .unwrap()
                .parent()
                .unwrap()
        };
        let first = row_named("First gain");
        let name = descendants::<gtk::Entry>(&first)[0].clone();
        name.set_text(&"x".repeat(1025));
        assert!(!apply.is_sensitive(), "invalid names must not be submitted");
        name.set_text("Voice polish");
        assert!(apply.is_sensitive());
        assert!(commands.borrow().is_empty(), "renaming must remain a draft");
        descendants::<gtk::Switch>(&first)[0].set_active(false);
        assert!(apply.is_sensitive());
        let down = descendants::<gtk::Button>(&first)
            .into_iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Move plugin down"))
            .unwrap();
        assert!(down.is_sensitive());
        down.emit_clicked();
        assert!(!descendants::<gtk::Switch>(&row_named("Voice polish"))[0].is_active());
        descendants::<gtk::Button>(&row_named("Second gain"))
            .into_iter()
            .find(|button| button.tooltip_text().as_deref() == Some("Remove plugin"))
            .unwrap()
            .emit_clicked();
        assert!(
            commands.borrow().is_empty(),
            "draft edits must not change live audio"
        );
        apply.emit_clicked();
        let commands = commands.borrow();
        assert_eq!(commands.len(), 1);
        let AppCommand::EditPlugins {
            expected: base,
            plugins,
            ..
        } = &commands[0]
        else {
            panic!("expected plugin edit")
        };
        assert_eq!(base, &expected);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].id, "first");
        assert_eq!(plugins[0].name, "Voice polish");
        assert!(plugins[0].bypassed);
        window.close();
    }
}

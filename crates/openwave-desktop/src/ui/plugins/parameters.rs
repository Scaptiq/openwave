use super::*;
use openwave_core::plugins::ParameterReport;

pub(super) fn present(editor: &Rc<Editor>, entry: PluginEntry, report: ParameterReport) {
    let Some(parent) = editor.dialog.upgrade() else {
        return;
    };
    let fallback_name = tr("vst3-parameters");
    let name = if entry.name.is_empty() {
        &fallback_name
    } else {
        &entry.name
    };
    let (dialog, navigation) = navigation_dialog(name, 560, 560);
    let (page, header, body) = page(name);
    cancel(&header, &dialog);
    let done = action(&header, &tr("vst3-parameters-keep"));
    let values = Rc::new(RefCell::new(entry.parameters.clone()));
    let hint = gtk::Label::builder()
        .label(tr("vst3-parameters-description"))
        .wrap(true)
        .xalign(0.0)
        .build();
    body.append(&hint);
    if report.parameters.is_empty() {
        body.append(&gtk::Label::new(Some(&tr("vst3-parameters-empty"))));
    }
    for parameter in report.parameters {
        let group = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let title = gtk::Label::builder()
            .label(&parameter.name)
            .xalign(0.0)
            .wrap(true)
            .build();
        title.add_css_class("heading");
        group.append(&title);
        if parameter.read_only {
            let text = parameter
                .display
                .unwrap_or_else(|| format!("{:.1}%", parameter.value * 100.0));
            let value = gtk::Label::builder()
                .label(tr_args("vst3-parameters-read-only", &[("detail", &text)]))
                .xalign(0.0)
                .wrap(true)
                .build();
            group.append(&value);
        } else if !parameter.choices.is_empty() {
            let labels: Vec<_> = parameter.choices.iter().map(String::as_str).collect();
            let control = gtk::DropDown::from_strings(&labels);
            control.update_property(&[gtk::accessible::Property::Label(&parameter.name)]);
            control.set_selected((parameter.value * parameter.step_count as f64).round() as u32);
            let values = values.clone();
            control.connect_selected_notify(move |control| {
                let selected = control.selected();
                if selected <= parameter.step_count {
                    values
                        .borrow_mut()
                        .insert(parameter.id, selected as f64 / parameter.step_count as f64);
                }
            });
            group.append(&control);
        } else {
            // A VST3 normalized position is not a frequency, dB or duration.
            // Do not pretend the unit string reveals the plugin's private mapping.
            if let Some(display) = parameter.display {
                let initial = gtk::Label::builder()
                    .label(tr_args(
                        "vst3-parameters-value-when-opened",
                        &[("detail", &display)],
                    ))
                    .xalign(0.0)
                    .wrap(true)
                    .build();
                initial.add_css_class("dim-label");
                group.append(&initial);
            }
            let (maximum, increment, value, caption) = if parameter.step_count > 0 {
                let steps = parameter.step_count as f64;
                (
                    steps,
                    1.0,
                    (parameter.value * steps).round(),
                    "vst3-parameters-choice-position",
                )
            } else {
                (
                    100.0,
                    0.1,
                    parameter.value * 100.0,
                    "vst3-parameters-control-position",
                )
            };
            let control = gtk::SpinButton::with_range(0.0, maximum, increment);
            control.set_digits(if parameter.step_count > 0 { 0 } else { 2 });
            control.set_value(value);
            control.update_property(&[gtk::accessible::Property::Label(&parameter.name)]);
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let label = gtk::Label::builder()
                .label(tr(caption))
                .xalign(0.0)
                .hexpand(true)
                .build();
            line.append(&label);
            line.append(&control);
            let values = values.clone();
            control.connect_value_changed(move |control| {
                let value = control.value() / maximum;
                values
                    .borrow_mut()
                    .insert(parameter.id, value.clamp(0.0, 1.0));
            });
            group.append(&line);
        }
        body.append(&group);
    }
    let (weak, dialog_weak) = (Rc::downgrade(editor), dialog.downgrade());
    done.connect_clicked(move |_| {
        if let Some(editor) = weak.upgrade().filter(|editor| !editor.closed.get()) {
            let mut draft = editor.draft.borrow_mut();
            if let Some(current) = draft.iter_mut().find(|current| **current == entry) {
                current.parameters = values.borrow().clone();
                editor.status.set_text(&tr("vst3-parameters-edited"));
            } else {
                editor.status.set_text(&tr("vst3-parameters-edit-stale"));
            }
            drop(draft);
            editor.update_actions();
        }
        if let Some(dialog) = dialog_weak.upgrade() {
            dialog.close();
        }
    });
    navigation.push(&page);
    dialog.present(Some(&parent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::descendants;

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn parameter_controls_keep_native_choices_and_do_not_write_read_only_values() {
        adw::init().unwrap();
        let previous = crate::i18n::current();
        crate::i18n::set_language(openwave_core::model::UiLanguage::German);
        let window = adw::Window::new();
        window.set_default_size(900, 700);
        window.present();
        let parent = adw::Dialog::new();
        parent.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        parent.present(Some(&window));
        let entry: PluginEntry = serde_json::from_value(serde_json::json!({
            "id":"gain","name":"Test gain","module":"/fixture.vst3",
            "class_id":"4F50454E574156454741494E00000001","parameters":{"2":0.25}
        }))
        .unwrap();
        let editor = Rc::new(Editor {
            dialog: parent.downgrade(),
            source: SourceId::new("music").unwrap(),
            expected: vec![entry.clone()],
            draft: RefCell::new(vec![entry.clone()]),
            rows: gtk::Box::new(gtk::Orientation::Vertical, 0),
            status: gtk::Label::new(None),
            apply: gtk::Button::new(),
            native_editors: RefCell::new(Vec::new()),
            submit: Rc::new(|_| {}),
            browse: gtk::Button::new(),
            paste: gtk::Button::new(),
            picker: gtk::Box::new(gtk::Orientation::Vertical, 0),
            choices: gtk::DropDown::from_strings(&[]),
            inspected: RefCell::new(None),
            cancel: RefCell::new(None),
            closed: Cell::new(false),
        });
        let report = serde_json::from_value(serde_json::json!({
            "schema":1,"module":"/fixture.vst3","class_id":entry.class_id,"parameters":[
                {"id":2,"name":"Gain","value":0.25,"default":1.0,"unit":"dB","step_count":0,"read_only":false,"display":"-12 dB","choices":[]},
                {"id":7,"name":"Mode","value":0.5,"default":0.0,"unit":"","step_count":2,"read_only":false,"display":"Speech","choices":["Music","Speech","Off"]},
                {"id":9,"name":"Meter","value":0.9,"default":0.0,"unit":"","step_count":0,"read_only":true,"display":"Ready","choices":[]}
            ]
        })).unwrap();
        present(&editor, entry.clone(), report);
        let dialog = window.visible_dialog().unwrap();
        let labels: Vec<_> = descendants::<gtk::Label>(&dialog)
            .iter()
            .map(|label| label.label())
            .collect();
        for expected in [
            "Gain",
            "Meter",
            "Wert beim Öffnen: -12 dB",
            "Ready · Schreibgeschützt",
        ] {
            assert!(
                labels.iter().any(|label| label.as_str() == expected),
                "missing {expected}"
            );
        }
        let spins = descendants::<gtk::SpinButton>(&dialog);
        assert_eq!(
            spins.len(),
            1,
            "read-only parameters must not acquire an editor"
        );
        assert_eq!(
            spins[0].value(),
            25.0,
            "normalized position must not be interpreted as dB"
        );
        let choices = descendants::<gtk::DropDown>(&dialog);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].selected(), 1);
        let model = choices[0]
            .model()
            .unwrap()
            .downcast::<gtk::StringList>()
            .unwrap();
        assert_eq!(model.string(1).as_deref(), Some("Speech"));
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
                        "/work/evidence/plugin-parameters.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        spins[0].set_value(75.0);
        choices[0].set_selected(2);
        assert_eq!(
            editor.draft.borrow()[0],
            entry,
            "parameter edits must remain local until kept"
        );
        descendants::<gtk::Button>(&dialog)
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Änderungen übernehmen"))
            .unwrap()
            .emit_clicked();
        let draft = editor.draft.borrow();
        assert_eq!(draft[0].parameters[&2], 0.75);
        assert_eq!(draft[0].parameters[&7], 1.0);
        assert!(!draft[0].parameters.contains_key(&9));
        drop(draft);
        window.close();
        crate::i18n::set_language(previous);
    }
}

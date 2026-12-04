use crate::Submit;
use adw::prelude::*;
use openwave_core::{model::*, routing::eligible_output, smart_switch::SmartSwitch};
use openwave_runtime::controller::AppCommand;
use std::{cell::RefCell, rc::Rc, sync::Arc};

type Latest = Rc<RefCell<Arc<AppSnapshot>>>;
type RenderKey = (SmartSwitch, Vec<(String, String)>);

pub(super) struct SmartSwitchControls {
    pub widget: gtk::Expander,
    body: gtk::Box,
    key: RefCell<Option<RenderKey>>,
    mix: MixId,
    latest: Latest,
    submit: Submit,
}
impl SmartSwitchControls {
    pub fn new(mix: MixId, latest: Latest, submit: Submit) -> Self {
        let widget = gtk::Expander::builder().label("Smart Switch").build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        widget.set_child(Some(&body));
        Self {
            widget,
            body,
            key: RefCell::new(None),
            mix,
            latest,
            submit,
        }
    }
    pub fn render(&self, snapshot: &AppSnapshot) {
        let Ok(policy) = snapshot.desired.matrix.smart_switch() else {
            return;
        };
        let mut available = Vec::new();
        for output in snapshot
            .outputs
            .iter()
            .filter(|output| eligible_output(output))
        {
            if !available.iter().any(|(name, _)| name == &output.node_name) {
                available.push((output.node_name.clone(), output.name.clone()));
            }
        }
        let key = (policy.clone(), available.clone());
        if self.key.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.key.borrow_mut() = Some(key);
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        let active = policy.enabled && policy.listening_mix == self.mix;
        self.widget.set_label(Some(if active {
            "Smart Switch - On"
        } else {
            "Smart Switch"
        }));
        let enable = gtk::CheckButton::with_label("Automatically listen to this mix");
        enable.set_active(active);
        enable.set_sensitive(!policy.priority.is_empty());
        enable.set_widget_name(&format!("mix-{}-smart-switch", self.mix));
        let (latest, submit, mix) = (self.latest.clone(), self.submit.clone(), self.mix.clone());
        enable.connect_toggled(move |check| {
            edit(&latest, &submit, |policy| {
                policy.enabled = check.is_active();
                policy.listening_mix = mix.clone();
            });
        });
        self.body.append(&enable);
        let hint = gtk::Label::builder()
            .label("The first connected device plays this mix. Manual output selection turns this off. Add devices below, then set their priority.")
            .wrap(true).max_width_chars(34).xalign(0.0).build();
        hint.add_css_class("caption");
        self.body.append(&hint);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(180)
            .child(&list)
            .build();
        self.body.append(&scroll);
        for (index, name) in policy.priority.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let title = available
                .iter()
                .find(|(id, _)| id == name)
                .map(|(_, title)| title.clone())
                .unwrap_or_else(|| format!("{name} (disconnected)"));
            let label = gtk::Label::builder()
                .label(format!("{}. {title}", index + 1))
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(22)
                .tooltip_text(&title)
                .build();
            row.append(&label);
            for (icon, action, delta, sensitive) in [
                ("go-up-symbolic", "Raise priority", -1isize, index > 0),
                (
                    "go-down-symbolic",
                    "Lower priority",
                    1,
                    index + 1 < policy.priority.len(),
                ),
                ("list-remove-symbolic", "Remove preferred device", 0, true),
            ] {
                let button = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(format!("{action}: {title}"))
                    .sensitive(sensitive)
                    .build();
                button.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{action}: {title}"
                ))]);
                let (latest, submit, name) =
                    (self.latest.clone(), self.submit.clone(), name.clone());
                button.connect_clicked(move |_| {
                    edit(&latest, &submit, |policy| {
                        if let Some(position) = policy.priority.iter().position(|id| id == &name) {
                            if delta == 0 {
                                policy.priority.remove(position);
                                if policy.priority.is_empty() {
                                    policy.enabled = false;
                                }
                            } else {
                                let next = position as isize + delta;
                                if next >= 0 && (next as usize) < policy.priority.len() {
                                    policy.priority.swap(position, next as usize);
                                }
                            }
                        }
                    })
                });
                row.append(&button);
            }
            list.append(&row);
        }
        for (name, title) in &available {
            if policy.priority.contains(name) {
                continue;
            }
            let add = gtk::Button::with_label(&format!("Add {title}"));
            add.set_tooltip_text(Some(name));
            let (latest, submit, name) = (self.latest.clone(), self.submit.clone(), name.clone());
            add.connect_clicked(move |_| {
                edit(&latest, &submit, |policy| {
                    if !policy.priority.contains(&name) {
                        policy.priority.push(name.clone());
                    }
                })
            });
            list.append(&add);
        }
        if policy.priority.is_empty() && available.is_empty() {
            list.append(&gtk::Label::new(Some(
                "Connect an output device to get started.",
            )));
        }
    }
}
fn edit(latest: &Latest, submit: &Submit, change: impl FnOnce(&mut SmartSwitch)) {
    let Ok(mut policy) = latest.borrow().desired.matrix.smart_switch() else {
        return;
    };
    change(&mut policy);
    if policy.validate().is_ok() {
        submit(AppCommand::SetSmartSwitch { policy });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn smart_switch_controls_preserve_disconnected_priority_and_submit_explicit_changes() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(
            serde_json::json!({"smart_switch":{
                "enabled":false,"listening_mix":"personal","priority":["missing","headset"]
            }}),
            vec![],
        );
        let latest = Rc::new(RefCell::new(rig.snapshot()));
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let controls = SmartSwitchControls::new(
            MixId::new("personal").unwrap(),
            latest.clone(),
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        controls.render(&latest.borrow());
        assert!(commands.borrow().is_empty());
        assert!(
            descendants::<gtk::Label>(&controls.widget)
                .iter()
                .any(|label| label.label().contains("missing (disconnected)"))
        );
        let enable = descendants::<gtk::CheckButton>(&controls.widget)
            .pop()
            .unwrap();
        assert!(!enable.is_active());
        enable.set_active(true);
        let apply = || {
            let command = commands.borrow_mut().remove(0);
            let AppCommand::SetSmartSwitch { policy } = command else {
                panic!("wrong command")
            };
            let mut snapshot = (**latest.borrow()).clone();
            Arc::make_mut(&mut snapshot.desired)
                .matrix
                .set_smart_switch(&policy)
                .unwrap();
            *latest.borrow_mut() = Arc::new(snapshot);
            controls.render(&latest.borrow());
            assert!(commands.borrow().is_empty(), "render must not emit changes");
            policy
        };
        assert!(apply().enabled);
        let click = |text: &str| {
            descendants::<gtk::Button>(&controls.widget)
                .into_iter()
                .find(|button| {
                    button
                        .tooltip_text()
                        .is_some_and(|tooltip| tooltip.starts_with(text))
                })
                .expect("priority action")
                .emit_clicked();
        };
        click("Lower priority: missing");
        assert_eq!(apply().priority, ["headset", "missing"]);
        click("Remove preferred device: headset");
        assert_eq!(apply().priority, ["missing"]);
        click("Remove preferred device: missing");
        let policy = apply();
        assert!(!policy.enabled);
        assert!(policy.priority.is_empty());
        assert!(!descendants::<gtk::CheckButton>(&controls.widget)[0].is_sensitive());
    }
}

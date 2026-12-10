use crate::Submit;
use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::{
    model::*,
    routing::eligible_output,
    smart_switch::{SmartSwitch, SmartSwitchEdit},
};
use openwave_runtime::controller::AppCommand;
use std::cell::RefCell;

type RenderKey = (SmartSwitch, Vec<(String, String)>);

pub(super) struct SmartSwitchControls {
    pub widget: gtk::Expander,
    body: gtk::Box,
    key: RefCell<Option<RenderKey>>,
    mix: MixId,
    enable_name: String,
    submit: Submit,
}
impl SmartSwitchControls {
    pub fn new(mix: MixId, submit: Submit) -> Self {
        let enable_name = format!("mix-{mix}-smart-switch");
        Self::with_name(mix, submit, enable_name)
    }

    pub fn for_listening_output(mix: MixId, submit: Submit) -> Self {
        let controls = Self::with_name(mix, submit, "listening-smart-switch-enable".into());
        controls.widget.set_expanded(true);
        controls
    }

    fn with_name(mix: MixId, submit: Submit, enable_name: String) -> Self {
        let widget = gtk::Expander::builder()
            .label(tr("matrix-smart-switch"))
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        widget.set_child(Some(&body));
        Self {
            widget,
            body,
            key: RefCell::new(None),
            mix,
            enable_name,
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
        self.widget.set_label(Some(&tr(if active {
            "matrix-smart-switch-on"
        } else {
            "matrix-smart-switch"
        })));
        let enable = gtk::CheckButton::with_label(&tr("matrix-smart-switch-enable"));
        enable.set_active(active);
        // An empty list can still be enabled when the mix plays to a device:
        // that device becomes the first preference.
        let current = snapshot.desired.matrix.output(&self.mix);
        enable.set_sensitive(!policy.priority.is_empty() || !matches!(current, "auto" | "none"));
        enable.set_widget_name(&self.enable_name);
        let (submit, mix) = (self.submit.clone(), self.mix.clone());
        enable.connect_toggled(move |check| {
            submit(AppCommand::EditSmartSwitch {
                edit: SmartSwitchEdit::SetEnabled {
                    mix: mix.clone(),
                    enabled: check.is_active(),
                },
            });
        });
        self.body.append(&enable);
        let hint = gtk::Label::builder()
            .label(tr("matrix-smart-switch-priority-help"))
            .wrap(true)
            .max_width_chars(34)
            .xalign(0.0)
            .build();
        hint.add_css_class("caption");
        self.body.append(&hint);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        self.body.append(&list);
        for (index, name) in policy.priority.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let title = available
                .iter()
                .find(|(id, _)| id == name)
                .map(|(_, title)| title.clone())
                .unwrap_or_else(|| tr_args("matrix-smart-switch-disconnected", &[("name", name)]));
            let label = gtk::Label::builder()
                .label(format!("{}. {title}", index + 1))
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .max_width_chars(22)
                .tooltip_text(&title)
                .build();
            row.append(&label);
            attach_priority_drag(&row, &label, name, self.submit.clone());
            for (icon, action, delta, sensitive) in [
                (
                    "go-up-symbolic",
                    "matrix-smart-switch-raise",
                    -1isize,
                    index > 0,
                ),
                (
                    "go-down-symbolic",
                    "matrix-smart-switch-lower",
                    1,
                    index + 1 < policy.priority.len(),
                ),
                (
                    "list-remove-symbolic",
                    "matrix-smart-switch-remove",
                    0,
                    true,
                ),
            ] {
                let action = tr_args(action, &[("name", &title)]);
                let button = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(&action)
                    .sensitive(sensitive)
                    .build();
                button.update_property(&[gtk::accessible::Property::Label(&action)]);
                let (submit, name) = (self.submit.clone(), name.clone());
                button.connect_clicked(move |_| {
                    let edit = if delta == 0 {
                        SmartSwitchEdit::Remove(name.clone())
                    } else {
                        SmartSwitchEdit::Move {
                            device: name.clone(),
                            offset: delta as i8,
                        }
                    };
                    submit(AppCommand::EditSmartSwitch { edit });
                });
                row.append(&button);
            }
            list.append(&row);
        }
        for (name, title) in &available {
            if policy.priority.contains(name) {
                continue;
            }
            let add =
                gtk::Button::with_label(&tr_args("matrix-smart-switch-add", &[("name", title)]));
            add.set_tooltip_text(Some(name));
            let (submit, name) = (self.submit.clone(), name.clone());
            add.connect_clicked(move |_| {
                submit(AppCommand::EditSmartSwitch {
                    edit: SmartSwitchEdit::Add(name.clone()),
                })
            });
            list.append(&add);
        }
        if policy.priority.is_empty() && available.is_empty() {
            list.append(&gtk::Label::new(Some(&tr(
                "matrix-smart-switch-no-devices",
            ))));
        }
    }
}
fn attach_priority_drag(row: &gtk::Box, label: &gtk::Label, name: &str, submit: Submit) {
    use gtk::gdk;
    let drag = gtk::DragSource::builder()
        .actions(gdk::DragAction::MOVE)
        .build();
    let payload = format!("openwave-output-priority:{name}");
    drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&payload.to_value())));
    label.add_controller(drag);
    label.set_cursor_from_name(Some("grab"));
    let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
    let weak = row.downgrade();
    drop.connect_motion(move |_, _, _| {
        if let Some(row) = weak.upgrade() {
            row.add_css_class("openwave-drop-target");
        }
        gdk::DragAction::MOVE
    });
    let weak = row.downgrade();
    drop.connect_leave(move |_| {
        if let Some(row) = weak.upgrade() {
            row.remove_css_class("openwave-drop-target");
        }
    });
    let (weak, target) = (row.downgrade(), name.to_owned());
    drop.connect_drop(move |_, value, _, y| {
        let Some(row) = weak.upgrade() else {
            return false;
        };
        row.remove_css_class("openwave-drop-target");
        let Ok(payload) = value.get::<String>() else {
            return false;
        };
        let Some(device) = payload.strip_prefix("openwave-output-priority:") else {
            return false;
        };
        if device == target || device.is_empty() {
            return false;
        }
        submit(AppCommand::EditSmartSwitch {
            edit: SmartSwitchEdit::Place {
                device: device.into(),
                target: target.clone(),
                after: y >= row.height() as f64 / 2.0,
            },
        });
        true
    });
    row.add_controller(drop);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants};
    use std::{rc::Rc, sync::Arc};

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
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        controls.render(&latest.borrow());
        controls.widget.set_expanded(true);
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
            let AppCommand::EditSmartSwitch { edit } = command else {
                panic!("wrong command")
            };
            let mut policy = latest.borrow().desired.matrix.smart_switch().unwrap();
            edit.apply(&mut policy).unwrap();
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

        let mut snapshot = (**latest.borrow()).clone();
        snapshot.outputs = Arc::new(
            ["headset", "speakers"]
                .into_iter()
                .enumerate()
                .map(|(index, name)| OutputSnapshot {
                    identity: NodeIdentity {
                        server_cookie: 1,
                        object_serial: name.into(),
                    },
                    node_id: index as u32 + 1,
                    node_name: name.into(),
                    name: name.into(),
                    priority: 1,
                    is_wave: false,
                    volume: 1.0,
                    muted: false,
                    properties: Default::default(),
                })
                .collect(),
        );
        *latest.borrow_mut() = Arc::new(snapshot);
        controls.render(&latest.borrow());
        // Both clicks happen before any controller acknowledgment or redraw.
        for name in ["headset", "speakers"] {
            descendants::<gtk::Button>(&controls.widget)
                .into_iter()
                .find(|button| button.label().as_deref() == Some(&format!("Add {name}")))
                .unwrap()
                .emit_clicked();
        }
        let pending: Vec<_> = commands.borrow_mut().drain(..).collect();
        assert_eq!(pending.len(), 2);
        let mut snapshot = (**latest.borrow()).clone();
        let mut policy = snapshot.desired.matrix.smart_switch().unwrap();
        for command in pending {
            let AppCommand::EditSmartSwitch { edit } = command else {
                panic!("expected action")
            };
            edit.apply(&mut policy).unwrap();
        }
        assert_eq!(policy.priority, ["headset", "speakers"]);
        Arc::make_mut(&mut snapshot.desired)
            .matrix
            .set_smart_switch(&policy)
            .unwrap();
        *latest.borrow_mut() = Arc::new(snapshot);
        controls.render(&latest.borrow());
        assert!(commands.borrow().is_empty());
        assert!(descendants::<gtk::CheckButton>(&controls.widget)[0].is_sensitive());
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;
    use crate::ui::test_support::{Rig, descendants};
    use std::{
        rc::Rc,
        time::{Duration, Instant},
    };

    fn pump() {
        while gtk::glib::MainContext::default().pending() {
            gtk::glib::MainContext::default().iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner and X11 pointer injection"]
    fn pointer_drag_places_a_preferred_output_after_its_neighbor() {
        adw::init().expect("private GTK display");
        let rig = Rig::new(
            serde_json::json!({"smart_switch":{
                "enabled":false,"listening_mix":"personal","priority":["headphones","speakers"]
            }}),
            vec![],
        );
        let commands = Rc::new(RefCell::new(Vec::new()));
        let collected = commands.clone();
        let controls = SmartSwitchControls::new(
            MixId::new("personal").unwrap(),
            Rc::new(move |command| collected.borrow_mut().push(command)),
        );
        controls.render(&rig.snapshot());
        controls.widget.set_expanded(true);
        let window = gtk::Window::builder()
            .title("OpenWave Smart Switch drag test")
            .decorated(false)
            .default_width(420)
            .default_height(380)
            .child(&controls.widget)
            .build();
        window.present();
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            pump();
        }
        let labels = descendants::<gtk::Label>(&controls.widget);
        let source = labels
            .iter()
            .find(|label| label.label().starts_with("1. headphones"))
            .unwrap();
        let target = labels
            .iter()
            .find(|label| label.label().starts_with("2. speakers"))
            .unwrap();
        let source_rect = source
            .compute_bounds(&window)
            .expect("mapped source bounds");
        let target_row = target.parent().unwrap();
        let target_rect = target_row
            .compute_bounds(&window)
            .expect("mapped target bounds");
        eprintln!(
            "drag source={source_rect:?}, target={target_rect:?}, window={}x{}",
            window.width(),
            window.height()
        );
        let controllers = source.observe_controllers();
        for index in 0..controllers.n_items() {
            if let Some(drag) = controllers
                .item(index)
                .and_then(|item| item.downcast::<gtk::DragSource>().ok())
            {
                drag.connect_drag_begin(|_, _| eprintln!("priority drag began"));
                drag.connect_drag_end(|_, _, delete| {
                    eprintln!("priority drag ended: delete={delete}")
                });
                drag.connect_drag_cancel(|_, _, reason| {
                    eprintln!("priority drag cancelled: {reason:?}");
                    false
                });
            }
        }
        if std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1") {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/smart-switch-before-drag.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let x = (source_rect.x() + 24.0).round() as i32;
        let y = (source_rect.y() + source_rect.height() / 2.0).round() as i32;
        let destination = (target_rect.y() + target_rect.height() * 0.75).round() as i32;
        let found = std::process::Command::new("xdotool")
            .args([
                "search",
                "--onlyvisible",
                "--name",
                "^OpenWave Smart Switch drag test$",
            ])
            .output()
            .expect("private X11 tooling");
        assert!(found.status.success());
        let id = String::from_utf8(found.stdout)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        eprintln!(
            "drag threshold={}",
            gtk::Settings::default()
                .unwrap()
                .property::<i32>("gtk-dnd-drag-threshold")
        );
        let mut input = std::process::Command::new("xdotool");
        input.args([
            "mousemove",
            "--window",
            &id,
            &x.to_string(),
            &y.to_string(),
            "mousedown",
            "1",
            "sleep",
            "0.2",
        ]);
        // Keep delivering real pointer motion after the asynchronous gesture
        // start and Xdnd negotiation, as a physical drag would do.
        for step in 1..=12 {
            let motion_y = y + (destination - y) * step / 12;
            input.args([
                "mousemove",
                "--window",
                &id,
                &x.to_string(),
                &motion_y.to_string(),
                "sleep",
                "0.06",
            ]);
        }
        for offset in [2, 4, 6] {
            input.args([
                "mousemove",
                "--window",
                &id,
                &(x + offset).to_string(),
                &destination.to_string(),
                "sleep",
                "0.06",
            ]);
        }
        input.args(["sleep", "0.3", "mouseup", "1"]);
        let mut mouse = input.spawn().expect("pointer injection");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            pump();
            if let Some(status) = mouse.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                let _ = mouse.kill();
                let _ = mouse.wait();
                panic!("pointer injection timed out");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while commands.borrow().is_empty() && Instant::now() < deadline {
            pump();
        }
        if commands.borrow().is_empty()
            && std::env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() == Ok("1")
        {
            let _ = std::process::Command::new("timeout")
                .args([
                    "5",
                    "import",
                    "-window",
                    "root",
                    "/work/evidence/smart-switch-failed-drag.png",
                ])
                .status();
            let pointer = std::process::Command::new("xdotool")
                .arg("getmouselocation")
                .output()
                .unwrap();
            eprintln!("pointer: {}", String::from_utf8_lossy(&pointer.stdout));
        }
        window.close();
        let commands = commands.borrow();
        assert_eq!(commands.len(), 1, "drag must submit exactly one placement");
        assert!(matches!(&commands[0], AppCommand::EditSmartSwitch {
            edit: SmartSwitchEdit::Place { device, target, after: true }
        } if device == "headphones" && target == "speakers"));
    }
}

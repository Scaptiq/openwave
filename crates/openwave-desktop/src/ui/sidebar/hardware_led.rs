use super::{DeviceSlider, Interaction};
use crate::Submit;
use crate::i18n::tr;
use adw::prelude::*;
use openwave_core::{
    hardware_led::{BrightnessTarget, Change, LedBlock, Mode, Rgb},
    model::{DeviceSetting, UnitId},
};
use openwave_runtime::controller::{AppCommand, EditTiming};
use std::{cell::RefCell, rc::Rc};

pub(super) struct HardwareLed {
    pub group: adw::PreferencesGroup,
    brightness: Vec<(BrightnessTarget, DeviceSlider)>,
    colors: Vec<(Mode, gtk::Button)>,
    current: Rc<RefCell<Option<(UnitId, LedBlock)>>>,
    color_edit: Rc<dyn Fn(UnitId, Mode, Rgb)>,
}

fn rgb(block: &LedBlock, mode: Mode) -> Rgb {
    let c = block.color(mode);
    Rgb {
        red: c.red.saturating_add(c.white),
        green: c.green.saturating_add(c.white),
        blue: c.blue.saturating_add(c.white),
    }
}
fn hex(c: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", c.red, c.green, c.blue)
}

impl HardwareLed {
    pub fn new(interaction: Rc<Interaction>, submit: Submit) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title(tr("hardware-led-title"))
            .build();
        let current = Rc::new(RefCell::new(None::<(UnitId, LedBlock)>));
        let color_edit: Rc<dyn Fn(UnitId, Mode, Rgb)> = {
            let current = current.clone();
            let interaction = interaction.clone();
            let submit = submit.clone();
            Rc::new(move |unit, mode, rgb| {
                if interaction.selected() != Some(unit)
                    || current.borrow().as_ref().map(|(id, _)| *id) != Some(unit)
                {
                    return;
                }
                submit(AppCommand::SetDeviceSetting {
                    unit,
                    setting: DeviceSetting::HardwareLed(Change::Color { mode, rgb }),
                    timing: EditTiming::Immediate,
                });
            })
        };
        let brightness = [
            (BrightnessTarget::Ring, "hardware-led-ring-brightness"),
            (BrightnessTarget::Meter, "hardware-led-meter-brightness"),
        ]
        .into_iter()
        .map(|(target, key)| {
            let title = tr(key);
            let slider = DeviceSlider::new(
                &title,
                6,
                &title,
                &gtk::Adjustment::new(100.0, 3.0, 100.0, 1.0, 10.0, 0.0),
                |_, value| format!("{value:.0}%"),
            );
            slider.add_to(&group);
            let current = current.clone();
            let interaction = interaction.clone();
            let submit = submit.clone();
            slider.connect_changed(move |value| {
                let unit = current.borrow().as_ref().map(|(id, _)| *id)?;
                if interaction.selected() != Some(unit) {
                    return None;
                }
                let percent = value.round().clamp(3.0, 100.0) as u8;
                submit(AppCommand::SetDeviceSetting {
                    unit,
                    setting: DeviceSetting::HardwareLed(Change::Brightness { target, percent }),
                    timing: EditTiming::Debounced,
                });
                Some((unit, f64::from(percent)))
            });
            (target, slider)
        })
        .collect();
        let colors = [
            (Mode::Gain, "hardware-led-gain-color"),
            (Mode::Headphones, "hardware-led-headphone-color"),
            (Mode::Monitor, "hardware-led-monitor-color"),
            (Mode::Mute, "hardware-led-mute-color"),
        ]
        .into_iter()
        .map(|(mode, key)| {
            let title = tr(key);
            let row = adw::ActionRow::builder().title(title.as_str()).build();
            let button = gtk::Button::builder()
                .label(tr("hardware-led-choose"))
                .valign(gtk::Align::Center)
                .build();
            button.update_property(&[gtk::accessible::Property::Label(&title)]);
            row.add_suffix(&button);
            row.set_activatable_widget(Some(&button));
            group.add(&row);
            let current = current.clone();
            let interaction = interaction.clone();
            let edit = color_edit.clone();
            button.connect_clicked(move |button| {
                let Some((unit, block)) = current.borrow().clone() else {
                    return;
                };
                if interaction.selected() != Some(unit) {
                    return;
                }
                let c = rgb(&block, mode);
                let initial = gtk::gdk::RGBA::new(
                    f32::from(c.red) / 255.0,
                    f32::from(c.green) / 255.0,
                    f32::from(c.blue) / 255.0,
                    1.0,
                );
                let parent = button
                    .root()
                    .and_then(|root| root.downcast::<gtk::Window>().ok());
                let dialog = gtk::ColorDialog::builder()
                    .title(title.as_str())
                    .modal(true)
                    .with_alpha(false)
                    .build();
                let edit = edit.clone();
                dialog.choose_rgba(
                    parent.as_ref(),
                    Some(&initial),
                    None::<&gio::Cancellable>,
                    move |result| {
                        if let Ok(color) = result {
                            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                            edit(
                                unit,
                                mode,
                                Rgb {
                                    red: byte(color.red()),
                                    green: byte(color.green()),
                                    blue: byte(color.blue()),
                                },
                            );
                        }
                    },
                );
            });
            (mode, button)
        })
        .collect();
        Self {
            group,
            brightness,
            colors,
            current,
            color_edit,
        }
    }

    pub fn render(&self, supported: bool, value: Option<(UnitId, LedBlock)>) {
        self.group.set_visible(supported);
        let value = value.filter(|_| supported);
        self.group.set_description(Some(&if value.is_some() {
            tr("hardware-led-description")
        } else {
            tr("hardware-led-unavailable")
        }));
        *self.current.borrow_mut() = value.clone();
        for (target, slider) in &self.brightness {
            // Preserve out-of-range observations; opening the UI must not normalize hardware.
            let observed = value
                .as_ref()
                .map(|(unit, block)| (*unit, block.brightness_raw(*target)));
            let valid = observed.filter(|(_, raw)| *raw >= 8);
            slider.render(
                valid.map(|(unit, raw)| (unit, (f64::from(raw) * 100.0 / 255.0).round())),
                valid.is_some(),
            );
            slider
                .value_row
                .set_subtitle(&if observed.is_some() && valid.is_none() {
                    tr("hardware-led-brightness-out-of-range")
                } else {
                    String::new()
                });
        }
        for (mode, button) in &self.colors {
            button.set_sensitive(value.is_some());
            button.set_label(&value.as_ref().map_or_else(
                || tr("device-unavailable"),
                |(_, block)| hex(rgb(block, *mode)),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::model::{AppSnapshot, Lifecycle};
    use std::{cell::Cell, sync::Arc};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn led_render_never_writes_and_delayed_color_keeps_captured_unit() {
        adw::init().unwrap();
        let mut unit = crate::ui::test_support::unit("LED", 1, -12.0);
        unit.id.profile = openwave_core::profiles::ProfileId::WaveXlrMk2;
        let interaction = Rc::new(Interaction {
            updating: Cell::new(false),
            pending_selection: Cell::new(None),
            snapshot: RefCell::new(Arc::new(AppSnapshot {
                lifecycle: Lifecycle::Running,
                selected_unit: Some(unit.id),
                units: vec![unit.clone()].into(),
                ..Default::default()
            })),
        });
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let received = submitted.clone();
        let controls = HardwareLed::new(
            interaction.clone(),
            Rc::new(move |command| received.borrow_mut().push(command)),
        );
        let mut block = LedBlock::decode(&[0; 61]).unwrap();
        block
            .apply(&[
                Change::Brightness {
                    target: BrightnessTarget::Ring,
                    percent: 60,
                },
                Change::Brightness {
                    target: BrightnessTarget::Meter,
                    percent: 80,
                },
                Change::Color {
                    mode: Mode::Gain,
                    rgb: Rgb {
                        red: 255,
                        green: 255,
                        blue: 255,
                    },
                },
                Change::Color {
                    mode: Mode::Headphones,
                    rgb: Rgb {
                        red: 64,
                        green: 128,
                        blue: 255,
                    },
                },
                Change::Color {
                    mode: Mode::Monitor,
                    rgb: Rgb {
                        red: 255,
                        green: 128,
                        blue: 64,
                    },
                },
            ])
            .unwrap();
        controls.render(true, Some((unit.id, block.clone())));
        assert!(submitted.borrow().is_empty());
        assert_eq!(controls.colors[0].1.label().as_deref(), Some("#FFFFFF"));
        assert_eq!(controls.brightness[0].1.widget().value(), 60.0);
        let clamp = adw::Clamp::builder()
            .maximum_size(380)
            .child(&controls.group)
            .build();
        clamp.set_margin_top(12);
        clamp.set_margin_start(12);
        clamp.set_margin_end(12);
        let window = adw::Window::builder()
            .default_width(460)
            .default_height(620)
            .content(&clamp)
            .build();
        window.present();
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
                        "/work/evidence/mk2-led.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        controls.brightness[0].1.widget().set_value(50.0);
        controls.render(true, Some((unit.id, block.clone())));
        assert_eq!(
            controls.brightness[0].1.widget().value(),
            50.0,
            "stale observation must not undo local slider feedback"
        );
        let color = Rgb {
            red: 1,
            green: 2,
            blue: 3,
        };
        (controls.color_edit)(unit.id, Mode::Gain, color);
        assert_eq!(submitted.borrow().len(), 2);
        assert!(
            matches!(submitted.borrow()[0], AppCommand::SetDeviceSetting { unit: target, setting: DeviceSetting::HardwareLed(Change::Brightness { target: BrightnessTarget::Ring, percent: 50 }), timing: EditTiming::Debounced } if target == unit.id)
        );
        assert!(
            matches!(submitted.borrow()[1], AppCommand::SetDeviceSetting { unit: target, setting: DeviceSetting::HardwareLed(Change::Color { mode: Mode::Gain, rgb }), timing: EditTiming::Immediate } if target == unit.id && rgb == color)
        );
        let mut second = unit.clone();
        second.id.incarnation += 1;
        *interaction.snapshot.borrow_mut() = Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            selected_unit: Some(second.id),
            units: vec![second.clone()].into(),
            ..Default::default()
        });
        controls.render(true, Some((second.id, block)));
        (controls.color_edit)(unit.id, Mode::Gain, color);
        assert_eq!(
            submitted.borrow().len(),
            2,
            "old dialog must not target a replacement unit"
        );
        controls.render(true, None);
        assert!(!controls.colors[0].1.is_sensitive());
        assert!(!controls.brightness[0].1.widget().is_sensitive());
        (controls.color_edit)(second.id, Mode::Gain, color);
        controls.render(false, None);
        assert!(!controls.group.is_visible());
        assert_eq!(submitted.borrow().len(), 2);
        window.close();
    }
}

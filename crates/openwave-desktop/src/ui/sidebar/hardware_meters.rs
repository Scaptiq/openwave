use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::{model::Observation, protocol::DeviceState};

/// Read-only hardware observations. No commands or independent USB owner.
pub(super) struct HardwareMeters {
    pub row: adw::ExpanderRow,
    values: Vec<gtk::Label>,
    dynamics: Vec<adw::ActionRow>,
}

fn level(value: Option<f32>) -> String {
    value.map_or_else(
        || tr("hardware-meter-floor"),
        |db| format!("{:.2} dBFS", if db == 0.0 { 0.0 } else { db }),
    )
}

impl HardwareMeters {
    pub fn new() -> Self {
        let row = adw::ExpanderRow::builder()
            .title(tr("hardware-meter-title"))
            .build();
        let mut values = Vec::new();
        let mut dynamics = Vec::new();
        for (index, title) in [
            "hardware-meter-input",
            "device-headphones",
            "hardware-meter-usb",
            "hardware-meter-processed",
            "hardware-meter-after-insert",
            "hardware-meter-monitor",
            "hardware-meter-expander",
            "hardware-meter-compressor",
        ]
        .into_iter()
        .enumerate()
        {
            let child = adw::ActionRow::builder().title(tr(title)).build();
            let value = gtk::Label::builder()
                .label(tr("device-unavailable"))
                .xalign(1.0)
                .valign(gtk::Align::Center)
                .selectable(true)
                .width_chars(17)
                .build();
            child.add_suffix(&value);
            row.add_row(&child);
            values.push(value);
            if index >= 6 {
                dynamics.push(child);
            }
        }
        Self {
            row,
            values,
            dynamics,
        }
    }

    pub fn render(&self, supported: bool, state: Option<&DeviceState>) {
        self.row.set_visible(supported);
        let observation = state.and_then(|s| s.hardware_meters.as_ref());
        let known = if supported {
            observation.and_then(Observation::known)
        } else {
            None
        };
        let missing = if supported && state.is_some() && observation.is_none() {
            tr("device-reading")
        } else {
            tr("device-unavailable")
        };
        for value in &self.values {
            value.set_label(&missing);
        }
        for row in &self.dynamics {
            row.set_subtitle("");
        }
        self.row.set_subtitle(
            &if supported && matches!(observation, Some(Observation::Unknown(_))) {
                tr("hardware-meter-unavailable")
            } else {
                String::new()
            },
        );
        self.row.set_tooltip_text(if supported {
            match observation {
                Some(Observation::Unknown(error)) => Some(error.message.as_str()),
                _ => None,
            }
        } else {
            None
        });
        if let Some(m) = known {
            for (value, pair) in self.values.iter().zip([
                m.input,
                m.headphones,
                m.usb,
                m.processed,
                m.after_insert,
                m.monitor,
            ]) {
                value.set_label(&format!(
                    "L {}\nR {}",
                    level(pair.left_dbfs),
                    level(pair.right_dbfs)
                ));
            }
            for (index, reading) in [m.expander, m.compressor].into_iter().enumerate() {
                self.values[6 + index].set_label(&format!("{:.2} dB", reading.reduction_db));
                self.dynamics[index].set_subtitle(&tr_args(
                    "hardware-meter-dynamics",
                    &[
                        ("detector", &level(reading.detector_dbfs)),
                        ("output", &level(reading.output_dbfs)),
                    ],
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        hardware_meters, model::OperationError, profiles::ProfileId, protocol::ConfigBuffer,
    };

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn hardware_levels_clear_stale_values_and_distinguish_floor_from_failure() {
        adw::init().unwrap();
        let meters = HardwareMeters::new();
        let mut state =
            ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6])
                .unwrap()
                .state();
        meters.render(true, Some(&state));
        assert_eq!(meters.values[0].label(), "Reading…");
        let mut bytes = [240; hardware_meters::LENGTH];
        bytes[0] = 48;
        bytes[1] = 49;
        bytes[8] = 96;
        bytes[11] = 3;
        state.hardware_meters = Some(Observation::Known(hardware_meters::decode(&bytes).unwrap()));
        meters.render(true, Some(&state));
        assert_eq!(meters.values[0].label(), "L -12.00 dBFS\nR -12.25 dBFS");
        assert_eq!(meters.values[1].label(), "L Floor\nR Floor");
        assert_eq!(meters.values[6].label(), "24.00 dB");
        assert_eq!(meters.values[7].label(), "0.75 dB");
        let group = adw::PreferencesGroup::new();
        group.set_margin_top(12);
        group.set_margin_start(12);
        group.set_margin_end(12);
        group.add(&meters.row);
        let clamp = adw::Clamp::builder()
            .maximum_size(380)
            .child(&group)
            .build();
        let window = adw::Window::builder()
            .default_width(460)
            .default_height(800)
            .content(&clamp)
            .build();
        meters.row.set_expanded(true);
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
                        "/work/evidence/mk2-meters.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        state.hardware_meters = Some(Observation::Unknown(OperationError::unavailable(
            "meter read failed",
        )));
        meters.render(true, Some(&state));
        assert_eq!(meters.values[0].label(), "Unavailable");
        assert_eq!(meters.values[6].label(), "Unavailable");
        assert_eq!(meters.dynamics[0].subtitle().as_deref().unwrap_or(""), "");
        assert!(meters.row.subtitle().contains("unavailable"));
        meters.render(false, Some(&state));
        assert!(!meters.row.is_visible());
        assert!(meters.row.tooltip_text().is_none());
        meters.render(true, None);
        assert_eq!(meters.values[0].label(), "Unavailable");
        state.hardware_meters = Some(Observation::Known(hardware_meters::decode(&bytes).unwrap()));
        meters.render(true, Some(&state));
        assert_eq!(meters.values[0].label(), "L -12.00 dBFS\nR -12.25 dBFS");
        assert_eq!(meters.row.subtitle(), "");
        assert!(meters.row.tooltip_text().is_none());
        window.close();
    }
}

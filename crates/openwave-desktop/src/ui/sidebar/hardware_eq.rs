use std::{cell::Cell, rc::Rc};

use adw::prelude::*;
use openwave_core::{
    hardware_eq::{Band, Equalizer, Filter},
    model::{DeviceSetting, UnitId},
};
use openwave_runtime::controller::{AppCommand, EditTiming};

use super::Interaction;
use crate::Submit;
use crate::i18n::{tr, tr_args};

const FILTERS: [Filter; 6] = [
    Filter::HighPass,
    Filter::LowShelf,
    Filter::Bell,
    Filter::Notch,
    Filter::HighShelf,
    Filter::LowPass,
];

pub(super) struct HardwareEq {
    pub group: adw::PreferencesGroup,
    enabled: adw::SwitchRow,
    bands: Vec<BandControls>,
    current: Rc<Cell<Option<(UnitId, Equalizer)>>>,
    rendered: Cell<Option<(UnitId, Equalizer)>>,
    updating: Rc<Cell<bool>>,
}

struct BandControls {
    row: adw::ExpanderRow,
    enabled: adw::SwitchRow,
    filter: adw::ComboRow,
    gain: gtk::SpinButton,
    frequency: gtk::SpinButton,
    q: gtk::SpinButton,
}

impl HardwareEq {
    pub fn new(interaction: Rc<Interaction>, submit: Submit) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title(tr("hardware-eq-title"))
            .build();
        let enabled = adw::SwitchRow::builder()
            .title(tr("hardware-eq-enable"))
            .subtitle(tr("hardware-eq-enable-description"))
            .build();
        group.add(&enabled);
        let current = Rc::new(Cell::new(None::<(UnitId, Equalizer)>));
        let updating = Rc::new(Cell::new(false));
        {
            let current = current.clone();
            let updating = updating.clone();
            let interaction = interaction.clone();
            let submit = submit.clone();
            enabled.connect_active_notify(move |row| {
                if updating.get() || !row.is_sensitive() {
                    return;
                }
                let Some((unit, mut eq)) = current.get() else {
                    return;
                };
                if interaction.selected() != Some(unit) {
                    return;
                }
                eq.enabled = row.is_active();
                current.set(Some((unit, eq)));
                submit(AppCommand::SetDeviceSetting {
                    unit,
                    setting: DeviceSetting::HardwareEqEnabled(eq.enabled),
                    timing: EditTiming::Immediate,
                });
            });
        }
        let bands = (0..4)
            .map(|index| {
                let row = adw::ExpanderRow::builder()
                    .title(tr_args(
                        "hardware-eq-band",
                        &[("number", &(index + 1).to_string())],
                    ))
                    .build();
                group.add(&row);
                let enabled = adw::SwitchRow::builder()
                    .title(tr("hardware-eq-band-enable"))
                    .build();
                row.add_row(&enabled);
                let filter = adw::ComboRow::builder()
                    .title(tr("hardware-eq-filter"))
                    .model(&gtk::StringList::new(&[
                        &tr("hardware-eq-filter-high-pass"),
                        &tr("hardware-eq-filter-low-shelf"),
                        &tr("hardware-eq-filter-bell"),
                        &tr("hardware-eq-filter-notch"),
                        &tr("hardware-eq-filter-high-shelf"),
                        &tr("hardware-eq-filter-low-pass"),
                    ]))
                    .build();
                row.add_row(&filter);
                let gain = spin(&row, &tr("device-gain"), "dB", -20.0, 20.0, 0.25, 2);
                let frequency = spin(
                    &row,
                    &tr("hardware-eq-frequency"),
                    "Hz",
                    20.0,
                    20000.0,
                    1.0,
                    0,
                );
                let q = spin(&row, "Q", &tr("hardware-eq-bandwidth"), 0.1, 10.0, 0.01, 2);
                let edit: Rc<dyn Fn(&dyn Fn(&mut Band))> = {
                    let current = current.clone();
                    let updating = updating.clone();
                    let interaction = interaction.clone();
                    let submit = submit.clone();
                    Rc::new(move |change| {
                        if updating.get() {
                            return;
                        }
                        let Some((unit, mut eq)) = current.get() else {
                            return;
                        };
                        if interaction.selected() != Some(unit) {
                            return;
                        }
                        change(&mut eq.bands[index]);
                        current.set(Some((unit, eq)));
                        submit(AppCommand::SetDeviceSetting {
                            unit,
                            setting: DeviceSetting::HardwareEqBand(index as u8, eq.bands[index]),
                            timing: EditTiming::Debounced,
                        });
                    })
                };
                {
                    let edit = edit.clone();
                    enabled.connect_active_notify(move |row| {
                        if row.is_sensitive() {
                            edit(&|band| band.enabled = row.is_active());
                        }
                    });
                }
                {
                    let edit = edit.clone();
                    filter.connect_selected_notify(move |row| {
                        if let Some(value) = FILTERS.get(row.selected() as usize).copied() {
                            if row.is_sensitive() {
                                edit(&|band| band.filter = value);
                            }
                        }
                    });
                }
                for (field, control) in [&gain, &frequency, &q].into_iter().enumerate() {
                    let edit = edit.clone();
                    control.connect_value_changed(move |spin| {
                        if spin.is_sensitive() {
                            edit(&|band| match field {
                                0 => band.gain_db = spin.value(),
                                1 => band.frequency_hz = spin.value(),
                                _ => band.q = spin.value(),
                            });
                        }
                    });
                }
                BandControls {
                    row,
                    enabled,
                    filter,
                    gain,
                    frequency,
                    q,
                }
            })
            .collect();
        Self {
            group,
            enabled,
            bands,
            current,
            rendered: Cell::new(None),
            updating,
        }
    }

    pub fn render(&self, mut value: Option<(UnitId, Equalizer)>) {
        // A repeated snapshot must not undo an edit awaiting controller admission.
        let previous = self.rendered.replace(value);
        if previous == value && value.is_some() {
            return;
        }
        // Admission of one band must not roll back an unacknowledged edit to another.
        if let (Some((old_unit, old)), Some((local_unit, local)), Some((unit, incoming))) =
            (previous, self.current.get(), value.as_mut())
        {
            if old_unit == *unit && local_unit == *unit {
                if incoming.enabled == old.enabled {
                    incoming.enabled = local.enabled;
                }
                for index in 0..4 {
                    if incoming.bands[index] == old.bands[index] {
                        incoming.bands[index] = local.bands[index];
                    }
                }
            }
        }
        self.updating.set(true);
        self.current.set(value);
        self.enabled.set_sensitive(value.is_some());
        self.enabled
            .set_active(value.is_some_and(|(_, eq)| eq.enabled));
        self.group.set_description(
            if value.is_some() {
                None
            } else {
                Some(tr("hardware-eq-unavailable"))
            }
            .as_deref(),
        );
        for (index, controls) in self.bands.iter().enumerate() {
            controls.row.set_sensitive(value.is_some());
            if let Some((_, eq)) = value {
                let band = eq.bands[index];
                controls.row.set_subtitle(&format!(
                    "{} · {:.0} Hz · {:+.2} dB",
                    if band.enabled {
                        tr("hardware-eq-on")
                    } else {
                        tr("fx-off")
                    },
                    band.frequency_hz,
                    band.gain_db
                ));
                controls.enabled.set_active(band.enabled);
                controls.filter.set_selected(
                    FILTERS
                        .iter()
                        .position(|filter| *filter == band.filter)
                        .unwrap_or(2) as u32,
                );
                controls.gain.set_value(band.gain_db);
                controls.frequency.set_value(band.frequency_hz);
                controls.q.set_value(band.q);
                controls.gain.set_sensitive(matches!(
                    band.filter,
                    Filter::Bell | Filter::LowShelf | Filter::HighShelf
                ));
            } else {
                controls.row.set_subtitle(&tr("device-unavailable"));
                controls.row.set_expanded(false);
            }
        }
        self.updating.set(false);
    }
}

fn spin(
    parent: &adw::ExpanderRow,
    title: &str,
    subtitle: &str,
    low: f64,
    high: f64,
    step: f64,
    digits: u32,
) -> gtk::SpinButton {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    let spin = gtk::SpinButton::with_range(low, high, step);
    spin.set_digits(digits);
    spin.set_numeric(true);
    spin.set_valign(gtk::Align::Center);
    spin.set_tooltip_text(Some(title));
    spin.update_property(&[gtk::accessible::Property::Label(title)]);
    row.set_activatable_widget(Some(&spin));
    row.add_suffix(&spin);
    parent.add_row(&row);
    spin
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::model::{AppSnapshot, Lifecycle};
    use std::{cell::RefCell, sync::Arc};

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn eq_render_is_read_only_and_edits_keep_identity_and_neighbor_fields() {
        adw::init().expect("private GTK display");
        let mut unit = crate::ui::test_support::unit("EQ", 1, -12.0);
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
        let commands = submitted.clone();
        let controls = HardwareEq::new(
            interaction.clone(),
            Rc::new(move |command| commands.borrow_mut().push(command)),
        );
        let band = Band {
            enabled: true,
            filter: Filter::Bell,
            gain_db: 0.0,
            frequency_hz: 1000.0,
            q: 1.0,
        };
        let eq = Equalizer {
            enabled: true,
            bands: [band; 4],
        };
        controls.render(Some((unit.id, eq)));
        assert!(submitted.borrow().is_empty());
        controls.bands[2].gain.set_value(3.0);
        controls.render(Some((unit.id, eq))); // stale snapshot while command is being admitted
        assert_eq!(controls.bands[2].gain.value(), 3.0);
        controls.bands[2].frequency.set_value(703.0);
        controls.enabled.set_active(false);
        let commands = submitted.borrow();
        assert_eq!(commands.len(), 3);
        match &commands[1] {
            AppCommand::SetDeviceSetting {
                unit: target,
                setting: DeviceSetting::HardwareEqBand(2, changed),
                ..
            } => {
                assert_eq!(*target, unit.id);
                assert_eq!(
                    *changed,
                    Band {
                        gain_db: 3.0,
                        frequency_hz: 703.0,
                        ..band
                    }
                );
            }
            other => panic!("unexpected EQ command: {other:?}"),
        }
        drop(commands);
        interaction.pending_selection.set(Some(unit.id));
        controls.bands[0].gain.set_value(6.0);
        assert_eq!(submitted.borrow().len(), 3);
        interaction.pending_selection.set(None);
        controls.render(None);
        assert!(!controls.enabled.is_sensitive());
        controls.bands[0].gain.set_value(9.0);
        assert_eq!(submitted.borrow().len(), 3);
    }
}

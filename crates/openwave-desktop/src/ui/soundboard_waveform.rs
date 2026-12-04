use adw::prelude::*;
use openwave_core::{
    model::{AppSnapshot, Lifecycle, SoundWaveformPreview},
    soundboard::{Waveform, library::Sound},
};
use openwave_runtime::controller::AppCommand;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

pub(super) type SnapshotReader = Rc<dyn Fn() -> Option<Arc<AppSnapshot>>>;
struct State {
    request: String,
    observed: Option<Arc<SoundWaveformPreview>>,
    waveform: Option<Arc<Waveform>>,
}

pub(super) fn create(
    dialog: &adw::Dialog,
    sound: &Sound,
    submit: crate::Submit,
    snapshots: SnapshotReader,
    range: Rc<dyn Fn() -> (f64, f64)>,
) -> (adw::PreferencesGroup, gtk::DrawingArea) {
    let group = adw::PreferencesGroup::builder()
        .title("Waveform")
        .description("The highlighted range will play. Adjust Start and End below.")
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let drawing = gtk::DrawingArea::builder()
        .content_height(120)
        .hexpand(true)
        .build();
    drawing.set_widget_name("soundboard-waveform");
    drawing.update_property(&[gtk::accessible::Property::Label(&format!(
        "Waveform for {}. Use Start and End to change the selected range.",
        sound.name
    ))]);
    let status = gtk::Label::builder()
        .label("Loading waveform…")
        .wrap(true)
        .xalign(0.0)
        .build();
    status.set_widget_name("soundboard-waveform-status");
    let retry = gtk::Button::with_label("Retry waveform");
    retry.set_widget_name("soundboard-waveform-retry");
    retry.set_halign(gtk::Align::Start);
    retry.set_visible(false);
    content.append(&drawing);
    content.append(&status);
    content.append(&retry);
    group.add(&content);
    let state = Rc::new(RefCell::new(State {
        request: String::new(),
        observed: None,
        waveform: None,
    }));
    let rendered = state.clone();
    drawing.set_draw_func(move |area, context, width, height| {
        let color = area.color();
        let (r, g, b) = (
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
        );
        let (width, height) = (f64::from(width), f64::from(height));
        context.set_source_rgba(r, g, b, 0.06);
        context.rectangle(0.0, 0.0, width, height);
        let _ = context.fill();
        let state = rendered.borrow();
        let Some(waveform) = &state.waveform else {
            return;
        };
        if waveform.frames == 0 || waveform.peaks.is_empty() {
            return;
        }
        let duration = waveform.frames as f64 / 48000.0;
        let (start, end) = range();
        let (start, end) = (
            (start / duration).clamp(0.0, 1.0) * width,
            (end / duration).clamp(0.0, 1.0) * width,
        );
        context.set_source_rgba(r, g, b, 0.14);
        context.rectangle(start, 0.0, (end - start).max(0.0), height);
        let _ = context.fill();
        let peak = waveform.peaks.iter().fold(1.0f32, |peak, bin| {
            peak.max(bin.min.abs()).max(bin.max.abs())
        }) as f64;
        let scale = height * 0.45 / peak;
        context.set_source_rgba(r, g, b, 0.85);
        context.set_line_width((width / waveform.peaks.len() as f64).max(1.0));
        for (index, bin) in waveform.peaks.iter().enumerate() {
            let x = (index as f64 + 0.5) * width / waveform.peaks.len() as f64;
            context.move_to(x, height / 2.0 - f64::from(bin.max) * scale);
            context.line_to(x, height / 2.0 - f64::from(bin.min) * scale);
        }
        let _ = context.stroke();
        context.set_source_rgb(r, g, b);
        context.set_line_width(2.0);
        for x in [start, end] {
            context.move_to(x, 0.0);
            context.line_to(x, height);
        }
        let _ = context.stroke();
    });
    let active = Rc::new(Cell::new(true));
    let cancel: Rc<dyn Fn()> = Rc::new({
        let (state, active, submit) = (state.clone(), active.clone(), submit.clone());
        move || {
            if active.replace(false) {
                submit(AppCommand::CancelSoundWaveform {
                    request: state.borrow().request.clone(),
                });
            }
        }
    });
    dialog.connect_closed({
        let cancel = cancel.clone();
        move |_| cancel()
    });
    let start: Rc<dyn Fn()> = Rc::new({
        let (state, submit, sound) = (state.clone(), submit, sound.id.clone());
        let (drawing, status, retry) = (drawing.downgrade(), status.downgrade(), retry.downgrade());
        move || {
            let request = glib::uuid_string_random().to_string();
            *state.borrow_mut() = State {
                request: request.clone(),
                observed: None,
                waveform: None,
            };
            if let Some(drawing) = drawing.upgrade() {
                drawing.queue_draw();
            }
            if let Some(status) = status.upgrade() {
                status.set_text("Loading waveform…");
            }
            if let Some(retry) = retry.upgrade() {
                retry.set_visible(false);
            }
            submit(AppCommand::RequestSoundWaveform {
                request,
                sound: sound.clone(),
            });
        }
    });
    retry.connect_clicked({
        let start = start.clone();
        move |_| start()
    });
    start();
    let (weak_drawing, weak_status, weak_retry) =
        (drawing.downgrade(), status.downgrade(), retry.downgrade());
    let sound_id = sound.id.clone();
    let frames = sound.frames;
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let (Some(drawing), Some(status), Some(retry)) = (
            weak_drawing.upgrade(),
            weak_status.upgrade(),
            weak_retry.upgrade(),
        ) else {
            cancel();
            return glib::ControlFlow::Break;
        };
        if !active.get() {
            return glib::ControlFlow::Break;
        }
        let Some(snapshot) = snapshots() else {
            cancel();
            return glib::ControlFlow::Break;
        };
        if !matches!(snapshot.lifecycle, Lifecycle::Running) {
            status.set_text(
                "Waveform analysis stopped. Close the editor and reopen it when OpenWave is ready.",
            );
            retry.set_visible(false);
            cancel();
            return glib::ControlFlow::Break;
        }
        let mut state = state.borrow_mut();
        let Some(preview) = snapshot
            .soundboard_waveform
            .as_ref()
            .filter(|preview| preview.request == state.request && preview.sound == sound_id)
        else {
            return glib::ControlFlow::Continue;
        };
        if state
            .observed
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, preview))
        {
            return glib::ControlFlow::Continue;
        }
        state.observed = Some(preview.clone());
        match &preview.result {
            None => status.set_text("Loading waveform…"),
            Some(Ok(waveform)) if waveform.frames == frames => {
                state.waveform = Some(waveform.clone());
                status.set_text("Full sound. The highlighted range follows Start and End.");
                retry.set_visible(false);
            }
            Some(Ok(_)) => {
                status.set_text(
                    "The sound changed. Close the editor and reopen it to load the current sound.",
                );
                retry.set_visible(false);
            }
            Some(Err(error)) => {
                status.set_text(&format!(
                    "Waveform unavailable: {} You can still edit the times below.",
                    error.message
                ));
                retry.set_visible(true);
            }
        }
        drawing.queue_draw();
        glib::ControlFlow::Continue
    });
    (group, drawing)
}

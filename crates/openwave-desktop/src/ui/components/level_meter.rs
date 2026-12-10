//! dBFS level meter with broadcast-style ballistics.
//!
//! Peaks arrive as linear sample magnitudes (0..1). The meter shows them on a
//! logarithmic scale, rises instantly, falls at a fixed rate and holds the
//! recent maximum as a thin marker. Drawing is driven by the frame clock only
//! while something is still moving.
use adw::prelude::*;
use std::{cell::Cell, rc::Rc, time::Duration};

/// Lowest displayed level; anything quieter reads as silence.
pub(crate) const FLOOR_DB: f64 = -60.0;
/// Fall rate of the main bar.
const RELEASE_DB_PER_SECOND: f64 = 24.0;
/// How long the peak marker stays put before it falls.
const HOLD: Duration = Duration::from_millis(1200);
/// Fall rate of the peak marker after the hold.
const HOLD_RELEASE_DB_PER_SECOND: f64 = 36.0;
/// Zone boundaries: green below, yellow between, red above.
const WARN_DB: f64 = -18.0;
const CLIP_DB: f64 = -6.0;

/// Linear sample magnitude to dBFS, clamped to the displayed range.
pub(crate) fn to_db(linear: f64) -> f64 {
    if !linear.is_finite() || linear <= 0.0 {
        return FLOOR_DB;
    }
    (20.0 * linear.log10()).clamp(FLOOR_DB, 0.0)
}

/// Position of a dBFS value along the meter, 0 at the floor and 1 at 0 dBFS.
pub(crate) fn fraction(db: f64) -> f64 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// Pure ballistics so the timing can be tested without GTK.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ballistics {
    pub level_db: f64,
    pub hold_db: f64,
    hold_left: Duration,
}

impl Default for Ballistics {
    fn default() -> Self {
        Self {
            level_db: FLOOR_DB,
            hold_db: FLOOR_DB,
            hold_left: Duration::ZERO,
        }
    }
}

impl Ballistics {
    pub fn push(&mut self, linear: f64) {
        let db = to_db(linear);
        if db >= self.level_db {
            self.level_db = db;
        }
        if db >= self.hold_db {
            self.hold_db = db;
            self.hold_left = HOLD;
        }
    }

    /// Advance by `elapsed`; returns whether anything is still moving.
    pub fn advance(&mut self, elapsed: Duration) -> bool {
        let seconds = elapsed.as_secs_f64();
        self.level_db = (self.level_db - RELEASE_DB_PER_SECOND * seconds).max(FLOOR_DB);
        if self.hold_left > elapsed {
            self.hold_left -= elapsed;
        } else {
            let falling = elapsed - self.hold_left;
            self.hold_left = Duration::ZERO;
            self.hold_db = (self.hold_db - HOLD_RELEASE_DB_PER_SECOND * falling.as_secs_f64())
                .max(self.level_db)
                .max(FLOOR_DB);
        }
        self.level_db > FLOOR_DB || self.hold_db > FLOOR_DB
    }
}

struct Inner {
    area: gtk::DrawingArea,
    vertical: bool,
    /// When set, the meter draws inside this scale's trough (a fader track).
    track: gtk::glib::WeakRef<gtk::Scale>,
    state: Cell<Ballistics>,
    last_frame: Cell<Option<i64>>,
    ticking: Cell<bool>,
}

/// Cheap to clone; all clones drive the same widget.
#[derive(Clone)]
pub(crate) struct LevelMeter {
    inner: Rc<Inner>,
}

impl LevelMeter {
    pub fn new(orientation: gtk::Orientation, width: i32, height: i32) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_size_request(width, height);
        area.add_css_class("openwave-level");
        area.set_can_target(false);
        let vertical = orientation == gtk::Orientation::Vertical;
        if vertical {
            area.set_halign(gtk::Align::Center);
        } else {
            area.set_valign(gtk::Align::Center);
        }
        area.update_property(&[gtk::accessible::Property::Label("Level meter")]);
        let inner = Rc::new(Inner {
            area,
            vertical,
            track: gtk::glib::WeakRef::new(),
            state: Cell::new(Ballistics::default()),
            last_frame: Cell::new(None),
            ticking: Cell::new(false),
        });
        let weak = Rc::downgrade(&inner);
        inner.area.set_draw_func(move |area, cr, width, height| {
            if let Some(inner) = weak.upgrade() {
                let (mut width, mut height) = (width, height);
                if let Some(bounds) = inner
                    .track
                    .upgrade()
                    .and_then(|scale| trough(&scale))
                    .and_then(|trough| trough.compute_bounds(area))
                {
                    cr.translate(f64::from(bounds.x()), f64::from(bounds.y()));
                    width = bounds.width().round() as i32;
                    height = bounds.height().round() as i32;
                }
                if width > 0 && height > 0 {
                    draw(area, cr, width, height, inner.vertical, inner.state.get());
                }
            }
        });
        Self { inner }
    }

    /// A meter that draws inside `scale`'s track. Place its widget under the
    /// scale (same allocation) so the level shows in the fader itself.
    pub fn in_track(scale: &gtk::Scale) -> Self {
        let vertical = scale.orientation() == gtk::Orientation::Vertical;
        let meter = Self::new(scale.orientation(), -1, -1);
        meter.inner.track.set(Some(scale));
        let area = meter.widget();
        area.set_halign(gtk::Align::Fill);
        area.set_valign(gtk::Align::Fill);
        area.set_hexpand(!vertical);
        area.set_vexpand(vertical);
        area.add_css_class("openwave-track-level");
        meter
    }

    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.inner.area
    }

    /// Feed one linear peak observation (0..1).
    pub fn push(&self, linear: f64) {
        let mut state = self.inner.state.get();
        let before = state;
        state.push(linear);
        self.inner.state.set(state);
        if state != before {
            self.inner.area.queue_draw();
        }
        if state.level_db > FLOOR_DB || state.hold_db > FLOOR_DB {
            self.ensure_ticking();
        }
    }

    fn ensure_ticking(&self) {
        if self.inner.ticking.replace(true) {
            return;
        }
        self.inner.last_frame.set(None);
        let weak = Rc::downgrade(&self.inner);
        self.inner.area.add_tick_callback(move |area, clock| {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let elapsed = inner
                .last_frame
                .replace(Some(now))
                .map_or(Duration::ZERO, |last| {
                    Duration::from_micros(u64::try_from(now - last).unwrap_or(0))
                });
            let mut state = inner.state.get();
            let moving = state.advance(elapsed);
            inner.state.set(state);
            area.queue_draw();
            if moving {
                gtk::glib::ControlFlow::Continue
            } else {
                inner.ticking.set(false);
                gtk::glib::ControlFlow::Break
            }
        });
    }
}

fn trough(scale: &gtk::Scale) -> Option<gtk::Widget> {
    let mut child = scale.first_child();
    while let Some(widget) = child {
        if widget.css_name() == "trough" {
            return Some(widget);
        }
        child = widget.next_sibling();
    }
    None
}

fn zone_color(db: f64) -> (f64, f64, f64) {
    if db >= CLIP_DB {
        (0.93, 0.27, 0.27)
    } else if db >= WARN_DB {
        (0.96, 0.76, 0.22)
    } else {
        (0.27, 0.80, 0.47)
    }
}

fn draw(
    area: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    width: i32,
    height: i32,
    vertical: bool,
    state: Ballistics,
) {
    let (w, h) = (f64::from(width), f64::from(height));
    let length = if vertical { h } else { w };
    let thickness = if vertical { w } else { h };
    let radius = (thickness / 2.0).min(3.0);
    let fg = area.color();
    // Map a position along the meter (0..length) to a rectangle.
    let rect = |start: f64, end: f64| {
        if vertical {
            (0.0, h - end, w, end - start)
        } else {
            (start, 0.0, end - start, h)
        }
    };
    rounded(cr, 0.0, 0.0, w, h, radius);
    // A meter inside a fader track also draws the track itself.
    let track = area.has_css_class("openwave-track-level");
    cr.set_source_rgba(
        f64::from(fg.red()),
        f64::from(fg.green()),
        f64::from(fg.blue()),
        if track { 0.16 } else { 0.10 },
    );
    let _ = cr.fill_preserve();
    cr.clip();

    let filled = fraction(state.level_db) * length;
    if filled > 0.0 {
        let zones = [(FLOOR_DB, WARN_DB), (WARN_DB, CLIP_DB), (CLIP_DB, 0.0)];
        for (low, high) in zones {
            let start = fraction(low) * length;
            let end = (fraction(high) * length).min(filled);
            if end <= start {
                continue;
            }
            let (r, g, b) = zone_color(low);
            cr.set_source_rgb(r, g, b);
            let (x, y, rw, rh) = rect(start, end);
            cr.rectangle(x, y, rw, rh);
            let _ = cr.fill();
        }
    }
    if state.hold_db > FLOOR_DB {
        let at = fraction(state.hold_db) * length;
        let mark = 2.0_f64.min(length);
        let (r, g, b) = zone_color(state.hold_db);
        cr.set_source_rgb(r, g, b);
        let (x, y, rw, rh) = rect((at - mark).max(0.0), at.max(mark));
        cr.rectangle(x, y, rw, rh);
        let _ = cr.fill();
    }
}

fn rounded(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_logarithmic_and_clamped() {
        assert_eq!(to_db(0.0), FLOOR_DB);
        assert_eq!(to_db(f64::NAN), FLOOR_DB);
        assert!((to_db(1.0)).abs() < 1e-9);
        assert!((to_db(0.1) + 20.0).abs() < 1e-9);
        assert_eq!(to_db(2.0), 0.0);
        // Ordinary speech peaks near -30 dBFS sit at half scale, not at 3 %.
        assert!((fraction(to_db(0.0316)) - 0.5).abs() < 0.01);
    }

    #[test]
    fn rises_instantly_falls_at_release_rate_and_holds_peak() {
        let mut b = Ballistics::default();
        b.push(1.0);
        assert_eq!(b.level_db, 0.0);
        assert_eq!(b.hold_db, 0.0);
        assert!(b.advance(Duration::from_millis(500)));
        assert!((b.level_db + 12.0).abs() < 1e-9);
        assert_eq!(b.hold_db, 0.0, "marker holds during the hold time");
        b.push(0.01); // -40 dB, below current level: no change
        assert!((b.level_db + 12.0).abs() < 1e-9);
        assert!(b.advance(Duration::from_millis(1000)));
        // Hold ran out 300 ms ago at 36 dB/s, but never below the bar.
        assert!((b.hold_db + 10.8).abs() < 1e-6);
        assert!((b.level_db + 36.0).abs() < 1e-9);
        assert!(!b.advance(Duration::from_secs(10)));
        assert_eq!(b, Ballistics::default());
    }
}

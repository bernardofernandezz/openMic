//! Level meters with ballistics, and gain-reduction gauges.

use super::{Animation, SMOOTH, approach, put_text, rect, text_layout};
use crate::format;
use crate::theme::palette;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4 as gtk;
use std::cell::Cell;

pub const FLOOR_DB: f32 = -60.0;
const TICKS: [f32; 7] = [-60.0, -48.0, -36.0, -24.0, -12.0, -6.0, 0.0];
/// Where a voice should peak: shaded on the track, the healthy range.
pub const TARGET: (f32, f32) = (-18.0, -6.0);
/// Above this the bar turns amber: the level is being pushed.
pub const HOT: f32 = -6.0;
/// Above this it turns red: one loud word away from clipping.
pub const DANGER: f32 = -3.0;
/// The scale only names the start of the target band when there is room.
const TARGET_LABEL_MIN_WIDTH: f32 = 360.0;
/// Rests this long before the peak mark falls.
const HOLD_S: f32 = 1.4;
const PEAK_FALL: f32 = 30.0;
const GAUGE_HEIGHT: i32 = 6;
/// Gauges let go about as slowly as their numbers change, so both agree.
const GAUGE_FALL: f32 = 0.4;
const HOLD_FALL: f32 = 18.0;

fn fraction(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// Fast up, calm down.
#[derive(Debug, Clone, Copy)]
pub struct Ballistics {
    peak: f32,
    rms: f32,
    hold: f32,
    held: f32,
}

impl Default for Ballistics {
    fn default() -> Self {
        Self {
            peak: FLOOR_DB,
            rms: FLOOR_DB,
            hold: FLOOR_DB,
            held: 0.0,
        }
    }
}

impl Ballistics {
    /// Returns whether anything is still moving.
    fn step(&mut self, peak: f32, rms: f32, dt: f32) -> bool {
        let before = (self.peak, self.rms, self.hold);
        let (peak, rms) = (peak.clamp(FLOOR_DB, 0.0), rms.clamp(FLOOR_DB, 0.0));
        self.peak = if peak > self.peak {
            self.peak + (peak - self.peak) * approach(dt, 0.012)
        } else {
            (self.peak - PEAK_FALL * dt).max(peak)
        };
        self.rms += (rms - self.rms) * approach(dt, if rms > self.rms { 0.05 } else { 0.16 });
        if (self.rms - rms).abs() < 0.05 {
            self.rms = rms;
        }
        if self.peak >= self.hold {
            (self.hold, self.held) = (self.peak, 0.0);
        } else {
            self.held += dt;
            if self.held > HOLD_S {
                self.hold = (self.hold - HOLD_FALL * dt).max(self.peak);
            }
        }
        before != (self.peak, self.rms, self.hold) || self.hold > self.peak
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct LevelMeter {
        pub target: Cell<Option<(f32, f32)>>,
        /// The target band is drawn unless this is set.
        pub hide_band: Cell<bool>,
        pub shown: Cell<Ballistics>,
        pub clipping: Cell<bool>,
        pub animation: Animation,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LevelMeter {
        const NAME: &'static str = "OpenMicLevelMeter";
        type Type = super::LevelMeter;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::Meter);
        }
    }

    impl ObjectImpl for LevelMeter {}

    impl WidgetImpl for LevelMeter {
        fn measure(&self, o: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if o == gtk::Orientation::Horizontal {
                (120, 240, -1, -1)
            } else {
                (18, 18, -1, -1)
            }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let (w, h) = (self.obj().width() as f32, self.obj().height() as f32);
            let p = palette();
            let b = self.shown.get();
            let clip = self.clipping.get();
            s.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(rect(0.0, 0.0, w, h), 4.0));
            s.append_color(&p.well.rgba(), &rect(0.0, 0.0, w, h));
            s.append_color(&p.line.rgba(), &rect(0.0, 0.0, w, h));
            if !self.hide_band.get() {
                let (from, to) = (
                    (w * fraction(TARGET.0)).round(),
                    (w * fraction(TARGET.1)).round(),
                );
                s.append_color(&p.good.alpha(0.10), &rect(from, 0.0, to - from, h));
                for x in [from, to - 1.0] {
                    s.append_color(&p.good.alpha(0.35), &rect(x, 0.0, 1.0, h));
                }
            }
            // Green, then amber, then red, each only as far as the bar reaches.
            let zones = [
                (fraction(HOT), p.good),
                (fraction(DANGER), p.warn),
                (1.0, p.danger),
            ];
            for (db, alpha) in [(b.peak, 0.42), (b.rms, 1.0)] {
                let end = w * fraction(db);
                if clip {
                    s.append_color(&p.danger.alpha(alpha), &rect(0.0, 0.0, end, h));
                    continue;
                }
                let mut start = 0.0;
                for (i, (until, color)) in zones.into_iter().enumerate() {
                    // Thin amber and red over the dark well read as brown.
                    let alpha = if i == 0 { alpha } else { alpha.max(0.62) };
                    let stop = (w * until).round().min(end);
                    if stop > start {
                        s.append_color(&color.alpha(alpha), &rect(start, 0.0, stop - start, h));
                    }
                    start = (w * until).round();
                }
            }
            for db in &TICKS[1..6] {
                s.append_color(
                    &p.surface.alpha(0.55),
                    &rect((w * fraction(*db)).round(), 0.0, 1.0, h),
                );
            }
            if b.hold > FLOOR_DB + 0.5 {
                let x = (w * fraction(b.hold) - 2.0).max(0.0);
                let mark = if clip { p.danger } else { p.text };
                s.append_color(&mark.alpha(0.9), &rect(x, 0.0, 2.0, h));
            }
            s.pop();
        }
    }

    #[derive(Default)]
    pub struct MeterScale;

    #[glib::object_subclass]
    impl ObjectSubclass for MeterScale {
        const NAME: &'static str = "OpenMicMeterScale";
        type Type = super::MeterScale;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for MeterScale {}

    impl WidgetImpl for MeterScale {
        fn measure(&self, o: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if o == gtk::Orientation::Horizontal {
                (120, 240, -1, -1)
            } else {
                (18, 18, -1, -1)
            }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let w = obj.width() as f32;
            let p = palette();
            // The target band continues under the meters, above the numbers.
            let (from, to) = (
                (w * fraction(TARGET.0)).round(),
                (w * fraction(TARGET.1)).round(),
            );
            s.append_color(&p.good.alpha(0.5), &rect(from, 0.0, to - from, 2.0));
            for db in scale_ticks(w) {
                let text = if db < 0.0 {
                    format!("\u{2212}{}", -db)
                } else {
                    "0".into()
                };
                let align = if db <= FLOOR_DB {
                    0.0
                } else if db >= 0.0 {
                    1.0
                } else {
                    0.5
                };
                // Where the gain tooltip asks peaks to land.
                let aim = db == -12.0;
                let layout = text_layout(&*obj, &text, 10.0, aim);
                let color = if aim { p.text } else { p.muted };
                put_text(s, &layout, w * fraction(db), 4.0, align, 0.0, &color.rgba());
            }
        }
    }

    #[derive(Default)]
    pub struct Gauge {
        pub target: Cell<f32>,
        pub shown: Cell<f32>,
        pub span: Cell<f32>,
        pub kind: Cell<GaugeKind>,
        pub animation: Animation,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Gauge {
        const NAME: &'static str = "OpenMicGauge";
        type Type = super::Gauge;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::Meter);
        }
    }

    impl ObjectImpl for Gauge {}

    impl WidgetImpl for Gauge {
        fn measure(&self, o: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if o == gtk::Orientation::Horizontal {
                (60, 120, -1, -1)
            } else {
                (GAUGE_HEIGHT, GAUGE_HEIGHT, -1, -1)
            }
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            self.obj().queue_draw();
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let p = palette();
            let frame = gtk::gsk::RoundedRect::from_rect(rect(0.0, 0.0, w, h), 2.0);
            s.push_rounded_clip(&frame);
            s.append_color(&p.well.rgba(), &rect(0.0, 0.0, w, h));
            let len = (w * (self.shown.get() / self.span.get().max(0.1)).clamp(0.0, 1.0)).round();
            if len >= 1.0 {
                let (x, color) = match self.kind.get() {
                    // Taken off the top: it grows from the right, like
                    // the needle of a gain-reduction meter.
                    GaugeKind::Reduction => (w - len, p.warn),
                    GaugeKind::Presence => (0.0, p.good),
                };
                let color = if obj.is_sensitive() { color } else { p.muted };
                s.append_color(&color.rgba(), &rect(x, 0.0, len, h));
            }
            s.pop();
            s.append_border(&frame, &[1.0; 4], &[p.line.rgba(); 4]);
        }
    }
}

glib::wrapper! {
    /// Peak and RMS bar.
    pub struct LevelMeter(ObjectSubclass<imp::LevelMeter>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LevelMeter {
    pub fn new(label: &str) -> Self {
        let this: Self = glib::Object::new();
        this.set_hexpand(true);
        this.set_valign(gtk::Align::Center);
        this.update_property(&[
            gtk::accessible::Property::Label(label),
            gtk::accessible::Property::ValueMin(FLOOR_DB.into()),
            gtk::accessible::Property::ValueMax(0.0),
        ]);
        this
    }

    /// `None`: no signal is being measured.
    pub fn set(&self, level: Option<(f32, f32)>) {
        let imp = self.imp();
        if imp.target.replace(level) == level {
            return;
        }
        imp.animation.start(
            self,
            SMOOTH,
            |w| &w.imp().animation,
            |w, dt| {
                let imp = w.imp();
                let mut b = imp.shown.get();
                let (peak, rms) = imp.target.get().unwrap_or((FLOOR_DB, FLOOR_DB));
                let moving = b.step(peak, rms, dt);
                imp.shown.set(b);
                w.queue_draw();
                moving
            },
        );
    }

    /// The shaded target band; on by default.
    pub fn set_target(&self, on: bool) {
        if self.imp().hide_band.replace(!on) == on {
            self.queue_draw();
        }
    }

    pub fn set_clipping(&self, on: bool) {
        if self.imp().clipping.replace(on) != on {
            self.queue_draw();
        }
    }

    /// Where the peak mark rests.
    pub fn held_peak(&self) -> f32 {
        let hold = self.imp().shown.get().hold;
        if hold > FLOOR_DB { hold } else { -120.0 }
    }

    /// For screen readers; too often would only be noise.
    pub fn describe(&self, db: f32) {
        self.update_property(&[
            gtk::accessible::Property::ValueNow(db.clamp(FLOOR_DB, 0.0).into()),
            gtk::accessible::Property::ValueText(&format::level(db)),
        ]);
    }
}

/// The labelled ticks of a scale `width` pixels wide: the start of the target
/// band only when it cannot collide with its neighbours.
fn scale_ticks(width: f32) -> Vec<f32> {
    let mut ticks = TICKS.to_vec();
    if width >= TARGET_LABEL_MIN_WIDTH {
        ticks.push(TARGET.0);
    }
    ticks
}

glib::wrapper! {
    /// Numbers below the meters.
    pub struct MeterScale(ObjectSubclass<imp::MeterScale>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl MeterScale {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

/// What a gauge measures, which decides its colour and the side it grows from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GaugeKind {
    /// Decibels taken off: amber, from the right edge.
    #[default]
    Reduction,
    /// How much of something there is, such as voice: green, from the left.
    Presence,
}

glib::wrapper! {
    /// Thin meter that shows how much something is acting right now.
    pub struct Gauge(ObjectSubclass<imp::Gauge>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Gauge {
    pub fn new(label: &str, span: f32, kind: GaugeKind) -> Self {
        let this: Self = glib::Object::new();
        this.imp().span.set(span);
        this.imp().kind.set(kind);
        this.set_valign(gtk::Align::Center);
        this.set_hexpand(true);
        this.update_property(&[gtk::accessible::Property::Label(label)]);
        this
    }

    /// What the bar shows right now, mid-animation.
    pub fn shown(&self) -> f32 {
        self.imp().shown.get()
    }

    pub fn set(&self, v: f32) {
        let imp = self.imp();
        if (imp.target.replace(v) - v).abs() < 0.01 {
            return;
        }
        imp.animation.start(
            self,
            SMOOTH,
            |w| &w.imp().animation,
            |w, dt| {
                let imp = w.imp();
                let (from, to) = (imp.shown.get(), imp.target.get());
                let next =
                    from + (to - from) * approach(dt, if to > from { 0.015 } else { GAUGE_FALL });
                let done = (to - next).abs() < imp.span.get() * 0.002;
                imp.shown.set(if done { to } else { next });
                w.queue_draw();
                !done
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rises_at_once_falls_slowly_and_comes_to_rest() {
        let mut b = Ballistics::default();
        for _ in 0..6 {
            b.step(-10.0, -20.0, 1.0 / 60.0);
        }
        assert!(b.peak > -11.0, "{}", b.peak);
        assert!(b.hold > -11.0);
        for _ in 0..30 {
            b.step(-120.0, -120.0, 1.0 / 60.0);
        }
        assert!(b.peak > -30.0 && b.peak < -20.0, "{}", b.peak);
        assert!(b.hold > -11.0, "the mark stays");
        let mut frames = 0;
        while b.step(-120.0, -120.0, 1.0 / 60.0) {
            frames += 1;
            assert!(frames < 600, "never stops redrawing");
        }
        assert_eq!((b.peak, b.hold), (FLOOR_DB, FLOOR_DB));
    }

    #[test]
    fn the_zones_follow_each_other_inside_the_scale() {
        assert!(FLOOR_DB < TARGET.0 && TARGET.0 < TARGET.1);
        assert!(TARGET.1 <= HOT && HOT < DANGER && DANGER < 0.0);
        assert!(fraction(HOT) < fraction(DANGER));
    }

    #[test]
    fn the_target_label_only_shows_when_it_fits() {
        assert!(!scale_ticks(300.0).contains(&TARGET.0));
        assert!(scale_ticks(400.0).contains(&TARGET.0));
        assert!(scale_ticks(200.0).contains(&-12.0));
    }

    #[test]
    fn scale_is_linear_in_db() {
        assert_eq!(fraction(-120.0), 0.0);
        assert_eq!(fraction(-30.0), 0.5);
        assert_eq!(fraction(3.0), 1.0);
    }
}

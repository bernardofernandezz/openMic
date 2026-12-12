//! Horizontal slider. Drawn by hand because a `GtkScale` steals the scroll
//! wheel from the page, has no logarithmic travel and cannot show the live
//! signal on its own track.

use super::{circle, fill_rounded, rect, ring};
use crate::format::Unit;
use crate::theme::palette;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};
use gtk4 as gtk;

const THUMB: f32 = 8.0;
const HEIGHT: i32 = 24;

/// Travel of a control: limits, default and how far one key press goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub step: f32,
    /// Equal distances are equal ratios (frequencies, times).
    pub log: bool,
}

impl Range {
    pub const fn linear(min: f32, max: f32, default: f32, step: f32) -> Self {
        Self {
            min,
            max,
            default,
            step,
            log: false,
        }
    }

    /// `step` is only the rounding; arrow keys move by a fraction of the travel.
    pub const fn log(min: f32, max: f32, default: f32, step: f32) -> Self {
        Self {
            min,
            max,
            default,
            step,
            log: true,
        }
    }

    pub fn position(&self, v: f32) -> f32 {
        let v = v.clamp(self.min, self.max);
        let p = if self.log {
            (v / self.min).ln() / (self.max / self.min).ln()
        } else {
            (v - self.min) / (self.max - self.min)
        };
        if p.is_finite() { p } else { 0.0 }
    }

    pub fn value(&self, position: f32) -> f32 {
        let p = position.clamp(0.0, 1.0);
        let v = if self.log {
            self.min * (self.max / self.min).powf(p)
        } else {
            self.min + (self.max - self.min) * p
        };
        self.snap(v)
    }

    pub fn snap(&self, v: f32) -> f32 {
        let v = if self.step > 0.0 {
            (v / self.step).round() * self.step
        } else {
            v
        };
        v.clamp(self.min, self.max)
    }

    /// One key press: `n` steps up or down.
    pub fn nudge(&self, v: f32, n: f32) -> f32 {
        if self.log {
            let moved = self.value(self.position(v) + n * 0.01);
            // Rounding must not swallow a small move.
            if moved == v {
                self.snap(v + self.step * n.signum())
            } else {
                moved
            }
        } else {
            self.snap(v + self.step * n)
        }
    }
}

mod imp {
    use super::*;
    use std::cell::{Cell, RefCell};

    type Handler = Box<dyn Fn(f32)>;
    type OnRelease = Box<dyn Fn()>;

    pub struct Slider {
        pub range: Cell<Range>,
        pub value: Cell<f32>,
        /// Level shown on the track, in the slider's own unit.
        pub live: Cell<Option<f32>>,
        /// The filled part starts here instead of at the left end.
        pub origin: Cell<Option<f32>>,
        pub has_live: Cell<bool>,
        pub dragging: Cell<bool>,
        pub grab: Cell<f32>,
        pub hover: Cell<bool>,
        /// Time of the press that was a double click: it must not also drag.
        pub reset_at: Cell<u32>,
        pub changed: RefCell<Option<Handler>>,
        pub released: RefCell<Option<OnRelease>>,
        pub unit: Cell<Option<Unit>>,
    }

    impl Default for Slider {
        fn default() -> Self {
            Self {
                range: Cell::new(Range::linear(0.0, 1.0, 0.0, 0.01)),
                value: Cell::default(),
                live: Cell::default(),
                origin: Cell::default(),
                has_live: Cell::default(),
                dragging: Cell::default(),
                grab: Cell::default(),
                hover: Cell::default(),
                reset_at: Cell::default(),
                changed: RefCell::default(),
                released: RefCell::default(),
                unit: Cell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Slider {
        const NAME: &'static str = "OpenMicSlider";
        type Type = super::Slider;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("openmic-slider");
            klass.set_accessible_role(gtk::AccessibleRole::Slider);
        }
    }

    impl ObjectImpl for Slider {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_focus_on_click(true);
            obj.set_hexpand(true);
            self.gestures();
        }
    }

    impl WidgetImpl for Slider {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (72, 160, -1, -1),
                _ => (HEIGHT, HEIGHT, -1, -1),
            }
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            self.obj().queue_draw();
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let p = palette();
            let (w, cy) = (obj.width() as f32, obj.height() as f32 / 2.0);
            let x = self.x_of(self.value.get());
            let live = self.has_live.get();
            let h = if live { 10.0 } else { 4.0 };
            let on = obj.is_sensitive();
            let start = THUMB - 2.0;
            let track = rect(start, cy - h / 2.0, w - 2.0 * start, h);
            // A control that is off shows only a faint track, so that it
            // never looks as filled in as one that works.
            let track_color = if on { p.line_strong } else { p.line };
            fill_rounded(s, &track, h / 2.0, &track_color.rgba());
            if live {
                if let Some(level) = self.live.get().filter(|l| on && *l > self.range.get().min) {
                    let end = self.x_of(level);
                    let color = if level >= self.value.get() {
                        p.good.rgba()
                    } else {
                        p.muted.alpha(0.7)
                    };
                    fill_rounded(
                        s,
                        &rect(start, cy - h / 2.0, end - start, h),
                        h / 2.0,
                        &color,
                    );
                }
            } else if on {
                let from = self.origin.get().map_or(start, |o| self.x_of(o));
                fill_rounded(
                    s,
                    &rect(from.min(x), cy - h / 2.0, (x - from).abs(), h),
                    h / 2.0,
                    &p.curve.rgba(),
                );
            }
            let busy = self.dragging.get() || self.hover.get();
            if obj.has_visible_focus() {
                ring(s, x, cy, THUMB + 3.0, 2.0, &p.accent.rgba());
            } else if busy && on {
                circle(s, x, cy, THUMB + 3.0, &p.line_strong.rgba());
            }
            // A control that is off has a flat handle.
            let (edge, face) = if on {
                (p.thumb_edge, p.thumb)
            } else {
                (p.line_strong, p.thumb_off)
            };
            circle(s, x, cy, THUMB, &edge.rgba());
            circle(s, x, cy, THUMB - 1.0, &face.rgba());
        }
    }

    impl Slider {
        fn travel(&self) -> f32 {
            (self.obj().width() as f32 - 2.0 * THUMB).max(1.0)
        }

        pub fn x_of(&self, v: f32) -> f32 {
            THUMB + self.range.get().position(v) * self.travel()
        }

        pub fn user_set(&self, v: f32) {
            if v == self.value.get() {
                return;
            }
            self.obj().set_value(v);
            if let Some(f) = &*self.changed.borrow() {
                f(v);
            }
        }

        fn drag_to(&self, x: f32) {
            let pos = (x - self.grab.get() - THUMB) / self.travel();
            self.user_set(self.range.get().value(pos));
        }

        fn gestures(&self) {
            let obj = self.obj();

            let drag = gtk::GestureDrag::new();
            drag.connect_drag_begin(glib::clone!(
                #[weak]
                obj,
                move |g, x, _| {
                    let imp = obj.imp();
                    obj.grab_focus();
                    if imp.reset_at.get() != 0 && imp.reset_at.get() == g.current_event_time() {
                        return;
                    }
                    let reset = g
                        .current_event_state()
                        .contains(gdk::ModifierType::CONTROL_MASK);
                    if reset {
                        imp.user_set(imp.range.get().default);
                        g.set_state(gtk::EventSequenceState::Claimed);
                        return;
                    }
                    let thumb = imp.x_of(imp.value.get());
                    let off = x as f32 - thumb;
                    imp.grab
                        .set(if off.abs() <= THUMB + 2.0 { off } else { 0.0 });
                    // A finger may only want to scroll the page.
                    if !is_touch(g) {
                        imp.dragging.set(true);
                        g.set_state(gtk::EventSequenceState::Claimed);
                        imp.drag_to(x as f32);
                    }
                }
            ));
            drag.connect_drag_update(glib::clone!(
                #[weak]
                obj,
                move |g, dx, dy| {
                    let imp = obj.imp();
                    if !imp.dragging.get() {
                        if !is_touch(g) || dx.abs() < 8.0 || dx.abs() < dy.abs() {
                            return;
                        }
                        imp.dragging.set(true);
                        g.set_state(gtk::EventSequenceState::Claimed);
                    }
                    if let Some((x, _)) = g.start_point() {
                        imp.drag_to((x + dx) as f32);
                    }
                }
            ));
            let stop = glib::clone!(
                #[weak]
                obj,
                move || obj.release()
            );
            drag.connect_drag_end(glib::clone!(
                #[strong]
                stop,
                move |_, _, _| stop()
            ));
            drag.connect_cancel(move |_, _| stop());
            obj.add_controller(drag.clone());

            let click = gtk::GestureClick::new();
            click.connect_pressed(glib::clone!(
                #[weak]
                obj,
                move |g, n, _, _| {
                    if n == 2 {
                        let imp = obj.imp();
                        imp.reset_at.set(g.current_event_time());
                        imp.dragging.set(false);
                        imp.user_set(imp.range.get().default);
                    }
                }
            ));
            obj.add_controller(click.clone());
            click.group_with(&drag);

            let motion = gtk::EventControllerMotion::new();
            motion.connect_enter(glib::clone!(
                #[weak]
                obj,
                move |_, _, _| {
                    obj.imp().hover.set(true);
                    obj.queue_draw();
                }
            ));
            motion.connect_leave(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.imp().hover.set(false);
                    obj.queue_draw();
                }
            ));
            obj.add_controller(motion);

            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, mods| {
                    if mods
                        .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK)
                    {
                        return glib::Propagation::Proceed;
                    }
                    let imp = obj.imp();
                    let (r, v) = (imp.range.get(), imp.value.get());
                    let to = match key {
                        gdk::Key::Left | gdk::Key::Down | gdk::Key::KP_Left | gdk::Key::KP_Down => {
                            r.nudge(v, -1.0)
                        }
                        gdk::Key::Right | gdk::Key::Up | gdk::Key::KP_Right | gdk::Key::KP_Up => {
                            r.nudge(v, 1.0)
                        }
                        gdk::Key::Page_Down => r.nudge(v, -10.0),
                        gdk::Key::Page_Up => r.nudge(v, 10.0),
                        gdk::Key::Home => r.min,
                        gdk::Key::End => r.max,
                        gdk::Key::Delete | gdk::Key::BackSpace => r.default,
                        _ => return glib::Propagation::Proceed,
                    };
                    imp.user_set(to);
                    glib::Propagation::Stop
                }
            ));
            obj.add_controller(keys);
        }
    }

    fn is_touch(g: &gtk::GestureDrag) -> bool {
        g.current_event_device()
            .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen)
    }
}

glib::wrapper! {
    pub struct Slider(ObjectSubclass<imp::Slider>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Slider {
    pub fn new(label: &str, range: Range, unit: Unit) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        imp.range.set(range);
        imp.unit.set(Some(unit));
        imp.value.set(f32::NAN); // so the first value is announced
        this.update_property(&[gtk::accessible::Property::Label(label)]);
        this.set_value(range.default);
        this
    }

    /// Start the filled part at `v` (for values that go both ways).
    pub fn set_origin(&self, v: f32) {
        self.imp().origin.set(Some(v));
    }

    /// Reserve a thicker track that displays a live level.
    pub fn show_live(&self) {
        self.imp().has_live.set(true);
    }

    pub fn set_live(&self, v: Option<f32>) {
        if self.imp().live.replace(v) != v {
            self.queue_draw();
        }
    }

    pub fn set_range(&self, range: Range) {
        if self.imp().range.replace(range) != range {
            self.queue_draw();
        }
    }

    pub fn range(&self) -> Range {
        self.imp().range.get()
    }

    /// Let go, whatever the pointer is doing.
    pub fn release(&self) {
        let imp = self.imp();
        if imp.dragging.replace(false)
            && let Some(f) = &*imp.released.borrow()
        {
            f();
        }
        self.queue_draw();
    }

    pub fn is_dragging(&self) -> bool {
        self.imp().dragging.get()
    }

    /// Show a value without reporting it as a user edit.
    pub fn set_value(&self, v: f32) {
        let imp = self.imp();
        if imp.value.replace(v) == v {
            return;
        }
        let r = imp.range.get();
        let text = imp.unit.get().map(|u| u.format(v)).unwrap_or_default();
        self.update_property(&[
            gtk::accessible::Property::ValueMin(r.min.into()),
            gtk::accessible::Property::ValueMax(r.max.into()),
            gtk::accessible::Property::ValueNow(v.into()),
            gtk::accessible::Property::ValueText(&text),
        ]);
        self.queue_draw();
    }

    /// Edit on behalf of the user, as if the slider had been moved.
    pub fn user_set(&self, v: f32) {
        self.imp().user_set(self.imp().range.get().snap(v));
    }

    /// The user let go of the handle.
    pub fn connect_released(&self, f: impl Fn() + 'static) {
        self.imp().released.replace(Some(Box::new(f)));
    }

    pub fn connect_changed(&self, f: impl Fn(f32) + 'static) {
        self.imp().changed.replace(Some(Box::new(f)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn travel_and_value_are_inverse() {
        for r in [
            Range::linear(-60.0, 0.0, -20.0, 0.5),
            Range::log(20.0, 400.0, 80.0, 1.0),
        ] {
            assert_eq!(r.value(0.0), r.min);
            assert_eq!(r.value(1.0), r.max);
            for i in 0..=20 {
                let v = r.value(i as f32 / 20.0);
                assert!((r.value(r.position(v)) - v).abs() < 1e-3);
            }
        }
        let r = Range::log(100.0, 10_000.0, 1000.0, 1.0);
        assert!((r.position(1000.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn keys_always_move_and_stay_in_range() {
        let r = Range::log(20.0, 400.0, 80.0, 1.0);
        assert!(r.nudge(20.0, 1.0) > 20.0);
        assert!(r.nudge(80.0, -1.0) < 80.0);
        assert_eq!(r.nudge(400.0, 1.0), 400.0);
        let r = Range::linear(1.0, 20.0, 2.5, 0.1);
        assert!((r.nudge(2.5, 1.0) - 2.6).abs() < 1e-5);
    }
}

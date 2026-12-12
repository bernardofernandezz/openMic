//! Hand-drawn and composite widgets. They know nothing about the daemon.

pub mod chip;
pub mod eq_graph;
pub mod meter;
pub mod module_card;
pub mod param;
pub mod slider;
pub mod transfer;
pub mod wrap;

use gtk::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};
use gtk4 as gtk;
use std::cell::Cell;

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> graphene::Rect {
    graphene::Rect::new(x, y, w.max(0.0), h.max(0.0))
}

pub fn fill_rounded(s: &gtk::Snapshot, r: &graphene::Rect, radius: f32, color: &gdk::RGBA) {
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return;
    }
    s.push_rounded_clip(&gsk::RoundedRect::from_rect(
        *r,
        radius.min(r.width() / 2.0).min(r.height() / 2.0),
    ));
    s.append_color(color, r);
    s.pop();
}

pub fn circle(s: &gtk::Snapshot, x: f32, y: f32, radius: f32, color: &gdk::RGBA) {
    fill_rounded(
        s,
        &rect(x - radius, y - radius, radius * 2.0, radius * 2.0),
        radius,
        color,
    );
}

pub fn ring(s: &gtk::Snapshot, x: f32, y: f32, radius: f32, width: f32, color: &gdk::RGBA) {
    let r = gsk::RoundedRect::from_rect(
        rect(x - radius, y - radius, radius * 2.0, radius * 2.0),
        radius,
    );
    s.append_border(&r, &[width; 4], &[*color; 4]);
}

pub fn stroke(width: f32) -> gsk::Stroke {
    let s = gsk::Stroke::new(width);
    s.set_line_cap(gsk::LineCap::Round);
    s.set_line_join(gsk::LineJoin::Round);
    s
}

/// A small label with tabular figures.
pub fn text_layout(w: &impl IsA<gtk::Widget>, text: &str, px: f64, bold: bool) -> pango::Layout {
    let layout = w.create_pango_layout(Some(text));
    let mut font = layout.context().font_description().unwrap_or_default();
    font.set_absolute_size(px * f64::from(pango::SCALE));
    font.set_weight(if bold {
        pango::Weight::Semibold
    } else {
        pango::Weight::Normal
    });
    layout.set_font_description(Some(&font));
    let attrs = pango::AttrList::new();
    attrs.insert(pango::AttrFontFeatures::new("tnum=1"));
    layout.set_attributes(Some(&attrs));
    layout
}

/// Draw `layout` with the point `(ax, ay)` of its box (0..1) placed at `x, y`.
pub fn put_text(
    s: &gtk::Snapshot,
    layout: &pango::Layout,
    x: f32,
    y: f32,
    ax: f32,
    ay: f32,
    color: &gdk::RGBA,
) {
    let (w, h) = layout.pixel_size();
    s.save();
    s.translate(&graphene::Point::new(
        (x - w as f32 * ax).round(),
        (y - h as f32 * ay).round(),
    ));
    s.append_layout(layout, color);
    s.restore();
}

/// Frame-clock animation that stops by itself once there is nothing to move.
#[derive(Default)]
pub struct Animation {
    running: Cell<bool>,
    last: Cell<i64>,
}

/// Shortest time between frames, in microseconds: faster displays gain
/// nothing from redrawing more often than this.
pub const SMOOTH: i64 = 12_000;
/// For large pictures of slow things.
pub const CALM: i64 = 28_000;

impl Animation {
    /// Call `step(widget, seconds since last frame)` until it returns false.
    pub fn start<W: IsA<gtk::Widget>>(
        &self,
        widget: &W,
        min_frame: i64,
        of: fn(&W) -> &Animation,
        step: fn(&W, f32) -> bool,
    ) {
        if self.running.replace(true) {
            return;
        }
        self.last.set(0);
        widget.add_tick_callback(move |w, clock| {
            let this = of(w);
            let now = clock.frame_time();
            let elapsed = now - this.last.get();
            if elapsed < min_frame {
                return glib::ControlFlow::Continue;
            }
            this.last.set(now);
            // First frame, or the window was hidden: do not jump.
            let dt = (elapsed as f32 / 1e6).min(0.05);
            if step(w, dt) {
                glib::ControlFlow::Continue
            } else {
                this.running.set(false);
                glib::ControlFlow::Break
            }
        });
    }
}

/// Share of the remaining distance to cover in `dt` for a time constant.
pub fn approach(dt: f32, seconds: f32) -> f32 {
    1.0 - (-dt / seconds).exp()
}

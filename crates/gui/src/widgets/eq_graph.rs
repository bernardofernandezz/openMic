//! The interactive equaliser: live spectra, response curve and one draggable
//! handle per band. Curves come from `openmic_core`, so what is drawn is what
//! is heard.

use super::{
    Animation, CALM, approach, circle, fill_rounded, put_text, rect, ring, stroke, text_layout,
};
use crate::format;
use crate::theme::{is_dark, palette};
use gtk::graphene;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, gsk};
use gtk4 as gtk;
use openmic_core::dsp::eq::{band_response_db, response_db};
use openmic_core::dsp::spectrum::{BINS, Spectrum};
use openmic_core::params::{ChainParams, EQ_BANDS, EQ_GAIN_RANGE, EqBand, FREQ_MAX, FREQ_MIN};
use openmic_core::presets::default_band;
use openmic_core::protocol::Spectra;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

/// Room for the frequency labels, under the plot.
pub const AXIS: f32 = 22.0;
/// Height of the plot for its width: wide windows get a taller graph, so the
/// curves never look flattened, but never so tall that the band editor under
/// it leaves the first screen of the default 1120x800 window.
const PLOT_MIN: i32 = 216;
const PLOT_MAX: i32 = 280;
const PLOT_RATIO: f32 = 0.21;
const HANDLE: f32 = 11.0;
const HANDLE_SMALL: f32 = 9.0;
/// Below this inner width handles and their numbers get smaller.
const SMALL_W: f32 = 520.0;
/// Pixels around a handle that still count as touching it.
const REACH: f32 = 17.0;
/// Room for handles at the edges of the plot.
const PAD_X: f32 = 14.0;
const PAD_TOP: f32 = 16.0;
const PAD_BOTTOM: f32 = 16.0;
const SPECTRUM_FLOOR: f32 = -96.0;
/// The spectra live in the lower part of the plot, under the curve: 0 dBFS
/// sits this far down from the top.
const SPECTRUM_TOP: f32 = 0.40;
const CURVE_POINTS: usize = 240;
/// Where the high-pass bends the response away from the equaliser's own,
/// in dB: the equaliser alone shows there as a separate, dashed line.
const HIGHPASS_SHOWS: f32 = 0.25;
/// Every decade line of the grid, and the labels a wide graph shows.
const FREQ_LABELS: [(f32, &str); 10] = [
    (20.0, "20"),
    (50.0, "50"),
    (100.0, "100"),
    (200.0, "200"),
    (500.0, "500"),
    (1000.0, "1k"),
    (2000.0, "2k"),
    (5000.0, "5k"),
    (10_000.0, "10k"),
    (20_000.0, "20k"),
];
const FREQ_LABELS_MID: [(f32, &str); 6] = [
    (20.0, "20"),
    (100.0, "100"),
    (500.0, "500"),
    (1000.0, "1k"),
    (5000.0, "5k"),
    (20_000.0, "20k"),
];
const FREQ_LABELS_FEW: [(f32, &str); 3] = [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")];
/// Lines of the gain grid; only the inner ones are labelled.
const DB_LINES: [f32; 7] = [-18.0, -12.0, -6.0, 0.0, 6.0, 12.0, 18.0];
const DB_LABELLED: f32 = 12.0;
/// The wheel acts on a handle only after the pointer rested on it this long:
/// scrolling the page must not change a band that happens to pass by.
const SCROLL_GUARD: Duration = Duration::from_millis(350);
const Q_MIN: f32 = 0.1;
const Q_MAX: f32 = 12.0;

/// Natural height of the whole widget, plot and axis, for a width.
fn height_for(width: i32) -> i32 {
    let plot = (width as f32 * PLOT_RATIO).round() as i32;
    plot.clamp(PLOT_MIN, PLOT_MAX) + AXIS as i32
}

/// Pixels <-> units. The plot is the rectangle above the axis strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Map {
    w: f32,
    h: f32,
}

impl Map {
    fn plot_h(self) -> f32 {
        (self.h - AXIS).max(1.0)
    }

    fn inner_w(self) -> f32 {
        (self.w - 2.0 * PAD_X).max(1.0)
    }

    fn inner_h(self) -> f32 {
        (self.plot_h() - PAD_TOP - PAD_BOTTOM).max(1.0)
    }

    fn x(self, hz: f32) -> f32 {
        PAD_X + self.inner_w() * (hz / FREQ_MIN).ln() / (FREQ_MAX / FREQ_MIN).ln()
    }

    fn hz(self, x: f32) -> f32 {
        let p = ((x - PAD_X) / self.inner_w()).clamp(0.0, 1.0);
        FREQ_MIN * (FREQ_MAX / FREQ_MIN).powf(p)
    }

    fn y(self, db: f32) -> f32 {
        PAD_TOP + self.inner_h() * (0.5 - db / (2.0 * EQ_GAIN_RANGE))
    }

    fn db(self, y: f32) -> f32 {
        ((0.5 - (y - PAD_TOP) / self.inner_h()) * 2.0 * EQ_GAIN_RANGE)
            .clamp(-EQ_GAIN_RANGE, EQ_GAIN_RANGE)
    }

    /// The spectra have their own dB scale, in the lower part of the plot.
    fn level_y(self, db: f32) -> f32 {
        let bottom = self.plot_h();
        let share = ((db - SPECTRUM_FLOOR) / -SPECTRUM_FLOOR).clamp(0.0, 1.0);
        bottom - bottom * (1.0 - SPECTRUM_TOP) * share
    }

    fn small(self) -> bool {
        self.inner_w() < SMALL_W
    }

    fn handle(self) -> f32 {
        if self.small() { HANDLE_SMALL } else { HANDLE }
    }

    fn handle_font(self) -> f64 {
        if self.small() { 10.0 } else { 11.0 }
    }

    /// As many frequency labels as fit without touching.
    fn freq_labels(self) -> &'static [(f32, &'static str)] {
        let w = self.inner_w();
        if w >= 560.0 {
            &FREQ_LABELS
        } else if w >= 420.0 {
            &FREQ_LABELS_MID
        } else {
            &FREQ_LABELS_FEW
        }
    }
}

/// Three significant figures: finer than anybody hears, and tidy to read.
pub fn round_hz(hz: f32) -> f32 {
    let step = if hz < 100.0 {
        1.0
    } else if hz < 1000.0 {
        5.0
    } else if hz < 10_000.0 {
        10.0
    } else {
        100.0
    };
    ((hz / step).round() * step).clamp(FREQ_MIN, FREQ_MAX)
}

pub fn round_db(db: f32) -> f32 {
    ((db * 10.0).round() / 10.0).clamp(-EQ_GAIN_RANGE, EQ_GAIN_RANGE)
}

pub fn round_q(q: f32) -> f32 {
    ((q * 100.0).round() / 100.0).clamp(Q_MIN, Q_MAX)
}

/// Pixels the pointer has to travel before it counts as moved: GTK repeats
/// the last position after redraws and relayouts, with a still hand.
const STILL: f32 = 2.0;

/// Whether the pointer really moved since `prev`, its last known position.
fn moved(prev: Option<(f32, f32)>, now: (f32, f32)) -> bool {
    prev.is_none_or(|(x, y)| (now.0 - x).abs() + (now.1 - y).abs() > STILL)
}

fn handle_db(b: &EqBand) -> f32 {
    if b.kind.uses_gain() { b.gain_db } else { 0.0 }
}

fn describe(i: usize, b: &EqBand) -> String {
    let mut s = format!(
        "Banda {}, {}, {}",
        i + 1,
        format::band_kind(b.kind),
        format::hz(b.freq_hz)
    );
    if b.kind.uses_gain() {
        s += &format!(", {}", format::signed_db(b.gain_db));
    }
    if !b.enabled {
        s += ", desligada";
    }
    s
}

mod imp {
    use super::*;

    /// Size, dark theme and font: what the grid depends on.
    type GridKey = (Map, bool, u32);
    type OnEdit = Box<dyn Fn(usize, EqBand)>;
    type OnSelect = Box<dyn Fn(usize)>;
    type OnMenu = Box<dyn Fn(usize, f64, f64)>;

    pub struct EqGraph {
        pub chain: Cell<ChainParams>,
        /// Processing as a whole is running.
        pub active: Cell<bool>,
        pub selected: Cell<usize>,
        pub hover: Cell<Option<usize>>,
        /// When the pointer came to the handle, or the page last scrolled.
        pub hover_since: Cell<Option<Instant>>,
        /// Band being dragged and where inside the handle it was grabbed.
        pub drag: Cell<Option<(usize, f32, f32)>>,
        /// What the daemon last reported, even for the band being held.
        pub latest: Cell<(ChainParams, bool)>,
        /// Time of the press that was a double click: it must not also drag.
        pub reset_at: Cell<u32>,
        /// The last thing done was with the keyboard: the selected band shows
        /// its halo and values while the graph has focus.
        pub keyboard: Cell<bool>,
        /// Where the pointer last was over the graph, to tell a real move
        /// from a repeated position.
        pub pointer: Cell<Option<(f32, f32)>>,
        /// The selected band's width is being changed: its values lead with it.
        pub q_mode: Cell<bool>,
        /// The equaliser alone, which the handles shape.
        pub eq_curve: RefCell<Vec<f32>>,
        /// With the high-pass filter too: what is really heard.
        pub full_curve: RefCell<Vec<f32>>,
        pub band_curve: RefCell<Vec<f32>>,
        pub freqs: Vec<f32>,
        pub bins: Vec<f32>,
        pub target: RefCell<Option<Spectra>>,
        pub shown: RefCell<Spectra>,
        pub animation: Animation,
        /// The grid never moves, and its labels are the slowest part to draw.
        pub grid: RefCell<Option<(GridKey, gsk::RenderNode)>>,
        pub on_edit: RefCell<Option<OnEdit>>,
        pub on_select: RefCell<Option<OnSelect>>,
        pub on_menu: RefCell<Option<OnMenu>>,
    }

    impl Default for EqGraph {
        fn default() -> Self {
            let silence = || vec![SPECTRUM_FLOOR; BINS];
            let ratio = FREQ_MAX / FREQ_MIN;
            Self {
                chain: Cell::default(),
                active: Cell::new(true),
                selected: Cell::default(),
                hover: Cell::default(),
                hover_since: Cell::default(),
                drag: Cell::default(),
                latest: Cell::default(),
                reset_at: Cell::default(),
                keyboard: Cell::default(),
                pointer: Cell::default(),
                q_mode: Cell::default(),
                eq_curve: RefCell::default(),
                full_curve: RefCell::default(),
                band_curve: RefCell::default(),
                freqs: (0..CURVE_POINTS)
                    .map(|i| FREQ_MIN * ratio.powf(i as f32 / (CURVE_POINTS - 1) as f32))
                    .collect(),
                bins: Spectrum::frequencies(),
                target: RefCell::default(),
                shown: RefCell::new(Spectra {
                    input: silence(),
                    output: silence(),
                }),
                animation: Animation::default(),
                grid: RefCell::default(),
                on_edit: RefCell::default(),
                on_select: RefCell::default(),
                on_menu: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EqGraph {
        const NAME: &'static str = "OpenMicEqGraph";
        type Type = super::EqGraph;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("openmic-eq");
            klass.set_accessible_role(gtk::AccessibleRole::Slider);
        }
    }

    impl ObjectImpl for EqGraph {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_focus_on_click(true);
            obj.set_hexpand(true);
            self.refresh_curves();
            self.controllers();
        }
    }

    impl WidgetImpl for EqGraph {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, o: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if o == gtk::Orientation::Horizontal {
                (320, 900, -1, -1)
            } else {
                let h = height_for(for_size.max(0));
                (h, h, -1, -1)
            }
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            self.obj().queue_draw();
        }

        /// One stop in the Tab chain: the keys pick the band inside.
        fn focus(&self, _: gtk::DirectionType) -> bool {
            let obj = self.obj();
            if obj.has_focus() {
                return false;
            }
            let taken = obj.grab_focus();
            if taken {
                self.keyboard.set(true);
                obj.queue_draw();
            }
            taken
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let m = self.map();
            let p = palette();
            let frame = gsk::RoundedRect::from_rect(rect(0.0, 0.0, m.w, m.h), 10.0);
            s.push_rounded_clip(&frame);
            s.append_color(&p.well.rgba(), &rect(0.0, 0.0, m.w, m.h));
            self.append_grid(s, m);
            // Nothing drawn in the plot may cross the frequency labels.
            s.push_clip(&rect(0.0, 0.0, m.w, m.plot_h()));
            self.shade_highpass(s, m);
            self.draw_spectra(s, m);
            self.draw_curves(s, m);
            self.label_gains(s, m);
            self.label_highpass(s, m);
            s.pop();
            self.draw_handles(s, m);
            s.pop();
            s.append_border(&frame, &[1.0; 4], &[p.line.rgba(); 4]);
            if obj.has_focus() && self.keyboard.get() {
                s.append_border(&frame, &[2.0; 4], &[p.accent.alpha(0.7); 4]);
            }
        }
    }

    impl EqGraph {
        fn map(&self) -> Map {
            Map {
                w: self.obj().width() as f32,
                h: self.obj().height() as f32,
            }
        }

        pub fn band(&self, i: usize) -> EqBand {
            self.chain.get().eq.bands[i.min(EQ_BANDS - 1)]
        }

        /// The band whose halo and values show: held, picked by keyboard, or
        /// under the pointer.
        fn focus_band(&self) -> Option<usize> {
            let typed = self.obj().has_focus() && self.keyboard.get();
            self.drag
                .get()
                .map(|d| d.0)
                .or(typed.then(|| self.selected.get()))
                .or(self.hover.get())
        }

        // -------------------------------------------------------- drawing

        fn append_grid(&self, s: &gtk::Snapshot, m: Map) {
            let key = (m, is_dark(), self.obj().pango_context().serial());
            let mut grid = self.grid.borrow_mut();
            if grid.as_ref().is_none_or(|g| g.0 != key) {
                let fresh = gtk::Snapshot::new();
                self.draw_grid(&fresh, m);
                *grid = fresh.to_node().map(|n| (key, n));
            }
            if let Some((_, node)) = &*grid {
                s.append_node(node);
            }
        }

        fn draw_grid(&self, s: &gtk::Snapshot, m: Map) {
            let p = palette();
            let obj = self.obj();
            let plot_h = m.plot_h();
            for (hz, _) in FREQ_LABELS {
                if hz > FREQ_MIN && hz < FREQ_MAX {
                    s.append_color(&p.line.rgba(), &rect(m.x(hz).round(), 0.0, 1.0, plot_h));
                }
            }
            for db in DB_LINES {
                let y = m.y(db).round();
                let color = if db == 0.0 { p.line_strong } else { p.line };
                s.append_color(&color.rgba(), &rect(0.0, y, m.w, 1.0));
            }
            // The axis: a strip of its own under the plot.
            s.append_color(&p.surface.rgba(), &rect(0.0, plot_h, m.w, AXIS));
            s.append_color(&p.line.rgba(), &rect(0.0, plot_h, m.w, 1.0));
            for (hz, label) in m.freq_labels() {
                let text = text_layout(&*obj, label, 10.0, false);
                put_text(
                    s,
                    &text,
                    m.x(*hz).round(),
                    plot_h + 1.0 + (AXIS - 1.0) / 2.0,
                    0.5,
                    0.5,
                    &p.muted.rgba(),
                );
            }
        }

        /// The gain labels go over the curves, on a patch of the well colour,
        /// so that no line (the dashed high-pass one included) runs through them.
        fn label_gains(&self, s: &gtk::Snapshot, m: Map) {
            let p = palette();
            let obj = self.obj();
            for db in DB_LINES {
                if db.abs() > DB_LABELLED {
                    continue;
                }
                let label = if db == 0.0 {
                    "0 dB".to_owned()
                } else {
                    format::signed_db(db).replace(",0 dB", "")
                };
                let text = text_layout(&*obj, &label, 10.0, false);
                let (w, h) = text.pixel_size();
                let y = m.y(db).round();
                s.append_color(
                    &p.well.alpha(0.85),
                    &rect(6.0, y - 1.0 - h as f32, w as f32 + 4.0, h as f32),
                );
                put_text(s, &text, 8.0, y - 1.0, 0.0, 1.0, &p.muted.rgba());
            }
        }

        /// What the high-pass filter takes away, so that its slope is not
        /// mistaken for the first band.
        fn shade_highpass(&self, s: &gtk::Snapshot, m: Map) {
            let hp = self.chain.get().highpass;
            if !hp.enabled {
                return;
            }
            let p = palette();
            let x = m.x(hp.freq_hz).round();
            s.append_color(&p.muted.alpha(0.08), &rect(0.0, 0.0, x, m.plot_h()));
            s.append_color(&p.line.rgba(), &rect(x, 0.0, 1.0, m.plot_h()));
        }

        fn label_highpass(&self, s: &gtk::Snapshot, m: Map) {
            let hp = self.chain.get().highpass;
            if !hp.enabled {
                return;
            }
            let p = palette();
            let x = m.x(hp.freq_hz).round();
            let text = text_layout(
                &*self.obj(),
                &format!("Filtro {}", format::hz(hp.freq_hz)),
                10.0,
                false,
            );
            let width = text.pixel_size().0 as f32;
            // Inside the shaded part when it fits, beside it otherwise.
            if width + 12.0 <= x {
                put_text(s, &text, x - 6.0, 5.0, 1.0, 0.0, &p.muted.rgba());
            } else {
                put_text(s, &text, x + 6.0, 5.0, 0.0, 0.0, &p.muted.rgba());
            }
        }

        /// Neutral, under the curve: the output as a soft grey area, the
        /// input as an outline, so their difference shows as a gap.
        fn draw_spectra(&self, s: &gtk::Snapshot, m: Map) {
            let p = palette();
            let shown = self.shown.borrow();
            let silent = |levels: &[f32]| levels.iter().all(|l| *l <= SPECTRUM_FLOOR + 1.0);
            let points = |levels: &[f32]| -> Vec<(f32, f32)> {
                self.bins
                    .iter()
                    .zip(levels)
                    .map(|(f, l)| (m.x(*f), m.level_y(*l)))
                    .collect()
            };
            let outline = |levels: &[f32]| {
                let b = gsk::PathBuilder::new();
                smooth(&points(levels), &b);
                b
            };
            let output = (!silent(&shown.output)).then(|| outline(&shown.output).to_path());
            if output.is_some() {
                let area = outline(&shown.output);
                area.line_to(m.w - PAD_X, m.plot_h());
                area.line_to(PAD_X, m.plot_h());
                area.close();
                let (top, floor) = (m.level_y(0.0), m.plot_h());
                s.push_fill(&area.to_path(), gsk::FillRule::Winding);
                s.append_linear_gradient(
                    &rect(0.0, 0.0, m.w, floor),
                    &graphene::Point::new(0.0, top),
                    &graphene::Point::new(0.0, floor),
                    &[
                        gsk::ColorStop::new(0.0, p.text.alpha(0.16)),
                        gsk::ColorStop::new(1.0, p.text.alpha(0.02)),
                    ],
                );
                s.pop();
            }
            if !silent(&shown.input) {
                s.append_stroke(
                    &outline(&shown.input).to_path(),
                    &gsk::Stroke::new(1.0),
                    &p.muted.alpha(0.35),
                );
            }
            if let Some(path) = output {
                s.append_stroke(&path, &gsk::Stroke::new(1.0), &p.text.alpha(0.30));
            }
        }

        fn draw_curves(&self, s: &gtk::Snapshot, m: Map) {
            let p = palette();
            let chain = self.chain.get();
            let on = self.active.get() && self.obj().is_sensitive();
            let point = |f: f32, db: f32| {
                // Steep filters leave the picture instead of piling up at its edge.
                (m.x(f), m.y(db).clamp(-20.0, m.plot_h() + 20.0))
            };
            let path = |levels: &[f32]| {
                let b = gsk::PathBuilder::new();
                for (i, (f, db)) in self.freqs.iter().zip(levels).enumerate() {
                    let (x, y) = point(*f, *db);
                    if i == 0 {
                        b.move_to(x, y)
                    } else {
                        b.line_to(x, y)
                    }
                }
                b
            };
            let band = self.band_curve.borrow();
            if on && chain.eq.enabled && self.band(self.selected.get()).enabled && !band.is_empty()
            {
                let area = path(&band);
                area.line_to(m.w - PAD_X, m.y(0.0));
                area.line_to(PAD_X, m.y(0.0));
                area.close();
                s.append_fill(
                    &area.to_path(),
                    gsk::FillRule::Winding,
                    &p.curve.alpha(0.10),
                );
                // Its edge only where it does something.
                let zero = vec![0.0; band.len()];
                if let Some(edge) = runs(&self.freqs, &zero, &band, 0.05, point) {
                    s.append_stroke(&edge, &dashed(1.0), &p.curve.alpha(0.5));
                }
            }

            // Where the high-pass bends the sound away from the equaliser,
            // the equaliser alone goes on as a thin dashed line, so that the
            // first handles stay on a line of their own.
            let eq = self.eq_curve.borrow();
            let full = self.full_curve.borrow();
            if let Some(apart) = runs(&self.freqs, &full, &eq, HIGHPASS_SHOWS, point) {
                s.append_stroke(&apart, &dashed(1.5), &p.muted.alpha(0.7));
            }

            // The bold line is what is heard: the high-pass included.
            let line = path(&full).to_path();
            // A dark edge keeps the curve readable over the spectra.
            s.append_stroke(&line, &stroke(6.0), &p.well.alpha(0.6));
            let color = if on { p.curve } else { p.muted };
            s.append_stroke(&line, &stroke(2.5), &color.rgba());
        }

        fn draw_handles(&self, s: &gtk::Snapshot, m: Map) {
            let p = palette();
            let obj = self.obj();
            let chain = self.chain.get();
            let eq_on = chain.eq.enabled && self.active.get() && obj.is_sensitive();
            let selected = self.selected.get();
            let r = m.handle();
            // The selected one last, so it is never covered.
            let order = (0..EQ_BANDS).filter(|i| *i != selected).chain([selected]);
            for i in order {
                let b = chain.eq.bands[i];
                let (x, y) = (m.x(b.freq_hz), m.y(handle_db(&b)));
                let on = eq_on && b.enabled;
                if self.focus_band() == Some(i) {
                    circle(s, x, y, r + 4.0, &p.curve.alpha(0.28));
                }
                let (fill, edge, ink) = match (i == selected, on) {
                    (true, true) => (p.fill, p.fill, p.on_fill),
                    (true, false) => (p.muted, p.muted, p.well),
                    (false, true) => (p.surface, p.curve, p.text),
                    (false, false) => (p.surface, p.line_strong, p.muted),
                };
                circle(s, x, y, r + 2.0, &p.well.rgba());
                circle(s, x, y, r, &fill.rgba());
                ring(s, x, y, r, 1.5, &edge.rgba());
                let label = text_layout(&*obj, &(i + 1).to_string(), m.handle_font(), true);
                put_text(s, &label, x, y, 0.5, 0.5, &ink.rgba());
            }
            if let Some(i) = self.focus_band().filter(|_| obj.is_sensitive()) {
                self.draw_bubble(s, m, i);
            }
        }

        fn draw_bubble(&self, s: &gtk::Snapshot, m: Map, i: usize) {
            let p = palette();
            let b = self.band(i);
            let mut parts = vec![format::hz(b.freq_hz)];
            if b.kind.uses_gain() {
                parts.push(format::signed_db(b.gain_db));
            }
            // The value being changed comes first.
            if self.q_mode.get() && i == self.selected.get() {
                parts.insert(0, format!("Largura {}", format::q(b.q)));
            } else {
                parts.push(format!("Q {}", format::q(b.q)));
            }
            let layout = text_layout(&*self.obj(), &parts.join("   "), 12.0, false);
            let (tw, th) = layout.pixel_size();
            let (w, h) = (tw as f32 + 20.0, th as f32 + 10.0);
            let (x, y) = (m.x(b.freq_hz), m.y(handle_db(&b)));
            let reach = m.handle() + 10.0;
            let left = (x - w / 2.0).clamp(6.0, (m.w - w - 6.0).max(6.0));
            let above = y - reach - h;
            let top = if above >= 4.0 { above } else { y + reach };
            let r = rect(left, top, w, h);
            fill_rounded(s, &r, 7.0, &p.surface.rgba());
            s.append_border(
                &gsk::RoundedRect::from_rect(r, 7.0),
                &[1.0; 4],
                &[p.line_strong.rgba(); 4],
            );
            put_text(
                s,
                &layout,
                left + w / 2.0,
                top + h / 2.0,
                0.5,
                0.5,
                &p.text.rgba(),
            );
        }

        // --------------------------------------------------------- editing

        pub fn refresh_curves(&self) {
            let chain = self.chain.get();
            let mut eq_only = chain;
            eq_only.highpass.enabled = false;
            self.eq_curve.replace(response_db(&eq_only, &self.freqs));
            self.full_curve.replace(response_db(&chain, &self.freqs));
            self.band_curve.replace(band_response_db(
                &self.band(self.selected.get()),
                &self.freqs,
            ));
            self.obj().queue_draw();
        }

        pub fn announce(&self) {
            let i = self.selected.get();
            let b = self.band(i);
            self.obj().update_property(&[
                gtk::accessible::Property::ValueMin((-EQ_GAIN_RANGE).into()),
                gtk::accessible::Property::ValueMax(EQ_GAIN_RANGE.into()),
                gtk::accessible::Property::ValueNow(handle_db(&b).into()),
                gtk::accessible::Property::ValueText(&describe(i, &b)),
            ]);
        }

        pub fn select(&self, i: usize) {
            if self.selected.replace(i) == i {
                return;
            }
            self.refresh_curves();
            self.announce();
            if let Some(f) = &*self.on_select.borrow() {
                f(i);
            }
        }

        fn edit(&self, i: usize, b: EqBand) {
            if b == self.band(i) {
                return;
            }
            let mut chain = self.chain.get();
            chain.eq.bands[i] = b;
            self.chain.set(chain);
            self.refresh_curves();
            self.announce();
            if let Some(f) = &*self.on_edit.borrow() {
                f(i, b);
            }
        }

        fn hit(&self, x: f32, y: f32) -> Option<usize> {
            let m = self.map();
            let chain = self.chain.get();
            let selected = self.selected.get();
            let distance = |i: usize| {
                let b = chain.eq.bands[i];
                let d = (m.x(b.freq_hz) - x).hypot(m.y(handle_db(&b)) - y);
                // Handles on top of each other: prefer the one already picked.
                if i == selected { d - 4.0 } else { d }
            };
            (0..EQ_BANDS)
                .map(|i| (i, distance(i)))
                .filter(|(_, d)| *d <= REACH)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        }

        fn set_hover(&self, to: Option<usize>) {
            if self.hover.replace(to) != to {
                self.hover_since.set(Some(Instant::now()));
                self.q_mode.set(false);
                self.obj().set_cursor_from_name(to.map(|_| "grab"));
                self.obj().queue_draw();
            }
        }

        fn drag_to(&self, x: f32, y: f32) {
            let Some((i, dx, dy)) = self.drag.get() else {
                return;
            };
            let m = self.map();
            let mut b = self.band(i);
            b.freq_hz = round_hz(m.hz(x - dx));
            if b.kind.uses_gain() {
                let db = round_db(m.db(y - dy));
                // Flat is a place people want to come back to.
                b.gain_db = if db.abs() < 0.25 { 0.0 } else { db };
            }
            self.edit(i, b);
        }

        /// A band picked by number or by its neighbour.
        fn band_key(&self, key: gdk::Key) -> Option<usize> {
            let i = self.selected.get();
            match key {
                gdk::Key::bracketleft => Some((i + EQ_BANDS - 1) % EQ_BANDS),
                gdk::Key::bracketright => Some((i + 1) % EQ_BANDS),
                _ => key
                    .to_unicode()
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as usize)
                    .filter(|d| (1..=EQ_BANDS).contains(d))
                    .map(|d| d - 1),
            }
        }

        fn key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return false;
            }
            if let Some(n) = self.band_key(key) {
                self.keyboard.set(true);
                self.q_mode.set(false);
                self.select(n);
                self.obj().queue_draw();
                return true;
            }
            let i = self.selected.get();
            let fine = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let mut b = self.band(i);
            let mut sweep = |up: bool| {
                let ratio = 2f32.powf(if fine { 1.0 / 48.0 } else { 1.0 / 12.0 });
                let to = round_hz(if up {
                    b.freq_hz * ratio
                } else {
                    b.freq_hz / ratio
                });
                b.freq_hz = if to == b.freq_hz {
                    to + if up { 1.0 } else { -1.0 }
                } else {
                    to
                };
                b.freq_hz = b.freq_hz.clamp(FREQ_MIN, FREQ_MAX);
            };
            let gain = if fine { 0.1 } else { 0.5 };
            let mut width = false;
            match key {
                gdk::Key::Left | gdk::Key::KP_Left => sweep(false),
                gdk::Key::Right | gdk::Key::KP_Right => sweep(true),
                gdk::Key::Up | gdk::Key::KP_Up if b.kind.uses_gain() => {
                    b.gain_db = round_db(b.gain_db + gain)
                }
                gdk::Key::Down | gdk::Key::KP_Down if b.kind.uses_gain() => {
                    b.gain_db = round_db(b.gain_db - gain)
                }
                gdk::Key::Up | gdk::Key::Down | gdk::Key::KP_Up | gdk::Key::KP_Down => {}
                gdk::Key::Page_Up => {
                    b.q = round_q(b.q * 1.12);
                    width = true;
                }
                gdk::Key::Page_Down => {
                    b.q = round_q(b.q / 1.12);
                    width = true;
                }
                gdk::Key::Delete | gdk::Key::BackSpace => b = default_band(i),
                gdk::Key::space => b.enabled = !b.enabled,
                gdk::Key::Menu => {
                    let m = self.map();
                    self.open_menu(i, m.x(b.freq_hz), m.y(handle_db(&b)));
                }
                _ => return false,
            }
            self.keyboard.set(true);
            self.q_mode.set(width);
            self.obj().queue_draw();
            self.edit(i, b);
            true
        }

        fn open_menu(&self, i: usize, x: f32, y: f32) {
            self.select(i);
            if let Some(f) = &*self.on_menu.borrow() {
                f(i, x.into(), y.into());
            }
        }

        fn controllers(&self) {
            let obj = self.obj();

            let drag = gtk::GestureDrag::new();
            drag.connect_drag_begin(glib::clone!(
                #[weak]
                obj,
                move |g, x, y| {
                    let imp = obj.imp();
                    obj.grab_focus();
                    imp.q_mode.set(false);
                    let (x, y) = (x as f32, y as f32);
                    let Some(i) = imp.hit(x, y) else { return };
                    g.set_state(gtk::EventSequenceState::Claimed);
                    imp.select(i);
                    if imp.reset_at.get() != 0 && imp.reset_at.get() == g.current_event_time() {
                        return;
                    }
                    let (m, b) = (imp.map(), imp.band(i));
                    imp.drag
                        .set(Some((i, x - m.x(b.freq_hz), y - m.y(handle_db(&b)))));
                    obj.set_cursor_from_name(Some("grabbing"));
                    obj.queue_draw();
                }
            ));
            drag.connect_drag_update(glib::clone!(
                #[weak]
                obj,
                move |g, dx, dy| {
                    // A still hand must not nudge the band by rounding.
                    if (dx != 0.0 || dy != 0.0)
                        && let Some((x, y)) = g.start_point()
                    {
                        obj.imp().drag_to((x + dx) as f32, (y + dy) as f32);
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

            let click = gtk::GestureClick::builder().button(0).build();
            click.connect_pressed(glib::clone!(
                #[weak]
                obj,
                move |g, n, x, y| {
                    let imp = obj.imp();
                    let Some(i) = imp.hit(x as f32, y as f32) else {
                        return;
                    };
                    if g.current_button() == gdk::BUTTON_SECONDARY {
                        g.set_state(gtk::EventSequenceState::Claimed);
                        imp.open_menu(i, x as f32, y as f32);
                    } else if n == 2 && g.current_button() == gdk::BUTTON_PRIMARY {
                        imp.drag.set(None);
                        imp.reset_at.set(g.current_event_time());
                        imp.edit(i, default_band(i));
                    }
                }
            ));
            obj.add_controller(click.clone());
            // Or a drag, which starts with every press, would cancel the click.
            click.group_with(&drag);

            let motion = gtk::EventControllerMotion::new();
            motion.connect_motion(glib::clone!(
                #[weak]
                obj,
                move |c, x, y| {
                    let imp = obj.imp();
                    // Emulated from touch, or the same spot repeated after a
                    // redraw: the keys stay in charge of what shows.
                    if c.current_event().is_some_and(|e| e.is_pointer_emulated()) {
                        return;
                    }
                    let now = (x as f32, y as f32);
                    if !moved(imp.pointer.replace(Some(now)), now) {
                        return;
                    }
                    if imp.keyboard.replace(false) {
                        obj.queue_draw();
                    }
                    if imp.drag.get().is_none() {
                        imp.set_hover(imp.hit(now.0, now.1));
                    }
                }
            ));
            motion.connect_leave(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    let imp = obj.imp();
                    imp.pointer.set(None);
                    imp.set_hover(None);
                }
            ));
            obj.add_controller(motion);

            // Only on the selected handle: elsewhere the wheel scrolls the page.
            let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            scroll.connect_scroll(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, _, dy| {
                    let imp = obj.imp();
                    let selected = imp.selected.get();
                    let Some(i) = imp.hover.get().filter(|i| *i == selected) else {
                        return glib::Propagation::Proceed;
                    };
                    if imp
                        .hover_since
                        .get()
                        .is_some_and(|t| t.elapsed() < SCROLL_GUARD)
                    {
                        imp.hover_since.set(Some(Instant::now()));
                        return glib::Propagation::Proceed;
                    }
                    let mut b = imp.band(i);
                    b.q = round_q(b.q * 1.12f32.powf(-dy as f32));
                    imp.q_mode.set(true);
                    obj.queue_draw();
                    imp.edit(i, b);
                    glib::Propagation::Stop
                }
            ));
            obj.add_controller(scroll);

            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, mods| {
                    if obj.imp().key(key, mods) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
            ));
            obj.add_controller(keys);
        }

        /// Returns whether the picture is still changing.
        pub fn advance(&self, dt: f32) -> bool {
            let target = self.target.borrow();
            let mut shown = self.shown.borrow_mut();
            let mut moving = false;
            let k = approach(dt, if target.is_some() { 0.045 } else { 0.15 });
            let Spectra { input, output } = &mut *shown;
            for (now, want) in [
                (input, target.as_ref().map(|t| &t.input)),
                (output, target.as_ref().map(|t| &t.output)),
            ] {
                for (i, v) in now.iter_mut().enumerate() {
                    let to = want
                        .and_then(|w| w.get(i))
                        .map_or(SPECTRUM_FLOOR, |x| x.max(SPECTRUM_FLOOR));
                    let d = to - *v;
                    if d.abs() < 0.1 {
                        *v = to;
                    } else {
                        *v += d * k;
                        moving = true;
                    }
                }
            }
            moving
        }
    }

    /// The stretches of `other` that stray more than `apart` from `base`,
    /// each branching off `base` where it starts.
    fn runs(
        freqs: &[f32],
        base: &[f32],
        other: &[f32],
        apart: f32,
        point: impl Fn(f32, f32) -> (f32, f32),
    ) -> Option<gsk::Path> {
        let b = gsk::PathBuilder::new();
        let mut drawn = false;
        let mut inside = false;
        for (i, (a, o)) in base.iter().zip(other).enumerate() {
            if (a - o).abs() <= apart {
                if inside {
                    // Back onto the base line.
                    let (x, y) = point(freqs[i], *o);
                    b.line_to(x, y);
                }
                inside = false;
                continue;
            }
            let (x, y) = point(freqs[i], *o);
            if inside {
                b.line_to(x, y);
            } else if i == 0 {
                b.move_to(x, y);
            } else {
                let (fx, fy) = point(freqs[i - 1], other[i - 1]);
                b.move_to(fx, fy);
                b.line_to(x, y);
            }
            inside = true;
            drawn = true;
        }
        drawn.then(|| b.to_path())
    }

    fn dashed(width: f32) -> gsk::Stroke {
        let s = gsk::Stroke::new(width);
        s.set_dash(&[4.0, 3.0]);
        s
    }

    /// A rounded line through the midpoints of neighbouring points.
    fn smooth(points: &[(f32, f32)], b: &gsk::PathBuilder) {
        if let (Some(first), Some(last)) = (points.first(), points.last()) {
            b.move_to(first.0, first.1);
            for p in points.windows(2) {
                let ((ax, ay), (bx, by)) = (p[0], p[1]);
                b.quad_to(ax, ay, (ax + bx) / 2.0, (ay + by) / 2.0);
            }
            b.line_to(last.0, last.1);
        }
    }
}

glib::wrapper! {
    pub struct EqGraph(ObjectSubclass<imp::EqGraph>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl EqGraph {
    pub fn new() -> Self {
        let this: Self = glib::Object::new();
        this.update_property(&[
            gtk::accessible::Property::Label("Equalizador"),
            gtk::accessible::Property::Description(
                "1 a 8 ou colchetes escolhem a banda; setas mudam frequência e ganho; \
                 Page Up e Page Down mudam a largura; Delete zera; Espaço liga e desliga",
            ),
        ]);
        this.imp().announce();
        this
    }

    /// Show the daemon's settings; a band the user is holding waits for the
    /// release.
    pub fn set_chain(&self, chain: &ChainParams, active: bool) {
        let imp = self.imp();
        imp.latest.set((*chain, active));
        let mut chain = *chain;
        if let Some((i, ..)) = imp.drag.get() {
            chain.eq.bands[i] = imp.band(i);
        }
        let was_active = imp.active.replace(active);
        if imp.chain.replace(chain) != chain || was_active != active {
            imp.refresh_curves();
            imp.announce();
        }
    }

    pub fn selected(&self) -> usize {
        self.imp().selected.get()
    }

    /// Let go, whatever the pointer is doing, and show the daemon's settings.
    pub fn release(&self) {
        let imp = self.imp();
        if imp.drag.take().is_some() {
            let (chain, active) = imp.latest.get();
            self.set_chain(&chain, active);
            self.set_cursor_from_name(imp.hover.get().map(|_| "grab"));
            self.queue_draw();
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.imp().drag.get().is_some()
    }

    /// `None`: nothing is being measured.
    pub fn set_spectra(&self, s: Option<Spectra>) {
        let imp = self.imp();
        imp.target.replace(s);
        imp.animation.start(
            self,
            CALM,
            |w| &w.imp().animation,
            |w, dt| {
                let moving = w.imp().advance(dt);
                w.queue_draw();
                moving
            },
        );
    }

    pub fn connect_edited(&self, f: impl Fn(usize, EqBand) + 'static) {
        self.imp().on_edit.replace(Some(Box::new(f)));
    }

    pub fn connect_selected(&self, f: impl Fn(usize) + 'static) {
        self.imp().on_select.replace(Some(Box::new(f)));
    }

    pub fn connect_menu(&self, f: impl Fn(usize, f64, f64) + 'static) {
        self.imp().on_menu.replace(Some(Box::new(f)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmic_core::params::BandKind;

    #[test]
    fn pixels_and_units_are_inverse() {
        let m = Map {
            w: 1040.0,
            h: 312.0,
        };
        assert_eq!(m.plot_h(), 312.0 - AXIS);
        assert_eq!(m.x(FREQ_MIN), PAD_X);
        assert!((m.x(FREQ_MAX) - (1040.0 - PAD_X)).abs() < 0.01);
        for hz in [20.0, 100.0, 1000.0, 7500.0, 20_000.0] {
            assert!((m.hz(m.x(hz)) / hz - 1.0).abs() < 1e-3);
        }
        for db in [-18.0, -3.5, 0.0, 12.0, 18.0] {
            assert!((m.db(m.y(db)) - db).abs() < 1e-3);
            // The whole gain range fits in the plot, above the axis strip.
            let y = m.y(db);
            assert!(
                y >= m.handle() && y <= m.plot_h() - m.handle(),
                "{db} dB at {y}"
            );
        }
        assert!(m.y(6.0) < m.y(0.0), "up is louder");
    }

    #[test]
    fn a_flat_band_sits_on_the_zero_line() {
        let m = Map { w: 700.0, h: 290.0 };
        let b = default_band(3);
        assert_eq!(handle_db(&b), 0.0);
        assert!((m.y(handle_db(&b)) - m.plot_h() / 2.0).abs() < 0.01);
    }

    #[test]
    fn dragging_outside_stays_in_range() {
        let m = Map { w: 700.0, h: 302.0 };
        assert!((m.hz(-500.0) - FREQ_MIN).abs() < 0.01);
        assert!((m.hz(5000.0) - FREQ_MAX).abs() < 1.0);
        assert_eq!(m.db(-500.0), EQ_GAIN_RANGE);
        assert_eq!(m.db(5000.0), -EQ_GAIN_RANGE);
        assert_eq!(m.level_y(-200.0), m.plot_h());
        // Even a full-scale spectrum stays in the lower part of the plot.
        assert!((m.level_y(6.0) - m.plot_h() * SPECTRUM_TOP).abs() < 0.01);
    }

    #[test]
    fn the_axis_keeps_fewer_labels_when_narrow() {
        let at = |w: f32| Map { w, h: 300.0 }.freq_labels().len();
        assert_eq!(at(1040.0), 10);
        assert_eq!(at(500.0), 6);
        assert_eq!(at(400.0), 3);
        assert!(Map { w: 500.0, h: 300.0 }.small());
        assert!(
            !Map {
                w: 1040.0,
                h: 300.0
            }
            .small()
        );
    }

    #[test]
    fn taller_when_wider() {
        assert_eq!(height_for(500), PLOT_MIN + AXIS as i32);
        assert_eq!(height_for(1040), 218 + AXIS as i32);
        assert_eq!(height_for(1600), PLOT_MAX + AXIS as i32);
    }

    #[test]
    fn a_still_pointer_has_not_moved() {
        assert!(moved(None, (10.0, 10.0)), "coming in is a move");
        assert!(!moved(Some((10.0, 10.0)), (10.0, 10.0)));
        assert!(!moved(Some((10.0, 10.0)), (11.0, 10.5)), "jitter");
        assert!(moved(Some((10.0, 10.0)), (13.0, 10.0)));
        assert!(moved(Some((10.0, 10.0)), (11.5, 11.5)));
    }

    #[test]
    fn rounding_is_tidy() {
        assert_eq!(round_hz(1234.4), 1230.0);
        assert_eq!(round_hz(87.3), 87.0);
        assert_eq!(round_hz(5.0), FREQ_MIN);
        assert_eq!(round_db(2.54), 2.5);
        assert_eq!(round_q(0.001), Q_MIN);
    }

    #[test]
    fn a_band_without_gain_sits_on_the_zero_line() {
        let mut b = default_band(1);
        b.gain_db = 6.0;
        assert_eq!(handle_db(&b), 6.0);
        b.kind = BandKind::Notch;
        assert_eq!(handle_db(&b), 0.0);
        assert!(!describe(1, &b).contains("dB"));
    }
}

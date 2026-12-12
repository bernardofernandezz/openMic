//! The compressor's input/output curve with the current level on it.

use super::{circle, rect, stroke};
use crate::theme::palette;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, gsk};
use gtk4 as gtk;
use openmic_core::dsp::dynamics::reduction_db;
use openmic_core::params::Compressor;
use std::cell::Cell;

const FLOOR: f32 = -60.0;
const SIZE: i32 = 112;
const RADIUS: f32 = 10.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TransferCurve {
        pub params: Cell<Compressor>,
        pub level: Cell<Option<f32>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TransferCurve {
        const NAME: &'static str = "OpenMicTransferCurve";
        type Type = super::TransferCurve;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for TransferCurve {}

    impl WidgetImpl for TransferCurve {
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (SIZE, SIZE, -1, -1)
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            self.obj().queue_draw();
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let p = palette();
            let c = self.params.get();
            let on = obj.is_sensitive();
            let x = |db: f32| w * (1.0 - db / FLOOR);
            let y = |db: f32| h * (db / FLOOR);
            let frame = gsk::RoundedRect::from_rect(rect(0.0, 0.0, w, h), RADIUS);
            s.push_rounded_clip(&frame);
            s.append_color(&p.well.rgba(), &rect(0.0, 0.0, w, h));
            for db in [-40.0, -20.0] {
                s.append_color(&p.line.rgba(), &rect(x(db).round(), 0.0, 1.0, h));
                s.append_color(&p.line.rgba(), &rect(0.0, y(db).round(), w, 1.0));
            }
            // Without make-up gain: what is taken off is easier to see.
            let out = |db: f32| db - reduction_db(&c, db);
            let steps = (0..=120).map(|i| FLOOR + i as f32 * 0.5);
            // What the compressor takes off: amber, like the gauges below.
            if on {
                let wedge = gsk::PathBuilder::new();
                wedge.move_to(x(FLOOR), y(FLOOR));
                wedge.line_to(x(0.0), y(0.0));
                for db in steps.clone().rev() {
                    wedge.line_to(x(db), y(out(db)));
                }
                wedge.close();
                s.append_fill(
                    &wedge.to_path(),
                    gsk::FillRule::Winding,
                    &p.warn.alpha(0.12),
                );
            }
            let dashed = gsk::Stroke::new(1.0);
            dashed.set_dash(&[2.0, 3.0]);
            let unity = gsk::PathBuilder::new();
            unity.move_to(0.0, h);
            unity.line_to(w, 0.0);
            s.append_stroke(&unity.to_path(), &dashed, &p.muted.alpha(0.6));
            // The threshold, where the bend starts.
            let tx = x(c.threshold_db.clamp(FLOOR, 0.0)).round() + 0.5;
            let threshold = gsk::PathBuilder::new();
            threshold.move_to(tx, 0.0);
            threshold.line_to(tx, h);
            let marker = if on { p.accent } else { p.muted };
            s.append_stroke(&threshold.to_path(), &dashed, &marker.alpha(0.6));
            let curve = gsk::PathBuilder::new();
            for (i, db) in steps.enumerate() {
                if i == 0 {
                    curve.move_to(x(db), y(out(db)))
                } else {
                    curve.line_to(x(db), y(out(db)))
                }
            }
            let color = if on { p.curve } else { p.muted };
            s.append_stroke(&curve.to_path(), &stroke(2.0), &color.rgba());
            if let Some(db) = self.level.get().filter(|l| on && *l > FLOOR) {
                let db = db.min(0.0);
                // A halo of the well keeps the dot apart from the curve.
                circle(s, x(db), y(out(db)), 6.0, &p.well.rgba());
                circle(s, x(db), y(out(db)), 4.5, &p.text.rgba());
            }
            s.pop();
            s.append_border(&frame, &[1.0; 4], &[p.line.rgba(); 4]);
        }
    }
}

glib::wrapper! {
    pub struct TransferCurve(ObjectSubclass<imp::TransferCurve>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TransferCurve {
    pub fn new(label: &str) -> Self {
        let this: Self = glib::Object::new();
        // Level with the first slider's label, not centred on the rows.
        this.set_valign(gtk::Align::Start);
        // Square wherever it goes, even under the sliders.
        this.set_halign(gtk::Align::Start);
        this.update_property(&[gtk::accessible::Property::Label(label)]);
        this
    }

    pub fn set(&self, c: &Compressor) {
        if self.imp().params.replace(*c) != *c {
            self.queue_draw();
        }
    }

    pub fn set_level(&self, db: Option<f32>) {
        if self.imp().level.replace(db) != db {
            self.queue_draw();
        }
    }
}

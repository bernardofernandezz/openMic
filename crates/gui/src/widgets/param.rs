//! One parameter: name, typed-in value and slider.

use super::slider::{Range, Slider};
use crate::format::Unit;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4 as gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub struct Spec {
    pub label: &'static str,
    pub unit: Unit,
    pub range: Range,
    pub tooltip: &'static str,
}

#[derive(Clone)]
pub struct Param {
    pub root: gtk::Box,
    pub slider: Slider,
    field: ValueField,
    /// Last value shown or asked for, even if the handle was being held.
    latest: Rc<Cell<f32>>,
    tooltip: &'static str,
}

impl Param {
    pub fn new(spec: &Spec) -> Self {
        let name = gtk::Label::builder()
            .label(spec.label)
            .xalign(0.0)
            .hexpand(true)
            .build();
        name.add_css_class("param-name");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let field = ValueField::new(spec.label, spec.unit, 8);
        let slider = Slider::new(spec.label, spec.range, spec.unit);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.append(&name);
        head.append(&field.entry);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&head);
        root.append(&slider);
        // On the whole row: the slider and the number explain themselves too.
        if !spec.tooltip.is_empty() {
            root.set_tooltip_text(Some(spec.tooltip));
        }
        field.set(spec.range.default);
        field.connect_typed(glib::clone!(
            #[weak]
            slider,
            move |v| slider.user_set(v)
        ));
        let latest = Rc::new(Cell::new(spec.range.default));
        slider.connect_released(glib::clone!(
            #[strong]
            latest,
            #[strong]
            field,
            #[weak]
            slider,
            move || {
                slider.set_value(latest.get());
                field.set(latest.get());
            }
        ));
        Self {
            root,
            slider,
            field,
            latest,
            tooltip: spec.tooltip,
        }
    }

    /// Greys the row out and says why, or brings it back with its usual
    /// explanation.
    pub fn set_unavailable(&self, why: Option<&str>) {
        self.root.set_sensitive(why.is_none());
        let text = why.unwrap_or(self.tooltip);
        self.root
            .set_tooltip_text((!text.is_empty()).then_some(text));
    }

    /// Everything on one line.
    pub fn inline(spec: &Spec) -> Self {
        let this = Self::new(spec);
        if let Some(head) = this.root.first_child().and_downcast::<gtk::Box>() {
            this.root.set_orientation(gtk::Orientation::Horizontal);
            this.root.set_spacing(16);
            head.remove(&this.field.entry);
            head.set_hexpand(false);
            if let Some(name) = head.first_child() {
                name.set_hexpand(false);
            }
            this.root.append(&this.field.entry);
            this.field.entry.set_width_chars(5);
            this.field.entry.set_max_width_chars(5);
        }
        this
    }

    /// Show the daemon's value, once the user lets go of the handle.
    pub fn set(&self, v: f32) {
        self.latest.set(v);
        if !self.slider.is_dragging() {
            self.slider.set_value(v);
            self.field.set(v);
        }
    }

    pub fn connect(&self, f: impl Fn(f32) + 'static) {
        let (field, latest) = (self.field.clone(), self.latest.clone());
        self.slider.connect_changed(move |v| {
            field.set(v);
            latest.set(v);
            f(v);
        });
    }
}

/// A number that looks like a label and can be typed over.
#[derive(Clone)]
pub struct ValueField {
    pub entry: gtk::Text,
    unit: Unit,
    value: Rc<Cell<f32>>,
    /// Text as we wrote it; anything else was typed.
    written: Rc<RefCell<String>>,
}

impl ValueField {
    pub fn new(label: &str, unit: Unit, width: i32) -> Self {
        let entry = gtk::Text::builder()
            .width_chars(width)
            .max_width_chars(width)
            .xalign(1.0)
            .build();
        entry.add_css_class("value-field");
        entry.update_property(&[gtk::accessible::Property::Label(&format!("{label}, valor"))]);
        Self {
            entry,
            unit,
            value: Rc::new(Cell::new(f32::NAN)),
            written: Rc::default(),
        }
    }

    pub fn set(&self, v: f32) {
        if self.value.replace(v) != v && !self.is_typed() {
            self.restore();
        }
    }

    fn is_typed(&self) -> bool {
        self.entry.text() != *self.written.borrow()
    }

    fn restore(&self) {
        let text = self.unit.format(self.value.get());
        if self.entry.text() != text {
            self.entry.set_text(&text);
        }
        self.written.replace(text);
    }

    pub fn connect_typed(&self, f: impl Fn(f32) + 'static) {
        let this = self.clone();
        let commit = Rc::new(move || {
            if this.is_typed()
                && let Some(v) = this.unit.parse(&this.entry.text())
            {
                f(v);
            }
            // Whatever was accepted, or the old value if it made no sense.
            this.restore();
        });
        let on_enter = commit.clone();
        self.entry.connect_activate(move |e| {
            on_enter();
            e.select_region(0, -1);
        });
        let focus = gtk::EventControllerFocus::new();
        let entry = self.entry.clone();
        focus.connect_leave(move |_| {
            commit();
            entry.select_region(0, 0);
        });
        self.entry.add_controller(focus);
        let keys = gtk::EventControllerKey::new();
        let this = self.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            this.restore();
            this.entry.select_region(0, -1);
            glib::Propagation::Stop
        });
        self.entry.add_controller(keys);
    }
}

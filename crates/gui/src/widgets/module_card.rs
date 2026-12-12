//! Card of one processing stage: what it does, a switch, a few sliders and
//! the rest behind "Mais ajustes".

use super::chip::Chip;
use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;

#[derive(Clone)]
pub struct ModuleCard {
    pub root: gtk::Box,
    pub switch: gtk::Switch,
    head: gtk::Box,
    title: gtk::Label,
    body: gtk::Box,
    always: gtk::Box,
    advanced: gtk::Box,
    disclosure: gtk::ToggleButton,
}

pub fn caption(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    l.add_css_class("caption-muted");
    l
}

pub fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .build();
    l.add_css_class("card-title");
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l.set_accessible_role(gtk::AccessibleRole::Heading);
    l
}

impl ModuleCard {
    pub fn new(title: &str, explanation: &str) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("panel");
        root.add_css_class("module-card");
        // The switch keeps to the right; a status chip sits by the title.
        let switch = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .halign(gtk::Align::End)
            .hexpand(true)
            .build();
        switch.update_property(&[gtk::accessible::Property::Label(title)]);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = heading(title);
        title.set_hexpand(false);
        head.append(&title);
        head.append(&switch);
        root.append(&head);
        let text = caption(explanation);
        text.set_margin_bottom(12);
        root.append(&text);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.append(&body);
        let always = gtk::Box::new(gtk::Orientation::Vertical, 8);
        always.set_margin_top(12);
        always.set_visible(false);
        root.append(&always);

        let advanced = gtk::Box::new(gtk::Orientation::Vertical, 8);
        advanced.set_margin_top(12);
        let reveal = gtk::Revealer::builder()
            .child(&advanced)
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(160)
            .build();
        let label = gtk::Label::new(Some("Mais ajustes"));
        let icon = gtk::Image::from_icon_name("pan-down-symbolic");
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        content.append(&label);
        content.append(&icon);
        let disclosure = gtk::ToggleButton::builder()
            .child(&content)
            .halign(gtk::Align::Start)
            // Right under the last control it belongs to.
            .margin_top(12)
            .visible(false)
            .build();
        disclosure.add_css_class("disclosure");
        disclosure.connect_toggled(glib::clone!(
            #[weak]
            reveal,
            move |b| {
                reveal.set_reveal_child(b.is_active());
                label.set_label(if b.is_active() {
                    "Menos ajustes"
                } else {
                    "Mais ajustes"
                });
                b.update_state(&[gtk::accessible::State::Expanded(Some(b.is_active()))]);
            }
        ));
        root.append(&reveal);
        root.append(&disclosure);
        Self {
            root,
            switch,
            head,
            title,
            body,
            always,
            advanced,
            disclosure,
        }
    }

    /// A live state next to the title, such as "Aberto". The chip hides
    /// itself while its text is empty.
    pub fn set_status(&self, chip: &Chip) {
        self.head.insert_child_after(chip.root(), Some(&self.title));
    }

    pub fn add(&self, w: &impl IsA<gtk::Widget>) {
        self.body.append(w);
    }

    /// A control that keeps working while the stage is off.
    pub fn add_always(&self, w: &impl IsA<gtk::Widget>) {
        self.always.append(w);
        self.always.set_visible(true);
    }

    pub fn add_advanced(&self, w: &impl IsA<gtk::Widget>) {
        self.advanced.append(w);
        self.disclosure.set_visible(true);
    }

    pub fn set_enabled(&self, on: bool) {
        if self.switch.is_active() != on {
            self.switch.set_active(on);
        }
        self.body.set_sensitive(on);
        self.advanced.set_sensitive(on);
    }

    /// The daemon is the source of truth, so only real user flips are
    /// reported: `known` tells what it currently holds.
    pub fn connect_switched(&self, known: impl Fn() -> bool + 'static, f: impl Fn(bool) + 'static) {
        self.switch.connect_active_notify(move |s| {
            if s.is_active() != known() {
                f(s.is_active());
            }
        });
    }
}

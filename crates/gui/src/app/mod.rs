//! The window and its parts.

pub mod calibration;
pub mod dialogs;
pub mod eq_panel;
pub mod model;
pub mod modules;
pub mod presets;
pub mod signal;
pub mod window;

use gtk::prelude::*;
use gtk4 as gtk;
use model::{Model, current};
use openmic_core::protocol::{Audition, AuditionAction, Command};
use std::rc::Rc;

pub fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class)
    } else {
        w.remove_css_class(class)
    }
}

pub fn set_button_content(b: &gtk::Button, icon: &str, label: &str) {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(label)));
    b.set_child(Some(&content));
    b.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// Device names are long; the closed list must not push its neighbours out.
pub fn ellipsize_dropdown(d: &gtk::DropDown) {
    let names = |ellipsize| {
        let f = gtk::SignalListItemFactory::new();
        f.connect_setup(move |_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                let l = gtk::Label::builder().xalign(0.0).build();
                l.set_ellipsize(ellipsize);
                if ellipsize != gtk::pango::EllipsizeMode::None {
                    // Asks for little; takes whatever room the row gives it.
                    l.set_max_width_chars(12);
                }
                item.set_child(Some(&l));
            }
        });
        f.connect_bind(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>()
                && let Some(l) = item.child().and_downcast::<gtk::Label>()
                && let Some(s) = item.item().and_downcast::<gtk::StringObject>()
            {
                l.set_label(&s.string());
            }
        });
        f
    };
    d.set_factory(Some(&names(gtk::pango::EllipsizeMode::End)));
    d.set_list_factory(Some(&names(gtk::pango::EllipsizeMode::None)));
}

/// Returns false when the microphone has no mute the computer can switch.
pub fn toggle_mute(model: &Rc<Model>) -> bool {
    let Some(h) = current(&model.state()).and_then(|d| d.hardware) else {
        return false;
    };
    model.set_muted(!h.muted);
    true
}

/// One key for the whole voice test: record, stop, listen, stop.
pub fn next_audition(a: Audition) -> Command {
    let action = match a {
        Audition::Empty => AuditionAction::Record,
        Audition::Ready { .. } => AuditionAction::Play,
        Audition::Recording { .. } | Audition::Playing { .. } => AuditionAction::Stop,
    };
    Command::Audition { action }
}

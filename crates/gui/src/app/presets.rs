//! Preset pills and the way into the automatic adjustment.

use super::model::{Model, current};
use super::{set_button_content, set_class};
use crate::widgets::wrap::{Flow, wrap_box};
use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;
use openmic_core::presets::{CUSTOM_AUTO, Preset};
use openmic_core::protocol::{Command, Device, DeviceSettings, State};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
struct Pill {
    name: String,
    tooltip: String,
    active: bool,
    modified: bool,
    deletable: bool,
    /// Only says what is on: the automatic adjustment, which no click can
    /// bring back.
    status_only: bool,
}

fn pills(d: &Device, presets: &[Preset]) -> Vec<Pill> {
    let status = d.preset_status(presets);
    let mut out = Vec::new();
    // The automatic adjustment is not a stored preset, but it can be active.
    if let Some((name, _)) = status
        && !presets.iter().any(|p| p.name == name)
    {
        out.push(Pill {
            name: name.into(),
            tooltip: "Feito sob medida para a sua voz e o seu ambiente".into(),
            active: true,
            modified: false,
            deletable: false,
            status_only: true,
        });
    }
    out.extend(presets.iter().map(|p| {
        let active = status.is_some_and(|(n, _)| n == p.name);
        let modified = active && status.is_some_and(|(_, m)| m);
        Pill {
            name: p.name.clone(),
            tooltip: if modified {
                "Clique para voltar ao original".into()
            } else if p.description.is_empty() {
                "Sua predefinição".into()
            } else {
                p.description.clone()
            },
            active,
            modified,
            deletable: !p.builtin,
            status_only: false,
        }
    }));
    out
}

/// Said next to the title, not on the pill: a pill that grows could push the
/// equaliser down while one of its points is being dragged.
fn status(pills: &[Pill]) -> String {
    match pills.iter().find(|p| p.active) {
        Some(p) if p.modified => format!("{} · modificado", p.name),
        Some(p) => p.tooltip.clone(),
        None => "Ajuste próprio".into(),
    }
}

/// The preset whose changes "Descartar" throws away.
fn modified(pills: &[Pill]) -> Option<&str> {
    pills
        .iter()
        .find(|p| p.active && p.modified)
        .map(|p| p.name.as_str())
}

/// Something of the user's that a click took away.
pub enum Gone {
    Preset(Preset),
    /// Of the microphone with this key.
    Settings(String, DeviceSettings),
}

/// Settings no preset can bring back.
fn is_own(d: &Device, presets: &[Preset]) -> bool {
    d.preset_status(presets)
        .is_none_or(|(name, modified)| modified || !presets.iter().any(|p| p.name == name))
}

/// Apply a preset, and offer to bring back what it replaced.
fn apply(model: &Model, name: &str, on_gone: &impl Fn(Gone)) {
    let before = model.state();
    model.apply_preset(name);
    let after = model.chain();
    if let Some(d) = current(&before)
        && is_own(d, &before.presets)
        && after != Some(d.settings.chain)
    {
        on_gone(Gone::Settings(d.key.clone(), d.settings.clone()));
    }
}

/// Where the line naming the current preset sits: beside the title, or on a
/// line of its own when the window is too narrow for both.
#[derive(Clone)]
pub struct Header {
    header: gtk::Box,
    head: gtk::Box,
    title: gtk::Label,
    line: gtk::Box,
}

impl Header {
    pub fn compact(&self, on: bool) {
        let inside = self.line.parent().as_ref() == Some(self.head.upcast_ref());
        if on == !inside {
            return;
        }
        if let Some(parent) = self.line.parent().and_downcast::<gtk::Box>() {
            parent.remove(&self.line);
        }
        if on {
            self.header.append(&self.line);
        } else {
            self.head.insert_child_after(&self.line, Some(&self.title));
        }
        // Something has to push the buttons to the end.
        self.title.set_hexpand(on);
        // Its own line keeps one height whether "Descartar" shows or not:
        // the equaliser below may be under the pointer.
        self.line.set_height_request(if on { 26 } else { -1 });
        // Under the title it lines up with it; beside it, a little apart.
        self.line.set_margin_start(if on { 0 } else { 4 });
    }
}

pub fn build(model: &Rc<Model>, on_gone: impl Fn(Gone) + 'static) -> (gtk::Box, Header) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let header = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::builder()
        .label("Predefinições")
        .xalign(0.0)
        .build();
    title.add_css_class("section-title");
    title.set_accessible_role(gtk::AccessibleRole::Heading);
    head.append(&title);
    let save = gtk::Button::with_label("Salvar como…");
    save.add_css_class("flat");
    save.set_valign(gtk::Align::Center);
    save.set_tooltip_text(Some("Guardar os ajustes atuais com um nome (Ctrl+S)"));
    save.set_action_name(Some("win.save-preset"));
    head.append(&save);
    let auto = gtk::Button::new();
    auto.add_css_class("tinted");
    auto.set_valign(gtk::Align::Center);
    let auto_label = gtk::Label::new(Some(CUSTOM_AUTO));
    let auto_content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    auto_content.append(&gtk::Image::from_icon_name(AUTO_ICON));
    auto_content.append(&auto_label);
    auto.set_child(Some(&auto_content));
    auto.set_tooltip_text(Some(
        "Ouve o ambiente e a sua voz e ajusta tudo sozinho (Ctrl+J)",
    ));
    auto.set_action_name(Some("win.calibrate"));
    head.append(&auto);
    header.append(&head);

    // Beside the title; `Header::compact` gives it a line of its own.
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.set_hexpand(true);
    line.set_margin_start(4);
    let current_name = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .single_line_mode(true)
        .build();
    current_name.add_css_class("caption-muted");
    current_name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    line.append(&current_name);
    let discard = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    discard.add_css_class("flat");
    discard.add_css_class("discard");
    set_button_content(&discard, "edit-undo-symbolic", "Descartar");
    line.append(&discard);
    head.insert_child_after(&line, Some(&title));
    root.append(&header);
    let layout = Header {
        header: header.clone(),
        head: head.clone(),
        title: title.clone(),
        line: line.clone(),
    };
    let row = wrap_box(Flow::Natural, 8);
    root.append(&row);

    let on_gone = Rc::new(on_gone);
    // The preset "Descartar" goes back to.
    let back_to: Rc<RefCell<Option<String>>> = Rc::default();
    discard.connect_clicked(glib::clone!(
        #[strong]
        model,
        #[strong]
        on_gone,
        #[strong]
        back_to,
        move |_| {
            let name = back_to.borrow().clone();
            if let Some(name) = name {
                apply(&model, &name, &*on_gone);
            }
        }
    ));
    let shown: RefCell<Vec<(Pill, gtk::Widget)>> = RefCell::default();
    model.watch(glib::clone!(
        #[strong]
        model,
        move |s: &State| {
            let Some(d) = current(s) else { return };
            let wanted = pills(d, &s.presets);
            // The pill of the same name next to it says it was done already.
            let done = d.settings.preset.as_deref() == Some(CUSTOM_AUTO);
            let label = if done { "Refazer ajuste" } else { CUSTOM_AUTO };
            if auto_label.label() != label {
                auto_label.set_label(label);
                auto.update_property(&[gtk::accessible::Property::Label(label)]);
            }
            current_name.set_label(&status(&wanted));
            let changed = modified(&wanted).map(str::to_owned);
            discard.set_visible(changed.is_some());
            if let Some(name) = &changed {
                discard.set_tooltip_text(Some(&format!("Voltar a “{name}” como era")));
            }
            // Saving is what comes next after changing a preset.
            set_class(&save, "flat", changed.is_none());
            set_class(&save, "tinted", changed.is_some());
            back_to.replace(changed);
            let mut shown = shown.borrow_mut();
            if shown.len() == wanted.len()
                && shown
                    .iter()
                    .zip(&wanted)
                    .all(|(a, b)| a.0.name == b.name && a.0.status_only == b.status_only)
            {
                // Same pills: keep the widgets, and with them the focus.
                for ((old, w), new) in shown.iter_mut().zip(wanted) {
                    if *old != new {
                        dress(w, &new);
                        *old = new;
                    }
                }
                return;
            }
            for (_, w) in shown.drain(..) {
                row.remove(&w);
            }
            for p in wanted {
                let w = if p.status_only {
                    status_pill(&p)
                } else {
                    pill(&model, &p, &on_gone)
                };
                dress(&w, &p);
                row.append(&w);
                shown.push((p, w));
            }
        }
    ));
    (root, layout)
}

/// The bundled sparkle of the automatic adjustment.
const AUTO_ICON: &str = "openmic-auto-symbolic";

/// Not a button: there is nothing to go back to by clicking it.
fn status_pill(p: &Pill) -> gtk::Widget {
    let holder = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    holder.add_css_class("pill");
    holder.add_css_class("status");
    holder.set_focusable(false);
    holder.set_tooltip_text(Some(&p.tooltip));
    let icon = gtk::Image::from_icon_name(AUTO_ICON);
    let name = gtk::Label::new(Some(&p.name));
    for w in [icon.upcast_ref::<gtk::Widget>(), name.upcast_ref()] {
        w.set_can_target(false);
        holder.append(w);
    }
    holder.upcast()
}

fn pill(model: &Rc<Model>, p: &Pill, on_gone: &Rc<impl Fn(Gone) + 'static>) -> gtk::Widget {
    let button = gtk::Button::new();
    button.add_css_class("pill-button");
    let name = p.name.clone();
    button.connect_clicked(glib::clone!(
        #[strong]
        model,
        #[strong]
        name,
        #[strong]
        on_gone,
        move |_| apply(&model, &name, &*on_gone)
    ));
    let holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    holder.add_css_class("pill");
    holder.append(&button);
    if p.deletable {
        let delete = gtk::Button::from_icon_name("window-close-symbolic");
        delete.add_css_class("pill-delete");
        let label = format!("Apagar a predefinição {name}");
        delete.set_tooltip_text(Some(&label));
        delete.update_property(&[gtk::accessible::Property::Label(&label)]);
        delete.connect_clicked(glib::clone!(
            #[strong]
            model,
            #[strong]
            on_gone,
            move |_| {
                if let Some(p) = model.state().presets.iter().find(|p| p.name == name) {
                    model.send(Command::DeletePreset { name: name.clone() });
                    on_gone(Gone::Preset(p.clone()));
                }
            }
        ));
        holder.append(&delete);
    }
    holder.upcast()
}

fn dress(w: &gtk::Widget, p: &Pill) {
    set_class(w, "active", p.active);
    set_class(w, "modified", p.modified);
    if let Some(b) = w.first_child().and_downcast::<gtk::Button>() {
        b.set_label(&p.name);
        b.set_tooltip_text(Some(&p.tooltip));
        b.update_state(&[gtk::accessible::State::Pressed(if p.active {
            gtk::AccessibleTristate::True
        } else {
            gtk::AccessibleTristate::False
        })]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::tests::mic;
    use openmic_core::presets::builtin;

    fn active(d: &Device) -> String {
        status(&pills(d, &builtin()))
    }

    #[test]
    fn the_title_tells_whether_it_was_changed() {
        let mut d = mic("a");
        assert_eq!(active(&d), builtin()[0].description);
        d.settings.chain.highpass.freq_hz += 10.0;
        assert_eq!(active(&d), "Natural · modificado");
        d.settings.preset = None;
        assert_eq!(active(&d), "Ajuste próprio");
    }

    #[test]
    fn only_settings_that_would_be_lost_are_worth_an_undo() {
        let mut d = mic("a");
        assert!(!is_own(&d, &builtin()));
        d.settings.chain.highpass.freq_hz += 10.0;
        assert!(is_own(&d, &builtin()));
        d.settings = DeviceSettings {
            preset: Some(CUSTOM_AUTO.into()),
            ..DeviceSettings::default()
        };
        assert!(is_own(&d, &builtin()));
        d.settings.preset = None;
        assert!(is_own(&d, &builtin()));
    }

    #[test]
    fn the_automatic_adjustment_gets_its_own_pill() {
        let mut d = mic("a");
        d.settings.preset = Some(CUSTOM_AUTO.into());
        assert!(pills(&d, &builtin())[0].active);
        assert!(pills(&d, &builtin())[0].status_only);
        assert_eq!(pills(&d, &builtin()).len(), builtin().len() + 1);
        assert_eq!(modified(&pills(&d, &builtin())), None);
    }

    #[test]
    fn only_a_changed_preset_can_be_discarded() {
        let mut d = mic("a");
        assert_eq!(modified(&pills(&d, &builtin())), None);
        d.settings.chain.highpass.freq_hz += 10.0;
        assert_eq!(modified(&pills(&d, &builtin())), Some("Natural"));
        d.settings.preset = None;
        assert_eq!(modified(&pills(&d, &builtin())), None);
    }
}

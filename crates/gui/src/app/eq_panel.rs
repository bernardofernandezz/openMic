//! Equaliser card: the graph plus exact values for the selected band.

use super::model::{Model, current};
use super::presets::Gone;
use crate::format::{self, Unit};
use crate::widgets::eq_graph::{EqGraph, round_db, round_hz, round_q};
use crate::widgets::module_card::caption;
use crate::widgets::param::ValueField;
use crate::widgets::wrap::{Flow, wrap_box};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4 as gtk;
use openmic_core::params::{BandKind, EQ_BANDS, EqBand};
use openmic_core::presets::default_band;
use openmic_core::protocol::State;
use std::cell::Cell;
use std::rc::Rc;

pub struct EqPanel {
    pub root: gtk::Box,
    pub graph: EqGraph,
}

/// What "Zerar" brings back.
fn defaults() -> [EqBand; EQ_BANDS] {
    std::array::from_fn(default_band)
}

fn kind_index(k: BandKind) -> u32 {
    BandKind::ALL.iter().position(|x| *x == k).unwrap_or(0) as u32
}

struct Editor {
    row: gtk::Box,
    /// The band's number, drawn like its handle in the graph.
    chip: gtk::Label,
    title: gtk::Label,
    kind: gtk::DropDown,
    freq: ValueField,
    gain: ValueField,
    gain_box: gtk::Box,
    q: ValueField,
    enabled: gtk::Switch,
    /// Widgets are being updated, not used.
    quiet: Cell<bool>,
}

impl Editor {
    fn new() -> Self {
        let row = wrap_box(Flow::Natural, 16);
        row.add_css_class("band-editor");
        // Two groups, so that a narrow window breaks the line between them.
        let which = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        // The fields wrap too, so the narrowest window still fits them.
        let values = wrap_box(Flow::Natural, 16);
        row.append(&which);
        row.append(&values);
        let chip = gtk::Label::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .xalign(0.5)
            .build();
        chip.add_css_class("band-chip");
        chip.set_accessible_role(gtk::AccessibleRole::Presentation);
        let title = gtk::Label::builder().xalign(0.0).width_chars(7).build();
        title.add_css_class("param-strong");
        which.append(&chip);
        let enabled = gtk::Switch::builder().valign(gtk::Align::Center).build();
        enabled.set_tooltip_text(Some("Ligar ou desligar só esta banda"));
        enabled.update_property(&[gtk::accessible::Property::Label("Banda ligada")]);
        which.append(&title);
        which.append(&enabled);
        let names: Vec<&str> = BandKind::ALL
            .iter()
            .map(|k| format::band_kind(*k))
            .collect();
        let kind = gtk::DropDown::from_strings(&names);
        kind.update_property(&[gtk::accessible::Property::Label("Tipo da banda")]);
        kind.set_tooltip_text(Some("Tipo da banda"));
        // As wide as the longest name: the fields beside it must not move.
        kind.set_size_request(148, -1);
        kind.set_valign(gtk::Align::Center);
        which.append(&kind);
        // Equal widths come from the style sheet.
        let freq = ValueField::new("Frequência", Unit::Hz, 6);
        values.append(&labelled("Frequência", &freq.entry));
        let gain = ValueField::new("Ganho", Unit::SignedDb, 6);
        let gain_box = labelled("Ganho", &gain.entry);
        values.append(&gain_box);
        let q = ValueField::new("Fator Q", Unit::Q, 6);
        let q_box = labelled("Q", &q.entry);
        q_box.set_tooltip_text(Some("Quanto maior, mais estreita a banda"));
        values.append(&q_box);
        for f in [&freq, &gain, &q] {
            f.entry.add_css_class("boxed");
        }
        Self {
            row,
            chip,
            title,
            kind,
            freq,
            gain,
            gain_box,
            q,
            enabled,
            quiet: Cell::new(false),
        }
    }

    fn show(&self, i: usize, b: &EqBand, eq_on: bool) {
        self.quiet.set(true);
        self.chip.set_label(&(i + 1).to_string());
        set_class(&self.chip, "off", !(eq_on && b.enabled));
        self.title.set_label(&format!("Banda {}", i + 1));
        if self.kind.selected() != kind_index(b.kind) {
            self.kind.set_selected(kind_index(b.kind));
        }
        self.freq.set(b.freq_hz);
        self.gain.set(b.gain_db);
        self.gain_box.set_sensitive(b.kind.uses_gain());
        self.q.set(b.q);
        if self.enabled.is_active() != b.enabled {
            self.enabled.set_active(b.enabled);
        }
        self.quiet.set(false);
    }
}

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

fn labelled(name: &str, w: &impl IsA<gtk::Widget>) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let l = gtk::Label::new(Some(name));
    l.add_css_class("param-name");
    b.append(&l);
    b.append(w);
    w.set_valign(gtk::Align::Center);
    b
}

/// Up and down arrows inside a value field.
fn arrows(field: &ValueField, f: impl Fn(f32) + 'static) {
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, _| {
        match key {
            gdk::Key::Up => f(1.0),
            gdk::Key::Down => f(-1.0),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    field.entry.add_controller(keys);
}

impl EqPanel {
    /// `on_gone` receives what "Zerar" replaced, so it can be brought back.
    pub fn new(model: &Rc<Model>, on_gone: impl Fn(Gone) + 'static) -> Rc<Self> {
        let graph = EqGraph::new();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("panel");

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 2);
        titles.set_hexpand(true);
        let title = gtk::Label::builder()
            .label("Equalizador")
            .xalign(0.0)
            .build();
        title.add_css_class("section-title");
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        titles.append(&title);
        // Wraps instead of being cut: it is the only place the gestures are told.
        let hint = caption(
            "Arraste os pontos. Roda do mouse sobre o ponto escolhido muda a largura; \
             dois cliques zeram.",
        );
        titles.append(&hint);
        head.append(&titles);
        let zero = gtk::Button::with_label("Zerar");
        zero.set_valign(gtk::Align::Center);
        zero.set_tooltip_text(Some("Voltar as oito bandas ao padrão"));
        head.append(&zero);
        let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
        switch.update_property(&[gtk::accessible::Property::Label("Equalizador")]);
        head.append(&switch);
        root.append(&head);
        root.append(&graph);
        let editor = Rc::new(Editor::new());
        root.append(&editor.row);

        zero.connect_clicked(glib::clone!(
            #[strong]
            model,
            move |_| {
                let before = model.state();
                let Some(d) = current(&before) else { return };
                if d.settings.chain.eq.bands == defaults() {
                    return;
                }
                let gone = Gone::Settings(d.key.clone(), d.settings.clone());
                model.edit_chain(|c| c.eq.bands = defaults());
                on_gone(gone);
            }
        ));
        switch.connect_active_notify(glib::clone!(
            #[strong]
            model,
            move |s| model.edit_chain(|c| c.eq.enabled = s.is_active())
        ));
        graph.connect_edited(glib::clone!(
            #[strong]
            model,
            move |i, b| model.edit_chain(|c| c.eq.bands[i] = b)
        ));

        // Every other way of changing the selected band.
        let edit = glib::clone!(
            #[strong]
            model,
            #[weak]
            graph,
            move |f: &dyn Fn(&mut EqBand)| {
                let i = graph.selected();
                model.edit_chain(|c| f(&mut c.eq.bands[i]));
            }
        );
        let refresh = glib::clone!(
            #[strong]
            model,
            #[strong]
            editor,
            move |i: usize| {
                if let Some(c) = model.chain() {
                    editor.show(i, &c.eq.bands[i], c.eq.enabled);
                }
            }
        );
        graph.connect_selected(refresh);
        editor.kind.connect_selected_notify(glib::clone!(
            #[strong]
            edit,
            #[weak]
            editor,
            move |d| {
                if !editor.quiet.get()
                    && let Some(k) = BandKind::ALL.get(d.selected() as usize)
                {
                    edit(&|b| b.kind = *k);
                }
            }
        ));
        editor.enabled.connect_active_notify(glib::clone!(
            #[strong]
            edit,
            #[weak]
            editor,
            move |s| {
                if !editor.quiet.get() {
                    edit(&|b| b.enabled = s.is_active());
                }
            }
        ));
        editor.freq.connect_typed({
            let edit = edit.clone();
            move |v| edit(&|b| b.freq_hz = round_hz(v))
        });
        editor.gain.connect_typed({
            let edit = edit.clone();
            move |v| edit(&|b| b.gain_db = round_db(v))
        });
        editor.q.connect_typed({
            let edit = edit.clone();
            move |v| edit(&|b| b.q = round_q(v))
        });

        menu(&graph, model, &edit);

        let this = Rc::new(Self { root, graph });
        for (field, step) in [(&editor.freq, 0usize), (&editor.gain, 1), (&editor.q, 2)] {
            let edit = edit.clone();
            arrows(field, move |n| {
                edit(&|b| match step {
                    0 => b.freq_hz = round_hz(b.freq_hz * 2f32.powf(n / 12.0)),
                    1 => b.gain_db = round_db(b.gain_db + 0.5 * n),
                    _ => b.q = round_q(b.q + 0.1 * n),
                });
            });
        }
        let graph = this.graph.clone();
        model.watch(move |s: &State| {
            let Some(d) = current(s) else { return };
            let eq = &d.settings.chain.eq;
            if switch.is_active() != eq.enabled {
                switch.set_active(eq.enabled);
            }
            graph.set_chain(&d.settings.chain, d.settings.enabled);
            editor.row.set_sensitive(eq.enabled);
            zero.set_sensitive(eq.bands != defaults());
            let i = graph.selected();
            editor.show(i, &eq.bands[i], eq.enabled);
        });
        this
    }
}

/// Right click on a handle.
fn menu(
    graph: &EqGraph,
    model: &Rc<Model>,
    edit: &(impl Fn(&dyn Fn(&mut EqBand)) + Clone + 'static),
) {
    let kinds = gio::Menu::new();
    for (i, k) in BandKind::ALL.iter().enumerate() {
        kinds.append(
            Some(format::band_kind(*k)),
            Some(&format!("band.kind({i})")),
        );
    }
    let more = gio::Menu::new();
    more.append(Some("Banda ligada"), Some("band.enabled"));
    more.append(Some("Zerar esta banda"), Some("band.reset"));
    let all = gio::Menu::new();
    all.append_section(Some("Tipo"), &kinds);
    all.append_section(None, &more);

    let kind =
        gio::SimpleAction::new_stateful("kind", Some(glib::VariantTy::INT32), &0i32.to_variant());
    let e = edit.clone();
    kind.connect_activate(move |_, v| {
        let i = v.and_then(|v| v.get::<i32>()).unwrap_or_default();
        if let Some(k) = BandKind::ALL.get(i as usize) {
            e(&|b| b.kind = *k);
        }
    });
    let enabled = gio::SimpleAction::new_stateful("enabled", None, &true.to_variant());
    let e = edit.clone();
    enabled.connect_activate(move |_, _| e(&|b| b.enabled = !b.enabled));
    let reset = gio::SimpleAction::new("reset", None);
    let (e, g) = (edit.clone(), graph.clone());
    reset.connect_activate(move |_, _| {
        let i = g.selected();
        e(&|b| *b = default_band(i));
    });
    let actions = gio::SimpleActionGroup::new();
    actions.add_action(&kind);
    actions.add_action(&enabled);
    actions.add_action(&reset);
    graph.insert_action_group("band", Some(&actions));

    let model = model.clone();
    let owner = graph.clone();
    graph.connect_menu(move |i, x, y| {
        let Some(c) = model.chain() else { return };
        let b = c.eq.bands[i];
        kind.set_state(&(kind_index(b.kind) as i32).to_variant());
        enabled.set_state(&b.enabled.to_variant());
        let popover = gtk::PopoverMenu::from_model(Some(&all));
        popover.set_parent(&owner);
        popover.set_has_arrow(false);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        // Let the chosen action run before its menu goes away.
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        popover.popup();
    });
}

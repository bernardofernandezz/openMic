//! Small dialogs opened from the menu.

use super::model::{Model, current};
use super::presets::Gone;
use crate::widgets::module_card::caption;
use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;
use openmic_core::presets::{CUSTOM_AUTO, DEFAULT_PRESET};
use openmic_core::protocol::{Command, State};
use std::rc::Rc;

/// The daemon's limit.
const NAME_MAX: i32 = 40;

/// Why a preset name cannot be used, or `Ok(the preset of the user it
/// replaces)`. Names differing only in case are the same name.
fn check_name<'a>(name: &str, s: &'a State) -> Result<Option<&'a str>, &'static str> {
    const TAKEN: &str = "Já existe uma predefinição do programa com esse nome.";
    let key = name.trim().to_lowercase();
    if key.is_empty() {
        return Err("");
    }
    if key == CUSTOM_AUTO.to_lowercase() {
        return Err(TAKEN);
    }
    match s
        .presets
        .iter()
        .find(|p| p.name.trim().to_lowercase() == key)
    {
        Some(p) if p.builtin => Err(TAKEN),
        found => Ok(found.map(|p| p.name.as_str())),
    }
}

pub fn save_preset(parent: &impl IsA<gtk::Widget>, model: &Rc<Model>) {
    let Some(chain) = model.chain() else { return };
    let entry = gtk::Entry::builder()
        .max_length(NAME_MAX)
        .activates_default(true)
        .placeholder_text("Nome")
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Nome da predefinição")]);
    let note = caption("");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.append(&entry);
    content.append(&note);
    let dialog = adw::AlertDialog::new(
        Some("Salvar predefinição"),
        Some("Guarda o equalizador e todos os efeitos como estão agora."),
    );
    dialog.set_extra_child(Some(&content));
    dialog.add_responses(&[("cancel", "Cancelar"), ("save", "Salvar")]);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("save", false);
    entry.connect_changed(glib::clone!(
        #[weak]
        dialog,
        #[strong]
        model,
        move |e| {
            let state = model.state();
            let check = check_name(&e.text(), &state);
            dialog.set_response_enabled("save", check.is_ok());
            note.set_label(&match check {
                Err(why) => why.to_owned(),
                Ok(Some(old)) => format!("Vai substituir a sua predefinição “{old}”."),
                Ok(None) => String::new(),
            });
        }
    ));
    dialog.connect_response(
        Some("save"),
        glib::clone!(
            #[strong]
            model,
            #[weak]
            entry,
            move |_, _| {
                let typed = entry.text();
                let state = model.state();
                // Replacing keeps the name as it was written the first time.
                let name = match check_name(&typed, &state) {
                    Ok(Some(old)) => old.to_owned(),
                    Ok(None) => typed.trim().to_owned(),
                    Err(_) => return,
                };
                model.send(Command::SavePreset { name, chain });
            }
        ),
    );
    dialog.present(Some(parent));
    entry.grab_focus();
}

/// `on_gone` gets what was there before, to offer an undo.
pub fn restore_defaults(
    parent: &impl IsA<gtk::Widget>,
    model: &Rc<Model>,
    on_gone: impl Fn(Gone) + 'static,
) {
    let dialog = adw::AlertDialog::new(
        Some("Restaurar padrões?"),
        Some(
            "O equalizador e os efeitos deste microfone voltam ao original. Suas predefinições continuam salvas.",
        ),
    );
    dialog.add_responses(&[("cancel", "Cancelar"), ("restore", "Restaurar")]);
    dialog.set_response_appearance("restore", adw::ResponseAppearance::Destructive);
    dialog.set_close_response("cancel");
    dialog.connect_response(
        Some("restore"),
        glib::clone!(
            #[strong]
            model,
            move |_, _| {
                let before = model.state();
                let Some(d) = current(&before) else { return };
                let gone = Gone::Settings(d.key.clone(), d.settings.clone());
                model.apply_preset(DEFAULT_PRESET);
                on_gone(gone);
            }
        ),
    );
    dialog.present(Some(parent));
}

pub fn about(parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::AboutDialog::builder()
        .application_name("openMic")
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments(
            "Equalizador, redução de ruído e controle de microfones USB no Linux, \
             feito com atenção especial aos FIFINE.\n\nProjeto independente, sem ligação com a FIFINE. \
             A marca pertence aos seus donos.",
        )
        .website("https://github.com/bernardofernandezz/openMic")
        .issue_url("https://github.com/bernardofernandezz/openMic/issues")
        .license_type(gtk::License::MitX11)
        .build();
    dialog.present(Some(parent));
}

pub const SHORTCUTS: [(&str, &str, &str); 8] = [
    ("win.mute", "<Control>m", "Silenciar ou ligar o microfone"),
    (
        "win.processing",
        "<Control>p",
        "Ligar ou desligar o processamento",
    ),
    ("win.listen", "<Control>l", "Ouvir meu microfone"),
    (
        "win.audition",
        "<Control>t",
        "Testar minha voz: gravar, parar, ouvir",
    ),
    ("win.calibrate", "<Control>j", "Ajuste automático"),
    ("win.save-preset", "<Control>s", "Salvar como predefinição"),
    ("win.shortcuts", "<Control>question", "Mostrar os atalhos"),
    ("window.close", "<Control>w", "Fechar a janela"),
];

/// What stands on the right of a row in the shortcuts dialog.
#[derive(Clone, Copy)]
pub enum Keys {
    /// Accelerators separated by spaces, drawn by gtk::ShortcutLabel.
    Accel(&'static str),
    /// A single key drawn as a keycap with a written name.
    Cap(&'static str),
    /// A mouse gesture, in words.
    Words(&'static str),
    /// A key held with others named in words: "Shift + setas".
    CapWith(&'static str, &'static str),
}

/// With the equaliser graph focused.
pub const EQ_KEYS: [(Keys, &str); 8] = [
    (Keys::Accel("Left Right"), "Mudar a frequência"),
    (Keys::Accel("Up Down"), "Mudar o ganho"),
    (Keys::Accel("Page_Up Page_Down"), "Mudar a largura (Q)"),
    (Keys::Cap("1 a 8"), "Escolher a banda"),
    (
        Keys::Accel("bracketleft bracketright"),
        "Banda anterior ou próxima",
    ),
    (Keys::Cap("Espaço"), "Ligar ou desligar a banda"),
    (Keys::Accel("Delete"), "Zerar a banda"),
    (
        Keys::Words("Roda do mouse sobre o ponto escolhido"),
        "Mudar a largura",
    ),
];

const SLIDER_KEYS: [(Keys, &str); 3] = [
    (Keys::CapWith("Shift", "setas"), "Ajuste fino"),
    (
        Keys::Words("Clique duplo ou Ctrl+clique"),
        "Voltar ao valor original",
    ),
    (Keys::Accel("Delete"), "O mesmo, com o controle selecionado"),
];

fn keycap(name: &str) -> gtk::Label {
    let cap = gtk::Label::builder()
        .label(name)
        .valign(gtk::Align::Center)
        .build();
    cap.add_css_class("keycap");
    cap
}

fn shortcut_group(content: &gtk::Box, title: &str, rows: &[(Keys, &str)]) {
    let heading = gtk::Label::builder().label(title).xalign(0.0).build();
    heading.add_css_class("group-heading");
    heading.set_accessible_role(gtk::AccessibleRole::Heading);
    content.append(&heading);
    let group = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for (keys, text) in rows {
        let label = gtk::Label::builder()
            .label(*text)
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .build();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("finding-row");
        row.append(&label);
        match keys {
            Keys::Accel(keys) => {
                for key in keys.split(' ') {
                    row.append(&gtk::ShortcutLabel::new(key));
                }
            }
            Keys::Cap(name) => row.append(&keycap(name)),
            Keys::Words(words) => {
                let l = gtk::Label::new(Some(words));
                l.add_css_class("caption-muted");
                row.append(&l);
            }
            Keys::CapWith(name, words) => {
                let keys = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                keys.append(&keycap(name));
                let plus = gtk::Label::new(Some("+"));
                plus.add_css_class("dim-label");
                keys.append(&plus);
                keys.append(&gtk::Label::new(Some(words)));
                row.append(&keys);
            }
        }
        group.append(&row);
    }
    content.append(&group);
}

pub fn shortcuts(parent: &impl IsA<gtk::Widget>) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("dialog-page");
    let general: Vec<_> = SHORTCUTS
        .iter()
        .map(|&(_, keys, text)| (Keys::Accel(keys), text))
        .collect();
    shortcut_group(&content, "Geral", &general);
    shortcut_group(&content, "Equalizador, com o gráfico selecionado", &EQ_KEYS);
    shortcut_group(&content, "Controles deslizantes", &SLIDER_KEYS);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&content)
        .build();
    let bar = adw::ToolbarView::new();
    bar.add_top_bar(&adw::HeaderBar::new());
    bar.set_content(Some(&scroll));
    let dialog = adw::Dialog::builder()
        .title("Atalhos")
        .child(&bar)
        .content_width(520)
        .build();
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmic_core::presets::{Preset, builtin};

    #[test]
    fn preset_names_are_checked_before_asking_the_daemon() {
        let mut s = State {
            presets: builtin(),
            ..Default::default()
        };
        s.presets.push(Preset {
            name: "Minha".into(),
            builtin: false,
            ..builtin().swap_remove(0)
        });
        assert_eq!(check_name("Nova", &s), Ok(None));
        assert_eq!(check_name(" Minha ", &s), Ok(Some("Minha")));
        assert_eq!(check_name("MINHA", &s), Ok(Some("Minha")), "case only");
        assert!(check_name("Podcast", &s).is_err());
        assert_eq!(
            check_name(" podcast", &s),
            Err("Já existe uma predefinição do programa com esse nome."),
            "a built-in name in other case"
        );
        assert!(check_name(&CUSTOM_AUTO.to_uppercase(), &s).is_err());
        assert!(check_name(CUSTOM_AUTO, &s).is_err());
        assert!(check_name("   ", &s).is_err());
    }
}

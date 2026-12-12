//! "Ajuste automático": guides the user through the two recordings and then
//! explains what was changed.

use super::model::{Model, current};
use crate::format::{self, Unit};
use crate::widgets::chip::Tone;
use crate::widgets::meter::{HOT, LevelMeter, MeterScale, TARGET};
use crate::widgets::module_card::caption;
use crate::widgets::param::{Param, Spec};
use crate::widgets::slider::Range;
use adw::prelude::*;
use gtk::{gdk, glib};
use gtk4 as gtk;
use libadwaita as adw;
use openmic_core::calibrate::{Calibration, CalibrationError, NOISE_SECONDS, SPEECH_SECONDS};
use openmic_core::dsp::meter::Meters;
use openmic_core::presets::CUSTOM_AUTO;
use openmic_core::protocol::{CalibrationStatus, Command, Device};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// About eight seconds at an easy pace, with open vowels, "s" and "ch".
const SENTENCE: &str = "“Hoje o dia amanheceu fresco. Da janela da cozinha dá para ouvir a chuva fina \
                        caindo no jardim, enquanto o café fica pronto e a casa acorda devagar.”";

const WIDTH: i32 = 460;
/// Room for the findings of a result: six rows, two of them on two lines,
/// the usual count; more scroll.
const RESULTS_HEIGHT: i32 = 344;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Intro,
    /// Asked to start, no answer yet.
    Starting,
    Running,
    Finished,
}

pub struct CalibrationDialog {
    pub dialog: adw::Dialog,
    model: Rc<Model>,
    stack: gtk::Stack,
    noise: Step,
    speech: Step,
    /// Live advice under the speech meter.
    hint: gtk::Label,
    verdict_badge: gtk::Box,
    verdict_icon: gtk::Image,
    verdict_title: gtk::Label,
    verdict_text: gtk::Label,
    results: gtk::Box,
    problem_title: gtk::Label,
    problem_text: gtk::Label,
    /// Offered when the voice came in too quiet.
    gain: Param,
    start: gtk::Button,
    keep: gtk::Button,
    again: gtk::Button,
    unmute: gtk::Button,
    phase: Cell<Phase>,
    before: RefCell<Option<Device>>,
    /// A result is in place and was not taken back.
    applied: Cell<bool>,
    /// What Enter does on the page on show.
    primary: RefCell<Option<gtk::Button>>,
}

struct Step {
    root: gtk::Box,
    progress: gtk::ProgressBar,
    left: gtk::Label,
    meter: LevelMeter,
    seconds: f32,
}

impl Step {
    /// Both steps read the same way: what to do, the thing to look at,
    /// then how long is left. `content` goes before the meter, `label`
    /// names the meter.
    fn new(
        number: u8,
        title: &str,
        text: &str,
        seconds: f32,
        content: Option<&gtk::Widget>,
        label: &gtk::Label,
        target: bool,
    ) -> Self {
        let root = page();
        let step = caption(&format!("Passo {number} de 2"));
        step.add_css_class("step");
        root.append(&step);
        root.append(&big(title));
        let text = caption(text);
        text.add_css_class("body-text");
        root.append(&text);
        if let Some(content) = content {
            root.append(content);
        }

        let visual = gtk::Box::new(gtk::Orientation::Vertical, 6);
        visual.add_css_class("cal-meter");
        // At the foot of the page: the meter and the time left stay at the
        // same place from one step to the next.
        visual.set_vexpand(true);
        visual.set_valign(gtk::Align::End);
        label.set_xalign(0.0);
        visual.append(label);
        let meter = LevelMeter::new("Nível do microfone");
        meter.set_size_request(-1, 28);
        meter.set_target(target);
        visual.append(&meter);
        visual.append(&MeterScale::new());
        root.append(&visual);

        let progress = gtk::ProgressBar::builder()
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        progress.update_property(&[gtk::accessible::Property::Label(title)]);
        let left = gtk::Label::builder().width_chars(4).xalign(1.0).build();
        left.add_css_class("readout");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("cal-progress");
        row.append(&progress);
        row.append(&left);
        root.append(&row);
        let this = Self {
            root,
            progress,
            left,
            meter,
            seconds,
        };
        this.set(0.0);
        this
    }

    fn set(&self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        self.progress.set_fraction(p.into());
        self.left
            .set_label(&format!("{:.0} s", (self.seconds * (1.0 - p)).ceil()));
    }
}

/// What to tell someone reading the sentence, from the meter's held peak.
fn speech_hint(peak_db: f32) -> (&'static str, &'static str) {
    match peak_db {
        p if p < -50.0 => ("Comece a ler quando quiser", "caption-muted"),
        p if p < TARGET.0 => ("Fale um pouco mais alto", "warn-text"),
        p if p <= HOT => ("Bom, continue assim", "good-text"),
        _ => ("Um pouco mais baixo", "warn-text"),
    }
}

/// The overall word on a result, from how far the voice is above the room,
/// with its colour and icon. Both good outcomes are green: amber means a
/// level being pushed. The icon tells them apart.
fn verdict(snr_db: f32) -> (&'static str, Tone, &'static str) {
    match snr_db {
        s if s > 45.0 => ("Sinal excelente", Tone::Good, "starred-symbolic"),
        s if s > 30.0 => ("Sinal bom", Tone::Good, "object-select-symbolic"),
        _ => ("Sinal fraco", Tone::Danger, "dialog-warning-symbolic"),
    }
}

fn page() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 12);
    b.add_css_class("dialog-page");
    b
}

fn big(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    l.add_css_class("title-2");
    l
}

/// An icon in a tinted circle.
fn badge(icon: &str, size: i32, class: &str) -> (gtk::Box, gtk::Image) {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.add_css_class(class);
    b.set_halign(gtk::Align::Center);
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(size);
    image.set_halign(gtk::Align::Center);
    image.set_valign(gtk::Align::Center);
    image.set_vexpand(true);
    b.append(&image);
    (b, image)
}

fn buttons(list: &[&gtk::Button]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.set_halign(gtk::Align::End);
    b.set_valign(gtk::Align::End);
    b.set_vexpand(true);
    b.set_margin_top(12);
    for w in list {
        b.append(*w);
    }
    b
}

pub fn explain(e: CalibrationError) -> (&'static str, &'static str) {
    match e {
        CalibrationError::NoSpeech => (
            "Não ouvi sua voz",
            "O que chegou foi quase igual ao ruído do ambiente. Fale mais perto do microfone, ou aumente o \
             ganho, e tente de novo.",
        ),
        CalibrationError::Silent => (
            "O microfone está em silêncio",
            "Não chegou som nenhum. Veja se ele não está mudo no próprio botão e se você escolheu o microfone \
             certo.",
        ),
        CalibrationError::Interrupted => (
            "A gravação foi interrompida",
            "O microfone parou de enviar som no meio do ajuste. Confira o cabo USB e tente de novo.",
        ),
    }
}

#[derive(Debug, PartialEq)]
struct Finding {
    name: &'static str,
    value: String,
    /// What it was before, when the adjustment changed it.
    old: Option<String>,
    meaning: String,
}

/// The value it had before, written the same way, if it moved.
fn changed(before: Option<f32>, now: f32, write: fn(f32) -> String) -> Option<String> {
    let old = before?;
    (write(old) != write(now)).then(|| write(old))
}

/// What was measured and what changed, in plain words.
fn summary(c: &Calibration, before: Option<&Device>) -> Vec<Finding> {
    let mut out = vec![
        Finding {
            name: "Ruído do ambiente",
            value: format::db(c.noise_db),
            old: None,
            meaning: match c.snr_db {
                s if s > 45.0 => "Seu ambiente é silencioso",
                s if s > 30.0 => "Um pouco de ruído, nada que atrapalhe",
                _ => "Ambiente barulhento: a redução de ruído foi ao máximo",
            }
            .into(),
        },
        Finding {
            name: "Sua voz",
            value: format::db(c.speech_db),
            old: None,
            // The distance from the noise is in the verdict above.
            meaning: format!("Picos em {}", format::db(c.peak_db)),
        },
    ];
    if let Some(gain) = c.hw_gain_db {
        let old = before.and_then(|d| d.hardware).map(|h| h.gain_db);
        out.push(Finding {
            name: "Ganho do microfone",
            value: format::db(gain),
            old: old.filter(|o| (o - gain).abs() >= 0.3).map(format::db),
            meaning: match old {
                Some(o) if (o - gain).abs() < 0.3 => "Já estava certo".into(),
                // The arrow beside it already shows what it was.
                Some(o) if o < gain => "Aumentado para a sua voz".into(),
                Some(_) => "Diminuído para não estourar".into(),
                None => "Ajustado para a sua voz".into(),
            },
        });
    }
    let chain = before.map(|d| d.settings.chain);
    if c.chain.input_gain_db != 0.0 {
        out.push(Finding {
            name: "Ganho digital",
            value: format::signed_db(c.chain.input_gain_db),
            old: changed(
                chain.map(|c| c.input_gain_db),
                c.chain.input_gain_db,
                format::signed_db,
            ),
            meaning: "Completa o que faltava no volume".into(),
        });
    }
    out.push(Finding {
        name: "Portão de ruído",
        value: format::db(c.chain.gate.threshold_db),
        old: changed(
            chain.map(|c| c.gate.threshold_db),
            c.chain.gate.threshold_db,
            format::db,
        ),
        meaning: "Abaixa o microfone quando você para de falar".into(),
    });
    let most = c
        .chain
        .eq
        .bands
        .iter()
        .map(|b| b.gain_db.abs())
        .fold(0.0, f32::max);
    out.push(Finding {
        name: "Equalizador",
        value: if most > 0.0 {
            format!("até {}", format::db(most))
        } else {
            "plano".into()
        },
        old: None,
        meaning: if most > 0.0 {
            "Correções leves para o timbre da sua voz".into()
        } else {
            "Seu timbre não precisou de correção".into()
        },
    });
    out.push(Finding {
        name: "Compressor",
        value: format::signed_db(c.chain.compressor.makeup_db),
        old: changed(
            chain.map(|c| c.compressor.makeup_db),
            c.chain.compressor.makeup_db,
            format::signed_db,
        ),
        meaning: "Deixa a voz mais alta e com volume constante".into(),
    });
    out
}

fn finding_row(f: &Finding) -> gtk::Box {
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
    texts.set_hexpand(true);
    let name = gtk::Label::builder().label(f.name).xalign(0.0).build();
    name.add_css_class("param-strong");
    texts.append(&name);
    texts.append(&caption(&f.meaning));
    // "12,0 → 18,5 dB": the old number quiet, the new one plain.
    let values = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    values.set_valign(gtk::Align::Center);
    if let Some(old) = &f.old {
        let unit = |v: &str| v.rsplit_once(' ').map(|(_, u)| u.to_owned());
        let same_unit = unit(old) == unit(&f.value);
        let old = match old.rsplit_once(' ') {
            Some((n, _)) if same_unit => n.to_owned(),
            _ => old.clone(),
        };
        for text in [old.as_str(), "→"] {
            let l = gtk::Label::new(Some(text));
            l.add_css_class("caption-muted");
            l.add_css_class("finding-old");
            values.append(&l);
        }
    }
    let value = gtk::Label::builder().label(&f.value).xalign(1.0).build();
    value.add_css_class("readout");
    value.add_css_class("finding");
    values.append(&value);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("finding-row");
    row.append(&texts);
    row.append(&values);
    row
}

impl CalibrationDialog {
    pub fn open(
        parent: &impl IsA<gtk::Widget>,
        model: &Rc<Model>,
        toasts: &adw::ToastOverlay,
    ) -> Rc<Self> {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(160)
            // One size for every page, so that the dialog never jumps or
            // moves its close button between steps.
            .vhomogeneous(true)
            .hhomogeneous(true)
            .build();

        let intro = page();
        intro.add_css_class("cal-intro");
        let (picture, _) = badge("audio-input-microphone-symbolic", 48, "status-badge");
        picture.add_css_class("cal-badge");
        // Centred in the room the tallest page leaves.
        let hero = gtk::Box::new(gtk::Orientation::Vertical, 12);
        hero.set_vexpand(true);
        hero.set_valign(gtk::Align::Center);
        hero.append(&picture);
        intro.append(&hero);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let title = big("Ajuste automático");
        title.set_xalign(0.5);
        title.set_justify(gtk::Justification::Center);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        column.append(&title);
        let text = caption(
            "O programa ouve o ambiente e a sua voz e acerta ganho, ruído e timbre sozinho.",
        );
        text.add_css_class("body-text");
        text.set_xalign(0.5);
        text.set_justify(gtk::Justification::Center);
        column.append(&text);
        let steps = gtk::Box::new(gtk::Orientation::Vertical, 0);
        steps.add_css_class("cal-steps");
        column.append(&steps);
        for (n, title, text) in [
            (
                "1",
                "Fique em silêncio",
                "3 segundos, para medir o ruído do ambiente.",
            ),
            (
                "2",
                "Fale normalmente",
                "8 segundos, lendo uma frase na distância de sempre.",
            ),
        ] {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("finding-row");
            let badge = gtk::Label::new(Some(n));
            badge.add_css_class("number");
            badge.set_valign(gtk::Align::Center);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let name = gtk::Label::builder().label(title).xalign(0.0).build();
            name.add_css_class("param-strong");
            texts.append(&name);
            texts.append(&caption(text));
            row.append(&badge);
            row.append(&texts);
            steps.append(&row);
        }
        hero.append(
            &adw::Clamp::builder()
                .maximum_size(420)
                .tightening_threshold(420)
                .child(&column)
                .build(),
        );
        let start = gtk::Button::with_label("Começar");
        start.add_css_class("suggested-action");
        let row = buttons(&[&start]);
        row.set_halign(gtk::Align::Center);
        row.set_vexpand(false);
        intro.append(&row);
        stack.add_named(&intro, Some("intro"));

        let noise = Step::new(
            1,
            "Fique em silêncio",
            "Estou ouvindo só o ambiente. Deixe o ventilador e o computador como sempre ficam.",
            NOISE_SECONDS,
            None,
            &caption("Ruído do ambiente"),
            false,
        );
        stack.add_named(&noise.root, Some("noise"));
        let sentence = gtk::Label::builder()
            .label(SENTENCE)
            .wrap(true)
            .xalign(0.0)
            .build();
        sentence.add_css_class("sentence");
        let hint = caption("");
        hint.add_css_class("cal-hint");
        let speech = Step::new(
            2,
            "Fale normalmente",
            "Leia em voz alta, no seu tom e na distância de sempre:",
            SPEECH_SECONDS,
            Some(sentence.upcast_ref()),
            &hint,
            true,
        );
        stack.add_named(&speech.root, Some("speech"));

        let done = page();
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        summary.add_css_class("cal-summary");
        let (verdict_badge, verdict_icon) = badge("object-select-symbolic", 32, "verdict-badge");
        verdict_badge.set_valign(gtk::Align::Center);
        summary.append(&verdict_badge);
        let verdict_texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        verdict_texts.set_valign(gtk::Align::Center);
        let verdict_title = gtk::Label::builder().xalign(0.0).wrap(true).build();
        verdict_title.add_css_class("verdict");
        verdict_title.set_accessible_role(gtk::AccessibleRole::Heading);
        let verdict_text = caption("");
        verdict_texts.append(&verdict_title);
        verdict_texts.append(&verdict_text);
        summary.append(&verdict_texts);
        done.append(&summary);
        let results = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // A fixed window onto the findings: their number varies, the
        // dialog's height does not.
        done.append(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .min_content_height(RESULTS_HEIGHT)
                .max_content_height(RESULTS_HEIGHT)
                .propagate_natural_height(true)
                .child(&results)
                .build(),
        );
        let undo = gtk::Button::with_label("Desfazer");
        undo.set_tooltip_text(Some("Voltar aos ajustes de antes"));
        let keep = gtk::Button::with_label("Manter");
        keep.add_css_class("suggested-action");
        done.append(&buttons(&[&undo, &keep]));
        stack.add_named(&done, Some("done"));

        // Laid out like the introduction: the page is as tall as the
        // result, so what went wrong sits in the middle of it.
        let problem = page();
        problem.add_css_class("cal-intro");
        let problem_hero = gtk::Box::new(gtk::Orientation::Vertical, 12);
        problem_hero.set_vexpand(true);
        problem_hero.set_valign(gtk::Align::Center);
        let (problem_picture, _) = badge("dialog-warning-symbolic", 48, "status-badge");
        problem_picture.add_css_class("cal-badge");
        problem_hero.append(&problem_picture);
        let problem_title = big("");
        problem_title.set_xalign(0.5);
        problem_title.set_justify(gtk::Justification::Center);
        problem_title.set_accessible_role(gtk::AccessibleRole::Heading);
        let problem_text = caption("");
        problem_text.add_css_class("body-text");
        problem_text.set_xalign(0.5);
        problem_text.set_justify(gtk::Justification::Center);
        let problem_column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        problem_column.append(&problem_title);
        problem_column.append(&problem_text);
        problem_hero.append(
            &adw::Clamp::builder()
                .maximum_size(420)
                .tightening_threshold(420)
                .child(&problem_column)
                .build(),
        );
        problem.append(&problem_hero);
        // A quiet voice is fixed with more gain: right here, no detour.
        let gain = Param::new(&Spec {
            label: "Ganho do microfone",
            unit: Unit::Db,
            range: Range::linear(0.0, 30.0, 0.0, 0.5),
            tooltip: "O ganho do próprio microfone. Aumente até os picos da voz chegarem perto de −12 dB.",
        });
        gain.root.add_css_class("cal-gain");
        gain.root.set_visible(false);
        gain.connect(glib::clone!(
            #[strong]
            model,
            move |v| model.set_gain(v)
        ));
        gain.root.set_margin_top(8);
        problem_column.append(&gain.root);
        let close = gtk::Button::with_label("Fechar");
        let unmute = gtk::Button::with_label("Ligar o microfone");
        let again = gtk::Button::with_label("Tentar de novo");
        problem.append(&buttons(&[&close, &unmute, &again]));
        stack.add_named(&problem, Some("problem"));

        let bar = adw::ToolbarView::new();
        let header = adw::HeaderBar::builder().show_title(false).build();
        bar.add_top_bar(&header);
        // 460 px wide and as tall as the tallest page, for every page: the
        // dialog keeps one size, the clamp keeps long lines wrapping.
        bar.set_content(Some(
            &adw::Clamp::builder()
                .maximum_size(WIDTH)
                .tightening_threshold(WIDTH)
                .child(&stack)
                .build(),
        ));
        let dialog = adw::Dialog::builder()
            .title(CUSTOM_AUTO)
            .child(&bar)
            .follows_content_size(true)
            .default_widget(&start)
            .build();

        let this = Rc::new(Self {
            dialog: dialog.clone(),
            model: model.clone(),
            stack,
            noise,
            speech,
            hint,
            verdict_badge,
            verdict_icon,
            verdict_title,
            verdict_text,
            results,
            problem_title,
            problem_text,
            gain,
            start,
            keep,
            again,
            unmute,
            phase: Cell::new(Phase::Intro),
            before: RefCell::default(),
            applied: Cell::new(false),
            primary: RefCell::default(),
        });
        // Enter still means the main button after a slider took the focus:
        // only what did not use the key arrives here.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            this,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, mods| {
                let enter = matches!(
                    key,
                    gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter
                );
                let primary = this.primary.borrow().clone();
                match primary {
                    Some(b) if enter && mods.is_empty() && b.is_sensitive() => {
                        b.activate();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        bar.add_controller(keys);
        let begin = glib::clone!(
            #[weak]
            this,
            move |_: &gtk::Button| this.begin()
        );
        this.start.connect_clicked(begin.clone());
        this.again.connect_clicked(begin);
        this.unmute.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.model.set_muted(false);
                this.begin();
            }
        ));
        for b in [&this.keep, &close] {
            b.connect_clicked(glib::clone!(
                #[weak]
                dialog,
                move |_| {
                    dialog.close();
                }
            ));
        }
        undo.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.applied.set(false);
                this.model
                    .with_device(|device| Command::UndoCalibration { device });
                this.dialog.close();
            }
        ));
        // Keeps `this` alive exactly as long as the dialog is open.
        let alive = RefCell::new(Some(this.clone()));
        let toasts = toasts.clone();
        dialog.connect_closed(move |_| {
            let Some(this) = alive.take() else { return };
            if this.is_running() {
                this.model.send(Command::CancelCalibration);
            }
            // "Manter", Escape or the close button: the result stays, and
            // can still be taken back from the main window.
            if this.applied.get() {
                toasts.add_toast(applied_toast());
            }
        });
        dialog.present(Some(parent));
        this.show("intro");
        this
    }

    /// Switch pages and make the page's main button answer to Enter.
    fn show(&self, name: &str) {
        if self.stack.visible_child_name().as_deref() != Some(name) {
            self.stack.set_visible_child_name(name);
        }
        let primary = match name {
            "intro" => Some(&self.start),
            "done" => Some(&self.keep),
            "problem" if self.unmute.is_visible() => Some(&self.unmute),
            "problem" => Some(&self.again),
            _ => None,
        };
        for b in [&self.unmute, &self.again] {
            if Some(b) == primary {
                b.add_css_class("suggested-action");
            } else {
                b.remove_css_class("suggested-action");
            }
        }
        self.dialog.set_default_widget(primary);
        if let Some(b) = primary {
            b.grab_focus();
        }
        self.primary.replace(primary.cloned());
    }

    fn begin(&self) {
        let state = self.model.state();
        let Some(d) = current(&state) else {
            self.fail(
                "Nenhum microfone",
                "Conecte um microfone e tente de novo.",
                false,
            );
            return;
        };
        if d.hardware.is_some_and(|h| h.muted) {
            self.fail(
                "O microfone está mudo",
                "Para ouvir a sua voz, ele precisa estar ligado.",
                true,
            );
            return;
        }
        self.before.replace(Some(d.clone()));
        self.applied.set(false);
        self.noise.set(0.0);
        self.speech.set(0.0);
        self.phase.set(Phase::Starting);
        self.show("noise");
        self.model
            .with_device(|device| Command::StartCalibration { device });
    }

    pub fn is_starting(&self) -> bool {
        self.phase.get() == Phase::Starting
    }

    /// Closing has to cancel it.
    pub fn is_running(&self) -> bool {
        matches!(self.phase.get(), Phase::Starting | Phase::Running)
    }

    pub fn fail(&self, title: &str, text: &str, muted: bool) {
        self.fail_with(title, text, muted, false);
    }

    /// `quiet`: the voice was too low, which more gain fixes.
    fn fail_with(&self, title: &str, text: &str, muted: bool, quiet: bool) {
        self.phase.set(Phase::Finished);
        self.problem_title.set_label(title);
        self.problem_text.set_label(text);
        self.unmute.set_visible(muted);
        let hardware = current(&self.model.state()).and_then(|d| d.hardware);
        if let Some(h) = hardware.filter(|_| quiet) {
            // The microphone's own range, as in the main window.
            self.gain
                .slider
                .set_range(Range::linear(h.min_db, h.max_db, h.gain_db, 0.5));
            self.gain.set(h.gain_db);
        }
        self.gain.root.set_visible(quiet && hardware.is_some());
        self.show("problem");
    }

    pub fn status(&self, s: &CalibrationStatus) {
        if !self.is_running() {
            return;
        }
        self.phase.set(Phase::Running);
        match s {
            CalibrationStatus::Noise { progress } => {
                self.noise.set(*progress);
                self.show("noise");
            }
            CalibrationStatus::Speech { progress } => {
                self.speech.set(*progress);
                self.show("speech");
            }
            CalibrationStatus::Done { result } => {
                self.phase.set(Phase::Finished);
                self.applied.set(true);
                let (word, tone, icon) = verdict(result.snr_db);
                self.verdict_title.set_label(word);
                self.verdict_text.set_label(&format!(
                    "Sua voz está {} acima do ruído",
                    format::db(result.snr_db.max(0.0))
                ));
                for t in [Tone::Good, Tone::Warn, Tone::Danger] {
                    self.verdict_badge.remove_css_class(t.class());
                }
                self.verdict_badge.add_css_class(tone.class());
                for c in ["good-text", "warn-text", "danger-text"] {
                    self.verdict_title.remove_css_class(c);
                }
                self.verdict_title
                    .add_css_class(&format!("{}-text", tone.class()));
                self.verdict_icon.set_icon_name(Some(icon));
                while let Some(c) = self.results.first_child() {
                    self.results.remove(&c);
                }
                for f in summary(result, self.before.borrow().as_ref()) {
                    self.results.append(&finding_row(&f));
                }
                self.show("done");
            }
            CalibrationStatus::Failed { error } => {
                let (title, text) = explain(*error);
                let quiet = matches!(error, CalibrationError::NoSpeech | CalibrationError::Silent);
                self.fail_with(title, text, false, quiet);
            }
            CalibrationStatus::Cancelled => {
                self.fail("Ajuste cancelado", "Nada foi alterado.", false);
            }
        }
    }

    pub fn meters(&self, m: &Meters) {
        for step in [&self.noise, &self.speech] {
            if step.root.is_mapped() {
                step.meter.set(Some((m.in_peak_db, m.in_rms_db)));
                step.meter.set_clipping(m.clipping);
            }
        }
        if self.speech.root.is_mapped() {
            let (text, class) = speech_hint(self.speech.meter.held_peak());
            if self.hint.label() != text {
                self.hint.set_label(text);
                for c in ["caption-muted", "warn-text", "good-text"] {
                    self.hint.remove_css_class(c);
                }
                self.hint.add_css_class(class);
            }
        }
    }
}

fn applied_toast() -> adw::Toast {
    let t = adw::Toast::builder()
        .title("Ajuste aplicado")
        .button_label("Desfazer")
        .action_name("win.undo-calibration")
        .timeout(8)
        .build();
    t.set_priority(adw::ToastPriority::High);
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::tests::mic;
    use openmic_core::params::ChainParams;

    fn result() -> Calibration {
        Calibration {
            noise_db: -62.0,
            speech_db: -30.0,
            peak_db: -14.0,
            snr_db: 32.0,
            hw_gain_db: Some(12.5),
            chain: ChainParams::default(),
        }
    }

    fn meaning(c: &Calibration, name: &str, before: &Device) -> Option<String> {
        summary(c, Some(before))
            .into_iter()
            .find(|f| f.name == name)
            .map(|f| f.meaning)
    }

    #[test]
    fn tells_which_way_the_gain_went() {
        let mut d = mic("a"); // 5 dB
        assert!(
            meaning(&result(), "Ganho do microfone", &d)
                .unwrap()
                .starts_with("Aumentado")
        );
        d.hardware.as_mut().unwrap().gain_db = 20.0;
        assert!(
            meaning(&result(), "Ganho do microfone", &d)
                .unwrap()
                .starts_with("Diminuído")
        );
        d.hardware.as_mut().unwrap().gain_db = 12.5;
        assert_eq!(
            meaning(&result(), "Ganho do microfone", &d).unwrap(),
            "Já estava certo"
        );
    }

    #[test]
    fn changed_values_keep_what_they_were() {
        let mut d = mic("a"); // 5 dB
        d.settings.chain.gate.threshold_db = -60.0;
        let all = summary(&result(), Some(&d));
        let old = |name: &str| all.iter().find(|f| f.name == name).unwrap().old.clone();
        assert_eq!(old("Ganho do microfone").as_deref(), Some("5,0 dB"));
        assert_eq!(old("Portão de ruído").as_deref(), Some("\u{2212}60,0 dB"));
        assert_eq!(old("Ruído do ambiente"), None);
        // Nothing to compare with: no arrow.
        assert!(summary(&result(), None).iter().all(|f| f.old.is_none()));
        // Unchanged values have none either.
        d.hardware.as_mut().unwrap().gain_db = 12.5;
        d.settings.chain.gate.threshold_db = result().chain.gate.threshold_db;
        assert!(summary(&result(), Some(&d)).iter().all(|f| f.old.is_none()));
    }

    #[test]
    fn the_verdict_follows_the_distance_from_the_noise() {
        assert_eq!(verdict(48.0).0, "Sinal excelente");
        assert_eq!(verdict(36.0).0, "Sinal bom");
        assert_eq!(verdict(20.0).0, "Sinal fraco");
        // A good result never wears the warning colour.
        assert_eq!(verdict(48.0).1, Tone::Good);
        assert_eq!(verdict(36.0).1, Tone::Good);
        assert_ne!(
            verdict(48.0).2,
            verdict(36.0).2,
            "the icon tells them apart"
        );
        assert_eq!(verdict(20.0).1, Tone::Danger);
    }

    #[test]
    fn the_speech_hint_points_to_the_target_band() {
        assert_eq!(speech_hint(-120.0).0, "Comece a ler quando quiser");
        assert_eq!(speech_hint(-30.0).0, "Fale um pouco mais alto");
        assert_eq!(speech_hint(-12.0).0, "Bom, continue assim");
        assert_eq!(speech_hint(TARGET.0).1, "good-text");
        assert_eq!(speech_hint(-3.0).0, "Um pouco mais baixo");
    }

    #[test]
    fn only_mentions_what_was_changed() {
        let mut c = result();
        c.hw_gain_db = None;
        assert_eq!(meaning(&c, "Ganho do microfone", &mic("a")), None);
        assert_eq!(meaning(&c, "Ganho digital", &mic("a")), None);
        c.chain.input_gain_db = 6.0;
        assert!(meaning(&c, "Ganho digital", &mic("a")).is_some());
    }
}

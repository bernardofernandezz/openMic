//! Cards of the processing stages, in the order the sound goes through them.

use super::model::{Model, current};
use crate::format::{self, Unit};
use crate::widgets::chip::{Chip, Tone};
use crate::widgets::meter::{Gauge, GaugeKind};
use crate::widgets::module_card::{ModuleCard, caption};
use crate::widgets::param::{Param, Spec};
use crate::widgets::slider::Range;
use crate::widgets::transfer::TransferCurve;
use crate::widgets::wrap::{Flow, wrap_box};
use adw::prelude::BreakpointBinExt;
use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;
use libadwaita as adw;
use openmic_core::dsp::meter::Meters;
use openmic_core::params::{ChainParams, DenoiseEngine};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Numbers that move faster than this cannot be read; slower, and the bar
/// under them falls too far from what they say.
const READOUT: Duration = Duration::from_millis(150);
/// Why "Volume final" does nothing while processing is off.
const BYPASSED: &str = "Sem efeito com o processamento desligado";

type Get<T> = fn(&ChainParams) -> T;
type Field = fn(&mut ChainParams) -> &mut f32;

pub struct Modules {
    /// The section: its heading, then the cards.
    pub root: gtk::Box,
    voice: Live,
    gate: Param,
    gate_state: Chip,
    deess: Live,
    comp: Live,
    curve: TransferCurve,
    limit: Live,
    /// The gate's switch, as the daemon holds it, and processing is on.
    gate_on: Cell<bool>,
    /// No meters are arriving.
    quiet: Cell<bool>,
}

/// When the number under a gauge may change again.
#[derive(Debug, Default)]
struct Readout {
    at: Option<Instant>,
}

impl Readout {
    fn due(&mut self, now: Instant) -> bool {
        if self.at.is_some_and(|t| now.duration_since(t) < READOUT) {
            return false;
        }
        self.at = Some(now);
        true
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// What the bar shows a moment from now: it reaches a higher value at once
/// and lets go of a lower one slowly, so the number takes the larger.
fn on_bar(target: f32, shown: f32) -> f32 {
    target.max(shown)
}

/// A label and a number over a thin meter that follows the sound.
struct Live {
    root: gtk::Box,
    gauge: Gauge,
    value: gtk::Label,
    format: fn(f32) -> String,
    readout: RefCell<Readout>,
}

impl Live {
    fn new(name: &str, span: f32, kind: GaugeKind, format: fn(f32) -> String) -> Self {
        // Laid out like a parameter, so the bar lines up with the tracks above.
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("live");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let label = gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .build();
        label.add_css_class("param-name");
        let value = gtk::Label::builder().xalign(1.0).build();
        value.add_css_class("readout");
        value.add_css_class("live-value");
        head.append(&label);
        head.append(&value);
        let gauge = Gauge::new(name, span, kind);
        root.append(&head);
        root.append(&gauge);
        let this = Self {
            root,
            gauge,
            value,
            format,
            readout: RefCell::default(),
        };
        this.write(0.0);
        this
    }

    fn set(&self, v: f32) {
        self.gauge.set(v);
        // The number says what the bar shows, not the loudest moment since
        // it last changed, so the two never tell different stories.
        if self.readout.borrow_mut().due(Instant::now()) {
            self.write(on_bar(v, self.gauge.shown()));
        }
    }

    /// Back to rest at once.
    fn reset(&self) {
        self.readout.borrow_mut().reset();
        self.gauge.set(0.0);
        self.write(0.0);
    }

    fn write(&self, v: f32) {
        let text = (self.format)(v);
        if self.value.label() != text {
            self.value.set_label(&text);
        }
        // Nothing happening is not news.
        let zero = text.starts_with("0 ") || text.starts_with("0,0 ");
        if zero {
            self.value.add_css_class("zero");
        } else {
            self.value.remove_css_class("zero");
        }
    }
}

/// Decibels taken off, written as the cut they are: "−1,8 dB".
fn cut(v: f32) -> String {
    format::db(-v)
}

struct Builder<'a> {
    model: &'a Rc<Model>,
    defaults: ChainParams,
}

impl Builder<'_> {
    fn card(
        &self,
        title: &str,
        text: &str,
        on: Get<bool>,
        set: fn(&mut ChainParams, bool),
    ) -> ModuleCard {
        let card = ModuleCard::new(title, text);
        let (m, known) = (self.model.clone(), self.model.clone());
        card.connect_switched(
            move || known.chain().is_some_and(|c| on(&c)),
            move |v| m.edit_chain(|c| set(c, v)),
        );
        let c = card.clone();
        self.model.watch(move |s| {
            if let Some(d) = current(s) {
                c.set_enabled(on(&d.settings.chain));
            }
        });
        card
    }

    fn param(
        &self,
        label: &'static str,
        unit: Unit,
        travel: Range,
        tooltip: &'static str,
        field: Field,
    ) -> Param {
        let mut defaults = self.defaults;
        let range = Range {
            default: *field(&mut defaults),
            ..travel
        };
        let p = Param::new(&Spec {
            label,
            unit,
            range,
            tooltip,
        });
        let m = self.model.clone();
        p.connect(move |v| m.edit_chain(|c| *field(c) = v));
        let shown = p.clone();
        self.model.watch(move |s| {
            if let Some(d) = current(s) {
                let mut chain = d.settings.chain;
                shown.set(*field(&mut chain));
            }
        });
        p
    }
}

const fn linear(min: f32, max: f32, step: f32) -> Range {
    Range::linear(min, max, 0.0, step)
}

const fn log(min: f32, max: f32, step: f32) -> Range {
    Range::log(min, max, 0.0, step)
}

/// Sliders show everything the daemon accepts that makes sense for a voice.
impl Modules {
    pub fn new(model: &Rc<Model>) -> Rc<Self> {
        let b = Builder {
            model,
            defaults: ChainParams::default(),
        };
        // Every card keeps its own height; dealt left to right, so the
        // signal chain still reads in order.
        let grid = wrap_box(Flow::Masonry { min: 320, most: 3 }, 16);

        let denoise = b.card(
            "Redução de ruído",
            "Apaga ventilador, teclado e rua, e deixa a voz.",
            |c| c.denoise.enabled,
            |c, v| c.denoise.enabled = v,
        );
        denoise.add(&engine(model));
        denoise.add(
            &b.param(
                "Intensidade",
                Unit::Percent,
                linear(0.0, 1.0, 0.01),
                "Quanto do ruído é removido",
                |c| &mut c.denoise.strength,
            )
            .root,
        );
        let voice = Live::new("Voz detectada", 1.0, GaugeKind::Presence, format::percent);
        voice
            .root
            .set_tooltip_text(Some("Quanto do som agora parece voz"));
        denoise.add(&voice.root);
        grid.append(&denoise.root);

        let highpass = b.card(
            "Filtro de graves",
            "Tira batidas na mesa, vento e ronco.",
            |c| c.highpass.enabled,
            |c, v| c.highpass.enabled = v,
        );
        highpass.add(
            &b.param(
                "Cortar abaixo de",
                Unit::Hz,
                log(20.0, 400.0, 1.0),
                "Sons mais graves que isto são cortados",
                |c| &mut c.highpass.freq_hz,
            )
            .root,
        );
        highpass.add(&caption("Voz grave: 70 Hz. Voz aguda: 110 Hz."));
        grid.append(&highpass.root);

        let gate_card = b.card(
            "Portão de ruído",
            "Abaixa o microfone enquanto você não fala.",
            |c| c.gate.enabled,
            |c, v| c.gate.enabled = v,
        );
        let gate = b.param(
            "Abrir a partir de",
            Unit::Db,
            linear(-80.0, 0.0, 1.0),
            "A barra mostra o som agora. Deixe o marcador acima do ruído e abaixo da sua voz.",
            |c| &mut c.gate.threshold_db,
        );
        gate.slider.show_live();
        gate_card.add(&gate.root);
        let gate_state = Chip::new();
        gate_card.set_status(&gate_state);
        gate_card.add_advanced(
            &b.param(
                "Redução ao fechar",
                Unit::Db,
                linear(0.0, 60.0, 1.0),
                "Quanto o microfone abaixa quando você não fala",
                |c| &mut c.gate.range_db,
            )
            .root,
        );
        gate_card.add_advanced(
            &b.param(
                "Espera antes de fechar",
                Unit::Ms,
                linear(0.0, 1000.0, 10.0),
                "Evita cortar o fim das palavras.",
                |c| &mut c.gate.hold_ms,
            )
            .root,
        );
        gate_card.add_advanced(
            &b.param(
                "Tempo para fechar",
                Unit::Ms,
                log(5.0, 2000.0, 5.0),
                "Quão devagar ele abaixa",
                |c| &mut c.gate.release_ms,
            )
            .root,
        );
        grid.append(&gate_card.root);

        let deesser = b.card(
            "Controle de sibilância",
            "Suaviza os “s” e “ch” que machucam o ouvido.",
            |c| c.deesser.enabled,
            |c, v| c.deesser.enabled = v,
        );
        deesser.add(
            &b.param(
                "Limiar",
                Unit::Db,
                linear(-40.0, 0.0, 0.5),
                "Quanto mais baixo, mais vezes ele age.",
                |c| &mut c.deesser.threshold_db,
            )
            .root,
        );
        let deess = Live::new("Redução agora", 12.0, GaugeKind::Reduction, cut);
        deesser.add(&deess.root);
        deesser.add_advanced(
            &b.param(
                "A partir de",
                Unit::Hz,
                log(2000.0, 12_000.0, 50.0),
                "Sibilância acima deste nível é suavizada",
                |c| &mut c.deesser.freq_hz,
            )
            .root,
        );
        deesser.add_advanced(
            &b.param(
                "Redução máxima",
                Unit::Db,
                linear(0.0, 24.0, 0.5),
                "O máximo que um “s” pode ser abaixado",
                |c| &mut c.deesser.range_db,
            )
            .root,
        );
        grid.append(&deesser.root);

        let compressor = b.card(
            "Compressor",
            "Aproxima o volume dos sussurros e dos gritos.",
            |c| c.compressor.enabled,
            |c, v| c.compressor.enabled = v,
        );
        let curve =
            TransferCurve::new("Curva do compressor: nível de saída para cada nível de entrada");
        let main = gtk::Box::new(gtk::Orientation::Vertical, 8);
        main.set_hexpand(true);
        main.append(
            &b.param(
                "Limiar",
                Unit::Db,
                linear(-60.0, 0.0, 0.5),
                "Acima deste nível a voz começa a ser comprimida.",
                |c| &mut c.compressor.threshold_db,
            )
            .root,
        );
        main.append(
            &b.param(
                "Taxa",
                Unit::Ratio,
                log(1.0, 20.0, 0.1),
                "Quanto maior, mais parecido fica o volume.",
                |c| &mut c.compressor.ratio,
            )
            .root,
        );
        compressor.add(&beside(&main, &curve));
        let comp = Live::new("Redução agora", 18.0, GaugeKind::Reduction, cut);
        compressor.add(&comp.root);
        compressor.add_advanced(
            &b.param(
                "Ganho de compensação",
                Unit::SignedDb,
                linear(0.0, 30.0, 0.5),
                "Devolve o volume que a compressão tirou.",
                |c| &mut c.compressor.makeup_db,
            )
            .root,
        );
        compressor.add_advanced(
            &b.param(
                "Ataque",
                Unit::Ms,
                log(0.1, 200.0, 0.1),
                "Quão rápido o compressor reage",
                |c| &mut c.compressor.attack_ms,
            )
            .root,
        );
        compressor.add_advanced(
            &b.param(
                "Retorno",
                Unit::Ms,
                log(5.0, 2000.0, 5.0),
                "Quão rápido ele solta",
                |c| &mut c.compressor.release_ms,
            )
            .root,
        );
        compressor.add_advanced(
            &b.param(
                "Transição suave",
                Unit::Db,
                linear(0.0, 24.0, 0.5),
                "Quanto maior, mais gradual é a entrada da compressão.",
                |c| &mut c.compressor.knee_db,
            )
            .root,
        );
        grid.append(&compressor.root);

        let limiter = b.card(
            "Limitador",
            "Trava de segurança contra estouros.",
            |c| c.limiter.enabled,
            |c, v| c.limiter.enabled = v,
        );
        limiter.add(
            &b.param(
                "Teto",
                Unit::Db,
                linear(-24.0, 0.0, 0.1),
                "O volume nunca passa daqui",
                |c| &mut c.limiter.ceiling_db,
            )
            .root,
        );
        let limit = Live::new("Redução agora", 12.0, GaugeKind::Reduction, cut);
        limiter.add(&limit.root);
        let output = b.param(
            "Volume final",
            Unit::SignedDb,
            linear(-24.0, 24.0, 0.5),
            "Volume entregue aos aplicativos, logo antes do limitador.",
            |c| &mut c.output_gain_db,
        );
        output.slider.set_origin(0.0);
        limiter.add_always(&output.root);
        // The daemon skips it together with every effect.
        model.watch(move |s| {
            if let Some(d) = current(s) {
                output.set_unavailable((!d.settings.enabled).then_some(BYPASSED));
            }
        });
        limiter.add_advanced(
            &b.param(
                "Retorno",
                Unit::Ms,
                log(5.0, 1000.0, 5.0),
                "Quão rápido ele solta",
                |c| &mut c.limiter.release_ms,
            )
            .root,
        );
        grid.append(&limiter.root);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.set_margin_top(8);
        root.append(&section_head());
        root.append(&grid);

        let this = Rc::new(Self {
            root,
            voice,
            gate,
            gate_state,
            deess,
            comp,
            curve,
            limit,
            gate_on: Cell::new(false),
            quiet: Cell::new(true),
        });
        this.idle();
        model.watch(glib::clone!(
            #[weak]
            this,
            move |s| {
                if let Some(d) = current(s) {
                    this.curve.set(&d.settings.chain.compressor);
                    this.gate_on
                        .set(d.settings.enabled && d.settings.chain.gate.enabled);
                    if this.quiet.get() {
                        this.show_quiet_gate();
                    }
                }
            }
        ));
        this
    }

    pub fn meters(&self, m: &Meters, chain: &ChainParams, active: bool) {
        self.quiet.set(false);
        // Stages that are off must not look busy.
        let when = |on: bool, v: f32| if on && active { v } else { 0.0 };
        self.voice.set(when(chain.denoise.enabled, m.voice));
        self.gate.slider.set_live(Some(m.in_peak_db));
        match (active && chain.gate.enabled, m.gate_open) {
            (false, _) => self.gate_state.set("", Tone::Neutral),
            (true, true) => self.gate_state.set("Aberto", Tone::Good),
            (true, false) => self.gate_state.set("Fechado", Tone::Neutral),
        }
        self.deess
            .set(when(chain.deesser.enabled, m.deess_db.abs()));
        self.comp
            .set(when(chain.compressor.enabled, m.comp_db.abs()));
        self.curve.set_level(active.then_some(m.in_rms_db));
        self.limit
            .set(when(chain.limiter.enabled, m.limit_db.abs()));
    }

    pub fn idle(&self) {
        self.quiet.set(true);
        for l in [&self.voice, &self.deess, &self.comp, &self.limit] {
            l.reset();
        }
        self.gate.slider.set_live(None);
        self.show_quiet_gate();
        self.curve.set_level(None);
    }

    fn show_quiet_gate(&self) {
        let text = if self.gate_on.get() { "Sem sinal" } else { "" };
        self.gate_state.set(text, Tone::Neutral);
    }
}

/// "Efeitos" and what the order of the cards means.
fn section_head() -> gtk::Box {
    let head = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title = gtk::Label::builder().label("Efeitos").xalign(0.0).build();
    title.add_css_class("section-title");
    title.set_accessible_role(gtk::AccessibleRole::Heading);
    head.append(&title);
    head.append(&caption("Na ordem em que o som passa"));
    head
}

/// The compressor's sliders with its curve to the right, or under them
/// when the card is too narrow for both.
fn beside(main: &gtk::Box, curve: &TransferCurve) -> adw::BreakpointBin {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.append(main);
    row.append(curve);
    let bin = adw::BreakpointBin::builder()
        .child(&row)
        // Required by BreakpointBin; smaller than any card.
        .width_request(200)
        .height_request(112)
        .build();
    if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 300px") {
        let narrow = adw::Breakpoint::new(condition);
        narrow.add_setters(&[(&row, "orientation", gtk::Orientation::Vertical)]);
        narrow.add_setters(&[(&row, "spacing", 12)]);
        bin.add_breakpoint(narrow);
    }
    bin
}

fn engine(model: &Rc<Model>) -> gtk::Box {
    let light = gtk::ToggleButton::with_label("Leve");
    light.set_tooltip_text(Some(
        "RNNoise: quase não usa processador e tem pouco atraso",
    ));
    let best = gtk::ToggleButton::with_label("Máxima (IA)");
    best.set_tooltip_text(Some(
        "DeepFilterNet: limpa melhor, usa mais processador e atrasa um pouco mais",
    ));
    best.set_group(Some(&light));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    row.set_homogeneous(true);
    row.append(&light);
    row.append(&best);
    best.connect_toggled(glib::clone!(
        #[strong]
        model,
        move |b| {
            let to = if b.is_active() {
                DenoiseEngine::DeepFilter
            } else {
                DenoiseEngine::Rnnoise
            };
            model.edit_chain(|c| c.denoise.engine = to);
        }
    ));
    model.watch(move |s| {
        if let Some(d) = current(s) {
            let b = if d.settings.chain.denoise.engine == DenoiseEngine::DeepFilter {
                &best
            } else {
                &light
            };
            if !b.is_active() {
                b.set_active(true);
            }
        }
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_follows_the_bar_a_few_times_a_second() {
        let t = Instant::now();
        let mut r = Readout::default();
        assert!(r.due(t), "the first value shows at once");
        assert!(!r.due(t + Duration::from_millis(50)));
        assert!(r.due(t + READOUT));
        r.reset();
        assert!(r.due(t + READOUT));
        // Rising: the bar is there at once. Falling: it is still up high.
        assert_eq!(on_bar(0.8, 0.2), 0.8);
        assert_eq!(on_bar(0.1, 0.6), 0.6);
    }

    #[test]
    fn cuts_read_with_a_real_minus_and_rest_at_zero() {
        assert_eq!(cut(1.8), "\u{2212}1,8 dB");
        assert_eq!(cut(0.0), "0,0 dB");
    }
}

//! Top strip: gain, mute, levels, listening to oneself and the voice test.

use super::model::{Model, current};
use super::set_class;
use crate::format::{self, Unit};
use crate::widgets::meter::{HOT, LevelMeter, MeterScale};
use crate::widgets::module_card::{caption, heading};
use crate::widgets::param::{Param, Spec};
use crate::widgets::slider::Range;
use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;
use openmic_core::dsp::meter::Meters;
use openmic_core::protocol::{
    Audition, AuditionAction, Command, Device, MonitorSource, Output, State,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long the clipping warning stays after the last overload.
const CLIP_SHOWN: Duration = Duration::from_secs(3);
/// The numbers next to the meters change this often, or nobody could read them.
const READOUT: Duration = Duration::from_millis(250);
/// This many separate peaks above `HOT` within `HOT_WINDOW` earn a hint to
/// lower the gain, as does one loud stretch that lasts `HOT_STRETCH`...
const HOT_PEAKS: usize = 3;
const HOT_WINDOW: Duration = Duration::from_secs(2);
const HOT_STRETCH: Duration = Duration::from_secs(1);
/// ...and peaks closer together than this are the same one.
const SAME_PEAK: Duration = Duration::from_millis(120);
/// The hint goes away once peaks have stayed below `HOT` this long.
const CALM_AFTER: Duration = Duration::from_secs(3);
/// Longest voice test, in seconds. Mirrors the daemon's `MAX_SAMPLE`
/// (crates/daemon/src/app.rs), which stops recording by itself there.
const TAKE_MAX_S: f32 = 12.0;

pub struct SignalPanel {
    pub root: gtk::Box,
    /// Side by side, or on top of each other in a narrow window.
    pub sliders: gtk::Box,
    /// Same for hearing oneself and the voice test, but the other way round.
    pub listening: gtk::Box,
    /// Between hearing oneself and the voice test; turns upright when they
    /// sit side by side.
    pub split: gtk::Separator,
    input: Level,
    output: Level,
    status: gtk::Label,
    clipped: gtk::Box,
    clipped_at: Cell<Option<Instant>>,
    readout_at: Cell<Option<Instant>>,
    calm_status: RefCell<(String, Tone)>,
    hot: RefCell<HotWatch>,
    offline: Cell<bool>,
    /// What the status line shows now, to touch it only on change.
    shown_status: RefCell<(String, Tone)>,
}

/// Colour of the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tone {
    #[default]
    Calm,
    Warn,
    Danger,
}

/// Notices when the input keeps going too loud, and when it has calmed down
/// for a while, so that the hint neither flickers nor nags. Fed the raw peak
/// of every meter frame: the meter's held peak would turn one short burst
/// into seconds of "too loud".
#[derive(Debug, Default)]
struct HotWatch {
    hot: bool,
    /// When each recent peak above `HOT` started.
    peaks: VecDeque<Instant>,
    /// The last frame above `HOT`.
    last_above: Option<Instant>,
    /// Since when the frames have been above `HOT` without a break.
    above_since: Option<Instant>,
}

impl HotWatch {
    fn step(&mut self, peak_db: f32, now: Instant) -> bool {
        let above = peak_db > HOT;
        if above {
            let new_peak = self
                .last_above
                .is_none_or(|t| now.duration_since(t) > SAME_PEAK);
            if new_peak {
                self.peaks.push_back(now);
                self.above_since = Some(now);
            }
            self.last_above = Some(now);
        } else if self
            .last_above
            .is_none_or(|t| now.duration_since(t) > SAME_PEAK)
        {
            self.above_since = None;
        }
        while self
            .peaks
            .front()
            .is_some_and(|t| now.duration_since(*t) > HOT_WINDOW)
        {
            self.peaks.pop_front();
        }
        let stretch = self
            .above_since
            .is_some_and(|t| now.duration_since(t) >= HOT_STRETCH);
        if !self.hot && (self.peaks.len() >= HOT_PEAKS || stretch) {
            self.hot = true;
        } else if self.hot
            && self
                .last_above
                .is_none_or(|t| now.duration_since(t) >= CALM_AFTER)
        {
            self.hot = false;
            self.peaks.clear();
        }
        self.hot
    }
}

/// What the status line says, by priority. The clipping warning has its own
/// place on top of all of this.
fn status_line(calm: &(String, Tone), offline: bool, hot: bool) -> (String, Tone) {
    if offline {
        (
            "Sem conexão: os valores podem estar desatualizados".into(),
            Tone::Warn,
        )
    } else if hot && calm.1 != Tone::Danger {
        (
            "Alto demais: baixe um pouco o ganho do microfone".into(),
            Tone::Warn,
        )
    } else {
        calm.clone()
    }
}

struct Level {
    meter: LevelMeter,
    value: gtk::Label,
}

impl Level {
    fn new(name: &str, description: &str) -> (Self, gtk::Label) {
        let label = gtk::Label::builder().label(name).xalign(0.0).build();
        label.add_css_class("meter-name");
        let value = gtk::Label::builder()
            .label(format::level(-120.0))
            .xalign(1.0)
            .width_chars(8)
            .build();
        value.add_css_class("readout");
        (
            Self {
                meter: LevelMeter::new(description),
                value,
            },
            label,
        )
    }

    fn set(&self, peak: f32, rms: f32, readout: bool) {
        self.meter.set(Some((peak, rms)));
        if readout {
            // The number belongs to the peak mark.
            let db = self.meter.held_peak();
            let text = format::level(db);
            if self.value.label() != text {
                self.value.set_label(&text);
                self.meter.describe(db);
            }
        }
    }

    fn clear(&self) {
        self.meter.set(None);
        self.value.set_label(&format::level(-120.0));
    }
}

/// One quiet line about what is going on.
fn status_text(d: &Device) -> (String, Tone) {
    if d.hardware.is_some_and(|h| h.muted) {
        return (
            "Microfone silenciado: os aplicativos não recebem sua voz".into(),
            Tone::Danger,
        );
    }
    let mut parts = vec![
        if d.in_use {
            "Em uso por um aplicativo"
        } else {
            "Nenhum aplicativo usando"
        }
        .to_owned(),
    ];
    if d.settings.enabled && d.latency_ms >= 1.0 {
        parts.push(format!("atraso de {}", format::ms(d.latency_ms)));
    }
    (parts.join(" · "), Tone::Calm)
}

/// The whole row, and the box of its two sliders.
fn gain_section(model: &Rc<Model>) -> (gtk::Box, gtk::Box) {
    let mute_icon = gtk::Image::from_icon_name("audio-input-microphone-symbolic");
    mute_icon.set_pixel_size(24);
    let mute_label = gtk::Label::new(Some("Silenciar"));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_valign(gtk::Align::Center);
    content.set_halign(gtk::Align::Center);
    content.append(&mute_icon);
    content.append(&mute_label);
    // A 64 px tile: the one control nobody may have to look for.
    let mute = gtk::Button::builder()
        .child(&content)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Start)
        .build();
    mute.add_css_class("mute");
    mute.connect_clicked(glib::clone!(
        #[strong]
        model,
        move |_| {
            // Insensitive without a hardware mute, so this always works.
            super::toggle_mute(&model);
        }
    ));

    let hardware = Param::new(&Spec {
        label: "Ganho do microfone",
        unit: Unit::Db,
        range: Range::linear(0.0, 30.0, 0.0, 0.5),
        tooltip: "O ganho do próprio microfone. Aumente até os picos da voz chegarem perto de −12 dB.",
    });
    hardware.connect(glib::clone!(
        #[strong]
        model,
        move |v| model.set_gain(v)
    ));
    let none = gtk::Box::new(gtk::Orientation::Vertical, 2);
    none.set_valign(gtk::Align::Center);
    let none_title = gtk::Label::builder()
        .label("Sem controle de ganho")
        .xalign(0.0)
        .build();
    none_title.add_css_class("param-name");
    none.append(&none_title);
    none.append(&caption(
        "Este microfone não deixa o computador mudar o ganho.",
    ));
    let gain = gtk::Stack::builder()
        .hhomogeneous(true)
        .vhomogeneous(false)
        .hexpand(true)
        .build();
    gain.add_named(&hardware.root, Some("hardware"));
    gain.add_named(&none, Some("none"));

    let trim = Param::new(&Spec {
        label: "Ganho digital",
        unit: Unit::SignedDb,
        range: Range::linear(-24.0, 24.0, 0.0, 0.5),
        tooltip: "Aumenta ou diminui o som depois do microfone, antes dos efeitos.",
    });
    trim.slider.set_origin(0.0);
    trim.root.set_hexpand(true);
    trim.connect(glib::clone!(
        #[strong]
        model,
        move |v| model.edit_chain(|c| c.input_gain_db = v)
    ));

    let sliders = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    sliders.set_homogeneous(true);
    sliders.set_valign(gtk::Align::Center);
    sliders.append(&gain);
    sliders.append(&trim.root);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    row.append(&mute);
    row.append(&sliders);
    sliders.set_hexpand(true);

    model.watch(move |s| {
        let Some(d) = current(s) else { return };
        trim.set(d.settings.chain.input_gain_db);
        // The daemon skips the trim while processing is off.
        trim.set_unavailable(
            (!d.settings.enabled).then_some("Sem efeito com o processamento desligado"),
        );
        gain.set_visible_child_name(if d.hardware.is_some() {
            "hardware"
        } else {
            "none"
        });
        mute.set_sensitive(d.hardware.is_some());
        if let Some(h) = d.hardware {
            hardware
                .slider
                // No value is "the" right one to reset to, so reset is inert.
                .set_range(Range::linear(h.min_db, h.max_db, h.gain_db, 0.5));
            hardware.set(h.gain_db);
        }
        let muted = d.hardware.is_some_and(|h| h.muted);
        set_class(&mute, "muted", muted);
        mute_icon.set_icon_name(Some(if muted {
            "microphone-disabled-symbolic"
        } else {
            "audio-input-microphone-symbolic"
        }));
        mute_label.set_label(if muted { "Mudo" } else { "Silenciar" });
        mute.set_tooltip_text(Some(match (d.hardware.is_some(), muted) {
            (false, _) => "Este microfone não tem mudo controlado pelo computador",
            (true, true) => "Ninguém está ouvindo você. Clique para voltar (Ctrl+M)",
            (true, false) => "Silenciar o microfone (Ctrl+M)",
        }));
        mute.update_state(&[gtk::accessible::State::Pressed(if muted {
            gtk::AccessibleTristate::True
        } else {
            gtk::AccessibleTristate::False
        })]);
    });
    (row, sliders)
}

impl SignalPanel {
    pub fn new(model: &Rc<Model>) -> Rc<Self> {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 12);
        card.add_css_class("panel");
        card.set_hexpand(true);
        let (gain, sliders) = gain_section(model);
        card.append(&gain);

        let (input, input_name) = Level::new("ENTRADA", "Nível de entrada");
        let (output, output_name) = Level::new("SAÍDA", "Nível de saída");
        let grid = gtk::Grid::builder()
            .column_spacing(12)
            .row_spacing(8)
            .build();
        grid.set_vexpand(true);
        grid.set_valign(gtk::Align::Center);
        for (row, level, name) in [(0, &input, &input_name), (1, &output, &output_name)] {
            grid.attach(name, 0, row, 1, 1);
            grid.attach(&level.meter, 1, row, 1, 1);
            grid.attach(&level.value, 2, row, 1, 1);
        }
        grid.attach(&MeterScale::new(), 1, 2, 1, 1);
        card.append(&grid);

        let status = caption("");
        status.set_wrap(false);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let clipped = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        clipped.add_css_class("clipped");
        clipped.append(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        let advice = gtk::Label::new(None);
        clipped.append(&advice);
        clipped.set_halign(gtk::Align::Start);
        // Same place, same height: nothing jumps when the warning appears.
        let foot = gtk::Stack::new();
        foot.add_child(&status);
        foot.add_child(&clipped);
        card.append(&foot);

        // Fixed width: state texts in here must never push the meters around.
        let listening = gtk::Box::new(gtk::Orientation::Vertical, 0);
        listening.add_css_class("panel");
        listening.set_hexpand(false);
        listening.set_width_request(376);
        let split = gtk::Separator::new(gtk::Orientation::Horizontal);
        split.add_css_class("split");
        listening.append(&listen_section(model));
        listening.append(&split);
        listening.append(&audition_section(model));

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        root.append(&card);
        root.append(&listening);

        let this = Rc::new(Self {
            root,
            sliders,
            listening,
            split,
            input,
            output,
            status,
            clipped,
            clipped_at: Cell::default(),
            readout_at: Cell::default(),
            calm_status: RefCell::default(),
            hot: RefCell::default(),
            offline: Cell::default(),
            shown_status: RefCell::default(),
        });
        model.watch(glib::clone!(
            #[weak]
            this,
            move |s| {
                let Some(d) = current(s) else { return };
                advice.set_label(if d.hardware.is_some() {
                    "Estourando — reduza o ganho"
                } else {
                    "Estourando — fale mais longe do microfone"
                });
                this.calm_status.replace(status_text(d));
                this.refresh_status();
            }
        ));
        this
    }

    pub fn meters(&self, m: &Meters) {
        let now = Instant::now();
        let readout = self
            .readout_at
            .get()
            .is_none_or(|t| now.duration_since(t) >= READOUT);
        if readout {
            self.readout_at.set(Some(now));
        }
        self.input.set(m.in_peak_db, m.in_rms_db, readout);
        self.output.set(m.out_peak_db, m.out_rms_db, readout);
        if m.clipping {
            self.clipped_at.set(Some(now));
        }
        let clipping = self
            .clipped_at
            .get()
            .is_some_and(|t| now.duration_since(t) < CLIP_SHOWN);
        let was_hot = self.hot.borrow().hot;
        // The clipping warning already says it, louder: the gentler hint
        // must not follow it with the same news, so it starts over after.
        let hot = if clipping {
            self.hot.replace(HotWatch::default());
            false
        } else {
            self.hot.borrow_mut().step(m.in_peak_db, now)
        };
        if hot != was_hot {
            self.refresh_status();
        }
        self.show_clipping(clipping);
    }

    /// No more readings: rest at silence instead of freezing.
    pub fn idle(&self) {
        self.input.clear();
        self.output.clear();
        self.clipped_at.set(None);
        self.show_clipping(false);
        self.hot.replace(HotWatch::default());
        self.refresh_status();
    }

    /// While the connection is lost, the last values stay on screen: say so.
    pub fn set_offline(&self, offline: bool) {
        if self.offline.replace(offline) != offline {
            self.refresh_status();
        }
    }

    fn refresh_status(&self) {
        let line = status_line(
            &self.calm_status.borrow(),
            self.offline.get(),
            self.hot.borrow().hot,
        );
        if *self.shown_status.borrow() == line {
            return;
        }
        self.status.set_label(&line.0);
        set_class(&self.status, "warn-text", line.1 == Tone::Warn);
        set_class(&self.status, "danger-text", line.1 == Tone::Danger);
        self.shown_status.replace(line);
    }

    fn show_clipping(&self, on: bool) {
        self.input.meter.set_clipping(on);
        if let Some(stack) = self.clipped.parent().and_downcast::<gtk::Stack>() {
            let child: &gtk::Widget = if on {
                self.clipped.upcast_ref()
            } else {
                self.status.upcast_ref()
            };
            if stack.visible_child().as_ref() != Some(child) {
                stack.set_visible_child(child);
            }
        }
    }
}

fn listen_section(model: &Rc<Model>) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_hexpand(true);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    switch.update_property(&[gtk::accessible::Property::Label("Ouvir meu microfone")]);
    switch.set_tooltip_text(Some("Ouvir meu microfone (Ctrl+L)"));
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    head.append(&heading("Ouvir meu microfone"));
    head.append(&switch);
    root.append(&head);
    switch.connect_active_notify(glib::clone!(
        #[strong]
        model,
        move |s| {
            model.edit_monitor(|m| m.enabled = s.is_active());
        }
    ));

    let hint = icon_caption(
        "audio-headphones-symbolic",
        "Use fones de ouvido para não dar microfonia",
    );
    // Hearing the raw sound can make the effects seem broken. The reminder
    // takes the place of the hint, so that nothing below moves.
    let unprocessed = icon_caption(
        "dialog-warning-symbolic",
        "Você está ouvindo sem os efeitos",
    );
    unprocessed.add_css_class("warn-text");
    let hints = gtk::Stack::builder()
        .hhomogeneous(true)
        .vhomogeneous(true)
        .build();
    hints.add_child(&hint);
    hints.add_child(&unprocessed);
    root.append(&hints);

    let volume = Param::inline(&Spec {
        label: "Volume",
        unit: Unit::Percent,
        range: Range::linear(0.0, 1.0, 0.7, 0.01),
        tooltip: "Só muda o que você ouve, não o que os aplicativos recebem.",
    });
    volume.connect(glib::clone!(
        #[strong]
        model,
        move |v| model.edit_monitor(|m| m.volume = v)
    ));
    root.append(&volume.root);

    let names = gtk::StringList::new(&[]);
    let outputs = gtk::DropDown::builder().model(&names).hexpand(true).build();
    outputs.update_property(&[gtk::accessible::Property::Label("Saída de som")]);
    outputs.set_tooltip_text(Some("Onde você se ouve"));
    super::ellipsize_dropdown(&outputs);
    let processed = gtk::ToggleButton::with_label("Processado");
    let raw = gtk::ToggleButton::with_label("Original");
    raw.set_group(Some(&processed));
    processed.set_tooltip_text(Some("Ouvir como os aplicativos recebem"));
    raw.set_tooltip_text(Some("Ouvir o som cru do microfone, para comparar"));
    let source = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    source.add_css_class("linked");
    source.append(&processed);
    source.append(&raw);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&outputs);
    row.append(&source);
    root.append(&row);

    raw.connect_toggled(glib::clone!(
        #[strong]
        model,
        move |b| {
            let to = if b.is_active() {
                MonitorSource::Raw
            } else {
                MonitorSource::Processed
            };
            model.edit_monitor(|m| m.source = to);
        }
    ));
    let shown: Rc<RefCell<Vec<Output>>> = Rc::default();
    let updating = Rc::new(Cell::new(false));
    outputs.connect_selected_notify(glib::clone!(
        #[strong]
        model,
        #[strong]
        shown,
        #[strong]
        updating,
        move |d| {
            if updating.get() {
                return;
            }
            let chosen = (d.selected() as usize)
                .checked_sub(1)
                .and_then(|i| shown.borrow().get(i).map(|o| o.node_name.clone()));
            model.edit_monitor(|m| m.output = chosen);
        }
    ));
    let first = Cell::new(true);
    model.watch(move |s| {
        let m = &s.monitor;
        if switch.is_active() != m.enabled {
            switch.set_active(m.enabled);
        }
        // Volume, output and source can be set up in advance and stay at full
        // strength: dimmed controls that still work would read as broken.
        let warn = m.enabled && m.source == MonitorSource::Raw;
        let wanted_hint = if warn { &unprocessed } else { &hint };
        if hints.visible_child().as_ref() != Some(wanted_hint.upcast_ref()) {
            hints.set_visible_child(wanted_hint);
        }
        volume.set(m.volume);
        let wanted = if m.source == MonitorSource::Raw {
            &raw
        } else {
            &processed
        };
        if !wanted.is_active() {
            wanted.set_active(true);
        }
        updating.set(true);
        if first.replace(false) || *shown.borrow() != s.outputs {
            let mut list = vec!["Saída padrão"];
            list.extend(s.outputs.iter().map(|o| o.name.as_str()));
            names.splice(0, names.n_items(), &list);
            shown.replace(s.outputs.clone());
        }
        let index = output_index(&s.outputs, m.output.as_deref());
        if outputs.selected() != index {
            outputs.set_selected(index);
        }
        updating.set(false);
    });
    root
}

/// A small icon and a one-line muted caption.
fn icon_caption(icon: &str, text: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    b.add_css_class("caption-muted");
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(14);
    b.append(&image);
    let label = gtk::Label::builder().label(text).xalign(0.0).build();
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    b.append(&label);
    b
}

/// Row of the output list: the first one means "system default". An output that
/// is gone shows as the default, which is what turning on will use.
fn output_index(outputs: &[Output], chosen: Option<&str>) -> u32 {
    outputs
        .iter()
        .position(|o| Some(o.node_name.as_str()) == chosen)
        .map_or(0, |i| i as u32 + 1)
}

struct AuditionView {
    primary: (&'static str, &'static str, AuditionAction),
    /// "Regravar" next to the main button.
    again: bool,
    text: String,
    /// The bar under the text: none, a red one for recording, an orange one
    /// for playing.
    bar: Bar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bar {
    None,
    Recording,
    Playing,
}

fn audition_view(a: Audition) -> AuditionView {
    match a {
        Audition::Empty => AuditionView {
            primary: ("media-record-symbolic", "Gravar", AuditionAction::Record),
            again: false,
            text: "Grave uma frase e ouça enquanto ajusta.".into(),
            bar: Bar::None,
        },
        Audition::Recording { .. } => AuditionView {
            primary: (
                "media-playback-stop-symbolic",
                "Parar",
                AuditionAction::Stop,
            ),
            again: false,
            // The time is in the readout on the heading row.
            text: "Gravando… fale uma frase.".into(),
            bar: Bar::Recording,
        },
        Audition::Ready { seconds } => AuditionView {
            primary: (
                "media-playback-start-symbolic",
                "Ouvir",
                AuditionAction::Play,
            ),
            again: true,
            text: format!(
                "Gravação de {} pronta para ouvir.",
                format::seconds(seconds)
            ),
            bar: Bar::None,
        },
        Audition::Playing { .. } => AuditionView {
            primary: (
                "media-playback-stop-symbolic",
                "Parar",
                AuditionAction::Stop,
            ),
            again: false,
            text: "Repetindo. Mexa nos controles e ouça.".into(),
            bar: Bar::Playing,
        },
    }
}

/// "2,1 s de 12 s"
fn of_seconds(done: f32, total: f32) -> String {
    let total = if total.fract() == 0.0 {
        format!("{} s", total as u32)
    } else {
        format::seconds(total)
    };
    format!("{} de {total}", format::seconds(done))
}

/// Where the loop is after `elapsed` seconds of playing a `take` seconds long.
fn loop_position(elapsed: f32, take: f32) -> f32 {
    if take > 0.0 {
        elapsed.rem_euclid(take)
    } else {
        0.0
    }
}

/// Playing since, and the length of the take: the daemon only says the
/// length, so the position is counted here.
type Loop = Rc<Cell<Option<(Instant, f32)>>>;

fn audition_section(model: &Rc<Model>) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
    // Wide enough for the busiest heading row (recording, or ready with two
    // buttons), so that side by side the halves keep their place.
    root.set_size_request(340, -1);
    let primary = gtk::Button::new();
    let again = gtk::Button::new();
    super::set_button_content(&again, "media-record-symbolic", "Regravar");
    again.add_css_class("flat");
    again.set_tooltip_text(Some("Apagar esta gravação e gravar outra"));
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("rec-dot");
    dot.set_valign(gtk::Align::Center);
    let title = heading("Testar minha voz");
    // The heading keeps its words; the card is wide enough for the buttons.
    title.set_ellipsize(gtk::pango::EllipsizeMode::None);
    let readout = gtk::Label::builder().xalign(1.0).build();
    readout.add_css_class("readout");
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head.append(&dot);
    head.append(&title);
    head.append(&readout);
    head.append(&again);
    head.append(&primary);
    root.append(&head);
    let text = caption("");
    text.set_max_width_chars(34);
    root.append(&text);

    // Always there, shown only while something runs: the card keeps its height.
    let bar = gtk::ProgressBar::new();
    bar.add_css_class("thin");
    bar.add_css_class("take");
    root.append(&bar);

    let action = Rc::new(Cell::new(AuditionAction::Record));
    primary.connect_clicked(glib::clone!(
        #[strong]
        model,
        #[strong]
        action,
        move |_| model.send(Command::Audition {
            action: action.get()
        })
    ));
    again.connect_clicked(glib::clone!(
        #[strong]
        model,
        move |_| model.send(Command::Audition {
            action: AuditionAction::Record
        })
    ));
    let playing: Loop = Rc::default();
    let ticking: RefCell<Option<gtk::TickCallbackId>> = RefCell::default();
    let last: Cell<Option<std::mem::Discriminant<Audition>>> = Cell::new(None);
    model.watch(move |s: &State| {
        let v = audition_view(s.audition);
        if text.label() != v.text {
            text.set_label(&v.text);
        }
        let kind = std::mem::discriminant(&s.audition);
        let changed = last.replace(Some(kind)) != Some(kind);
        if changed {
            let (icon, label, a) = v.primary;
            action.set(a);
            super::set_button_content(&primary, icon, label);
            again.set_visible(v.again);
            dot.set_visible(v.bar == Bar::Recording);
            set_class(&primary, "recording", v.bar == Bar::Recording);
            set_class(&primary, "tinted", a == AuditionAction::Play);
            set_class(&bar, "danger", v.bar == Bar::Recording);
            bar.set_opacity(if v.bar == Bar::None { 0.0 } else { 1.0 });
            readout.set_visible(v.bar != Bar::None);
        }
        match s.audition {
            Audition::Recording { seconds } => {
                bar.set_fraction(f64::from((seconds / TAKE_MAX_S).clamp(0.0, 1.0)));
                set_label(&readout, &of_seconds(seconds.min(TAKE_MAX_S), TAKE_MAX_S));
            }
            Audition::Playing { seconds } => {
                let since = playing.get().map_or_else(Instant::now, |(t, _)| t);
                playing.set(Some((since, seconds)));
                if ticking.borrow().is_none() {
                    ticking.replace(Some(follow_loop(&bar, &readout, &playing)));
                }
            }
            _ => {
                playing.set(None);
                if let Some(id) = ticking.take() {
                    id.remove();
                }
            }
        }
    });
    root
}

fn set_label(l: &gtk::Label, text: &str) {
    if l.label() != text {
        l.set_label(text);
    }
}

/// Move the bar with the loop, until the returned callback is removed.
fn follow_loop(
    bar: &gtk::ProgressBar,
    readout: &gtk::Label,
    playing: &Loop,
) -> gtk::TickCallbackId {
    let step = glib::clone!(
        #[strong]
        playing,
        #[weak]
        readout,
        move |bar: &gtk::ProgressBar| {
            if let Some((since, take)) = playing.get() {
                let at = loop_position(since.elapsed().as_secs_f32(), take);
                bar.set_fraction(f64::from(if take > 0.0 { at / take } else { 0.0 }));
                set_label(&readout, &of_seconds(at, take));
            }
        }
    );
    step(bar);
    bar.add_tick_callback(move |bar, _| {
        step(bar);
        glib::ControlFlow::Continue
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_outputs_fall_back_to_the_default() {
        let o = |n: &str| Output {
            node_name: n.into(),
            name: n.into(),
        };
        let list = [o("hdmi"), o("usb")];
        assert_eq!(output_index(&list, None), 0);
        assert_eq!(output_index(&list, Some("usb")), 2);
        assert_eq!(output_index(&list, Some("gone")), 0);
    }

    #[test]
    fn the_hot_hint_needs_repeated_peaks_and_waits_before_it_goes() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut w = HotWatch::default();
        // One burst of 0.6 s, frames every 33 ms: one peak, no hint.
        for ms in (0..600).step_by(33) {
            assert!(!w.step(-3.0, at(ms)), "a short burst is fine");
        }
        for ms in (600..4000).step_by(33) {
            assert!(!w.step(-30.0, at(ms)), "and nothing lingers after it");
        }
        // Three separate loud words within two seconds.
        assert!(!w.step(-4.0, at(5000)));
        assert!(!w.step(-20.0, at(5300)));
        assert!(!w.step(-4.0, at(5600)));
        assert!(!w.step(-20.0, at(5900)));
        assert!(w.step(-4.0, at(6200)));
        // Quiet for a moment: still shown. Quiet for long: gone.
        assert!(w.step(-20.0, at(8000)));
        assert!(!w.step(-20.0, at(9300)));
        // Frames of the same peak count once, even with a dip between.
        let mut w = HotWatch::default();
        for ms in [0, 33, 66, 150, 183] {
            assert!(!w.step(if ms == 33 { -9.0 } else { -4.0 }, at(ms)));
        }
        assert_eq!(w.peaks.len(), 1);
        // A long loud stretch is enough on its own.
        let mut w = HotWatch::default();
        let mut hot = false;
        for ms in (0..1100).step_by(33) {
            hot = w.step(-4.0, at(ms));
        }
        assert!(hot);
    }

    #[test]
    fn the_status_line_puts_the_most_urgent_first() {
        let calm = ("Em uso por um aplicativo".to_owned(), Tone::Calm);
        assert_eq!(status_line(&calm, false, false), calm);
        assert_eq!(status_line(&calm, false, true).1, Tone::Warn);
        assert!(status_line(&calm, true, true).0.starts_with("Sem conexão"));
        let muted = ("Microfone silenciado".to_owned(), Tone::Danger);
        assert_eq!(
            status_line(&muted, false, true),
            muted,
            "muted beats too loud"
        );
    }

    #[test]
    fn take_readouts_count_up_to_the_limit() {
        assert_eq!(of_seconds(2.14, TAKE_MAX_S), "2,1 s de 12 s");
        assert_eq!(of_seconds(1.0, 3.5), "1,0 s de 3,5 s");
        assert_eq!(loop_position(7.0, 3.0), 1.0);
        assert_eq!(loop_position(1.0, 0.0), 0.0);
    }

    #[test]
    fn the_main_button_always_does_the_next_sensible_thing() {
        assert_eq!(
            audition_view(Audition::Empty).primary.2,
            AuditionAction::Record
        );
        assert_eq!(
            audition_view(Audition::Recording { seconds: 1.0 })
                .primary
                .2,
            AuditionAction::Stop
        );
        assert_eq!(
            audition_view(Audition::Ready { seconds: 1.0 }).primary.2,
            AuditionAction::Play
        );
        assert_eq!(
            audition_view(Audition::Playing { seconds: 1.0 }).primary.2,
            AuditionAction::Stop
        );
    }
}

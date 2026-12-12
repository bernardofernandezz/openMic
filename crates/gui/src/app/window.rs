//! The main window: header, pages for every situation, and the event loop.

use super::calibration::CalibrationDialog;
use super::eq_panel::EqPanel;
use super::model::{Model, current, device};
use super::modules::Modules;
use super::presets::{self, Gone};
use super::signal::SignalPanel;
use super::{dialogs, set_class};
use crate::client::{Client, Event};
use crate::widgets::{eq_graph::EqGraph, slider::Slider};
use adw::prelude::*;
use gtk::{gio, glib};
use gtk4 as gtk;
use libadwaita as adw;
use openmic_core::protocol::{Command, Device, Message, PROTOCOL_VERSION, State};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

/// Failed attempts before "connecting" turns into "cannot connect" (~3 s).
const PATIENCE: u32 = 4;
/// Without a reading for this long the meters drop to silence.
const METER_TIMEOUT: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Connecting,
    Offline,
    /// The daemon speaks another version of the protocol.
    Mismatch,
    NoAudio,
    NoMic,
    Main,
}

impl Page {
    const ALL: [Self; 6] = [
        Self::Connecting,
        Self::Offline,
        Self::Mismatch,
        Self::NoAudio,
        Self::NoMic,
        Self::Main,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Offline => "offline",
            Self::Mismatch => "mismatch",
            Self::NoAudio => "no-audio",
            Self::NoMic => "no-mic",
            Self::Main => "main",
        }
    }

    /// `state` is `None` until the daemon has answered once.
    fn choose(online: bool, failures: u32, state: Option<&State>) -> Self {
        match state {
            None if online || failures < PATIENCE => Self::Connecting,
            None => Self::Offline,
            Some(s) if s.protocol != PROTOCOL_VERSION => Self::Mismatch,
            Some(s) if !s.audio_server => Self::NoAudio,
            Some(s) if current(s).is_none() => Self::NoMic,
            // After a lost connection the last state stays, under a banner.
            Some(_) => Self::Main,
        }
    }
}

pub struct MainWindow {
    window: adw::ApplicationWindow,
    model: Rc<Model>,
    pages: gtk::Stack,
    banner: adw::Banner,
    /// Processing is off: sticky under the header, wherever the page is.
    bypass: adw::Banner,
    toasts: adw::ToastOverlay,
    /// Everything that needs the daemon.
    content: gtk::Box,
    controls: gtk::Box,
    bar: adw::HeaderBar,
    /// The microphone picker and the muted pill next to it.
    device_box: gtk::Box,
    signal: Rc<SignalPanel>,
    eq: Rc<EqPanel>,
    modules: Rc<Modules>,
    online: Cell<bool>,
    failures: Cell<u32>,
    last_reading: Cell<Option<Instant>>,
    last_toast: RefCell<Option<(String, Instant)>>,
    /// Asked to become the system default, not confirmed yet.
    new_default: RefCell<Option<String>>,
    /// Microphone the controls were last shown for.
    shown: RefCell<Option<String>>,
    calibration: RefCell<Weak<CalibrationDialog>>,
}

impl MainWindow {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let (client, events) = Client::start();
        let model = Model::new(client);

        let signal = SignalPanel::new(&model);
        let toasts = adw::ToastOverlay::new();
        let eq = EqPanel::new(
            &model,
            glib::clone!(
                #[strong]
                model,
                #[strong]
                toasts,
                move |gone| offer_undo(&toasts, &model, gone, Some("Equalizador zerado"))
            ),
        );
        let modules = Modules::new(&model);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
        content.add_css_class("content");
        content.append(&signal.root);
        let (preset_row, preset_header) = presets::build(
            &model,
            glib::clone!(
                #[strong]
                model,
                #[strong]
                toasts,
                move |gone| offer_undo(&toasts, &model, gone, None)
            ),
        );
        content.append(&preset_row);
        content.append(&eq.root);
        content.append(&modules.root);

        let clamp = adw::Clamp::builder()
            .maximum_size(1360)
            .tightening_threshold(1240)
            .child(&content)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();

        let pages = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(160)
            .vexpand(true)
            .build();
        for page in Page::ALL {
            let widget = if page == Page::Main {
                scroll.clone().upcast()
            } else {
                status_page(page, &model, &toasts)
            };
            pages.add_named(&widget, Some(page.name()));
        }
        toasts.set_child(Some(&pages));

        let banner = adw::Banner::builder()
            .title("Sem conexão com o serviço de áudio. Tentando de novo…")
            .button_label("Tentar agora")
            .build();
        banner.connect_button_clicked(glib::clone!(
            #[strong]
            model,
            move |_| model.retry()
        ));
        let bypass = adw::Banner::builder()
            .title("Processamento desligado: os aplicativos recebem o som original do microfone")
            .button_label("Ligar processamento")
            .build();
        bypass.add_css_class("bypass-banner");
        bypass.connect_button_clicked(glib::clone!(
            #[strong]
            model,
            move |_| model.set_enabled(true)
        ));

        let Header {
            bar,
            controls,
            device_box,
            brand,
            muted_word,
        } = header(&model);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&bar);
        view.add_top_bar(&banner);
        view.add_top_bar(&bypass);
        view.set_content(Some(&toasts));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("openMic")
            .default_width(1120)
            .default_height(800)
            .width_request(480)
            .height_request(360)
            .content(&view)
            .build();

        // Only one breakpoint applies at a time: the last matching one.
        // Wide windows give the listening card a little room too.
        if let Ok(condition) = adw::BreakpointCondition::parse("min-width: 1280sp") {
            let wide = adw::Breakpoint::new(condition);
            wide.add_setters(&[(&signal.listening, "width-request", 420)]);
            window.add_breakpoint(wide);
        }
        // Below this the two cards of the top strip go on top of each other,
        // and the two halves of the listening card side by side.
        if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 940sp") {
            let narrow = adw::Breakpoint::new(condition);
            narrow.add_setters(&[
                (&signal.root, "orientation", gtk::Orientation::Vertical),
                (
                    &signal.listening,
                    "orientation",
                    gtk::Orientation::Horizontal,
                ),
            ]);
            narrow.add_setters(&[(&signal.split, "orientation", gtk::Orientation::Vertical)]);
            window.add_breakpoint(narrow);
        }
        // Too narrow for those halves side by side: stacked again.
        if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 780sp") {
            let medium = adw::Breakpoint::new(condition);
            medium.add_setters(&[(&signal.root, "orientation", gtk::Orientation::Vertical)]);
            window.add_breakpoint(medium);
        }
        // A quarter of a tiled screen.
        if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 600sp") {
            let tiny = adw::Breakpoint::new(condition);
            for b in [&signal.root, &signal.sliders] {
                tiny.add_setters(&[(b, "orientation", gtk::Orientation::Vertical)]);
            }
            // The switch keeps its one name; the room comes from the margin.
            tiny.add_setters(&[(&controls, "margin-end", 0)]);
            // The name of the microphone matters more than its brand.
            tiny.add_setters(&[(&brand, "visible", false)]);
            tiny.add_setters(&[(&muted_word, "visible", false)]);
            let compact = preset_header.clone();
            tiny.connect_apply(glib::clone!(
                #[weak]
                content,
                move |_| {
                    content.add_css_class("tiny");
                    compact.compact(true);
                }
            ));
            tiny.connect_unapply(glib::clone!(
                #[weak]
                content,
                move |_| {
                    content.remove_css_class("tiny");
                    preset_header.compact(false);
                }
            ));
            window.add_breakpoint(tiny);
        }

        let this = Rc::new(Self {
            window,
            model,
            pages,
            banner,
            bypass,
            toasts,
            content,
            controls,
            bar,
            device_box,
            signal,
            eq,
            modules,
            online: Cell::default(),
            failures: Cell::default(),
            last_reading: Cell::default(),
            last_toast: RefCell::default(),
            new_default: RefCell::default(),
            shown: RefCell::default(),
            calibration: RefCell::default(),
        });
        this.actions();
        this.model.watch(glib::clone!(
            #[weak]
            this,
            move |s| this.show(s)
        ));
        this.model.connect_error(glib::clone!(
            #[weak]
            this,
            move |e| this.refused(e)
        ));
        this.window.connect_suspended_notify(glib::clone!(
            #[weak]
            this,
            move |w| this.model.watch_meters(!w.is_suspended())
        ));
        this.choose_page();
        glib::spawn_future_local(glib::clone!(
            #[weak]
            this,
            async move {
                while let Ok(e) = events.recv().await {
                    this.event(e);
                }
            }
        ));
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    // ------------------------------------------------------------- events

    fn event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Connected => {
                self.online.set(true);
                self.model.connected(!self.window.is_suspended());
                self.choose_page();
            }
            Event::Disconnected => {
                self.online.set(false);
                self.failures.set(self.failures.get().saturating_add(1));
                self.idle();
                let dialog = self.calibration.borrow().upgrade();
                if let Some(d) = dialog.filter(|d| d.is_running()) {
                    d.fail(
                        "O ajuste parou",
                        "A conexão com o serviço de áudio caiu. Tente de novo.",
                        false,
                    );
                }
                self.choose_page();
            }
            Event::Message(m) => {
                self.failures.set(0);
                self.message(m);
            }
        }
    }

    fn message(self: &Rc<Self>, m: Message) {
        match m {
            Message::Reply { id, error, state } => {
                self.model.replied(id, error.as_deref());
                if let Some(s) = state {
                    self.model.receive(*s);
                }
            }
            Message::State(s) => self.model.receive(*s),
            Message::Meters(m) => {
                self.reading();
                self.signal.meters(&m);
                if let Some(d) = current(&self.model.state()) {
                    self.modules
                        .meters(&m, &d.settings.chain, d.settings.enabled);
                }
                let dialog = self.calibration.borrow().upgrade();
                if let Some(d) = dialog {
                    d.meters(&m);
                }
            }
            Message::Spectrum(s) => {
                self.reading();
                self.eq.graph.set_spectra(Some(s));
            }
            Message::Calibration(s) => {
                let dialog = self.calibration.borrow().upgrade();
                if let Some(d) = dialog {
                    d.status(&s);
                }
            }
        }
    }

    /// Something live arrived: make sure somebody notices when it stops.
    fn reading(self: &Rc<Self>) {
        if self.last_reading.replace(Some(Instant::now())).is_some() {
            return;
        }
        glib::timeout_add_local(
            METER_TIMEOUT,
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    if this
                        .last_reading
                        .get()
                        .is_some_and(|t| t.elapsed() < METER_TIMEOUT)
                    {
                        return glib::ControlFlow::Continue;
                    }
                    this.last_reading.set(None);
                    this.idle();
                    glib::ControlFlow::Break
                }
            ),
        );
    }

    fn idle(&self) {
        self.signal.idle();
        self.modules.idle();
        self.eq.graph.set_spectra(None);
    }

    fn refused(&self, error: &str) {
        self.new_default.take();
        let dialog = self.calibration.borrow().upgrade();
        if let Some(d) = dialog.filter(|d| d.is_starting()) {
            d.fail("Não deu para começar", &sentence(error), false);
            return;
        }
        // A refused drag must not pile up thirty messages a second.
        let now = Instant::now();
        let repeated =
            self.last_toast.borrow().as_ref().is_some_and(|(e, t)| {
                e == error && now.duration_since(*t) < Duration::from_secs(4)
            });
        if !repeated {
            self.last_toast.replace(Some((error.to_owned(), now)));
            self.toasts.add_toast(toast(&sentence(error)));
        }
    }

    // -------------------------------------------------------------- state

    fn choose_page(&self) {
        let state = self.model.state();
        let known = self.model.is_known().then_some(&*state);
        let online = self.online.get();
        let page = Page::choose(online, self.failures.get(), known);
        if self.pages.visible_child_name().as_deref() != Some(page.name()) {
            self.pages.set_visible_child_name(page.name());
        }
        let live = online && page == Page::Main;
        self.content.set_sensitive(live);
        self.controls.set_sensitive(live);
        self.controls.set_visible(page == Page::Main);
        self.device_box.set_visible(page == Page::Main);
        // Without a microphone to name, the window still says what it is.
        self.bar.set_show_title(page != Page::Main);
        let stale = !online && known.is_some();
        self.banner.set_revealed(stale);
        self.signal.set_offline(stale);
        self.bypass.set_revealed(
            page == Page::Main && current(&state).is_some_and(|d| !d.settings.enabled),
        );
        let Some(d) = current(&state) else { return };
        // Shortcuts also reach the window from within the dialog.
        let free = !state.calibrating;
        for (name, possible) in [
            ("default", !d.is_default),
            ("undo-calibration", free && d.can_undo_calibration),
            // Without a hardware mute the shortcut explains instead.
            ("mute", free),
            ("save-preset", true),
            ("restore", free),
            ("processing", free),
            ("listen", free),
            ("audition", free),
            ("calibrate", free),
        ] {
            if let Some(a) = self
                .window
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                a.set_enabled(live && possible);
            }
        }
    }

    fn show(&self, s: &State) {
        self.choose_page();
        if *self.shown.borrow() != s.selected {
            self.shown.replace(s.selected.clone());
            // What is being held belongs to the previous microphone.
            release_drags(self.content.upcast_ref());
        }
        let Some(d) = current(s) else { return };
        let off = !d.settings.enabled;
        set_class(&self.eq.root, "bypassed", off);
        set_class(&self.modules.root, "bypassed", off);
        let done = |key: &mut String| device(s, key).is_some_and(|d| d.is_default);
        if self.new_default.borrow_mut().take_if(done).is_some() {
            self.toasts
                .add_toast(toast("Agora este é o microfone padrão do sistema"));
        }
    }

    // ------------------------------------------------------------ actions

    fn actions(self: &Rc<Self>) {
        let add = |name: &str, f: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| f(&this)
            ));
            self.window.add_action(&action);
        };
        add("mute", |w| {
            if !super::toggle_mute(&w.model) {
                w.toasts.add_toast(toast(
                    "Este microfone não pode ser silenciado pelo computador",
                ));
            }
        });
        add("processing", |w| {
            if let Some(d) = current(&w.model.state()) {
                w.model.set_enabled(!d.settings.enabled);
            }
        });
        add("listen", |w| {
            w.model.edit_monitor(|m| m.enabled = !m.enabled)
        });
        add("audition", |w| {
            w.model.send(super::next_audition(w.model.state().audition))
        });
        add("default", |w| {
            w.new_default.replace(w.model.state().selected.clone());
            w.model
                .with_device(|device| Command::MakeDefault { device });
        });
        add("undo-calibration", |w| {
            w.model
                .with_device(|device| Command::UndoCalibration { device })
        });
        add("save-preset", |w| dialogs::save_preset(&w.window, &w.model));
        add("restore", |w| {
            let (toasts, model) = (w.toasts.clone(), w.model.clone());
            dialogs::restore_defaults(&w.window, &w.model, move |gone| {
                offer_undo(&toasts, &model, gone, Some("Padrões restaurados"))
            });
        });
        add("shortcuts", |w| dialogs::shortcuts(&w.window));
        add("about", |w| dialogs::about(&w.window));
        add("calibrate", |w| {
            if w.calibration.borrow().upgrade().is_none() {
                let dialog = CalibrationDialog::open(&w.window, &w.model, &w.toasts);
                w.calibration.replace(Rc::downgrade(&dialog));
            }
        });
    }
}

fn toast(text: &str) -> adw::Toast {
    adw::Toast::builder()
        .title(glib::markup_escape_text(text))
        .timeout(4)
        .build()
}

fn release_drags(w: &gtk::Widget) {
    if let Some(s) = w.downcast_ref::<Slider>() {
        s.release();
    } else if let Some(g) = w.downcast_ref::<EqGraph>() {
        g.release();
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        release_drags(&c);
        child = c.next_sibling();
    }
}

/// The daemon's messages start in lower case, like error chains do.
fn sentence(e: &str) -> String {
    let mut c = e.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// A toast with "Desfazer" that brings back what `gone` holds. `title`
/// replaces the usual text.
pub fn offer_undo(toasts: &adw::ToastOverlay, model: &Rc<Model>, gone: Gone, title: Option<&str>) {
    let t = toast(&match (&gone, title) {
        (_, Some(title)) => title.to_owned(),
        (Gone::Preset(p), None) => format!("“{}” foi apagada", p.name),
        (Gone::Settings(..), None) => "Seus ajustes foram substituídos".into(),
    });
    t.set_button_label(Some("Desfazer"));
    t.set_timeout(8);
    t.set_priority(adw::ToastPriority::High);
    t.connect_button_clicked(glib::clone!(
        #[strong]
        model,
        move |_| match &gone {
            Gone::Preset(p) => model.send(Command::SavePreset {
                name: p.name.clone(),
                chain: p.chain,
            }),
            Gone::Settings(device, settings) => model.send(Command::RestoreSettings {
                device: device.clone(),
                settings: settings.clone(),
            }),
        }
    ));
    toasts.add_toast(t);
}

/// The command that starts the background service, for the offline page:
/// the user unit install.sh sets up (a test keeps the two in step).
/// `enable --now` also brings back a service that was switched off for good.
const START_SERVICE: &str = "systemctl --user enable --now openmic";

/// A centred page for every situation without controls: a picture, a title,
/// a short text and something to do about it.
fn status_page(page: Page, model: &Rc<Model>, toasts: &adw::ToastOverlay) -> gtk::Widget {
    let (icon, title, text) = match page {
        Page::Connecting | Page::Main => {
            (None, "Conectando ao serviço de áudio", "Só um instante.")
        }
        Page::Offline => (
            Some("network-offline-symbolic"),
            "O serviço de áudio não respondeu",
            "O openMic usa um programa em segundo plano, o openmicd, para tratar o som. Ele não está \
             rodando. Para ligar o serviço, use este comando no terminal:",
        ),
        Page::Mismatch => (
            Some("dialog-warning-symbolic"),
            "Reinicie o serviço de áudio",
            "Esta janela e o serviço em segundo plano são de versões diferentes. Sair da sessão e entrar de \
             novo resolve.",
        ),
        Page::NoAudio => (
            Some("audio-volume-muted-symbolic"),
            "O som do sistema está parado",
            "O PipeWire não está respondendo. Assim que ele voltar, esta tela muda sozinha.",
        ),
        Page::NoMic => (
            Some("audio-input-microphone-symbolic"),
            "Conecte seu microfone",
            "Ligue o cabo USB. Ele é reconhecido automaticamente, não precisa instalar nada nem reabrir o \
             programa.",
        ),
    };
    let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    column.set_valign(gtk::Align::Center);
    column.add_css_class("status");

    let badge = gtk::Box::new(gtk::Orientation::Vertical, 0);
    badge.add_css_class("status-badge");
    badge.set_halign(gtk::Align::Center);
    let picture: gtk::Widget = match icon {
        Some(icon) => {
            let image = gtk::Image::from_icon_name(icon);
            image.set_pixel_size(56);
            image.upcast()
        }
        None => {
            let spinner = adw::Spinner::new();
            spinner.set_size_request(32, 32);
            spinner.upcast()
        }
    };
    picture.set_halign(gtk::Align::Center);
    picture.set_valign(gtk::Align::Center);
    picture.set_vexpand(true);
    badge.append(&picture);
    if matches!(page, Page::NoAudio | Page::Offline | Page::Mismatch) {
        badge.add_css_class("danger");
    }
    column.append(&badge);

    let heading = gtk::Label::builder()
        .label(title)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    heading.add_css_class("title-1");
    heading.set_accessible_role(gtk::AccessibleRole::Heading);
    column.append(&heading);
    // The text keeps to about 420 px; the title may be a little wider rather
    // than leave a word alone on its second line.
    let description = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    description.add_css_class("body-text");
    description.add_css_class("caption-muted");
    column.append(
        &adw::Clamp::builder()
            .maximum_size(420)
            .tightening_threshold(420)
            .child(&description)
            .build(),
    );

    let retry = || {
        let b = gtk::Button::builder()
            .label("Tentar de novo")
            .halign(gtk::Align::Center)
            .build();
        b.add_css_class("suggested-action");
        b.add_css_class("pill");
        b.connect_clicked(glib::clone!(
            #[strong]
            model,
            move |_| model.retry()
        ));
        b
    };
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 16);
    actions.add_css_class("status-actions");
    match page {
        Page::NoMic => {
            let searching = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            searching.set_halign(gtk::Align::Center);
            let spinner = adw::Spinner::new();
            spinner.set_size_request(16, 16);
            searching.append(&spinner);
            searching.append(&caption_label("Procurando microfones…"));
            actions.append(&searching);
        }
        Page::NoAudio => actions.append(&retry()),
        Page::Offline => {
            actions.append(&command_row(START_SERVICE, toasts));
            actions.append(&retry());
        }
        Page::Connecting | Page::Mismatch | Page::Main => {}
    }
    if actions.first_child().is_some() {
        column.append(&actions);
    }

    let clamp = adw::Clamp::builder()
        .maximum_size(560)
        .tightening_threshold(560)
        .child(&column)
        .build();
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build()
        .upcast()
}

fn caption_label(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("caption-muted");
    l
}

/// A command to paste in a terminal, with a button that copies it.
fn command_row(command: &str, toasts: &adw::ToastOverlay) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("callout");
    row.add_css_class("command");
    row.set_halign(gtk::Align::Center);
    let text = gtk::Label::builder()
        .label(command)
        .xalign(0.0)
        .hexpand(true)
        .selectable(true)
        // Breaks between words in the narrowest window instead of
        // widening it.
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    text.add_css_class("monospace");
    let copy = gtk::Button::builder().valign(gtk::Align::Center).build();
    super::set_button_content(&copy, "edit-copy-symbolic", "Copiar");
    copy.set_tooltip_text(Some("Copiar o comando"));
    let command = command.to_owned();
    copy.connect_clicked(glib::clone!(
        #[weak]
        toasts,
        move |b| {
            b.clipboard().set_text(&command);
            toasts.add_toast(toast("Comando copiado"));
        }
    ));
    row.append(&text);
    row.append(&copy);
    row
}

// ----------------------------------------------------------------- header

struct Header {
    bar: adw::HeaderBar,
    /// The processing switch and its label.
    controls: gtk::Box,
    device_box: gtk::Box,
    /// Holds the FIFINE badge of the picker, which narrow windows leave out.
    brand: gtk::Box,
    /// "Mudo" in the muted pill: in the narrowest windows its red and its
    /// icon say it, and the processing switch keeps its whole name.
    muted_word: gtk::Label,
}

fn header(model: &Rc<Model>) -> Header {
    let bar = adw::HeaderBar::builder()
        .show_title(false)
        .title_widget(&adw::WindowTitle::new("openMic", ""))
        .build();
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    let processing = gtk::Label::builder()
        .label("Processamento")
        .mnemonic_widget(&switch)
        .build();
    processing.add_css_class("param-strong");
    controls.append(&processing);
    controls.append(&switch);
    switch.connect_active_notify(glib::clone!(
        #[strong]
        model,
        #[weak]
        controls,
        move |s| {
            controls.set_tooltip_text(Some(if s.is_active() {
                "Ligado: os aplicativos recebem a voz tratada (Ctrl+P)"
            } else {
                "Desligado: os aplicativos recebem o som original (Ctrl+P)"
            }));
            if current(&model.state()).is_some_and(|d| d.settings.enabled != s.is_active()) {
                model.set_enabled(s.is_active());
            }
        }
    ));
    controls.set_tooltip_text(Some(
        "Desligado: os aplicativos recebem o som original (Ctrl+P)",
    ));

    let (picker, brand) = mic_picker(model);
    let (muted, muted_word) = muted_pill();
    model.watch(glib::clone!(
        #[weak]
        muted,
        move |s| {
            let d = current(s);
            if let Some(d) = d
                && switch.is_active() != d.settings.enabled
            {
                switch.set_active(d.settings.enabled);
            }
            muted.set_visible(d.and_then(|d| d.hardware).is_some_and(|h| h.muted));
        }
    ));
    let device_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    device_box.append(&picker);
    device_box.append(&muted);

    let menu = gio::Menu::new();
    let mic = gio::Menu::new();
    // Nothing to do when it already is the default.
    let default = gio::MenuItem::new(Some("Tornar microfone padrão"), Some("win.default"));
    default.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    mic.append_item(&default);
    mic.append(Some("Salvar como predefinição…"), Some("win.save-preset"));
    mic.append(Some("Restaurar padrões"), Some("win.restore"));
    let undo = gio::MenuItem::new(
        Some("Desfazer ajuste automático"),
        Some("win.undo-calibration"),
    );
    undo.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    mic.append_item(&undo);
    let app = gio::Menu::new();
    app.append(Some("Atalhos"), Some("win.shortcuts"));
    app.append(Some("Sobre o openMic"), Some("win.about"));
    menu.append_section(None, &mic);
    menu.append_section(None, &app);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .tooltip_text("Menu principal")
        .build();
    menu_button.update_property(&[gtk::accessible::Property::Label("Menu principal")]);

    bar.pack_start(&device_box);
    bar.pack_end(&menu_button);
    controls.set_margin_end(8);
    bar.pack_end(&controls);
    Header {
        bar,
        controls,
        device_box,
        brand,
        muted_word,
    }
}

/// Shown only while the microphone is muted, wherever the page is scrolled.
/// The pill, and its word, which the narrowest windows leave out.
fn muted_pill() -> (gtk::Button, gtk::Label) {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&gtk::Image::from_icon_name("microphone-disabled-symbolic"));
    let word = gtk::Label::new(Some("Mudo"));
    content.append(&word);
    let b = gtk::Button::builder()
        .child(&content)
        .valign(gtk::Align::Center)
        .action_name("win.mute")
        .tooltip_text("Microfone silenciado. Clique para ligar (Ctrl+M)")
        .visible(false)
        .build();
    b.add_css_class("header-mute");
    b.update_property(&[gtk::accessible::Property::Label(
        "Microfone silenciado. Ligar o microfone",
    )]);
    (b, word)
}

fn badge() -> gtk::Label {
    let l = gtk::Label::builder()
        .label("FIFINE")
        .valign(gtk::Align::Center)
        .build();
    l.add_css_class("badge");
    l
}

/// "Fifine K669 · padrão do sistema", without repeating the name above it.
fn detail(d: &Device) -> String {
    let mut parts = Vec::new();
    let model = match (&d.brand, &d.model) {
        (Some(b), Some(m)) if m.to_lowercase().contains(&b.to_lowercase()) => Some(m.clone()),
        (Some(b), Some(m)) => Some(format!("{b} {m}")),
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (None, None) => None,
    };
    parts.extend(model.filter(|m| !m.eq_ignore_ascii_case(&d.name)));
    if d.is_default {
        parts.push("padrão do sistema".into());
    }
    if parts.is_empty() {
        parts.push(
            if d.usb_id.is_some() {
                "Microfone USB"
            } else {
                "Microfone"
            }
            .into(),
        );
    }
    parts.join(" · ")
}

/// The button, and the slot of its brand badge.
fn mic_picker(model: &Rc<Model>) -> (gtk::MenuButton, gtk::Box) {
    let name = gtk::Label::builder()
        .xalign(0.0)
        .max_width_chars(28)
        .build();
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let tag = badge();
    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    brand.append(&tag);
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let icon = gtk::Image::from_icon_name("audio-input-microphone-symbolic");
    face.append(&icon);
    face.append(&name);
    face.append(&brand);
    face.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("mic-list");
    let popover = gtk::Popover::builder().child(&list).build();
    let button = gtk::MenuButton::builder()
        .child(&face)
        .popover(&popover)
        .build();
    button.add_css_class("mic-picker");
    button.set_tooltip_text(Some("Escolher o microfone"));

    list.connect_row_activated(glib::clone!(
        #[strong]
        model,
        #[weak]
        popover,
        move |_, row| {
            popover.popdown();
            let state = model.state();
            if let Some(d) = usize::try_from(row.index())
                .ok()
                .and_then(|i| state.devices.get(i))
            {
                model.select(&d.key);
            }
        }
    ));
    let shown: RefCell<Vec<(String, String, bool, bool)>> = RefCell::default();
    model.watch(glib::clone!(
        #[weak]
        button,
        move |s| {
            if let Some(d) = current(s) {
                let muted = d.hardware.is_some_and(|h| h.muted);
                icon.set_icon_name(Some(if muted {
                    "microphone-disabled-symbolic"
                } else {
                    "audio-input-microphone-symbolic"
                }));
                set_class(&icon, "danger-text", muted);
                name.set_label(&d.name);
                tag.set_visible(d.is_fifine);
                button.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Microfone: {}",
                    d.name
                ))]);
            }
            let wanted: Vec<_> = s
                .devices
                .iter()
                .map(|d| {
                    (
                        d.name.clone(),
                        detail(d),
                        d.is_fifine,
                        s.selected.as_ref() == Some(&d.key),
                    )
                })
                .collect();
            if *shown.borrow() == wanted {
                return;
            }
            list.remove_all();
            for (name, detail, fifine, selected) in &wanted {
                list.append(&mic_row(name, detail, *fifine, *selected));
            }
            shown.replace(wanted);
        }
    ));
    (button, brand)
}

fn mic_row(name: &str, detail: &str, fifine: bool, selected: bool) -> gtk::ListBoxRow {
    let title = gtk::Label::builder().label(name).xalign(0.0).build();
    title.add_css_class("param-strong");
    let first = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    first.append(&title);
    if fifine {
        first.append(&badge());
    }
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    texts.append(&first);
    let second = gtk::Label::builder().label(detail).xalign(0.0).build();
    second.add_css_class("caption-muted");
    texts.append(&second);
    let check = gtk::Image::from_icon_name("object-select-symbolic");
    check.set_opacity(if selected { 1.0 } else { 0.0 });
    check.add_css_class("accent");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.append(&texts);
    row.append(&check);
    gtk::ListBoxRow::builder().child(&row).build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::tests::mic;

    fn state() -> State {
        State {
            protocol: PROTOCOL_VERSION,
            devices: vec![mic("a")],
            selected: Some("a".into()),
            audio_server: true,
            ..Default::default()
        }
    }

    #[test]
    fn every_situation_has_its_page() {
        assert_eq!(Page::choose(false, 0, None), Page::Connecting);
        assert_eq!(Page::choose(false, PATIENCE, None), Page::Offline);
        assert_eq!(Page::choose(true, 0, None), Page::Connecting);
        assert_eq!(Page::choose(true, 0, Some(&state())), Page::Main);
        assert_eq!(
            Page::choose(false, 50, Some(&state())),
            Page::Main,
            "the banner tells the rest"
        );
        let s = State {
            selected: None,
            devices: vec![],
            ..state()
        };
        assert_eq!(Page::choose(true, 0, Some(&s)), Page::NoMic);
        assert_eq!(
            Page::choose(
                true,
                0,
                Some(&State {
                    audio_server: false,
                    ..s
                })
            ),
            Page::NoAudio
        );
        assert_eq!(
            Page::choose(
                true,
                0,
                Some(&State {
                    protocol: 99,
                    ..state()
                })
            ),
            Page::Mismatch
        );
    }

    #[test]
    fn microphone_details_do_not_repeat_the_brand() {
        let mut d = mic("USB Mic");
        assert_eq!(detail(&d), "Microfone");
        d.brand = Some("FIFINE".into());
        d.model = Some("K669".into());
        d.is_default = true;
        assert_eq!(detail(&d), "FIFINE K669 · padrão do sistema");
        d.model = Some("Fifine K669".into());
        assert_eq!(detail(&d), "Fifine K669 · padrão do sistema");
    }

    #[test]
    fn the_offline_page_starts_the_installed_service() {
        const SERVICE_UNIT: &str = "openmic.service";
        let install = include_str!("../../../../install.sh");
        assert!(
            install
                .lines()
                .any(|l| l.trim() == format!("service={SERVICE_UNIT}")),
            "install.sh names another unit"
        );
        let unit = SERVICE_UNIT.trim_end_matches(".service");
        assert_eq!(START_SERVICE.split_whitespace().last(), Some(unit));
    }

    #[test]
    fn errors_read_like_sentences() {
        assert_eq!(sentence("já existe um ajuste"), "Já existe um ajuste");
        assert_eq!(sentence(""), "");
    }
}

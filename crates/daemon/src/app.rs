//! The daemon's brain. Owns settings, clients and (while PipeWire is up) the
//! audio session, and keeps the running pipelines in line with both.
//!
//! Single-threaded: events are queued by callbacks and handled here between
//! two iterations of the PipeWire loop, so nothing needs a lock.

use crate::audio::graph::{Graph, Mic};
use crate::audio::pipeline::{KeepAlive, Pipeline, Target};
use crate::audio::playback::{Feed, LiveFeed, Playback};
use crate::backends;
use crate::calibration::{Progress, Recording};
use crate::ipc::{ClientEvent, ClientId, Outbox, encode};
use crate::processor::{Handle, processor};
use anyhow::{Result, bail};
use openmic_core::calibrate::{self, CalibrationError, HwGain};
use openmic_core::config::Config;
use openmic_core::devices::identify;
use openmic_core::dsp::denoise::Backend;
use openmic_core::dsp::spectrum::Spectrum;
use openmic_core::params::{ChainParams, DenoiseEngine, SAMPLE_RATE};
use openmic_core::presets::{self, Preset};
use openmic_core::protocol::{
    Audition, AuditionAction, CalibrationStatus, Command, Device, DeviceSettings, Hardware,
    Message, Monitor, MonitorSource, Output, PROTOCOL_VERSION, Request, Spectra, State,
};
use pipewire as pw;
use rtrb::RingBuffer;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(33);
const STATE_INTERVAL: Duration = Duration::from_millis(50);
const SAVE_DELAY: Duration = Duration::from_millis(800);
const SAVE_RETRY: Duration = Duration::from_secs(30);
const MONITOR_REARM: Duration = Duration::from_secs(1);
const RECONNECT: Duration = Duration::from_secs(1);
const MAX_SAMPLE: usize = 12 * SAMPLE_RATE as usize;
const MIN_SAMPLE: usize = SAMPLE_RATE as usize / 2;
const MAX_USER_PRESETS: usize = 100;

pub enum Event {
    Client(ClientEvent),
    Loaded(LoadedModel),
    Quit,
}

/// A noise suppression model that finished loading on a worker thread.
pub struct LoadedModel {
    owner: Owner,
    engine: DenoiseEngine,
    result: Result<Box<dyn Backend>>,
}

/// Which processor a model is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Owner {
    Device(String),
    Audition,
}

struct Client {
    outbox: Outbox,
    subscribed: bool,
    meters: bool,
}

/// Main-thread side of one processor plus its model loading state.
struct Voice {
    handle: Handle,
    loading: Option<DenoiseEngine>,
    /// Could not be loaded; do not retry until something else is chosen.
    broken: Option<DenoiseEngine>,
}

struct Running {
    pipeline: Pipeline,
    voice: Voice,
    node_name: String,
}

/// Everything that dies with the connection to PipeWire.
struct Session {
    // Streams go first, the core they belong to last.
    playback: Option<(PlaybackKind, Playback)>,
    audition: Option<Voice>,
    /// With the name of the node it listens to.
    keep_alive: Option<(String, KeepAlive)>,
    running: BTreeMap<String, Running>,
    graph: Graph,
    mics: Vec<Mic>,
    lost: Rc<Cell<bool>>,
    _listener: pw::core::Listener,
    core: pw::core::CoreRc,
}

#[derive(Debug, Clone, PartialEq)]
enum PlaybackKind {
    Live {
        device: String,
        node_name: String,
        output: Option<String>,
    },
    Audition {
        output: Option<String>,
    },
}

/// The recorded voice sample, kept in memory only.
enum Sample {
    None,
    Recording {
        device: String,
        samples: Vec<f32>,
    },
    Ready {
        device: String,
        samples: Arc<[f32]>,
        playing: bool,
    },
}

/// Live monitoring that somebody turned on. It ends with that client, and
/// never moves to other equipment by itself: that is how speakers howl.
struct Listening {
    client: ClientId,
    device: String,
    /// Where it plays, as far as we know.
    sink: Option<String>,
}

struct Undo {
    settings: DeviceSettings,
    gain_db: Option<f32>,
}

pub struct App {
    main_loop: pw::main_loop::MainLoopRc,
    send: Arc<dyn Fn(Event) + Send + Sync>,
    config: Config,
    config_path: PathBuf,
    clients: HashMap<ClientId, Client>,
    session: Option<Session>,
    builtin: Vec<Preset>,
    /// Present exactly while `config.monitor.enabled`.
    listening: Option<Listening>,
    /// When monitoring last had to be stopped because of a change of equipment.
    monitor_cut: Option<Instant>,
    sample: Sample,
    sample_owner: ClientId,
    recording: Option<Recording>,
    recording_owner: ClientId,
    undo: HashMap<String, Undo>,
    spectra: (Spectrum, Spectrum),
    state_dirty: bool,
    last_state: Instant,
    last_tick: Instant,
    even_tick: bool,
    save_at: Option<Instant>,
    connect_at: Instant,
    reconcile: bool,
}

impl App {
    pub fn new(
        main_loop: pw::main_loop::MainLoopRc,
        config: Config,
        config_path: PathBuf,
        send: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        let now = Instant::now();
        Self {
            main_loop,
            send,
            config,
            config_path,
            clients: HashMap::new(),
            session: None,
            builtin: presets::builtin(),
            listening: None,
            monitor_cut: None,
            sample: Sample::None,
            sample_owner: 0,
            recording: None,
            recording_owner: 0,
            undo: HashMap::new(),
            spectra: (Spectrum::new(), Spectrum::new()),
            state_dirty: true,
            last_state: now,
            last_tick: now,
            even_tick: false,
            save_at: None,
            connect_at: now,
            reconcile: true,
        }
    }

    /// How long the loop may sleep. `None` = until something happens.
    pub fn timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut at = |t: Instant| next = Some(next.map_or(t, |n| n.min(t)));
        if self.needs_ticks() {
            at(self.last_tick + TICK);
        }
        if self.state_dirty && self.clients.values().any(|c| c.subscribed) {
            at(self.last_state + STATE_INTERVAL);
        }
        if let Some(t) = self.save_at {
            at(t);
        }
        if self.session.is_none() {
            at(self.connect_at);
        }
        next.map(|t| t.saturating_duration_since(now))
    }

    /// Called after every loop iteration.
    pub fn step(&mut self) {
        if self.session.as_ref().is_some_and(|s| s.lost.get()) {
            log::warn!("connection to PipeWire lost");
            self.session = None;
            self.recording_failed(CalibrationError::Interrupted);
            self.connect_at = Instant::now() + RECONNECT;
            self.state_dirty = true;
        }
        if self.session.is_none() && Instant::now() >= self.connect_at {
            match self.connect() {
                Ok(s) => {
                    log::info!("connected to PipeWire");
                    self.session = Some(s);
                    self.state_dirty = true;
                }
                Err(e) => {
                    log::debug!("PipeWire is not available: {e}");
                    self.connect_at = Instant::now() + RECONNECT;
                }
            }
        }
        if let Some(s) = &mut self.session
            && s.graph.take_changed()
        {
            s.mics = s
                .graph
                .mics(|key| self.config.devices.contains_key(key), &s.mics);
            self.reconcile = true;
            self.state_dirty = true;
            self.equipment_changed();
        }
        if std::mem::take(&mut self.reconcile) {
            self.apply();
        }
        if self.needs_ticks() && self.last_tick.elapsed() >= TICK {
            self.last_tick = Instant::now();
            self.tick();
        }
        if self.state_dirty && self.last_state.elapsed() >= STATE_INTERVAL {
            self.state_dirty = false;
            self.last_state = Instant::now();
            if self.clients.values().any(|c| c.subscribed) {
                let line = encode(&Message::State(Box::new(self.state())));
                self.clients
                    .retain(|_, c| !c.subscribed || c.outbox.send(line.clone()));
            }
        }
        if self.save_at.is_some_and(|t| Instant::now() >= t) {
            self.save();
        }
    }

    pub fn save(&mut self) {
        if self.save_at.take().is_some()
            && let Err(e) = self.config.save(&self.config_path)
        {
            log::error!("settings not saved: {e:#}");
            self.save_at = Some(Instant::now() + SAVE_RETRY);
        }
    }

    /// Microphones or outputs came or went. Whatever was live stops rather
    /// than carry on with equipment nobody chose.
    fn equipment_changed(&mut self) {
        let selected = self.selected();
        let sink = self.monitor_sink();
        if let Some(l) = &self.listening {
            let gone = l.sink.as_ref().is_some_and(|s| !self.has_output(s));
            let moved = sink.is_some() && l.sink.is_some() && sink != l.sink;
            if gone || moved || selected.as_ref() != Some(&l.device) {
                self.stop_listening();
                self.monitor_cut = Some(Instant::now());
            }
        }
        if let Some(l) = &mut self.listening
            && l.sink.is_none()
        {
            l.sink = sink;
        }
        if self
            .recording
            .as_ref()
            .is_some_and(|r| Some(&r.device) != selected.as_ref())
        {
            self.recording_failed(CalibrationError::Interrupted);
        }
        if matches!(&self.sample, Sample::Recording { device, .. } if Some(device) != selected.as_ref())
        {
            self.finish_sample();
        }
        // It would play through the settings of a microphone not on screen.
        // With no microphone at all, wait: it may be a loose cable.
        if selected.is_some()
            && matches!(&self.sample, Sample::Ready { device, .. } if Some(device) != selected.as_ref())
        {
            self.sample = Sample::None;
        }
    }

    fn has_output(&self, node_name: &str) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.graph.outputs().iter().any(|(n, _)| n == node_name))
    }

    /// The output monitoring would use right now.
    fn monitor_sink(&self) -> Option<String> {
        let default = || self.session.as_ref().and_then(|s| s.graph.default_sink());
        self.config.monitor.output.clone().or_else(default)
    }

    fn stop_listening(&mut self) {
        self.listening = None;
        self.config.monitor.enabled = false;
        self.reconcile = true;
        self.state_dirty = true;
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Client(ClientEvent::Connected(id, outbox)) => {
                self.clients.insert(
                    id,
                    Client {
                        outbox,
                        subscribed: false,
                        meters: false,
                    },
                );
            }
            Event::Client(ClientEvent::Disconnected(id)) => {
                self.clients.remove(&id);
                // Nobody left to stop it: no microphone in the speakers, no
                // recording lying around.
                if self.listening.as_ref().is_some_and(|l| l.client == id) {
                    self.stop_listening();
                }
                if self.sample_owner == id {
                    self.sample = Sample::None;
                }
                if self.recording_owner == id {
                    self.cancel_recording();
                }
                self.reconcile = true;
                self.state_dirty = true;
            }
            Event::Client(ClientEvent::Request(id, request)) => {
                let Request {
                    id: request,
                    command,
                } = *request;
                let wants_state = matches!(command, Command::GetState);
                let error = self.command(id, command).err().map(|e| format!("{e:#}"));
                let state = (wants_state && error.is_none()).then(|| Box::new(self.state()));
                let reply = encode(&Message::Reply {
                    id: request,
                    error,
                    state,
                });
                if self.clients.get(&id).is_some_and(|c| !c.outbox.send(reply)) {
                    self.clients.remove(&id);
                }
            }
            Event::Loaded(m) => self.model_loaded(m),
            Event::Quit => {}
        }
    }

    // ------------------------------------------------------------ commands

    fn command(&mut self, client: ClientId, command: Command) -> Result<()> {
        match command {
            Command::GetState => return Ok(()),
            Command::Subscribe { meters } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    (c.subscribed, c.meters) = (true, meters);
                }
            }
            Command::Select { device } => {
                self.known(&device)?;
                if self.selected().as_deref() != Some(&device) {
                    self.cancel_recording();
                    self.sample = Sample::None;
                }
                if self.config.selected.as_ref() != Some(&device) {
                    self.config.selected = Some(device);
                    self.changed();
                }
                // An explicit choice does take monitoring along.
                if let (Some(now), Some(l)) = (self.selected(), &mut self.listening) {
                    l.device = now;
                }
            }
            Command::SetEnabled { device, enabled } => {
                self.settings(&device)?.enabled = enabled;
                self.changed();
            }
            Command::SetChain { device, chain } => {
                self.settings(&device)?.chain = chain.sanitized();
                self.changed();
            }
            Command::ApplyPreset { device, name } => {
                let Some(chain) = self.presets().find(|p| p.name == name).map(|p| p.chain) else {
                    bail!("não existe a predefinição \"{name}\"");
                };
                let s = self.settings(&device)?;
                (s.chain, s.preset) = (chain.with_trim(s.chain.input_gain_db), Some(name));
                self.changed();
            }
            Command::RestoreSettings { device, settings } => {
                let s = self.settings(&device)?;
                (s.chain, s.preset) = (settings.chain.sanitized(), settings.preset);
                self.changed();
            }
            Command::SavePreset { name, chain } => self.save_preset(name, &chain)?,
            Command::DeletePreset { name } => {
                let before = self.config.presets.len();
                self.config.presets.retain(|p| p.name != name);
                if self.config.presets.len() == before {
                    bail!("essa predefinição não pode ser apagada");
                }
                for d in self.config.devices.values_mut() {
                    d.preset.take_if(|p| *p == name);
                }
                self.changed();
            }
            Command::SetHardwareGain { device, gain_db } => {
                if !gain_db.is_finite() {
                    bail!("ganho inválido");
                }
                self.set_route(&device, Some(gain_db), None)?;
            }
            Command::SetMuted { device, muted } => self.set_route(&device, None, Some(muted))?,
            Command::SetMonitor { mut monitor } => {
                monitor.volume = if monitor.volume.is_finite() {
                    monitor.volume.clamp(0.0, 1.0)
                } else {
                    0.7
                };
                if monitor.enabled {
                    let Some(device) = self.selected() else {
                        bail!("nenhum microfone conectado")
                    };
                    if monitor.output.as_ref().is_some_and(|o| !self.has_output(o)) {
                        bail!("a saída de som escolhida não está conectada");
                    }
                    if self.recording.is_some() {
                        bail!("espere o ajuste automático terminar");
                    }
                    // Somebody may be dragging the volume while the headphones
                    // drop out: that is not a request to use the speakers.
                    if self.listening.is_none()
                        && self
                            .monitor_cut
                            .is_some_and(|t| t.elapsed() < MONITOR_REARM)
                    {
                        bail!("o microfone ou a saída de som mudou; ligue o retorno de novo");
                    }
                    // Whoever turned it on stays responsible for it.
                    let client = self.listening.as_ref().map_or(client, |l| l.client);
                    self.config.monitor = monitor;
                    self.listening = Some(Listening {
                        client,
                        device,
                        sink: self.monitor_sink(),
                    });
                } else {
                    self.config.monitor = monitor;
                    self.listening = None;
                }
                self.changed();
            }
            Command::MakeDefault { device } => {
                let (s, mic) = self.connected(&device)?;
                if !s.graph.set_default_source(&mic.node_name) {
                    bail!("o servidor de som não permitiu mudar o padrão");
                }
            }
            Command::StartCalibration { device } => {
                let (_, mic) = self.connected(&device)?;
                if mic.route.as_ref().is_some_and(|r| r.mute) {
                    bail!("o microfone está mudo");
                }
                if self.recording.is_some() {
                    bail!("já existe um ajuste em andamento");
                }
                if self.selected().as_deref() != Some(&device) {
                    self.sample = Sample::None;
                }
                self.config.selected = Some(device.clone());
                self.stop_audition();
                // It would be heard by the microphone, and the gain is about
                // to jump.
                self.stop_listening();
                self.recording = Some(Recording::new(device));
                self.recording_owner = client;
                self.changed();
            }
            Command::CancelCalibration => self.cancel_recording(),
            Command::UndoCalibration { device } => {
                let Some(undo) = self.undo.remove(&device) else {
                    bail!("nada para desfazer")
                };
                *self.settings(&device)? = undo.settings;
                if undo.gain_db.is_some() {
                    self.set_route(&device, undo.gain_db, None)?;
                }
                self.changed();
            }
            Command::Audition { action } => self.audition(client, action)?,
        }
        self.reconcile = true;
        self.state_dirty = true;
        Ok(())
    }

    /// Settings were modified: apply, tell clients and save soon.
    fn changed(&mut self) {
        self.reconcile = true;
        self.state_dirty = true;
        self.save_at
            .get_or_insert_with(|| Instant::now() + SAVE_DELAY);
    }

    fn presets(&self) -> impl Iterator<Item = &Preset> {
        self.builtin.iter().chain(&self.config.presets)
    }

    fn save_preset(&mut self, name: String, chain: &ChainParams) -> Result<()> {
        let name = name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 40 {
            bail!("o nome precisa ter de 1 a 40 caracteres");
        }
        if name == presets::CUSTOM_AUTO || self.builtin.iter().any(|p| p.name == name) {
            bail!("\"{name}\" já é uma predefinição do programa; escolha outro nome");
        }
        let preset = Preset {
            name: name.clone(),
            description: String::new(),
            builtin: false,
            chain: chain.sanitized().without_trim(),
        };
        let mine = &mut self.config.presets;
        match mine.iter().position(|p| p.name == name) {
            Some(i) => mine[i] = preset,
            None if mine.len() >= MAX_USER_PRESETS => bail!("predefinições demais"),
            None => mine.push(preset),
        }
        // Whoever sounds like this now is using it.
        let chain = chain.sanitized().without_trim();
        if let Some(d) = self
            .selected()
            .and_then(|k| self.config.devices.get_mut(&k))
            && d.chain.without_trim() == chain
        {
            d.preset = Some(name);
        }
        self.changed();
        Ok(())
    }

    fn known(&self, device: &str) -> Result<()> {
        if !self.config.devices.contains_key(device) {
            bail!("microfone desconhecido: {device}");
        }
        Ok(())
    }

    fn settings(&mut self, device: &str) -> Result<&mut DeviceSettings> {
        match self.config.devices.get_mut(device) {
            Some(d) => Ok(d),
            None => bail!("microfone desconhecido: {device}"),
        }
    }

    fn connected(&self, device: &str) -> Result<(&Session, &Mic)> {
        let Some(s) = &self.session else {
            bail!("o servidor de som não está rodando")
        };
        match s.mics.iter().find(|m| m.key == device) {
            Some(m) => Ok((s, m)),
            None => bail!("esse microfone não está conectado"),
        }
    }

    fn set_route(&mut self, device: &str, gain_db: Option<f32>, mute: Option<bool>) -> Result<()> {
        let (s, mic) = self.connected(device)?;
        if !s.graph.set_route(mic.node_id, gain_db, mute) {
            bail!("este microfone não tem esse controle");
        }
        // The device reports back a little later. Until then, go by what was
        // asked for: the next command may depend on it.
        let mics = self.session.iter_mut().flat_map(|s| &mut s.mics);
        for route in mics
            .filter(|m| m.key == device)
            .filter_map(|m| m.route.as_mut())
        {
            route.set(gain_db, mute);
        }
        Ok(())
    }

    /// The microphone the window is about: the user's choice while it is
    /// plugged in, otherwise the best one available.
    fn selected(&self) -> Option<String> {
        let mics = &self.session.as_ref()?.mics;
        let chosen = self.config.selected.as_ref();
        mics.iter()
            .find(|m| Some(&m.key) == chosen)
            .or_else(|| mics.iter().find(|m| identify(m.usb, &m.name).is_fifine))
            .or_else(|| mics.first())
            .map(|m| m.key.clone())
    }

    // ------------------------------------------------------------ audition

    fn audition(&mut self, client: ClientId, action: AuditionAction) -> Result<()> {
        if self.recording.is_some() && action != AuditionAction::Stop {
            bail!("espere o ajuste automático terminar");
        }
        match action {
            AuditionAction::Record => {
                let Some(device) = self.selected() else {
                    bail!("nenhum microfone conectado")
                };
                self.sample_owner = client;
                self.sample = Sample::Recording {
                    device,
                    samples: Vec::with_capacity(MAX_SAMPLE),
                };
            }
            AuditionAction::Play => {
                self.finish_sample();
                match &mut self.sample {
                    Sample::Ready { playing, .. } => {
                        *playing = true;
                        self.sample_owner = client;
                    }
                    _ => bail!("grave sua voz primeiro"),
                }
            }
            AuditionAction::Stop => {
                self.finish_sample();
                self.stop_audition();
            }
        }
        Ok(())
    }

    fn finish_sample(&mut self) {
        if let Sample::Recording { .. } = self.sample
            && let Sample::Recording { device, samples } =
                std::mem::replace(&mut self.sample, Sample::None)
            && samples.len() >= MIN_SAMPLE
        {
            self.sample = Sample::Ready {
                device,
                samples: samples.into(),
                playing: false,
            };
        }
    }

    fn stop_audition(&mut self) {
        if let Sample::Ready { playing, .. } = &mut self.sample {
            *playing = false;
        }
    }

    // --------------------------------------------------------- calibration

    fn cancel_recording(&mut self) {
        if self.recording.take().is_some() {
            self.publish(&CalibrationStatus::Cancelled);
            self.reconcile = true;
            self.state_dirty = true;
        }
    }

    fn recording_failed(&mut self, error: CalibrationError) {
        if self.recording.take().is_some() {
            self.publish(&CalibrationStatus::Failed { error });
            self.reconcile = true;
            self.state_dirty = true;
        }
    }

    fn publish(&mut self, status: &CalibrationStatus) {
        let line = encode(&Message::Calibration(status.clone()));
        self.clients
            .retain(|_, c| !c.subscribed || c.outbox.send(line.clone()));
    }

    fn finish_calibration(&mut self, recording: &Recording) {
        let device = &recording.device;
        let hardware = self
            .connected(device)
            .ok()
            .and_then(|(_, m)| m.route.as_ref())
            .map(|r| {
                let (min_db, max_db) = r.range_db();
                HwGain {
                    current_db: r.gain_db(),
                    min_db,
                    max_db,
                }
            });
        let Ok(settings) = self.settings(device) else {
            return;
        };
        let before = settings.clone();
        let (noise, speech) = recording.samples();
        let status = match calibrate::analyze(noise, speech, hardware, &before.chain) {
            Ok(result) => {
                settings.chain = result.chain;
                settings.preset = Some(presets::CUSTOM_AUTO.into());
                settings.enabled = true;
                if let Some(g) = result.hw_gain_db
                    && let Err(e) = self.set_route(device, Some(g), None)
                {
                    log::warn!("calibration could not set the gain: {e}");
                }
                self.undo.insert(
                    device.clone(),
                    Undo {
                        settings: before,
                        gain_db: hardware.map(|h| h.current_db),
                    },
                );
                self.changed();
                CalibrationStatus::Done {
                    result: Box::new(result),
                }
            }
            Err(error) => CalibrationStatus::Failed { error },
        };
        self.publish(&status);
        self.reconcile = true;
        self.state_dirty = true;
    }

    // --------------------------------------------------------------- audio

    fn connect(&self) -> Result<Session> {
        let context = pw::context::ContextRc::new(&self.main_loop, None)?;
        let core = context.connect_rc(None)?;
        let lost = Rc::new(Cell::new(false));
        let flag = lost.clone();
        let listener = core
            .add_listener_local()
            .error(move |id, _, res, message| {
                if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
                    flag.set(true);
                } else {
                    log::debug!("PipeWire error on object {id}: {message} ({res})");
                }
            })
            .register();
        Ok(Session {
            playback: None,
            audition: None,
            keep_alive: None,
            running: BTreeMap::new(),
            graph: Graph::new(&core)?,
            mics: Vec::new(),
            lost,
            _listener: listener,
            core,
        })
    }

    fn metered(&self) -> bool {
        self.clients.values().any(|c| c.meters)
    }

    fn needs_ticks(&self) -> bool {
        self.session.is_some()
            && (self.metered()
                || self.recording.is_some()
                || matches!(self.sample, Sample::Recording { .. }))
    }

    /// Bring what is running in line with what is wanted.
    fn apply(&mut self) {
        // New microphones: Fifine ones work out of the box, others wait until
        // the user turns processing on.
        let Some(session) = &self.session else { return };
        for m in &session.mics {
            if !self.config.devices.contains_key(&m.key) {
                let enabled = identify(m.usb, &m.name).is_fifine;
                // Saved even if never touched: keys of identical microphones
                // are told apart by which are known.
                self.save_at
                    .get_or_insert_with(|| Instant::now() + SAVE_DELAY);
                self.config.devices.insert(
                    m.key.clone(),
                    DeviceSettings {
                        enabled,
                        ..Default::default()
                    },
                );
            }
        }

        let selected = self.selected();
        let playing = matches!(self.sample, Sample::Ready { playing: true, .. });
        let listening = self.config.monitor.enabled && !playing;
        let recording = self.recording.is_some() || matches!(self.sample, Sample::Recording { .. });
        let attention = self.metered() || recording || listening;
        let tap = self.metered() || recording;

        let Some(session) = &mut self.session else {
            return;
        };
        let Session {
            playback,
            audition,
            keep_alive,
            running,
            core,
            mics,
            ..
        } = session;

        // Pipelines for enabled microphones, plus the one being looked at.
        let wanted: BTreeMap<&str, &Mic> = mics
            .iter()
            .filter(|m| {
                self.config.devices[&m.key].enabled
                    || (attention && selected.as_ref() == Some(&m.key))
            })
            .map(|m| (m.key.as_str(), m))
            .collect();
        let selected_mic = selected.as_deref().and_then(|s| wanted.get(s));
        if let Some((node_name, _)) = keep_alive
            && !(attention && !playing && selected_mic.is_some_and(|m| m.node_name == *node_name))
        {
            *keep_alive = None;
        }
        running.retain(|key, r| {
            let keep = wanted
                .get(key.as_str())
                .is_some_and(|m| m.node_name == r.node_name);
            if !keep {
                log::info!("stopped processing {key}");
            }
            keep
        });
        for (key, mic) in wanted {
            let settings = &self.config.devices[key];
            if !running.contains_key(key) {
                let (rt, handle) = processor(&settings.chain, settings.enabled);
                let target = Target {
                    node_name: &mic.node_name,
                    description: &mic.name,
                };
                match Pipeline::new(core, &target, rt) {
                    Ok(pipeline) => {
                        log::info!("processing {} [{key}]", mic.name);
                        let voice = Voice {
                            handle,
                            loading: None,
                            broken: None,
                        };
                        running.insert(
                            key.to_owned(),
                            Running {
                                pipeline,
                                voice,
                                node_name: mic.node_name.clone(),
                            },
                        );
                    }
                    Err(e) => {
                        log::error!("cannot process {key}: {e:#}");
                        continue;
                    }
                }
            }
            if let Some(r) = running.get_mut(key) {
                r.voice.handle.set(&settings.chain, settings.enabled);
                r.voice
                    .handle
                    .set_tap(tap && !playing && selected.as_deref() == Some(key));
                r.voice
                    .want(&settings.chain, Owner::Device(key.to_owned()), &self.send);
                r.pipeline.report_latency(r.voice.handle.latency());
            }
        }

        if attention
            && !playing
            && keep_alive.is_none()
            && let Some(r) = selected.as_ref().and_then(|s| running.get(s))
        {
            match KeepAlive::new(core, &r.node_name) {
                Ok(k) => *keep_alive = Some((r.node_name.clone(), k)),
                Err(e) => log::error!("cannot start the meter stream: {e:#}"),
            }
        }

        // What goes to the headphones.
        let Monitor {
            volume,
            source,
            output,
            ..
        } = &self.config.monitor;
        let kind = if playing {
            Some(PlaybackKind::Audition {
                output: output.clone(),
            })
        } else if listening {
            selected.as_ref().and_then(|device| {
                let node_name = running.get(device)?.node_name.clone();
                Some(PlaybackKind::Live {
                    device: device.clone(),
                    node_name,
                    output: output.clone(),
                })
            })
        } else {
            None
        };
        if playback.as_ref().map(|(k, _)| k) != kind.as_ref() {
            *playback = None;
            *audition = None;
            for r in running.values_mut() {
                r.voice.handle.set_monitor(None);
            }
            let feed = match (&kind, &self.sample) {
                (Some(PlaybackKind::Live { device, .. }), _) => running.get_mut(device).map(|r| {
                    let (tx, rx) = RingBuffer::new(16_384);
                    r.voice.handle.set_monitor(Some(tx));
                    Feed::Live(LiveFeed::new(rx))
                }),
                (
                    Some(PlaybackKind::Audition { .. }),
                    Sample::Ready {
                        device, samples, ..
                    },
                ) => self.config.devices.get(device).map(|s| {
                    let (rt, handle) = processor(&s.chain, s.enabled);
                    *audition = Some(Voice {
                        handle,
                        loading: None,
                        broken: None,
                    });
                    Feed::Sample {
                        samples: samples.clone(),
                        position: 0,
                        processor: Box::new(rt),
                    }
                }),
                _ => None,
            };
            if let (Some(kind), Some(feed)) = (kind, feed) {
                match Playback::new(core, output.as_deref(), *volume, feed) {
                    Ok(p) => *playback = Some((kind, p)),
                    Err(e) => log::error!("cannot play to the headphones: {e:#}"),
                }
            }
        }
        if let Some((_, p)) = playback {
            p.set_volume(*volume);
        }
        if let Some(r) = selected.as_ref().and_then(|s| running.get_mut(s)) {
            r.voice
                .handle
                .set_monitor_raw(*source == MonitorSource::Raw);
        }
        if let (Some(v), Sample::Ready { device, .. }) = (audition, &self.sample)
            && let Some(s) = self.config.devices.get(device)
        {
            v.handle
                .set(&s.chain, s.enabled && *source == MonitorSource::Processed);
            v.handle.set_tap(true);
            v.want(&s.chain, Owner::Audition, &self.send);
        }
    }

    fn model_loaded(&mut self, m: LoadedModel) {
        let Some(session) = &mut self.session else {
            return;
        };
        let voice = match &m.owner {
            Owner::Device(key) => session.running.get_mut(key).map(|r| &mut r.voice),
            Owner::Audition => session.audition.as_mut(),
        };
        let Some(voice) = voice else { return };
        if voice.loading != Some(m.engine) {
            return; // changed their mind meanwhile
        }
        voice.loading = None;
        match m.result {
            Ok(b) => voice.handle.install(Some(b)),
            Err(e) => {
                log::error!("noise suppression {:?} unavailable: {e:#}", m.engine);
                voice.broken = Some(m.engine);
            }
        }
        // New latency, or the fallback for a broken model.
        self.reconcile = true;
        self.state_dirty = true;
    }

    /// Thirty times a second while somebody is watching or we are recording.
    fn tick(&mut self) {
        let metered = self.metered();
        let selected = self.selected();
        let Some(session) = &mut self.session else {
            return;
        };
        let playing = session.audition.is_some();
        let voice = if playing {
            session.audition.as_mut()
        } else {
            selected
                .as_ref()
                .and_then(|s| session.running.get_mut(s))
                .map(|r| &mut r.voice)
        };
        if let Some(v) = voice {
            let (recording, sample, spectra) =
                (&mut self.recording, &mut self.sample, &mut self.spectra);
            v.handle.collect();
            v.handle.drain_raw(|s| {
                if !playing {
                    if let Some(r) = recording.as_mut() {
                        r.push(s);
                    }
                    if let Sample::Recording { samples, .. } = sample {
                        let n = s.len().min(MAX_SAMPLE - samples.len());
                        samples.extend_from_slice(&s[..n]);
                    }
                }
                if metered {
                    spectra.0.push(s.iter().copied());
                }
            });
            v.handle.drain_output(|s| {
                if metered {
                    spectra.1.push(s.iter().copied());
                }
            });
            if metered {
                let mut lines = Vec::new();
                if let Some(m) = v.handle.meters() {
                    lines.push(encode(&Message::Meters(m)));
                }
                self.even_tick = !self.even_tick;
                if self.even_tick {
                    lines.push(encode(&Message::Spectrum(Spectra {
                        input: rounded(spectra.0.compute()),
                        output: rounded(spectra.1.compute()),
                    })));
                }
                self.clients.retain(|_, c| {
                    !c.meters || lines.iter().all(|l| c.outbox.send_lossy(l.clone()))
                });
            }
        }
        if let Some(session) = &mut self.session {
            for r in session.running.values_mut() {
                r.voice.handle.collect();
            }
        }

        if let Sample::Recording { samples, .. } = &self.sample {
            self.state_dirty = true;
            if samples.len() >= MAX_SAMPLE {
                self.finish_sample();
                self.reconcile = true;
            }
        }
        match self.recording.as_ref().map(Recording::progress) {
            Some(Progress::Running(status)) => self.publish(&status),
            Some(Progress::Stalled) => self.recording_failed(CalibrationError::Interrupted),
            Some(Progress::Finished) => {
                if let Some(r) = self.recording.take() {
                    self.finish_calibration(&r);
                }
            }
            None => {}
        }
    }

    // --------------------------------------------------------------- state

    fn state(&self) -> State {
        let mut devices: Vec<Device> = Vec::new();
        let mut outputs = Vec::new();
        if let Some(s) = &self.session {
            let default = s.graph.default_source();
            outputs = s
                .graph
                .outputs()
                .into_iter()
                .map(|(node_name, name)| Output { node_name, name })
                .collect();
            devices = s
                .mics
                .iter()
                .map(|m| self.device(s, m, default.as_deref()))
                .collect();
            devices.sort_by(|a, b| {
                b.is_fifine
                    .cmp(&a.is_fifine)
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        State {
            protocol: PROTOCOL_VERSION,
            version: env!("CARGO_PKG_VERSION").into(),
            devices,
            selected: self.selected(),
            monitor: self.config.monitor.clone(),
            outputs,
            presets: self.presets().cloned().collect(),
            audition: match &self.sample {
                Sample::None => Audition::Empty,
                Sample::Recording { samples, .. } => Audition::Recording {
                    seconds: seconds(samples.len()),
                },
                Sample::Ready {
                    samples,
                    playing: false,
                    ..
                } => Audition::Ready {
                    seconds: seconds(samples.len()),
                },
                Sample::Ready { samples, .. } => Audition::Playing {
                    seconds: seconds(samples.len()),
                },
            },
            calibrating: self.recording.is_some(),
            audio_server: self.session.is_some(),
        }
    }

    fn device(&self, s: &Session, m: &Mic, default: Option<&str>) -> Device {
        let identity = identify(m.usb, &m.name);
        let running = s.running.get(&m.key);
        let mut sources = vec![m.node_id];
        let mut ours: Vec<u32> = s.keep_alive.iter().map(|(_, k)| k.node_id()).collect();
        if let Some(r) = running {
            sources.push(r.pipeline.source_id());
            ours.push(r.pipeline.capture_id());
        }
        Device {
            key: m.key.clone(),
            name: m.name.clone(),
            model: identity.model.map(Into::into),
            brand: identity.brand.map(Into::into),
            is_fifine: identity.is_fifine,
            usb_id: m.usb.map(|(v, p)| format!("{v:04x}:{p:04x}")),
            is_default: default == Some(&m.node_name),
            node_name: m.node_name.clone(),
            hardware: m.route.as_ref().map(|r| {
                let (min_db, max_db) = r.range_db();
                Hardware {
                    gain_db: r.gain_db(),
                    min_db,
                    max_db,
                    muted: r.mute,
                }
            }),
            settings: self.config.devices.get(&m.key).cloned().unwrap_or_default(),
            in_use: s.graph.is_recorded(&sources, &ours),
            latency_ms: running.map_or(0.0, |r| r.voice.handle.latency_ms()),
            can_undo_calibration: self.undo.contains_key(&m.key),
        }
    }
}

impl Voice {
    /// Make sure the model these settings ask for is installed or loading.
    fn want(&mut self, chain: &ChainParams, owner: Owner, send: &Arc<dyn Fn(Event) + Send + Sync>) {
        let chosen = chain.denoise.engine;
        if self.broken.is_some_and(|b| b != chosen) {
            self.broken = None;
        }
        let engine = if self.broken.is_some() {
            DenoiseEngine::Rnnoise
        } else {
            chosen
        };
        let wanted = chain.denoise.enabled.then_some(engine);
        if self.handle.engine() == wanted {
            self.loading = None;
            return;
        }
        match wanted {
            None => {
                self.loading = None;
                self.handle.install(None);
            }
            Some(e) if self.loading == Some(e) => {}
            // Ready in microseconds.
            Some(DenoiseEngine::Rnnoise) => {
                self.loading = None;
                match backends::load(DenoiseEngine::Rnnoise) {
                    Ok(b) => self.handle.install(Some(b)),
                    Err(e) => log::error!("{e:#}"),
                }
            }
            Some(engine) => {
                self.loading = Some(engine);
                let send = send.clone();
                std::thread::spawn(move || {
                    let result = backends::load(engine);
                    send(Event::Loaded(LoadedModel {
                        owner,
                        engine,
                        result,
                    }));
                });
            }
        }
    }
}

fn seconds(samples: usize) -> f32 {
    samples as f32 / SAMPLE_RATE
}

/// Tenths of a dB are plenty for drawing and halve the message size.
fn rounded(v: &[f32]) -> Vec<f32> {
    v.iter().map(|x| (x * 10.0).round() / 10.0).collect()
}

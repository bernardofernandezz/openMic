//! What the window shows. The daemon's last word is in `remote`; `local` is
//! that plus edits the daemon has not confirmed yet, and is what views draw.

use crate::client::Client;
use crate::sync::Sync;
use gtk::glib;
use gtk4 as gtk;
use openmic_core::params::ChainParams;
use openmic_core::protocol::{Command, Device, DeviceSettings, Hardware, Monitor, State};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Hardware controls report back through the sound server, a little late.
const HARDWARE_SETTLE: Duration = Duration::from_millis(600);

type Keyed<T> = (String, T);
type View = Rc<dyn Fn(&State)>;
type OnError = Rc<dyn Fn(&str)>;

pub struct Model {
    client: Client,
    remote: RefCell<Rc<State>>,
    local: RefCell<Rc<State>>,
    settings: RefCell<Sync<Keyed<DeviceSettings>>>,
    hardware: RefCell<Sync<Keyed<Hardware>>>,
    monitor: RefCell<Sync<Monitor>>,
    selected: RefCell<Sync<String>>,
    views: RefCell<Vec<View>>,
    on_error: RefCell<Option<OnError>>,
    known: Cell<bool>,
}

pub fn device<'a>(s: &'a State, key: &str) -> Option<&'a Device> {
    s.devices.iter().find(|d| d.key == key)
}

/// The microphone the window is about.
pub fn current(s: &State) -> Option<&Device> {
    device(s, s.selected.as_deref()?)
}

/// The system default (`None`) is always there.
fn has_output(s: &State, name: Option<&str>) -> bool {
    name.is_none_or(|n| s.outputs.iter().any(|o| o.node_name == n))
}

fn device_mut<'a>(s: &'a mut State, key: &str) -> Option<&'a mut Device> {
    s.devices.iter_mut().find(|d| d.key == key)
}

/// Edits that are newer than what the daemon reports.
#[derive(Default)]
struct Ahead {
    settings: Option<Keyed<DeviceSettings>>,
    hardware: Option<Keyed<Hardware>>,
    monitor: Option<Monitor>,
    selected: Option<String>,
}

impl Ahead {
    fn over(self, remote: &State) -> State {
        let mut s = remote.clone();
        if let Some((key, v)) = self.settings
            && let Some(d) = device_mut(&mut s, &key)
        {
            d.settings = v;
        }
        if let Some((key, v)) = self.hardware
            && let Some(d) = device_mut(&mut s, &key)
            && let Some(h) = &mut d.hardware
        {
            *h = v;
        }
        if let Some(m) = self.monitor {
            s.monitor = m;
        }
        if let Some(key) = self.selected.filter(|k| device(remote, k).is_some()) {
            s.selected = Some(key);
        }
        s
    }
}

impl Model {
    pub fn new(client: Client) -> Rc<Self> {
        Rc::new(Self {
            client,
            remote: RefCell::default(),
            local: RefCell::default(),
            settings: RefCell::new(Sync::new(Duration::ZERO)),
            hardware: RefCell::new(Sync::new(HARDWARE_SETTLE)),
            monitor: RefCell::new(Sync::new(Duration::ZERO)),
            selected: RefCell::new(Sync::new(Duration::ZERO)),
            views: RefCell::default(),
            on_error: RefCell::default(),
            known: Cell::default(),
        })
    }

    pub fn state(&self) -> Rc<State> {
        self.local.borrow().clone()
    }

    /// A state has been received at least once.
    pub fn is_known(&self) -> bool {
        self.known.get()
    }

    pub fn chain(&self) -> Option<ChainParams> {
        current(&self.state()).map(|d| d.settings.chain)
    }

    /// `f` runs on every change, including the user's own.
    pub fn watch(&self, f: impl Fn(&State) + 'static) {
        self.views.borrow_mut().push(Rc::new(f));
    }

    pub fn connect_error(&self, f: impl Fn(&str) + 'static) {
        self.on_error.replace(Some(Rc::new(f)));
    }

    fn notify(&self) {
        let state = self.state();
        let views = self.views.borrow().clone();
        for v in views {
            v(&state);
        }
    }

    // ---------------------------------------------------- from the daemon

    pub fn retry(&self) {
        self.client.retry();
    }

    pub fn connected(&self, meters: bool) {
        self.settings.borrow_mut().reset();
        self.hardware.borrow_mut().reset();
        self.monitor.borrow_mut().reset();
        self.selected.borrow_mut().reset();
        self.client.send(Command::Subscribe { meters });
        self.client.send(Command::GetState);
    }

    pub fn watch_meters(&self, meters: bool) {
        self.client.send(Command::Subscribe { meters });
    }

    pub fn receive(&self, state: State) {
        let before = self.remote.replace(Rc::new(state));
        if before.monitor.enabled && !self.remote.borrow().monitor.enabled {
            // Cut off, for example because the headphones are gone. An edit
            // still on its way must not turn it back on.
            self.monitor.borrow_mut().reset();
        }
        self.known.set(true);
        self.merge();
    }

    fn merge(&self) {
        let now = Instant::now();
        let local = self.state();
        let keep = |ahead: bool| if ahead { current(&local) } else { None };
        let ahead = Ahead {
            settings: keep(self.settings.borrow().ahead(now))
                .map(|d| (d.key.clone(), d.settings.clone())),
            hardware: keep(self.hardware.borrow().ahead(now))
                .and_then(|d| Some((d.key.clone(), d.hardware?))),
            monitor: self
                .monitor
                .borrow()
                .ahead(now)
                .then(|| local.monitor.clone()),
            selected: self
                .selected
                .borrow()
                .ahead(now)
                .then(|| local.selected.clone())
                .flatten(),
        };
        let merged = ahead.over(&self.remote.borrow());
        if merged != *local {
            self.local.replace(Rc::new(merged));
        }
        self.notify();
    }

    pub fn replied(self: &Rc<Self>, id: u64, error: Option<&str>) {
        let now = Instant::now();
        let ok = error.is_none();
        let settings = self.settings.borrow_mut().replied(id, ok, now);
        let hardware = self.hardware.borrow_mut().replied(id, ok, now);
        let monitor = self.monitor.borrow_mut().replied(id, ok, now);
        let selected = self.selected.borrow_mut().replied(id, ok, now);
        // Confirmed, although the next `State` is still on its way.
        let mut settled = false;
        {
            let mut remote = self.remote.borrow_mut();
            let remote = Rc::make_mut(&mut remote);
            if let Some((key, v)) = settings
                && let Some(d) = device_mut(remote, &key)
            {
                d.settings = v;
            }
            if let Some((key, v)) = hardware
                && let Some(d) = device_mut(remote, &key)
            {
                d.hardware = d.hardware.map(|_| v);
                settled = true;
            }
            if let Some(m) = monitor {
                remote.monitor = m;
            }
            if selected.is_some() {
                remote.selected = selected;
            }
        }
        if settled {
            let this = Rc::downgrade(self);
            glib::timeout_add_local_once(HARDWARE_SETTLE + Duration::from_millis(20), move || {
                if let Some(m) = this.upgrade() {
                    m.merge();
                }
            });
        }
        if let Some(e) = error {
            log::warn!("the daemon refused request {id}: {e}");
            self.merge();
            let handler = self.on_error.borrow().clone();
            if let Some(f) = handler {
                f(e);
            }
        }
    }

    // ------------------------------------------------------ from the user

    /// Commands with nothing to show beforehand. Pending edits leave first,
    /// so the daemon sees everything in the order it was done.
    pub fn send(&self, command: Command) {
        self.flush();
        self.client.send(command);
    }

    fn flush(&self) {
        let chain = self.settings.borrow_mut().take_due();
        if let Some(v) = chain {
            self.send_chain(v);
        }
        let gain = self.hardware.borrow_mut().take_due();
        if let Some(v) = gain {
            self.send_gain(v);
        }
        let monitor = self.monitor.borrow_mut().take_due();
        if let Some(v) = monitor {
            self.send_monitor(v);
        }
    }

    /// Change the local state; `None` when there is nothing to change.
    fn edit<T>(&self, f: impl FnOnce(&mut State) -> Option<T>) -> Option<T> {
        let mut state = State::clone(&self.local.borrow());
        let out = f(&mut state)?;
        self.local.replace(Rc::new(state));
        self.notify();
        Some(out)
    }

    fn edit_device<T>(&self, f: impl FnOnce(&mut Device) -> Option<T>) -> Option<T> {
        self.edit(|s| {
            let key = s.selected.clone()?;
            f(device_mut(s, &key)?)
        })
    }

    /// Send pending edits after `wait`, unless that is already planned.
    fn plan(self: &Rc<Self>, wait: Option<Duration>) {
        match wait {
            None => {}
            Some(Duration::ZERO) => self.flush(),
            Some(wait) => {
                let this = Rc::downgrade(self);
                glib::timeout_add_local_once(wait, move || {
                    if let Some(m) = this.upgrade() {
                        m.flush();
                    }
                });
            }
        }
    }

    fn send_chain(&self, v: Keyed<DeviceSettings>) {
        if let Some(id) = self.client.send(Command::SetChain {
            device: v.0.clone(),
            chain: v.1.chain,
        }) {
            self.settings.borrow_mut().sent(id, v, Instant::now());
        }
    }

    fn send_gain(&self, v: Keyed<Hardware>) {
        if let Some(id) = self.client.send(Command::SetHardwareGain {
            device: v.0.clone(),
            gain_db: v.1.gain_db,
        }) {
            self.hardware.borrow_mut().sent(id, v, Instant::now());
        }
    }

    fn send_monitor(&self, v: Monitor) {
        if let Some(id) = self.client.send(Command::SetMonitor { monitor: v.clone() }) {
            self.monitor.borrow_mut().sent(id, v, Instant::now());
        }
    }

    pub fn edit_chain(self: &Rc<Self>, f: impl FnOnce(&mut ChainParams)) {
        let Some(v) = self.edit_device(|d| {
            let before = d.settings.chain;
            f(&mut d.settings.chain);
            (d.settings.chain != before).then(|| (d.key.clone(), d.settings.clone()))
        }) else {
            return;
        };
        let wait = self.settings.borrow_mut().edit(v, Instant::now());
        self.plan(wait);
    }

    pub fn set_gain(self: &Rc<Self>, gain_db: f32) {
        let Some(v) = self.edit_device(|d| {
            let h = d.hardware.as_mut()?;
            h.gain_db = gain_db;
            Some((d.key.clone(), *h))
        }) else {
            return;
        };
        let wait = self.hardware.borrow_mut().edit(v, Instant::now());
        self.plan(wait);
    }

    pub fn edit_monitor(self: &Rc<Self>, f: impl FnOnce(&mut Monitor)) {
        let Some(v) = self.edit(|s| {
            let before = s.monitor.clone();
            f(&mut s.monitor);
            if s.monitor.enabled && !has_output(s, s.monitor.output.as_deref()) {
                if before.enabled {
                    // Headphones unplugged: never carry on in the speakers.
                    s.monitor.enabled = false;
                } else {
                    s.monitor.output = None;
                }
            }
            (s.monitor != before).then(|| s.monitor.clone())
        }) else {
            return;
        };
        let wait = self.monitor.borrow_mut().edit(v, Instant::now());
        self.plan(wait);
    }

    pub fn set_muted(&self, muted: bool) {
        self.flush();
        let Some(v) = self.edit_device(|d| {
            let h = d.hardware.as_mut()?;
            h.muted = muted;
            Some((d.key.clone(), *h))
        }) else {
            return;
        };
        if let Some(id) = self.client.send(Command::SetMuted {
            device: v.0.clone(),
            muted,
        }) {
            self.hardware.borrow_mut().sent(id, v, Instant::now());
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.flush();
        let Some(v) = self.edit_device(|d| {
            d.settings.enabled = enabled;
            Some((d.key.clone(), d.settings.clone()))
        }) else {
            return;
        };
        if let Some(id) = self.client.send(Command::SetEnabled {
            device: v.0.clone(),
            enabled,
        }) {
            self.settings.borrow_mut().sent(id, v, Instant::now());
        }
    }

    pub fn apply_preset(&self, name: &str) {
        self.flush();
        let Some(chain) = self
            .state()
            .presets
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.chain)
        else {
            return;
        };
        let Some(v) = self.edit_device(|d| {
            // Presets leave alone how quiet this microphone is.
            d.settings.chain = chain.with_trim(d.settings.chain.input_gain_db);
            d.settings.preset = Some(name.to_owned());
            Some((d.key.clone(), d.settings.clone()))
        }) else {
            return;
        };
        if let Some(id) = self.client.send(Command::ApplyPreset {
            device: v.0.clone(),
            name: name.to_owned(),
        }) {
            self.settings.borrow_mut().sent(id, v, Instant::now());
        }
    }

    pub fn select(&self, key: &str) {
        self.flush();
        if self.state().selected.as_deref() == Some(key) {
            return;
        }
        // Unconfirmed edits belong to the previous microphone.
        self.settings.borrow_mut().reset();
        self.hardware.borrow_mut().reset();
        let edited = self.edit(|s| {
            device(s, key)?;
            s.selected = Some(key.to_owned());
            Some(())
        });
        if edited.is_some()
            && let Some(id) = self.client.send(Command::Select {
                device: key.to_owned(),
            })
        {
            self.selected
                .borrow_mut()
                .sent(id, key.to_owned(), Instant::now());
        }
    }

    /// Send a command about the current microphone.
    pub fn with_device(&self, f: impl FnOnce(String) -> Command) {
        if let Some(key) = self.state().selected.clone() {
            self.send(f(key));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn mic(key: &str) -> Device {
        Device {
            key: key.into(),
            name: key.into(),
            model: None,
            brand: None,
            is_fifine: false,
            usb_id: None,
            node_name: key.into(),
            is_default: false,
            hardware: Some(Hardware {
                gain_db: 5.0,
                min_db: 0.0,
                max_db: 31.0,
                muted: false,
            }),
            settings: DeviceSettings::default(),
            in_use: false,
            latency_ms: 0.0,
            can_undo_calibration: false,
        }
    }

    fn two() -> State {
        State {
            devices: vec![mic("a"), mic("b")],
            selected: Some("a".into()),
            ..Default::default()
        }
    }

    #[test]
    fn nothing_pending_means_the_daemon_wins() {
        assert_eq!(Ahead::default().over(&two()), two());
    }

    #[test]
    fn unconfirmed_edits_cover_only_their_own_device() {
        let mut edited = DeviceSettings::default();
        edited.chain.highpass.freq_hz = 200.0;
        let s = Ahead {
            settings: Some(("b".into(), edited.clone())),
            ..Default::default()
        }
        .over(&two());
        assert_eq!(s.devices[0].settings, DeviceSettings::default());
        assert_eq!(s.devices[1].settings, edited);
    }

    #[test]
    fn an_unplugged_microphone_cannot_stay_selected() {
        let s = Ahead {
            selected: Some("gone".into()),
            ..Default::default()
        }
        .over(&two());
        assert_eq!(s.selected.as_deref(), Some("a"));
        let s = Ahead {
            selected: Some("b".into()),
            ..Default::default()
        }
        .over(&two());
        assert_eq!(s.selected.as_deref(), Some("b"));
    }

    #[test]
    fn an_unplugged_output_is_noticed() {
        let mut s = two();
        assert!(has_output(&s, None));
        assert!(!has_output(&s, Some("usb")));
        s.outputs.push(openmic_core::protocol::Output {
            node_name: "usb".into(),
            name: "Fone".into(),
        });
        assert!(has_output(&s, Some("usb")));
    }

    #[test]
    fn gain_is_not_invented_for_mics_without_a_control() {
        let mut remote = two();
        remote.devices[0].hardware = None;
        let h = Hardware {
            gain_db: 9.0,
            min_db: 0.0,
            max_db: 31.0,
            muted: true,
        };
        let s = Ahead {
            hardware: Some(("a".into(), h)),
            ..Default::default()
        }
        .over(&remote);
        assert_eq!(s.devices[0].hardware, None);
    }
}

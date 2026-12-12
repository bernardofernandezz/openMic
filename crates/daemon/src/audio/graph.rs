//! A live picture of the parts of the PipeWire graph we care about:
//! microphones, outputs, who is recording, defaults and hardware gain.
//!
//! Callbacks only update this picture and raise `changed`; decisions are made
//! elsewhere, after the event loop returns.

use super::pod;
use anyhow::Result;
use pipewire as pw;
use pw::proxy::Listener;
use pw::spa::param::ParamType;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray, deserialize::PodDeserializer};
use pw::spa::sys as ss;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use openmic_core::devices::parse_id;

type Props = BTreeMap<String, String>;

/// A physical microphone, resolved from its node and device.
#[derive(Debug, Clone, PartialEq)]
pub struct Mic {
    /// Stable identity, see `protocol::Device::key`.
    pub key: String,
    pub node_id: u32,
    pub node_name: String,
    pub name: String,
    pub usb: Option<(u16, u16)>,
    pub route: Option<Route>,
}

/// The part of a device "route" (ALSA mixer path) that holds gain and mute.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Route {
    index: i32,
    device: i32,
    direction: u32,
    pub mute: bool,
    volumes: Vec<f32>,
    /// Linear volume at which the hardware sits at 0 dB.
    base: f32,
}

/// Range offered for microphones whose gain only goes down from 0 dB.
const ATTENUATION_ONLY_DB: f32 = -40.0;

impl Route {
    fn base(&self) -> f32 {
        if self.base > 1e-5 && self.base < 1.0 {
            self.base
        } else {
            1.0
        }
    }

    pub fn gain_db(&self) -> f32 {
        let v = self.volumes.iter().copied().fold(0.0, f32::max);
        20.0 * (v.max(1e-5) / self.base()).log10()
    }

    pub fn range_db(&self) -> (f32, f32) {
        let max = -20.0 * self.base().log10();
        if max > 0.5 {
            (0.0, max)
        } else {
            (ATTENUATION_ONLY_DB, 0.0)
        }
    }

    /// What the device will report once it has caught up with a request.
    pub fn set(&mut self, gain_db: Option<f32>, mute: Option<bool>) {
        if let Some(db) = gain_db {
            let v = self.volume_for(db);
            self.volumes = vec![v; self.volumes.len().max(1)];
        }
        self.mute = mute.unwrap_or(self.mute);
    }

    /// Below the hardware's range the sound server attenuates in software.
    fn volume_for(&self, db: f32) -> f32 {
        let (_, hi) = self.range_db();
        (self.base() * 10f32.powf(db.clamp(-60.0, hi) / 20.0)).min(1.0)
    }
}

// In the entries below the listener comes before its proxy: it is linked into
// the proxy's memory, so it has to be dropped first.

struct DeviceEntry {
    props: Props,
    routes: BTreeMap<(u32, i32), Route>,
    _listener: Box<dyn Listener>,
    proxy: pw::device::Device,
}

struct NodeEntry {
    props: Props,
    /// Full properties have arrived (the registry only announces a few).
    complete: bool,
    _listener: Box<dyn Listener>,
    _proxy: pw::node::Node,
}

#[derive(Default)]
struct Tables {
    devices: BTreeMap<u32, DeviceEntry>,
    nodes: BTreeMap<u32, NodeEntry>,
    /// link id → (output node, input node)
    links: BTreeMap<u32, (u32, u32)>,
    default_source: Option<String>,
    default_sink: Option<String>,
    defaults: Option<(u32, Box<dyn Listener>, pw::metadata::Metadata)>,
}

struct Inner {
    tables: RefCell<Tables>,
    changed: Cell<bool>,
    /// Devices that announced new parameters: their routes must be asked for.
    stale: RefCell<Vec<u32>>,
}

impl Inner {
    /// Run `f` on the tables and drop what it removes after the borrow ends.
    fn update<R>(&self, f: impl FnOnce(&mut Tables) -> R) -> R {
        self.changed.set(true);
        f(&mut self.tables.borrow_mut())
    }
}

pub struct Graph {
    _listener: pw::registry::Listener,
    _registry: pw::registry::RegistryRc,
    inner: Rc<Inner>,
}

fn to_props(d: Option<&DictRef>) -> Props {
    d.map(|d| {
        d.iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    })
    .unwrap_or_default()
}

/// Properties from an `info` event. State changes arrive with an empty list,
/// which means "same as before".
fn new_props(d: Option<&DictRef>) -> Option<Props> {
    Some(to_props(d)).filter(|p| !p.is_empty())
}

fn number<T: std::str::FromStr>(p: &Props, key: &str) -> Option<T> {
    p.get(key)?.parse().ok()
}

impl Graph {
    pub fn new(core: &pw::core::CoreRc) -> Result<Self> {
        let registry = core.get_registry_rc()?;
        let inner = Rc::new(Inner {
            tables: RefCell::default(),
            changed: Cell::new(true),
            stale: RefCell::default(),
        });
        let (added, removed) = (Rc::downgrade(&inner), Rc::downgrade(&inner));
        let reg = registry.downgrade();
        let listener = registry
            .add_listener_local()
            .global(move |g| {
                let (Some(reg), Some(inner)) = (reg.upgrade(), added.upgrade()) else {
                    return;
                };
                if let Err(e) = bind(&reg, &inner, g) {
                    log::warn!("could not follow object {}: {e}", g.id);
                }
            })
            .global_remove(move |id| {
                let Some(inner) = removed.upgrade() else {
                    return;
                };
                let _gone = inner.update(|t| {
                    let defaults = match &t.defaults {
                        Some((i, ..)) if *i == id => t.defaults.take(),
                        _ => None,
                    };
                    (
                        t.devices.remove(&id),
                        t.nodes.remove(&id),
                        t.links.remove(&id),
                        defaults,
                    )
                });
            })
            .register();
        Ok(Self {
            _listener: listener,
            _registry: registry,
            inner,
        })
    }

    /// Whether anything changed since the last call.
    pub fn take_changed(&self) -> bool {
        let t = self.inner.tables.borrow();
        for id in self.inner.stale.take() {
            if let Some(d) = t.devices.get(&id) {
                d.proxy.enum_params(0, Some(ParamType::Route), 0, u32::MAX);
            }
        }
        self.inner.changed.replace(false)
    }

    /// `known` tells whether a key already has settings, `before` is what this
    /// returned last time.
    pub fn mics(&self, known: impl Fn(&str) -> bool, before: &[Mic]) -> Vec<Mic> {
        let t = self.inner.tables.borrow();
        let mut found: Vec<(Mic, String)> = t
            .nodes
            .iter()
            .filter_map(|(&node_id, n)| {
                let mic = resolve_mic(&t, node_id, n)?;
                let bus = number::<u32>(&n.props, "device.id")
                    .and_then(|d| t.devices.get(&d))
                    .and_then(|d| d.props.get("device.bus-path"));
                let bus = bus.unwrap_or(&mic.node_name);
                // One USB device can have several inputs.
                let input = n
                    .props
                    .get("card.profile.device")
                    .map_or("0", String::as_str);
                let port = format!("{bus}/{input}");
                Some((mic, port))
            })
            .collect();
        // Node ids are recycled, so order says nothing about age: whoever has
        // the plain key now gets to keep it.
        found.sort_by_key(|(m, _)| {
            !before
                .iter()
                .any(|b| (b.node_id, &b.node_name, &b.key) == (m.node_id, &m.node_name, &m.key))
        });
        let (mics, ports): (Vec<Mic>, Vec<String>) = found.into_iter().unzip();
        unique_keys(mics, &ports, known)
    }

    /// (node name, description) of every audio output.
    pub fn outputs(&self) -> Vec<(String, String)> {
        let t = self.inner.tables.borrow();
        t.nodes
            .values()
            .filter(|n| {
                n.complete
                    && n.props
                        .get("media.class")
                        .is_some_and(|c| c == "Audio/Sink")
            })
            .filter_map(|n| {
                let name = n.props.get("node.name")?;
                Some((
                    name.clone(),
                    n.props.get("node.description").unwrap_or(name).clone(),
                ))
            })
            .collect()
    }

    pub fn default_source(&self) -> Option<String> {
        self.inner.tables.borrow().default_source.clone()
    }

    pub fn default_sink(&self) -> Option<String> {
        self.inner.tables.borrow().default_sink.clone()
    }

    /// Does any node outside `ours` receive audio from one of `sources`?
    pub fn is_recorded(&self, sources: &[u32], ours: &[u32]) -> bool {
        let t = self.inner.tables.borrow();
        t.links
            .values()
            .any(|(from, to)| sources.contains(from) && !ours.contains(to))
    }

    pub fn set_default_source(&self, node_name: &str) -> bool {
        let t = self.inner.tables.borrow();
        let Some((_, _, metadata)) = &t.defaults else {
            return false;
        };
        let value = serde_json::json!({ "name": node_name }).to_string();
        metadata.set_property(
            0,
            "default.configured.audio.source",
            Some("Spa:String:JSON"),
            Some(&value),
        );
        true
    }

    /// Change gain and/or mute in the microphone itself. The session manager
    /// remembers it, exactly as if it had been done in the system mixer.
    pub fn set_route(&self, node_id: u32, gain_db: Option<f32>, mute: Option<bool>) -> bool {
        let t = self.inner.tables.borrow();
        let Some((device, route)) = t.nodes.get(&node_id).and_then(|n| find_route(&t, n)) else {
            return false;
        };
        let mut props = Vec::new();
        if let Some(m) = mute {
            props.push(Property::new(ss::SPA_PROP_mute, Value::Bool(m)));
        }
        if let Some(db) = gain_db {
            let volumes = vec![route.volume_for(db); route.volumes.len().max(1)];
            props.push(Property::new(
                ss::SPA_PROP_channelVolumes,
                Value::ValueArray(ValueArray::Float(volumes)),
            ));
        }
        let param = pod::serialize(&Value::Object(Object {
            type_: ss::SPA_TYPE_OBJECT_ParamRoute,
            id: ss::SPA_PARAM_Route,
            properties: vec![
                Property::new(ss::SPA_PARAM_ROUTE_index, Value::Int(route.index)),
                Property::new(ss::SPA_PARAM_ROUTE_device, Value::Int(route.device)),
                Property::new(
                    ss::SPA_PARAM_ROUTE_props,
                    Value::Object(Object {
                        type_: ss::SPA_TYPE_OBJECT_Props,
                        id: ss::SPA_PARAM_Route,
                        properties: props,
                    }),
                ),
                Property::new(ss::SPA_PARAM_ROUTE_save, Value::Bool(true)),
            ],
        }));
        device
            .proxy
            .set_param(ParamType::Route, 0, pod::as_pod(&param));
        true
    }
}

/// Two units of the same model share a USB ID. The first one seen keeps the
/// plain key, so it can move between ports; the others are told apart by port,
/// and stay that way even when they are the only one plugged in.
fn unique_keys(mut mics: Vec<Mic>, ports: &[String], known: impl Fn(&str) -> bool) -> Vec<Mic> {
    let keys: Vec<String> = mics
        .iter()
        .zip(ports)
        .map(|(m, port)| format!("{}@{port}", m.key))
        .collect();
    let mut plain_taken: Vec<String> = Vec::new();
    for (m, key) in mics.iter_mut().zip(keys) {
        if known(&key) || plain_taken.contains(&m.key) {
            m.key = key;
        } else {
            plain_taken.push(m.key.clone());
        }
    }
    mics
}

fn find_route<'a>(t: &'a Tables, node: &NodeEntry) -> Option<(&'a DeviceEntry, &'a Route)> {
    let device = t.devices.get(&number(&node.props, "device.id")?)?;
    let profile_device: i32 = number(&node.props, "card.profile.device")?;
    let route = device
        .routes
        .values()
        .find(|r| r.device == profile_device && r.direction == ss::SPA_DIRECTION_INPUT)?;
    Some((device, route))
}

/// Real microphones only: no monitors, no virtual sources, not our own.
fn resolve_mic(t: &Tables, node_id: u32, n: &NodeEntry) -> Option<Mic> {
    let get = |k: &str| n.props.get(k).map(String::as_str);
    if !n.complete
        || get("media.class") != Some("Audio/Source")
        || get("node.link-group").is_some()
        || get("node.virtual") == Some("true")
    {
        return None;
    }
    let device = t.devices.get(&number(&n.props, "device.id")?)?;
    let node_name = get("node.name")?.to_owned();
    let id = |k: &str| device.props.get(k).and_then(|v| parse_id(v));
    let usb = match device.props.get("device.bus").map(String::as_str) {
        Some("usb") => id("device.vendor.id").zip(id("device.product.id")),
        _ => None,
    };
    Some(Mic {
        key: match usb {
            Some((v, p)) => format!("usb:{v:04x}:{p:04x}"),
            None => node_name.clone(),
        },
        node_id,
        name: device
            .props
            .get("device.description")
            .map(String::as_str)
            .or(get("node.description"))
            .unwrap_or(&node_name)
            .to_owned(),
        node_name,
        usb,
        route: find_route(t, n).map(|(_, r)| r.clone()),
    })
}

fn bind(
    reg: &pw::registry::RegistryRc,
    inner: &Rc<Inner>,
    g: &pw::registry::GlobalObject<&DictRef>,
) -> Result<(), pw::Error> {
    let props = to_props(g.props);
    let id = g.id;
    let class = props
        .get("media.class")
        .map(String::as_str)
        .unwrap_or_default();
    let weak = Rc::downgrade(inner);
    match g.type_ {
        ObjectType::Device if class == "Audio/Device" => {
            let proxy: pw::device::Device = reg.bind(g)?;
            let weak2 = weak.clone();
            let listener = proxy
                .add_listener_local()
                .info(move |i| {
                    let Some(inner) = weak.upgrade() else { return };
                    inner.stale.borrow_mut().push(id);
                    if let Some(p) = new_props(i.props()) {
                        inner.update(|t| {
                            if let Some(d) = t.devices.get_mut(&id) {
                                d.props = p;
                            }
                        });
                    }
                })
                .param(move |_, kind, _, _, param| {
                    if kind != ParamType::Route {
                        return;
                    }
                    if let (Some(inner), Some(r)) = (weak2.upgrade(), param.and_then(parse_route)) {
                        inner.update(|t| {
                            if let Some(d) = t.devices.get_mut(&id) {
                                d.routes.insert((r.direction, r.device), r);
                            }
                        });
                    }
                })
                .register();
            let entry = DeviceEntry {
                props,
                routes: BTreeMap::new(),
                proxy,
                _listener: Box::new(listener),
            };
            inner.update(|t| t.devices.insert(id, entry));
        }
        ObjectType::Node if class == "Audio/Source" || class == "Audio/Sink" => {
            let proxy: pw::node::Node = reg.bind(g)?;
            let listener = proxy
                .add_listener_local()
                .info(move |i| {
                    if let (Some(inner), Some(p)) = (weak.upgrade(), new_props(i.props())) {
                        let same = inner
                            .tables
                            .borrow()
                            .nodes
                            .get(&id)
                            .is_none_or(|n| n.complete && n.props == p);
                        if !same {
                            inner.update(|t| {
                                if let Some(n) = t.nodes.get_mut(&id) {
                                    (n.props, n.complete) = (p, true);
                                }
                            });
                        }
                    }
                })
                .register();
            let entry = NodeEntry {
                props,
                complete: false,
                _proxy: proxy,
                _listener: Box::new(listener),
            };
            inner.update(|t| t.nodes.insert(id, entry));
        }
        ObjectType::Link => {
            if let (Some(from), Some(to)) = (
                number(&props, "link.output.node"),
                number(&props, "link.input.node"),
            ) {
                inner.update(|t| t.links.insert(id, (from, to)));
            }
        }
        ObjectType::Metadata if props.get("metadata.name").is_some_and(|n| n == "default") => {
            let proxy: pw::metadata::Metadata = reg.bind(g)?;
            let listener = proxy
                .add_listener_local()
                .property(move |_, key, _, value| {
                    if let Some(inner) = weak.upgrade() {
                        let name = value
                            .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
                            .and_then(|v| Some(v.get("name")?.as_str()?.to_owned()));
                        match key {
                            Some("default.audio.source") => {
                                inner.update(|t| t.default_source = name)
                            }
                            Some("default.audio.sink") => inner.update(|t| t.default_sink = name),
                            None => {
                                inner.update(|t| (t.default_source, t.default_sink) = (None, None))
                            }
                            _ => {}
                        }
                    }
                    0
                })
                .register();
            inner.update(|t| t.defaults = Some((id, Box::new(listener), proxy)));
        }
        _ => {}
    }
    Ok(())
}

fn parse_route(p: &Pod) -> Option<Route> {
    let (_, Value::Object(o)) = PodDeserializer::deserialize_any_from(p.as_bytes()).ok()? else {
        return None;
    };
    let mut r = Route::default();
    for p in o.properties {
        match (p.key, p.value) {
            (ss::SPA_PARAM_ROUTE_index, Value::Int(v)) => r.index = v,
            (ss::SPA_PARAM_ROUTE_direction, Value::Id(v)) => r.direction = v.0,
            (ss::SPA_PARAM_ROUTE_device, Value::Int(v)) => r.device = v,
            (ss::SPA_PARAM_ROUTE_props, Value::Object(o)) => {
                for p in o.properties {
                    match (p.key, p.value) {
                        (ss::SPA_PROP_mute, Value::Bool(v)) => r.mute = v,
                        (ss::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(v))) => {
                            r.volumes = v
                        }
                        (ss::SPA_PROP_volumeBase, Value::Float(v)) => r.base = v,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_maps_like_the_fifine_mixer() {
        // Values reported by a real 3142:5060, whose preamp spans 0..31 dB.
        let r = Route {
            base: 0.028184,
            volumes: vec![0.028184],
            ..Default::default()
        };
        let (lo, hi) = r.range_db();
        assert_eq!(lo, 0.0);
        assert!((hi - 31.0).abs() < 0.01);
        assert!(r.gain_db().abs() < 0.01);
        assert!((r.volume_for(31.0) - 1.0).abs() < 1e-3);
        assert_eq!(r.volume_for(99.0), r.volume_for(31.0));
        assert!((r.volume_for(0.0) - 0.028184).abs() < 1e-5);
    }

    #[test]
    fn twins_keep_their_names_whatever_the_order() {
        let mic = |node_name: &str| Mic {
            key: "usb:3142:5060".into(),
            node_id: 0,
            node_name: node_name.into(),
            name: String::new(),
            usb: None,
            route: None,
        };
        let keys = |names: &[&str], ports: &[&str], known: &[&str]| -> Vec<String> {
            let ports: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
            unique_keys(names.iter().map(|n| mic(n)).collect(), &ports, |k| {
                known.contains(&k)
            })
            .into_iter()
            .map(|m| m.key)
            .collect()
        };
        let (a, b) = ("usb:3142:5060", "usb:3142:5060@usb-2");
        assert_eq!(keys(&["a", "b"], &["usb-1", "usb-2"], &[]), [a, b]);
        let known = [a, b];
        assert_eq!(keys(&["b", "a"], &["usb-2", "usb-1"], &known), [b, a]);
        assert_eq!(keys(&["b"], &["usb-2"], &known), [b]);
        assert_eq!(keys(&["a"], &["usb-7"], &known), [a]);
    }

    #[test]
    fn inputs_of_one_card_stay_apart_scan_after_scan() {
        let mics = || {
            (1..=3)
                .map(|i| Mic {
                    key: "usb:1:2".into(),
                    node_id: i,
                    node_name: format!("in{i}"),
                    name: String::new(),
                    usb: None,
                    route: None,
                })
                .collect::<Vec<_>>()
        };
        let ports: Vec<String> = (1..=3).map(|i| format!("usb-1/{i}")).collect();
        let first: Vec<String> = unique_keys(mics(), &ports, |_| false)
            .into_iter()
            .map(|m| m.key)
            .collect();
        assert_eq!(first, ["usb:1:2", "usb:1:2@usb-1/2", "usb:1:2@usb-1/3"]);
        let again = unique_keys(mics(), &ports, |k| first.iter().any(|f| f == k));
        assert!(again.iter().map(|m| &m.key).eq(&first));
    }

    #[test]
    fn attenuation_only_devices() {
        let r = Route {
            base: 1.0,
            volumes: vec![0.1, 0.1],
            ..Default::default()
        };
        assert_eq!(r.range_db(), (-40.0, 0.0));
        assert!((r.gain_db() + 20.0).abs() < 0.01);
    }
}

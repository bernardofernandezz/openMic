//! JSON-lines protocol spoken on the daemon's Unix socket.
//!
//! A client writes one [`Request`] per line and reads one [`Message`] per
//! line. Every request gets exactly one `Reply`; `State`, `Meters`, `Spectrum`
//! and `Calibration` events are pushed to clients that subscribed.

use crate::calibrate::{Calibration, CalibrationError};
use crate::dsp::meter::Meters;
use crate::params::ChainParams;
use crate::presets::Preset;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;

pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENMIC_SOCKET") {
        return p.into();
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    dir.join("openmic.sock")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    GetState,
    /// Receive `State` events; with `meters`, also live levels and spectrum.
    /// While somebody watches the meters the microphone is kept running.
    Subscribe {
        meters: bool,
    },
    /// Choose which microphone monitoring, meters and calibration refer to.
    Select {
        device: String,
    },
    /// Turn processing on or off (off = raw microphone).
    SetEnabled {
        device: String,
        enabled: bool,
    },
    SetChain {
        device: String,
        chain: ChainParams,
    },
    /// Put back sound and preset name as they were, e.g. to undo a preset.
    RestoreSettings {
        device: String,
        settings: DeviceSettings,
    },
    SetHardwareGain {
        device: String,
        gain_db: f32,
    },
    SetMuted {
        device: String,
        muted: bool,
    },
    ApplyPreset {
        device: String,
        name: String,
    },
    SavePreset {
        name: String,
        chain: ChainParams,
    },
    DeletePreset {
        name: String,
    },
    SetMonitor {
        monitor: Monitor,
    },
    /// Make this microphone the system default.
    MakeDefault {
        device: String,
    },
    StartCalibration {
        device: String,
    },
    CancelCalibration,
    /// Put back the settings that were active before the last calibration.
    UndoCalibration {
        device: String,
    },
    Audition {
        action: AuditionAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditionAction {
    /// Record a raw sample (kept in memory only).
    Record,
    /// Loop the sample through the chain, live-following every knob.
    Play,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<Box<State>>,
    },
    State(Box<State>),
    Meters(Meters),
    Spectrum(Spectra),
    Calibration(CalibrationStatus),
}

/// Levels in dB at `dsp::spectrum::Spectrum::frequencies()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spectra {
    pub input: Vec<f32>,
    pub output: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum CalibrationStatus {
    Noise { progress: f32 },
    Speech { progress: f32 },
    Done { result: Box<Calibration> },
    Failed { error: CalibrationError },
    Cancelled,
}

impl Device {
    /// Name of the active preset and whether it has been changed since.
    pub fn preset_status<'a>(&'a self, presets: &[Preset]) -> Option<(&'a str, bool)> {
        let name = self.settings.preset.as_deref()?;
        let chain = self.settings.chain.without_trim();
        let modified = presets
            .iter()
            .find(|p| p.name == name)
            .is_some_and(|p| p.chain.without_trim() != chain);
        Some((name, modified))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct State {
    pub protocol: u32,
    pub version: String,
    /// Fifine microphones first, then the rest.
    pub devices: Vec<Device>,
    pub selected: Option<String>,
    pub monitor: Monitor,
    pub outputs: Vec<Output>,
    pub presets: Vec<Preset>,
    pub audition: Audition,
    pub calibrating: bool,
    /// False when the sound server is down or restarting.
    pub audio_server: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    /// Stable across reboots and ports, e.g. `usb:3142:5060`.
    pub key: String,
    pub name: String,
    /// Retail model when it can be told from the USB ID.
    pub model: Option<String>,
    pub brand: Option<String>,
    pub is_fifine: bool,
    pub usb_id: Option<String>,
    pub node_name: String,
    pub is_default: bool,
    pub hardware: Option<Hardware>,
    pub settings: DeviceSettings,
    /// Some application is receiving audio from it right now.
    pub in_use: bool,
    pub latency_ms: f32,
    pub can_undo_calibration: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Hardware {
    pub gain_db: f32,
    pub min_db: f32,
    pub max_db: f32,
    pub muted: bool,
}

/// What is remembered for each microphone. Hardware gain and mute are not
/// here: the sound server already remembers those per device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSettings {
    pub enabled: bool,
    /// Last applied preset. Stays set while knobs are moved; compare `chain`
    /// with the preset to know whether it was modified.
    pub preset: Option<String>,
    pub chain: ChainParams,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        let natural = crate::presets::builtin().swap_remove(0);
        Self {
            enabled: false,
            preset: Some(natural.name),
            chain: natural.chain,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Monitor {
    /// Never restored at start-up, so speakers do not howl by surprise.
    pub enabled: bool,
    /// 0..1, perceptual.
    pub volume: f32,
    pub source: MonitorSource,
    /// Node name of the output, `None` = system default.
    pub output: Option<String>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            enabled: false,
            volume: 0.7,
            source: MonitorSource::Processed,
            output: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorSource {
    Processed,
    Raw,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub node_name: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Audition {
    #[default]
    Empty,
    Recording {
        seconds: f32,
    },
    Ready {
        seconds: f32,
    },
    Playing {
        seconds: f32,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_flat_json() {
        let r: Request = serde_json::from_str(
            r#"{"id":7,"cmd":"set_muted","device":"usb:3142:5060","muted":true}"#,
        )
        .unwrap();
        assert_eq!(
            r.command,
            Command::SetMuted {
                device: "usb:3142:5060".into(),
                muted: true
            }
        );
        let line = serde_json::to_string(&r).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), r);
    }

    #[test]
    fn every_message_round_trips() {
        for m in [
            Message::Reply {
                id: 1,
                error: Some("x".into()),
                state: None,
            },
            Message::State(Box::default()),
            Message::Meters(Meters::default()),
            Message::Calibration(CalibrationStatus::Failed {
                error: CalibrationError::NoSpeech,
            }),
        ] {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<Message>(&s).unwrap(), m);
        }
    }
}

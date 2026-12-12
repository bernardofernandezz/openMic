//! Persistent settings: one JSON file, written atomically by the daemon.

use crate::presets::Preset;
use crate::protocol::{DeviceSettings, Monitor};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub devices: BTreeMap<String, DeviceSettings>,
    pub selected: Option<String>,
    pub monitor: Monitor,
    pub presets: Vec<Preset>,
}

pub fn config_path() -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    dir.join("openmic/config.json")
}

impl Config {
    /// A missing file is a fresh start. An unreadable one is set aside rather
    /// than overwritten, so hand edits with a typo are never lost.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return Self::set_aside(path, &e),
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(c) => (c.sanitized(), None),
            Err(e) => Self::set_aside(path, &e),
        }
    }

    fn set_aside(path: &Path, why: &dyn std::fmt::Display) -> (Self, Option<String>) {
        let backup = path.with_extension("json.invalid");
        let moved = match std::fs::rename(path, &backup) {
            Ok(()) => format!("moved to {}", backup.display()),
            Err(e) => format!("and could not be set aside: {e}"),
        };
        (
            Self::default(),
            Some(format!("{} is unreadable ({why}), {moved}", path.display())),
        )
    }

    fn sanitized(mut self) -> Self {
        for d in self.devices.values_mut() {
            d.chain = d.chain.sanitized();
        }
        for p in &mut self.presets {
            p.chain = p.chain.sanitized();
            p.builtin = false;
        }
        self.monitor.enabled = false;
        self.monitor.volume = if self.monitor.volume.is_finite() {
            self.monitor.volume.clamp(0.0, 1.0)
        } else {
            0.7
        };
        self
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("config path has no parent")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = path.with_extension("json.tmp");
        let mut f =
            std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("openmic-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("config.json")
    }

    #[test]
    fn round_trip_never_restores_live_monitoring() {
        let p = tmp("rt");
        let mut c = Config::default();
        c.devices.insert(
            "usb:3142:5060".into(),
            DeviceSettings {
                enabled: true,
                ..Default::default()
            },
        );
        c.monitor.enabled = true;
        c.save(&p).unwrap();
        let (l, warn) = Config::load(&p);
        assert!(warn.is_none());
        assert_eq!(l.devices, c.devices);
        assert!(!l.monitor.enabled);
    }

    #[test]
    fn broken_file_is_kept_aside() {
        let p = tmp("bad");
        // A typo, and something that is not even text.
        for content in [&b"{ nope"[..], b"\xff\xfe\x00"] {
            std::fs::write(&p, content).unwrap();
            let (c, warn) = Config::load(&p);
            assert_eq!(c, Config::default());
            assert!(warn.is_some());
            assert!(!p.exists());
            assert_eq!(
                std::fs::read(p.with_extension("json.invalid")).unwrap(),
                content
            );
        }
    }
}

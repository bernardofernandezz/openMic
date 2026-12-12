//! Factory presets. User presets live in the config file.

use crate::params::{BandKind, ChainParams, EqBand};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    pub chain: ChainParams,
}

pub const DEFAULT_PRESET: &str = "Natural";
pub const CUSTOM_AUTO: &str = "Ajuste automático";

/// Set the gains of the eight default bands:
/// 100 (shelf), 200, 400, 900, 2k, 4k, 7.5k, 11k (shelf).
fn gains(c: &mut ChainParams, g: [f32; 8]) {
    for (b, g) in c.eq.bands.iter_mut().zip(g) {
        b.gain_db = g;
    }
}

/// Presets cannot know how loud this microphone is, so their gate only goes
/// for what noise suppression left behind.
const GATE_DB: f32 = -55.0;

pub fn builtin() -> Vec<Preset> {
    let mut out = Vec::new();
    let mut add = |name: &str, description: &str, f: &dyn Fn(&mut ChainParams)| {
        let mut chain = ChainParams::default();
        f(&mut chain);
        out.push(Preset {
            name: name.into(),
            description: description.into(),
            builtin: true,
            chain: chain.sanitized(),
        });
    };

    add(
        DEFAULT_PRESET,
        "Limpa o ruído e nivela a voz sem mudar o timbre",
        &|c| {
            gains(c, [0.0, 0.0, -1.5, 0.0, 0.0, 1.0, 0.0, 1.0]);
        },
    );
    add(
        "Podcast",
        "Voz encorpada e próxima, com brilho controlado",
        &|c| {
            c.highpass.freq_hz = 70.0;
            gains(c, [2.0, 1.0, -3.0, -1.0, 0.5, 2.5, 0.0, 2.0]);
            c.deesser.enabled = true;
            c.compressor.threshold_db = -26.0;
            c.compressor.ratio = 3.5;
            c.compressor.makeup_db = 5.0;
        },
    );
    add(
        "Streaming",
        "Presença e volume constante para lives e jogos",
        &|c| {
            c.highpass.freq_hz = 90.0;
            c.denoise.strength = 1.0;
            gains(c, [1.0, 0.0, -3.0, -1.0, 1.5, 3.0, 1.0, 2.0]);
            c.gate.enabled = true;
            c.gate.threshold_db = GATE_DB;
            c.deesser.enabled = true;
            c.compressor.threshold_db = -28.0;
            c.compressor.ratio = 4.0;
            c.compressor.attack_ms = 5.0;
            c.compressor.makeup_db = 7.0;
        },
    );
    add(
        "Reuniões",
        "Inteligibilidade máxima para chamadas",
        &|c| {
            c.highpass.freq_hz = 110.0;
            c.denoise.strength = 1.0;
            gains(c, [-2.0, -1.0, -2.5, 0.0, 2.0, 3.0, 0.0, 0.0]);
            c.compressor.threshold_db = -26.0;
            c.compressor.ratio = 3.0;
            c.compressor.makeup_db = 5.0;
        },
    );
    add(
        "Rádio",
        "Grave cheio e bem comprimido, estilo locução",
        &|c| {
            c.highpass.freq_hz = 60.0;
            gains(c, [4.0, 1.5, -4.0, -1.5, 1.0, 3.5, 0.5, 2.5]);
            c.deesser.enabled = true;
            c.deesser.threshold_db = -11.0;
            c.compressor.threshold_db = -32.0;
            c.compressor.ratio = 5.0;
            c.compressor.attack_ms = 4.0;
            c.compressor.release_ms = 100.0;
            c.compressor.makeup_db = 10.0;
        },
    );
    add(
        "Ambiente barulhento",
        "Supressão máxima: ventilador, teclado, rua",
        &|c| {
            c.highpass.freq_hz = 120.0;
            c.denoise.strength = 1.0;
            c.gate.enabled = true;
            c.gate.threshold_db = GATE_DB;
            c.gate.range_db = 40.0;
            gains(c, [-2.0, 0.0, -2.0, 0.0, 1.5, 2.5, 0.0, 0.0]);
            c.compressor.threshold_db = -24.0;
            c.compressor.ratio = 2.5;
            c.compressor.makeup_db = 4.0;
        },
    );
    add(
        "Canto e instrumentos",
        "Sem supressão de ruído, dinâmica preservada",
        &|c| {
            c.highpass.freq_hz = 60.0;
            c.denoise.enabled = false;
            gains(c, [0.0, 0.0, -1.5, 0.0, 0.0, 1.5, 0.0, 2.0]);
            c.compressor.threshold_db = -18.0;
            c.compressor.ratio = 2.0;
            c.compressor.attack_ms = 20.0;
            c.compressor.release_ms = 200.0;
            c.compressor.makeup_db = 2.0;
        },
    );
    add(
        "Sem efeitos",
        "Som cru do microfone, só com proteção contra estouro",
        &|c| {
            *c = ChainParams::flat();
            c.limiter.enabled = true;
        },
    );
    out
}

/// A band users get when they reset a single EQ point.
pub fn default_band(index: usize) -> EqBand {
    ChainParams::default()
        .eq
        .bands
        .get(index)
        .copied()
        .unwrap_or(EqBand {
            enabled: true,
            kind: BandKind::Bell,
            freq_hz: 1000.0,
            gain_db: 0.0,
            q: 1.0,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_values_in_range() {
        let all = builtin();
        for (i, p) in all.iter().enumerate() {
            assert!(all[..i].iter().all(|o| o.name != p.name));
            assert_eq!(p.chain, p.chain.sanitized());
        }
        assert!(all.iter().any(|p| p.name == DEFAULT_PRESET));
    }
}

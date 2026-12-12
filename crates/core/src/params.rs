//! Parameters of the voice chain.
//!
//! Everything here is `Copy` with a fixed size so a full parameter set can be
//! handed to the real-time thread without allocating or locking.

use serde::{Deserialize, Serialize};

pub const SAMPLE_RATE: f32 = 48_000.0;
pub const EQ_BANDS: usize = 8;

pub const FREQ_MIN: f32 = 20.0;
pub const FREQ_MAX: f32 = 20_000.0;
pub const EQ_GAIN_RANGE: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainParams {
    /// Digital trim applied before everything else.
    pub input_gain_db: f32,
    pub highpass: Highpass,
    pub denoise: Denoise,
    pub gate: Gate,
    pub eq: Eq,
    pub deesser: Deesser,
    pub compressor: Compressor,
    pub limiter: Limiter,
    /// Digital gain applied right before the limiter.
    pub output_gain_db: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Highpass {
    pub enabled: bool,
    pub freq_hz: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseEngine {
    /// RNNoise: tiny CPU cost, low latency.
    Rnnoise,
    /// DeepFilterNet 3: best quality, more CPU and latency.
    DeepFilter,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Denoise {
    pub enabled: bool,
    pub engine: DenoiseEngine,
    /// 0.0 = untouched signal, 1.0 = full suppression.
    pub strength: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub enabled: bool,
    pub threshold_db: f32,
    /// How much the signal is attenuated while closed (positive dB).
    pub range_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandKind {
    LowShelf,
    Bell,
    HighShelf,
    Notch,
    LowPass,
    HighPass,
}

impl BandKind {
    pub const ALL: [BandKind; 6] = [
        BandKind::LowShelf,
        BandKind::Bell,
        BandKind::HighShelf,
        BandKind::Notch,
        BandKind::LowPass,
        BandKind::HighPass,
    ];

    pub fn uses_gain(self) -> bool {
        matches!(self, Self::LowShelf | Self::Bell | Self::HighShelf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub enabled: bool,
    pub kind: BandKind,
    pub freq_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub enabled: bool,
    pub bands: [EqBand; EQ_BANDS],
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Deesser {
    pub enabled: bool,
    pub freq_hz: f32,
    /// Sibilance level relative to the whole signal above which it acts.
    /// Relative, so it does not depend on how loud the user speaks.
    pub threshold_db: f32,
    /// Maximum attenuation (positive dB).
    pub range_db: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Compressor {
    pub enabled: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limiter {
    pub enabled: bool,
    pub ceiling_db: f32,
    pub release_ms: f32,
}

impl Default for ChainParams {
    /// The out-of-the-box sound: conservative clean-up that suits any voice.
    fn default() -> Self {
        Self {
            input_gain_db: 0.0,
            highpass: Highpass::default(),
            denoise: Denoise::default(),
            gate: Gate::default(),
            eq: Eq::default(),
            deesser: Deesser::default(),
            compressor: Compressor::default(),
            limiter: Limiter::default(),
            output_gain_db: 0.0,
        }
    }
}

impl ChainParams {
    /// A chain that leaves the signal alone.
    pub fn flat() -> Self {
        let mut p = Self::default();
        p.highpass.enabled = false;
        p.denoise.enabled = false;
        p.gate.enabled = false;
        p.eq.enabled = false;
        p.deesser.enabled = false;
        p.compressor.enabled = false;
        p.limiter.enabled = false;
        p
    }

    /// Everything except the input trim, which makes up for how quiet a
    /// microphone is. Presets neither change it nor are told apart by it.
    pub fn without_trim(self) -> Self {
        Self {
            input_gain_db: 0.0,
            ..self
        }
    }

    /// This sound on a microphone that needs `trim` dB.
    pub fn with_trim(self, trim: f32) -> Self {
        Self {
            input_gain_db: trim,
            ..self
        }
    }

    /// Clamp every value to a range the DSP is stable in. Non-finite values
    /// fall back to the default. Applied to everything that comes from a
    /// config file or from the IPC socket.
    pub fn sanitized(mut self) -> Self {
        fn c(v: &mut f32, lo: f32, hi: f32, default: f32) {
            *v = if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                default
            };
        }
        let d = Self::default();
        c(&mut self.input_gain_db, -24.0, 24.0, 0.0);
        c(&mut self.output_gain_db, -24.0, 24.0, 0.0);
        c(&mut self.highpass.freq_hz, 20.0, 400.0, d.highpass.freq_hz);
        c(&mut self.denoise.strength, 0.0, 1.0, d.denoise.strength);

        let g = &mut self.gate;
        c(&mut g.threshold_db, -90.0, 0.0, d.gate.threshold_db);
        c(&mut g.range_db, 0.0, 90.0, d.gate.range_db);
        c(&mut g.attack_ms, 0.1, 100.0, d.gate.attack_ms);
        c(&mut g.hold_ms, 0.0, 2000.0, d.gate.hold_ms);
        c(&mut g.release_ms, 5.0, 2000.0, d.gate.release_ms);

        for (b, db) in self.eq.bands.iter_mut().zip(d.eq.bands) {
            c(&mut b.freq_hz, FREQ_MIN, FREQ_MAX, db.freq_hz);
            c(&mut b.gain_db, -EQ_GAIN_RANGE, EQ_GAIN_RANGE, 0.0);
            c(&mut b.q, 0.1, 12.0, db.q);
        }

        let s = &mut self.deesser;
        c(&mut s.freq_hz, 2000.0, 12_000.0, d.deesser.freq_hz);
        c(&mut s.threshold_db, -40.0, 0.0, d.deesser.threshold_db);
        c(&mut s.range_db, 0.0, 24.0, d.deesser.range_db);

        let k = &mut self.compressor;
        c(&mut k.threshold_db, -60.0, 0.0, d.compressor.threshold_db);
        c(&mut k.ratio, 1.0, 20.0, d.compressor.ratio);
        c(&mut k.knee_db, 0.0, 24.0, d.compressor.knee_db);
        c(&mut k.attack_ms, 0.1, 200.0, d.compressor.attack_ms);
        c(&mut k.release_ms, 5.0, 2000.0, d.compressor.release_ms);
        c(&mut k.makeup_db, 0.0, 30.0, d.compressor.makeup_db);

        let l = &mut self.limiter;
        c(&mut l.ceiling_db, -24.0, 0.0, d.limiter.ceiling_db);
        c(&mut l.release_ms, 5.0, 1000.0, d.limiter.release_ms);
        self
    }
}

impl Default for Highpass {
    fn default() -> Self {
        Self {
            enabled: true,
            freq_hz: 80.0,
        }
    }
}

impl Default for Denoise {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: DenoiseEngine::Rnnoise,
            strength: 0.9,
        }
    }
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -45.0,
            range_db: 24.0,
            attack_ms: 3.0,
            hold_ms: 180.0,
            release_ms: 180.0,
        }
    }
}

impl Default for Eq {
    /// Eight useful voice bands, all flat.
    fn default() -> Self {
        let b = |kind, freq_hz, q| EqBand {
            enabled: true,
            kind,
            freq_hz,
            gain_db: 0.0,
            q,
        };
        Self {
            enabled: true,
            bands: [
                b(BandKind::LowShelf, 100.0, 0.71),
                b(BandKind::Bell, 200.0, 1.0),
                b(BandKind::Bell, 400.0, 1.0),
                b(BandKind::Bell, 900.0, 1.0),
                b(BandKind::Bell, 2000.0, 1.0),
                b(BandKind::Bell, 4000.0, 1.0),
                b(BandKind::Bell, 7500.0, 1.2),
                b(BandKind::HighShelf, 11_000.0, 0.71),
            ],
        }
    }
}

impl Default for Deesser {
    fn default() -> Self {
        Self {
            enabled: false,
            freq_hz: 6000.0,
            threshold_db: -9.0,
            range_db: 8.0,
        }
    }
}

impl Default for Compressor {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -22.0,
            ratio: 2.5,
            knee_db: 8.0,
            attack_ms: 8.0,
            release_ms: 140.0,
            makeup_db: 3.0,
        }
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 80.0,
        }
    }
}

pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Linear amplitude to dBFS, floored at -120 dB.
pub fn lin_to_db(lin: f32) -> f32 {
    20.0 * lin.max(1e-6).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clamps_and_replaces_non_finite() {
        let mut p = ChainParams::default();
        p.eq.bands[2].freq_hz = f32::NAN;
        p.eq.bands[3].gain_db = 400.0;
        p.compressor.ratio = 0.0;
        p.limiter.ceiling_db = f32::INFINITY;
        let s = p.sanitized();
        assert_eq!(s.eq.bands[2].freq_hz, 400.0);
        assert_eq!(s.eq.bands[3].gain_db, EQ_GAIN_RANGE);
        assert_eq!(s.compressor.ratio, 1.0);
        assert_eq!(s.limiter.ceiling_db, -1.0);
    }

    #[test]
    fn defaults_survive_sanitizing() {
        assert_eq!(ChainParams::default().sanitized(), ChainParams::default());
    }

    #[test]
    fn partial_json_uses_defaults() {
        let p: ChainParams = serde_json::from_str(r#"{"highpass":{"freq_hz":120}}"#).unwrap();
        assert_eq!(p.highpass.freq_hz, 120.0);
        assert!(p.highpass.enabled);
        assert_eq!(p.eq, Eq::default());
    }
}

//! What the UI needs to see, gathered by the audio thread.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Meters {
    /// Signal as it leaves the microphone (after input trim).
    pub in_peak_db: f32,
    pub in_rms_db: f32,
    /// Signal as applications receive it.
    pub out_peak_db: f32,
    pub out_rms_db: f32,
    /// Gains in dB, zero or negative.
    pub gate_db: f32,
    pub gate_open: bool,
    pub deess_db: f32,
    pub comp_db: f32,
    pub limit_db: f32,
    /// Voice probability, 0..1, when the denoiser provides one.
    pub voice: f32,
    /// The converter itself is clipping: only less hardware gain helps.
    pub clipping: bool,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            in_peak_db: -120.0,
            in_rms_db: -120.0,
            out_peak_db: -120.0,
            out_rms_db: -120.0,
            gate_db: 0.0,
            gate_open: true,
            deess_db: 0.0,
            comp_db: 0.0,
            limit_db: 0.0,
            voice: 0.0,
            clipping: false,
        }
    }
}

/// Accumulates between two reads by the UI.
#[derive(Debug, Clone, Copy, Default)]
pub struct LevelAcc {
    peak: f32,
    sum: f64,
    n: u32,
}

impl LevelAcc {
    pub fn add(&mut self, buf: &[f32]) {
        for s in buf {
            self.peak = self.peak.max(s.abs());
            self.sum += (*s as f64) * (*s as f64);
        }
        self.n += buf.len() as u32;
    }

    /// (peak dB, rms dB); resets the accumulator.
    pub fn take(&mut self) -> (f32, f32) {
        let rms = if self.n > 0 {
            (self.sum / self.n as f64).sqrt() as f32
        } else {
            0.0
        };
        let out = (
            crate::params::lin_to_db(self.peak),
            crate::params::lin_to_db(rms),
        );
        *self = Self::default();
        out
    }
}

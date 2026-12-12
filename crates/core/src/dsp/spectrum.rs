//! Log-frequency spectrum for the analyser behind the EQ curve. Runs outside
//! the audio thread.

use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::sync::Arc;

use crate::params::{FREQ_MAX, FREQ_MIN, SAMPLE_RATE};

const FFT: usize = 4096;
pub const BINS: usize = 120;
/// Compensates the ~4.5 dB/oct fall of natural sound so speech looks level.
const TILT_DB_PER_OCT: f32 = 3.0;

pub struct Spectrum {
    plan: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    ring: Vec<f32>,
    pos: usize,
    time: Vec<f32>,
    freq: Vec<Complex32>,
    scratch: Vec<Complex32>,
    smooth: Vec<f32>,
}

impl Default for Spectrum {
    fn default() -> Self {
        Self::new()
    }
}

impl Spectrum {
    pub fn new() -> Self {
        let plan = RealFftPlanner::<f32>::new().plan_fft_forward(FFT);
        let window: Vec<f32> = (0..FFT)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos())
            .collect();
        Self {
            time: plan.make_input_vec(),
            freq: plan.make_output_vec(),
            scratch: plan.make_scratch_vec(),
            plan,
            window,
            ring: vec![0.0; FFT],
            pos: 0,
            smooth: vec![-120.0; BINS],
        }
    }

    pub fn push(&mut self, samples: impl IntoIterator<Item = f32>) {
        for s in samples {
            self.ring[self.pos] = s;
            self.pos = (self.pos + 1) % FFT;
        }
    }

    /// Centre frequency of each output bin.
    pub fn frequencies() -> Vec<f32> {
        (0..BINS)
            .map(|i| FREQ_MIN * (FREQ_MAX / FREQ_MIN).powf(i as f32 / (BINS - 1) as f32))
            .collect()
    }

    /// Smoothed levels in dB, one per entry of [`Self::frequencies`].
    pub fn compute(&mut self) -> &[f32] {
        for i in 0..FFT {
            self.time[i] = self.ring[(self.pos + i) % FFT] * self.window[i];
        }
        self.plan
            .process_with_scratch(&mut self.time, &mut self.freq, &mut self.scratch)
            .expect("buffers come from the plan");

        let hz = SAMPLE_RATE / FFT as f32;
        let half_step = (FREQ_MAX / FREQ_MIN).powf(0.5 / (BINS - 1) as f32);
        for (i, f) in Self::frequencies().into_iter().enumerate() {
            let (lo, hi) = (f / half_step / hz, f * half_step / hz);
            let mag = if hi - lo < 1.0 {
                // Narrower than an FFT bin: interpolate.
                let x = (f / hz).min((FFT / 2 - 1) as f32);
                let (k, frac) = (x as usize, x.fract());
                self.freq[k].norm() * (1.0 - frac) + self.freq[k + 1].norm() * frac
            } else {
                let (a, b) = (lo as usize, (hi.ceil() as usize).min(FFT / 2));
                self.freq[a..=b].iter().fold(0.0f32, |m, c| m.max(c.norm()))
            };
            // Hann window: a full-scale sine peaks at N/4.
            let db = 20.0 * (mag * 4.0 / FFT as f32).max(1e-6).log10()
                + TILT_DB_PER_OCT * (f / 1000.0).log2();
            let c = if db > self.smooth[i] { 0.35 } else { 0.82 };
            self.smooth[i] = (db + (self.smooth[i] - db) * c).max(-120.0);
        }
        &self.smooth
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::sine;

    #[test]
    fn a_tone_peaks_at_its_own_bin_with_the_right_level() {
        let mut s = Spectrum::new();
        s.push(sine(1000.0, 0.5, FFT * 2));
        let mut out = Vec::new();
        for _ in 0..40 {
            out = s.compute().to_vec();
        }
        let (i, db) = out
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let f = Spectrum::frequencies()[i];
        assert!((f / 1000.0 - 1.0).abs() < 0.07, "{f}");
        assert!((db + 6.0).abs() < 2.0, "{db}");
    }
}

//! Trapezoidal state-variable filter (Andrew Simper, Cytomic).
//!
//! Chosen over direct-form biquads because it stays stable and click-free when
//! its coefficients move while audio is running, which is exactly what happens
//! when someone drags an EQ point.

use crate::params::{BandKind, SAMPLE_RATE};
use std::f32::consts::PI;

#[derive(Debug, Clone, Copy)]
pub struct Coefs {
    g: f32,
    k: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    m0: f32,
    m1: f32,
    m2: f32,
}

impl Coefs {
    pub fn new(kind: BandKind, freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let freq = freq_hz.clamp(10.0, SAMPLE_RATE * 0.49);
        let q = q.max(0.05);
        let w = (PI * freq / SAMPLE_RATE).tan();
        let a = 10f32.powf(gain_db / 40.0);
        let (g, k, m0, m1, m2) = match kind {
            BandKind::LowPass => (w, 1.0 / q, 0.0, 0.0, 1.0),
            BandKind::HighPass => (w, 1.0 / q, 1.0, -1.0 / q, -1.0),
            BandKind::Notch => (w, 1.0 / q, 1.0, -1.0 / q, 0.0),
            BandKind::Bell => {
                let k = 1.0 / (q * a);
                (w, k, 1.0, k * (a * a - 1.0), 0.0)
            }
            BandKind::LowShelf => {
                let k = 1.0 / q;
                (w / a.sqrt(), k, 1.0, k * (a - 1.0), a * a - 1.0)
            }
            BandKind::HighShelf => {
                let k = 1.0 / q;
                (w * a.sqrt(), k, a * a, k * (1.0 - a) * a, 1.0 - a * a)
            }
        };
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self {
            g,
            k,
            a1,
            a2,
            a3,
            m0,
            m1,
            m2,
        }
    }

    /// Magnitude of the frequency response at `freq_hz`, in dB.
    pub fn response_db(&self, freq_hz: f32) -> f32 {
        // Evaluate the analog prototype at s = j·Ω with Ω = tan(πf/fs)/g.
        let o = (PI * (freq_hz.min(SAMPLE_RATE * 0.4999)) / SAMPLE_RATE).tan() / self.g;
        let (dr, di) = (1.0 - o * o, self.k * o);
        let d2 = (dr * dr + di * di).max(1e-30);
        // band = jΩ/D, low = 1/D
        let (br, bi) = (o * di / d2, o * dr / d2);
        let (lr, li) = (dr / d2, -di / d2);
        let re = self.m0 + self.m1 * br + self.m2 * lr;
        let im = self.m1 * bi + self.m2 * li;
        10.0 * (re * re + im * im).max(1e-12).log10()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Svf {
    ic1: f32,
    ic2: f32,
}

impl Svf {
    #[inline]
    pub fn tick(&mut self, c: &Coefs, v0: f32) -> f32 {
        let v3 = v0 - self.ic2;
        let v1 = c.a1 * self.ic1 + c.a2 * v3;
        let v2 = self.ic2 + c.a2 * self.ic1 + c.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        c.m0 * v0 + c.m1 * v1 + c.m2 * v2
    }

    /// Flush values on their way to becoming denormals (a hardware-muted mic
    /// sends pure digital silence).
    pub fn flush(&mut self) {
        if self.ic1.abs() < 1e-15 {
            self.ic1 = 0.0;
        }
        if self.ic2.abs() < 1e-15 {
            self.ic2 = 0.0;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::{rms_db, sine};

    /// Run a sine through the filter and compare with the analytic response.
    fn measured(c: &Coefs, f: f32) -> f32 {
        let x = sine(f, 0.25, 48_000);
        let mut s = Svf::default();
        let y: Vec<f32> = x.iter().map(|&v| s.tick(c, v)).collect();
        rms_db(&y[24_000..]) - rms_db(&x[24_000..])
    }

    #[test]
    fn response_matches_the_signal_path_for_every_kind() {
        for kind in BandKind::ALL {
            let c = Coefs::new(kind, 1500.0, 7.0, 1.3);
            for f in [60.0, 400.0, 1000.0, 1800.0, 5000.0, 14_000.0] {
                let (m, r) = (measured(&c, f), c.response_db(f));
                assert!(
                    (m - r).abs() < 0.1,
                    "{kind:?} at {f} Hz: measured {m}, analytic {r}"
                );
            }
        }
    }

    #[test]
    fn landmark_gains() {
        assert!(
            (Coefs::new(BandKind::Bell, 1000.0, 6.0, 1.0).response_db(1000.0) - 6.0).abs() < 0.01
        );
        assert!(
            (Coefs::new(BandKind::LowShelf, 200.0, -9.0, 0.71).response_db(20.0) + 9.0).abs() < 0.1
        );
        assert!(
            (Coefs::new(BandKind::HighShelf, 4000.0, 5.0, 0.71).response_db(20_000.0) - 5.0).abs()
                < 0.1
        );
        assert!(
            (Coefs::new(
                BandKind::HighPass,
                80.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2
            )
            .response_db(80.0)
                + 3.01)
                .abs()
                < 0.05
        );
        assert!(Coefs::new(BandKind::Notch, 1000.0, 0.0, 2.0).response_db(1000.0) < -60.0);
    }
}

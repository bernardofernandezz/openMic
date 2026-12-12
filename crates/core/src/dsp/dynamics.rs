//! Noise gate, de-esser and compressor. Each reports its gain in dB so the UI
//! can show what it is doing.

use super::svf::{Coefs, Svf};
use super::{Ramp, time_coef};
use crate::params::{self, BandKind, db_to_lin};

const XFADE_MS: f32 = 12.0;

#[inline]
fn fast_db(lin: f32) -> f32 {
    20.0 * (lin + 1e-9).log10()
}

// ---------------------------------------------------------------- gate

pub struct NoiseGate {
    p: params::Gate,
    on: Ramp,
    env: f32,
    env_rel: f32,
    hold_left: u32,
    open: bool,
    gain_db: f32,
    attack: f32,
    release: f32,
}

/// The gate closes this far below the opening threshold, to avoid chatter.
const HYSTERESIS_DB: f32 = 6.0;

impl NoiseGate {
    pub fn new(p: &params::Gate) -> Self {
        let mut g = Self {
            p: *p,
            on: Ramp::new(p.enabled as u8 as f32),
            env: 0.0,
            env_rel: time_coef(12.0),
            hold_left: 0,
            open: false,
            gain_db: -p.range_db,
            attack: 0.0,
            release: 0.0,
        };
        g.set(p);
        g
    }

    pub fn set(&mut self, p: &params::Gate) {
        self.p = *p;
        self.on.set(p.enabled as u8 as f32, XFADE_MS);
        self.attack = time_coef(p.attack_ms / 3.0);
        self.release = time_coef(p.release_ms / 3.0);
    }

    /// Returns (gain in dB, open?).
    pub fn process(&mut self, buf: &mut [f32]) -> (f32, bool) {
        if self.on.is_off() {
            return (0.0, true);
        }
        let open_at = db_to_lin(self.p.threshold_db);
        let close_at = db_to_lin(self.p.threshold_db - HYSTERESIS_DB);
        let hold = (self.p.hold_ms * 0.001 * params::SAMPLE_RATE) as u32;
        let floor = -self.p.range_db;
        for s in buf.iter_mut() {
            let a = s.abs();
            self.env = if a > self.env {
                a
            } else {
                a + (self.env - a) * self.env_rel
            };
            if self.env >= open_at {
                self.open = true;
                self.hold_left = hold;
            } else if self.env < close_at && self.open {
                if self.hold_left > 0 {
                    self.hold_left -= 1;
                } else {
                    self.open = false;
                }
            }
            let (target, c) = if self.open {
                (0.0, self.attack)
            } else {
                (floor, self.release)
            };
            self.gain_db = target + (self.gain_db - target) * c;
            let g = db_to_lin(self.gain_db);
            *s *= 1.0 + (g - 1.0) * self.on.tick();
        }
        (self.gain_db * self.on.value(), self.open)
    }
}

// ------------------------------------------------------------ de-esser

/// The shelf follows the detector this often, in samples.
const DEESS_BLOCK: u32 = 16;

pub struct Deess {
    p: params::Deesser,
    on: Ramp,
    detect: Svf,
    detect_coefs: Coefs,
    shelf: Svf,
    shelf_coefs: Coefs,
    env_s: f32,
    env_full: f32,
    attack: f32,
    release: f32,
    average: f32,
    gain_db: f32,
    tick: u32,
}

impl Deess {
    pub fn new(p: &params::Deesser) -> Self {
        Self {
            p: *p,
            on: Ramp::new(p.enabled as u8 as f32),
            detect: Svf::default(),
            detect_coefs: Coefs::new(BandKind::HighPass, p.freq_hz, 0.0, 0.707),
            shelf: Svf::default(),
            shelf_coefs: Coefs::new(BandKind::HighShelf, p.freq_hz, 0.0, 0.707),
            env_s: 0.0,
            env_full: 0.0,
            attack: time_coef(1.0),
            release: time_coef(40.0),
            average: time_coef(15.0),
            gain_db: 0.0,
            tick: 0,
        }
    }

    pub fn set(&mut self, p: &params::Deesser) {
        if p.freq_hz != self.p.freq_hz {
            self.detect_coefs = Coefs::new(BandKind::HighPass, p.freq_hz, 0.0, 0.707);
        }
        self.p = *p;
        self.on.set(p.enabled as u8 as f32, XFADE_MS);
    }

    /// Returns the current gain of the sibilance range in dB.
    pub fn process(&mut self, buf: &mut [f32]) -> f32 {
        if self.on.is_off() {
            return 0.0;
        }
        for s in buf.iter_mut() {
            let high = self.detect.tick(&self.detect_coefs, *s);
            self.env_s = high * high + (self.env_s - high * high) * self.average;
            self.env_full = *s * *s + (self.env_full - *s * *s) * self.average;
            // Compare powers; ignore anything that is basically room noise.
            let ratio_db = 0.5 * (fast_db(self.env_s) - fast_db(self.env_full));
            let over = if self.env_full > 1e-7 {
                ratio_db - self.p.threshold_db
            } else {
                0.0
            };
            let target = -(over.max(0.0) * 2.0).min(self.p.range_db);
            let c = if target < self.gain_db {
                self.attack
            } else {
                self.release
            };
            self.gain_db = target + (self.gain_db - target) * c;
            if self.tick == 0 {
                self.shelf_coefs = Coefs::new(
                    BandKind::HighShelf,
                    self.p.freq_hz * 0.8,
                    self.gain_db,
                    0.707,
                );
            }
            self.tick = (self.tick + 1) % DEESS_BLOCK;
            let wet = self.shelf.tick(&self.shelf_coefs, *s);
            *s += (wet - *s) * self.on.tick();
        }
        self.detect.flush();
        self.shelf.flush();
        self.gain_db * self.on.value()
    }
}

// ---------------------------------------------------------- compressor

pub struct Comp {
    p: params::Compressor,
    on: Ramp,
    makeup: f32,
    power: f32,
    gr_db: f32,
    attack: f32,
    release: f32,
    rms: f32,
    glide: f32,
}

impl Comp {
    pub fn new(p: &params::Compressor) -> Self {
        let mut c = Self {
            p: *p,
            on: Ramp::new(p.enabled as u8 as f32),
            makeup: p.makeup_db,
            power: 0.0,
            gr_db: 0.0,
            attack: 0.0,
            release: 0.0,
            rms: time_coef(5.0),
            glide: time_coef(10.0),
        };
        c.set(p);
        c
    }

    pub fn set(&mut self, p: &params::Compressor) {
        self.p = *p;
        self.on.set(p.enabled as u8 as f32, XFADE_MS);
        self.attack = time_coef(p.attack_ms);
        self.release = time_coef(p.release_ms);
    }

    /// Returns the gain reduction in dB (zero or negative, without make-up).
    pub fn process(&mut self, buf: &mut [f32]) -> f32 {
        if self.on.is_off() {
            return 0.0;
        }
        for s in buf.iter_mut() {
            let x2 = *s * *s;
            self.power = x2 + (self.power - x2) * self.rms;
            // +3 dB so a sine reads its peak level, like the meters do.
            let level = 10.0 * (2.0 * self.power + 1e-12).log10();
            let target = -reduction_db(&self.p, level);
            let c = if target < self.gr_db {
                self.attack
            } else {
                self.release
            };
            self.gr_db = target + (self.gr_db - target) * c;
            self.makeup = self.p.makeup_db + (self.makeup - self.p.makeup_db) * self.glide;
            let g = db_to_lin(self.gr_db + self.makeup);
            *s *= 1.0 + (g - 1.0) * self.on.tick();
        }
        self.gr_db * self.on.value()
    }
}

/// Static curve: how many dB to take off at a given input level.
pub fn reduction_db(p: &params::Compressor, level_db: f32) -> f32 {
    let slope = 1.0 - 1.0 / p.ratio;
    let over = level_db - p.threshold_db;
    let half = p.knee_db * 0.5;
    if over <= -half {
        0.0
    } else if over < half {
        slope * (over + half).powi(2) / (2.0 * p.knee_db)
    } else {
        slope * over
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::*;

    #[test]
    fn gate_attenuates_noise_and_passes_speech_level() {
        let p = params::Gate {
            enabled: true,
            threshold_db: -40.0,
            range_db: 30.0,
            ..Default::default()
        };
        let mut g = NoiseGate::new(&p);
        let x = noise(db_to_lin(-55.0), 96_000);
        let mut y = x.clone();
        g.process(&mut y);
        let cut = rms_db(&y[48_000..]) - rms_db(&x[48_000..]);
        assert!((cut + 30.0).abs() < 0.5, "cut {cut}");

        let x = sine(200.0, 0.2, 48_000);
        let mut y = x.clone();
        assert!(g.process(&mut y).1);
        assert!((rms_db(&y[4800..]) - rms_db(&x[4800..])).abs() < 0.1);
    }

    #[test]
    fn gate_holds_then_closes() {
        let p = params::Gate {
            enabled: true,
            threshold_db: -40.0,
            hold_ms: 200.0,
            ..Default::default()
        };
        let mut g = NoiseGate::new(&p);
        g.process(&mut sine(200.0, 0.2, 9600));
        assert!(g.process(&mut vec![0.0; 7200]).1, "still held after 150 ms");
        assert!(!g.process(&mut vec![0.0; 9600]).1, "closed after 350 ms");
    }

    #[test]
    fn compressor_follows_its_static_curve() {
        let p = params::Compressor {
            enabled: true,
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 0.0,
            makeup_db: 0.0,
            ..Default::default()
        };
        let mut c = Comp::new(&p);
        let mut y = sine(1000.0, db_to_lin(-8.0), 96_000);
        let gr = c.process(&mut y);
        assert!(
            (gr + 9.0).abs() < 0.3,
            "12 dB over at 4:1 is 9 dB off, got {gr}"
        );
        assert_eq!(reduction_db(&p, -30.0), 0.0);
    }

    #[test]
    fn compressor_knee_is_continuous() {
        let p = params::Compressor {
            threshold_db: -20.0,
            ratio: 3.0,
            knee_db: 10.0,
            ..Default::default()
        };
        let mut last = reduction_db(&p, -60.0);
        for i in 0..600 {
            let r = reduction_db(&p, -60.0 + i as f32 * 0.1);
            assert!(r >= last - 1e-5 && r - last < 0.08);
            last = r;
        }
    }

    #[test]
    fn deesser_only_touches_sibilance() {
        let p = params::Deesser {
            enabled: true,
            ..Default::default()
        };
        let mut d = Deess::new(&p);
        let x = sine(300.0, 0.3, 48_000);
        let mut y = x.clone();
        d.process(&mut y);
        assert!(
            (rms_db(&y[9600..]) - rms_db(&x[9600..])).abs() < 0.1,
            "vowel untouched"
        );

        let x = sine(8000.0, 0.1, 48_000);
        let mut y = x.clone();
        let gr = d.process(&mut y);
        assert!((gr + 8.0).abs() < 0.3, "full range used, got {gr}");
        assert!(rms_db(&y[9600..]) - rms_db(&x[9600..]) < -5.0);
    }

    #[test]
    fn disabled_stages_are_bit_transparent() {
        let x = noise(0.4, 4800);
        let mut y = x.clone();
        NoiseGate::new(&params::Gate {
            enabled: false,
            ..Default::default()
        })
        .process(&mut y);
        Deess::new(&params::Deesser {
            enabled: false,
            ..Default::default()
        })
        .process(&mut y);
        Comp::new(&params::Compressor {
            enabled: false,
            ..Default::default()
        })
        .process(&mut y);
        assert_eq!(x, y);
    }
}

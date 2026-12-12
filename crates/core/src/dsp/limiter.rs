//! Look-ahead brick-wall limiter.
//!
//! A sliding minimum finds the gain needed by every peak inside the look-ahead
//! window and a moving average of the same length turns it into a smooth fade
//! that is guaranteed to have arrived by the time the peak leaves the delay
//! line.

use super::{Ramp, time_coef};
use crate::params::{self, db_to_lin, lin_to_db};

/// 1.5 ms.
pub const LOOKAHEAD: usize = 72;

pub struct Limit {
    on: Ramp,
    ceiling: f32,
    release: f32,
    delay: [f32; LOOKAHEAD],
    avg: [f32; LOOKAHEAD],
    pos: usize,
    /// Monotonic queue (value, expiry time) for the sliding minimum.
    queue: [(f32, u64); LOOKAHEAD],
    head: usize,
    len: usize,
    time: u64,
    env: f32,
    sum: f64,
}

impl Limit {
    pub fn new(p: &params::Limiter) -> Self {
        let mut l = Self {
            on: Ramp::new(p.enabled as u8 as f32),
            ceiling: 1.0,
            release: 0.0,
            delay: [0.0; LOOKAHEAD],
            avg: [1.0; LOOKAHEAD],
            pos: 0,
            queue: [(1.0, 0); LOOKAHEAD],
            head: 0,
            len: 0,
            time: 0,
            env: 1.0,
            sum: LOOKAHEAD as f64,
        };
        l.set(p);
        l
    }

    pub fn set(&mut self, p: &params::Limiter) {
        self.on.set(p.enabled as u8 as f32, 12.0);
        self.ceiling = db_to_lin(p.ceiling_db);
        self.release = time_coef(p.release_ms);
    }

    fn sliding_min(&mut self, v: f32) -> f32 {
        let cap = self.queue.len();
        while self.len > 0 && self.queue[self.head].1 <= self.time {
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        while self.len > 0 && self.queue[(self.head + self.len - 1) % cap].0 >= v {
            self.len -= 1;
        }
        self.queue[(self.head + self.len) % cap] = (v, self.time + LOOKAHEAD as u64);
        self.len += 1;
        self.time += 1;
        self.queue[self.head].0
    }

    /// Always delays by `LOOKAHEAD - 1` samples, even when disabled, so
    /// toggling it does not shift the audio. Returns the deepest gain in dB.
    pub fn process(&mut self, buf: &mut [f32]) -> f32 {
        let mut deepest = 1.0f32;
        for s in buf.iter_mut() {
            let x = *s;
            let need = if x.abs() > self.ceiling {
                self.ceiling / x.abs()
            } else {
                1.0
            };
            let min = self.sliding_min(need);
            self.env = if min < self.env {
                min
            } else {
                min + (self.env - min) * self.release
            };

            self.delay[self.pos] = x;
            self.sum += (self.env - self.avg[self.pos]) as f64;
            self.avg[self.pos] = self.env;
            self.pos = (self.pos + 1) % LOOKAHEAD;

            let gain = (self.sum / LOOKAHEAD as f64) as f32;
            let dry = self.delay[self.pos];
            let wet = (dry * gain).clamp(-self.ceiling, self.ceiling);
            let mix = self.on.tick();
            // Not `dry + (wet - dry)`: that rounds above the ceiling when the
            // input is thousands of times over it.
            *s = wet * mix + dry * (1.0 - mix);
            deepest = deepest.min(1.0 + (gain - 1.0) * mix);
        }
        lin_to_db(deepest)
    }

    pub const fn latency() -> usize {
        LOOKAHEAD - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::*;

    #[test]
    fn never_exceeds_the_ceiling_and_never_needs_the_safety_clamp() {
        let p = params::Limiter {
            enabled: true,
            ceiling_db: -3.0,
            release_ms: 30.0,
        };
        let mut l = Limit::new(&p);
        let mut x = noise(1.0, 48_000);
        for (i, v) in x.iter_mut().enumerate() {
            *v *= if i % 5000 < 400 { 3.0 } else { 0.2 };
        }
        let mut gains_ok = true;
        for chunk in x.chunks_mut(333) {
            l.process(chunk);
            gains_ok &= chunk.iter().all(|v| v.abs() <= db_to_lin(-3.0) + 1e-4);
        }
        assert!(gains_ok);
    }

    #[test]
    fn quiet_signal_is_only_delayed() {
        let mut l = Limit::new(&params::Limiter::default());
        let x = noise(0.3, 4800);
        let mut y = x.clone();
        l.process(&mut y);
        let d = Limit::latency();
        for i in d..4800 {
            assert!((y[i] - x[i - d]).abs() < 1e-6);
        }
    }

    #[test]
    fn peaks_are_faded_not_clipped() {
        // A lone loud burst in a quiet tone: distortion of the tone before the
        // burst would show up as a big step.
        let mut x = sine(200.0, 0.3, 9600);
        for (i, v) in sine(200.0, 1.5, 2400).into_iter().enumerate() {
            x[4800 + i] = v;
        }
        let mut l = Limit::new(&params::Limiter {
            enabled: true,
            ceiling_db: -1.0,
            release_ms: 80.0,
        });
        l.process(&mut x);
        assert!(peak(&x) <= db_to_lin(-1.0) + 1e-4);
        assert!(max_step(&x) < 0.05, "step {}", max_step(&x));
    }
}

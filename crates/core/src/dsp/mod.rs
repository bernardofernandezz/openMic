//! Real-time voice processing. Nothing in `process` paths allocates or locks.

pub mod chain;
pub mod denoise;
pub mod dynamics;
pub mod eq;
pub mod limiter;
pub mod meter;
pub mod spectrum;
pub mod svf;

#[cfg(test)]
pub(crate) mod testutil;

/// Per-sample coefficient of a one-pole smoother with time constant `ms`.
pub fn time_coef(ms: f32) -> f32 {
    (-1.0 / (ms.max(0.01) * 0.001 * crate::params::SAMPLE_RATE)).exp()
}

/// Linear ramp towards a target, used for gains and bypass crossfades.
#[derive(Debug, Clone, Copy)]
pub struct Ramp {
    value: f32,
    target: f32,
    step: f32,
}

impl Ramp {
    pub fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            step: 0.0,
        }
    }

    pub fn set(&mut self, target: f32, ms: f32) {
        if target != self.target {
            self.target = target;
            let samples = (ms * 0.001 * crate::params::SAMPLE_RATE).max(1.0);
            self.step = (target - self.value) / samples;
        }
    }

    #[inline]
    pub fn tick(&mut self) -> f32 {
        if self.value != self.target {
            self.value += self.step;
            if (self.step >= 0.0 && self.value >= self.target)
                || (self.step < 0.0 && self.value <= self.target)
            {
                self.value = self.target;
            }
        }
        self.value
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// True once the ramp rests at zero: the stage can be skipped entirely.
    pub fn is_off(&self) -> bool {
        self.value == 0.0 && self.target == 0.0
    }
}

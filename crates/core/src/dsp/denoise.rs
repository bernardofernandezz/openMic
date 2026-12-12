//! Noise suppression backends behind one interface, plus the re-blocking that
//! lets them run inside arbitrary audio quanta.

use super::Ramp;
use crate::params::DenoiseEngine;

/// Every backend works on 10 ms frames at 48 kHz.
pub const FRAME: usize = 480;
/// Longest backend delay the dry path can be aligned with.
const MAX_DELAY: usize = 4096;

pub trait Backend: Send {
    fn engine(&self) -> DenoiseEngine;
    /// Samples by which `output` lags `input`.
    fn delay(&self) -> usize;
    /// The backend high-passes its input internally (RNNoise does). The dry
    /// signal then gets the same filter, or the two would partly cancel.
    fn highpasses_input(&self) -> bool {
        false
    }
    /// Process one frame; returns the voice probability if the model has one.
    /// Runs on the audio thread: must not allocate, lock or block.
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Option<f32>;
    fn reset(&mut self);
}

/// The biquad RNNoise runs its input through.
#[derive(Default)]
struct RnnoiseHighpass([f32; 2]);

impl RnnoiseHighpass {
    #[inline]
    fn tick(&mut self, x: f32) -> f32 {
        let y = x + self.0[0];
        self.0[0] = self.0[1] + (-2.0 * x + 1.99599 * y);
        self.0[1] = x - 0.99600 * y;
        y
    }
}

/// Feeds a backend 480 samples at a time and blends with a delay-matched dry
/// signal, so partial strength never causes comb filtering.
pub struct DenoiseStage {
    backend: Option<Box<dyn Backend>>,
    input: [f32; FRAME],
    output: [f32; FRAME],
    wet: [f32; FRAME],
    fill: usize,
    dry: [f32; MAX_DELAY],
    dry_pos: usize,
    dry_filter: RnnoiseHighpass,
    strength: Ramp,
    voice: f32,
}

impl Default for DenoiseStage {
    fn default() -> Self {
        Self {
            backend: None,
            input: [0.0; FRAME],
            output: [0.0; FRAME],
            wet: [0.0; FRAME],
            fill: 0,
            dry: [0.0; MAX_DELAY],
            dry_pos: 0,
            dry_filter: RnnoiseHighpass::default(),
            strength: Ramp::new(0.0),
            voice: 0.0,
        }
    }
}

impl DenoiseStage {
    pub fn engine(&self) -> Option<DenoiseEngine> {
        self.backend.as_ref().map(|b| b.engine())
    }

    /// Install another backend (or none). The old one is handed back so the
    /// caller can free it away from the audio thread. Changes the latency, so
    /// the caller mutes the output around it.
    pub fn swap(&mut self, backend: Option<Box<dyn Backend>>) -> Option<Box<dyn Backend>> {
        debug_assert!(backend.as_ref().is_none_or(|b| b.delay() < MAX_DELAY));
        let old = std::mem::replace(&mut self.backend, backend);
        self.clear();
        old
    }

    pub fn set_strength(&mut self, strength: f32) {
        self.strength.set(strength, 30.0);
    }

    pub fn voice(&self) -> f32 {
        self.voice
    }

    pub fn latency(&self) -> usize {
        self.backend.as_ref().map_or(0, |b| FRAME + b.delay())
    }

    pub fn reset(&mut self) {
        if let Some(b) = &mut self.backend {
            b.reset();
        }
        self.clear();
    }

    fn clear(&mut self) {
        self.input.fill(0.0);
        self.output.fill(0.0);
        self.dry.fill(0.0);
        self.dry_filter = RnnoiseHighpass::default();
        self.fill = 0;
        self.voice = 0.0;
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        let Some(backend) = &mut self.backend else {
            return;
        };
        for s in buf.iter_mut() {
            let x = *s;
            *s = self.output[self.fill];
            self.input[self.fill] = x;
            self.fill += 1;
            if self.fill == FRAME {
                self.fill = 0;
                if let Some(v) = backend.process(&self.input, &mut self.wet) {
                    self.voice = v;
                }
                let highpass = backend.highpasses_input();
                let delay = backend.delay().min(MAX_DELAY - 1);
                for i in 0..FRAME {
                    let x = self.input[i];
                    self.dry[self.dry_pos] = if highpass { self.dry_filter.tick(x) } else { x };
                    let dry = self.dry[(self.dry_pos + MAX_DELAY - delay) % MAX_DELAY];
                    self.dry_pos = (self.dry_pos + 1) % MAX_DELAY;
                    self.output[i] = dry + (self.wet[i] - dry) * self.strength.tick();
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// Pure delay, optionally scaled: lets tests check alignment exactly.
    pub struct Delay {
        pub samples: usize,
        pub gain: f32,
        pub line: std::collections::VecDeque<f32>,
    }

    impl Delay {
        pub fn new(samples: usize, gain: f32) -> Self {
            Self {
                samples,
                gain,
                line: std::iter::repeat_n(0.0, samples).collect(),
            }
        }
    }

    impl Backend for Delay {
        fn engine(&self) -> DenoiseEngine {
            DenoiseEngine::Rnnoise
        }
        fn delay(&self) -> usize {
            self.samples
        }
        fn process(&mut self, i: &[f32; FRAME], o: &mut [f32; FRAME]) -> Option<f32> {
            for (i, o) in i.iter().zip(o) {
                self.line.push_back(*i);
                *o = self.line.pop_front().unwrap() * self.gain;
            }
            Some(0.5)
        }
        fn reset(&mut self) {
            self.line.iter_mut().for_each(|v| *v = 0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::noise;

    #[test]
    fn any_block_size_gives_the_same_aligned_blend() {
        let x = noise(0.5, 20_000);
        let mut reference: Option<Vec<f32>> = None;
        for block in [1, 64, 479, 480, 1024, 5000] {
            let mut st = DenoiseStage::default();
            st.swap(Some(Box::new(fake::Delay::new(700, 1.0))));
            st.set_strength(0.5);
            let mut y = x.clone();
            y.chunks_mut(block).for_each(|c| st.process(c));
            let d = st.latency();
            assert_eq!(d, 480 + 700);
            for i in d..x.len() {
                // wet == dry when aligned, whatever the strength
                assert!((y[i] - x[i - d]).abs() < 1e-6, "block {block} sample {i}");
            }
            match &reference {
                Some(r) => assert_eq!(r, &y),
                None => reference = Some(y),
            }
        }
    }
}

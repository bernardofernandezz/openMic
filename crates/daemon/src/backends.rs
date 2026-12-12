//! Noise suppression models.

use openmic_core::dsp::denoise::{Backend, FRAME};
use openmic_core::params::DenoiseEngine;
use std::ffi::{c_float, c_int};
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;

#[repr(C)]
struct RawState {
    _private: [u8; 0],
}

#[repr(C)]
struct RawModel {
    _private: [u8; 0],
}

// Linked by build.rs through pkg-config.
unsafe extern "C" {
    fn rnnoise_get_frame_size() -> c_int;
    fn rnnoise_create(model: *mut RawModel) -> *mut RawState;
    fn rnnoise_init(st: *mut RawState, model: *mut RawModel) -> c_int;
    fn rnnoise_destroy(st: *mut RawState);
    fn rnnoise_process_frame(
        st: *mut RawState,
        out: *mut c_float,
        input: *const c_float,
    ) -> c_float;
}

pub struct Rnnoise {
    state: NonNull<RawState>,
    buf: [f32; FRAME],
    delay: usize,
}

// SAFETY: the C state is one self-contained heap block without thread affinity,
// and `&mut self` on every use rules out concurrent access.
unsafe impl Send for Rnnoise {}

impl Rnnoise {
    pub fn new() -> Option<Self> {
        // SAFETY: a null model selects the built-in weights.
        unsafe {
            if rnnoise_get_frame_size() as usize != FRAME {
                return None;
            }
            let mut s = Self {
                state: NonNull::new(rnnoise_create(null_mut()))?,
                buf: [0.0; FRAME],
                delay: 0,
            };
            static DELAY: OnceLock<usize> = OnceLock::new();
            s.delay = *DELAY.get_or_init(|| s.measure_delay());
            Some(s)
        }
    }

    /// The library gained a frame of look-ahead in 0.2 but does not tell its
    /// version, so find out which delay fits. Takes a few milliseconds.
    fn measure_delay(&mut self) -> usize {
        const FRAMES: usize = 40;
        let mut seed = 0x9e37_79b9_u32;
        let x: Vec<f32> = (0..FRAMES * FRAME)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as f32 / u32::MAX as f32 * 0.4 - 0.2
            })
            .collect();
        let mut y = vec![0.0; x.len()];
        for (i, o) in x
            .as_chunks::<FRAME>()
            .0
            .iter()
            .zip(y.as_chunks_mut::<FRAME>().0)
        {
            self.process(i, o);
        }
        self.reset();
        let match_at = |lag: usize| -> f32 { x.iter().zip(&y[lag..]).map(|(a, b)| a * b).sum() };
        if match_at(2 * FRAME) >= match_at(FRAME) {
            2 * FRAME
        } else {
            FRAME
        }
    }
}

/// RNNoise was trained on 16-bit sample values.
const PCM16: f32 = 32768.0;

impl Backend for Rnnoise {
    fn engine(&self) -> DenoiseEngine {
        DenoiseEngine::Rnnoise
    }

    fn delay(&self) -> usize {
        self.delay
    }

    fn highpasses_input(&self) -> bool {
        true
    }

    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Option<f32> {
        for (b, x) in self.buf.iter_mut().zip(input) {
            *b = x * PCM16;
        }
        // SAFETY: both buffers hold exactly FRAME samples, checked in `new`.
        let voice = unsafe {
            rnnoise_process_frame(self.state.as_ptr(), output.as_mut_ptr(), self.buf.as_ptr())
        };
        for y in output.iter_mut() {
            *y /= PCM16;
        }
        Some(voice)
    }

    fn reset(&mut self) {
        // SAFETY: re-initialising a live state is the documented reset.
        unsafe {
            rnnoise_init(self.state.as_ptr(), null_mut());
        }
    }
}

impl Drop for Rnnoise {
    fn drop(&mut self) {
        // SAFETY: created by rnnoise_create and dropped once.
        unsafe { rnnoise_destroy(self.state.as_ptr()) }
    }
}

#[cfg(feature = "deepfilter")]
mod deep {
    use super::*;
    use df::tract::{DfParams, DfTract, RuntimeParams};
    use ndarray::{ArrayView2, ArrayViewMut2};

    pub struct DeepFilter {
        model: DfTract,
        delay: usize,
    }

    // SAFETY: tract uses `Rc` internally, but every clone lives inside `model`,
    // which is built here, moved as a whole and never shared. No reference
    // count is therefore ever touched by two threads.
    unsafe impl Send for DeepFilter {}

    impl DeepFilter {
        pub fn new() -> anyhow::Result<Self> {
            // 100 dB = no attenuation limit; partial strength is our own mix.
            let runtime = RuntimeParams::default_with_ch(1).with_atten_lim(100.0);
            let model = DfTract::new(DfParams::default(), &runtime)?;
            anyhow::ensure!(
                model.hop_size == FRAME && model.sr == 48_000,
                "unexpected model framing"
            );
            let delay = model.fft_size - model.hop_size + model.lookahead * model.hop_size;
            let mut s = Self { model, delay };
            // The first frames allocate scratch space: get that over with here
            // rather than on the audio thread.
            let mut out = [0.0; FRAME];
            for _ in 0..20 {
                s.process(&[0.0; FRAME], &mut out);
            }
            Ok(s)
        }
    }

    impl Backend for DeepFilter {
        fn engine(&self) -> DenoiseEngine {
            DenoiseEngine::DeepFilter
        }

        fn delay(&self) -> usize {
            self.delay
        }

        fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Option<f32> {
            let (Ok(i), Ok(o)) = (
                ArrayView2::from_shape((1, FRAME), &input[..]),
                ArrayViewMut2::from_shape((1, FRAME), &mut output[..]),
            ) else {
                return None;
            };
            if self.model.process(i, o).is_err() {
                output.fill(0.0);
            }
            None
        }

        /// The recurrent state forgets on its own within a second, and a full
        /// reset would allocate on the audio thread.
        fn reset(&mut self) {}
    }
}

/// Load a model. DeepFilterNet takes a fraction of a second: call this from a
/// worker thread.
pub fn load(engine: DenoiseEngine) -> anyhow::Result<Box<dyn Backend>> {
    match engine {
        DenoiseEngine::Rnnoise => {
            Ok(Box::new(Rnnoise::new().ok_or_else(|| {
                anyhow::anyhow!("rnnoise failed to start")
            })?))
        }
        #[cfg(feature = "deepfilter")]
        DenoiseEngine::DeepFilter => Ok(Box::new(deep::DeepFilter::new()?)),
        #[cfg(not(feature = "deepfilter"))]
        DenoiseEngine::DeepFilter => anyhow::bail!("built without DeepFilterNet"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmic_core::dsp::denoise::DenoiseStage;

    /// Gliding pitch, vowel formants and syllables: enough like a voice for
    /// both models to let it through, and never periodic.
    fn voice(n: usize) -> Vec<f32> {
        use std::f32::consts::TAU;
        let mut phase = 0.0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                let f0 = 130.0 + 35.0 * (t * 0.9 * TAU).sin() + 8.0 * (t * 5.3 * TAU).sin();
                phase = (phase + f0 / 48_000.0).fract();
                let first = 600.0 + 200.0 * (t * 1.7 * TAU).sin();
                let formant = |f: f32, at: f32, width: f32| (-((f - at) / width).powi(2)).exp();
                let tone: f32 = (1..28)
                    .map(|h| {
                        let f = f0 * h as f32;
                        let level = formant(f, first, 250.0)
                            + 0.5 * formant(f, 1500.0, 300.0)
                            + 0.25 * formant(f, 2600.0, 400.0)
                            + 0.02;
                        level * (phase * h as f32 * TAU).sin()
                    })
                    .sum();
                0.1 * tone * (t * 2.0 * TAU).sin().max(0.0).sqrt()
            })
            .collect()
    }

    fn noise(n: usize, amp: f32) -> Vec<f32> {
        let mut s = 99u32;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                amp * (s as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    fn rms_db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32)
            .max(1e-12)
            .log10()
    }

    fn check(engine: DenoiseEngine) {
        let mut stage = DenoiseStage::default();
        stage.swap(Some(load(engine).unwrap()));
        stage.set_strength(1.0);
        let x = noise(48_000 * 4, 0.02);
        let mut y = x.clone();
        stage.process(&mut y);
        let cut = rms_db(&y[96_000..]) - rms_db(&x[96_000..]);
        assert!(cut < -20.0, "{engine:?} removes steady noise, got {cut} dB");
    }

    /// The delay each backend declares must be the real one, otherwise partial
    /// strength turns into a comb filter.
    fn check_delay(engine: DenoiseEngine) {
        let mut b = load(engine).unwrap();
        let x = voice(48_000 * 3);
        let mut y = vec![0.0; x.len()];
        for (i, o) in x
            .as_chunks::<FRAME>()
            .0
            .iter()
            .zip(y.as_chunks_mut::<FRAME>().0)
        {
            b.process(i, o);
        }
        let d = b.delay();
        let at = |lag: usize| -> f32 { (72_000..140_000).map(|i| y[i] * x[i - lag]).sum() };
        let best = (d - 600..d + 600)
            .max_by(|&a, &b| at(a).total_cmp(&at(b)))
            .unwrap();
        assert!(
            best.abs_diff(d) <= 4,
            "{engine:?}: declared {d}, measured {best}"
        );
    }

    #[test]
    fn rnnoise_works_and_declares_its_delay() {
        check(DenoiseEngine::Rnnoise);
        check_delay(DenoiseEngine::Rnnoise);
    }

    #[cfg(feature = "deepfilter")]
    #[test]
    fn deepfilter_works_and_declares_its_delay() {
        check(DenoiseEngine::DeepFilter);
        check_delay(DenoiseEngine::DeepFilter);
    }
}

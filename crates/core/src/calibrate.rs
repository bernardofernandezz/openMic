//! "Ajuste automático": listens to the room, then to the voice, and derives
//! gain, noise suppression, gate, EQ and compression from what it heard.
//!
//! Works on the raw (unprocessed) microphone signal.

use crate::params::{ChainParams, EQ_BANDS, SAMPLE_RATE, db_to_lin, lin_to_db};
use realfft::RealFftPlanner;
use serde::{Deserialize, Serialize};

pub const NOISE_SECONDS: f32 = 3.0;
pub const SPEECH_SECONDS: f32 = 8.0;

/// Where raw speech peaks should land: hot enough to bury converter noise,
/// with room for a laugh.
const TARGET_PEAK_DB: f32 = -12.0;
/// Active speech level handed to applications.
const TARGET_SPEECH_DB: f32 = -19.0;
/// Below this, even with all the gain there is, it is not usable speech.
const MIN_SPEECH_DB: f32 = -50.0;
const FRAME: usize = 2400; // 50 ms

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    pub noise_db: f32,
    pub speech_db: f32,
    pub peak_db: f32,
    pub snr_db: f32,
    /// Hardware gain to set, when the mic has one.
    pub hw_gain_db: Option<f32>,
    pub chain: ChainParams,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationError {
    /// Nothing clearly louder than the background was heard.
    NoSpeech,
    /// Only digital silence: muted, or another device is being spoken to.
    Silent,
    Interrupted,
}

/// Hardware gain state while the recording was made.
#[derive(Debug, Clone, Copy)]
pub struct HwGain {
    pub current_db: f32,
    pub min_db: f32,
    pub max_db: f32,
}

fn frame_levels(x: &[f32]) -> Vec<f32> {
    x.as_chunks::<FRAME>()
        .0
        .iter()
        .map(|f| lin_to_db((f.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt()))
        .collect()
}

fn percentile(v: &mut [f32], p: f32) -> f32 {
    v.sort_by(f32::total_cmp);
    v[((v.len() - 1) as f32 * p) as usize]
}

/// `base` supplies everything calibration has no opinion about (e.g. which
/// denoiser the user prefers).
pub fn analyze(
    noise: &[f32],
    speech: &[f32],
    hw: Option<HwGain>,
    base: &ChainParams,
) -> Result<Calibration, CalibrationError> {
    let mut noise_frames = frame_levels(noise);
    let speech_frames = frame_levels(speech);
    if noise_frames.len() < 10 || speech_frames.len() < 40 {
        return Err(CalibrationError::Interrupted);
    }
    if speech.iter().all(|s| s.abs() < 1e-5) {
        return Err(CalibrationError::Silent);
    }
    // Median: a single cough or click must not count as room noise.
    let noise_db = percentile(&mut noise_frames, 0.5);

    let active: Vec<usize> = (0..speech_frames.len())
        .filter(|&i| speech_frames[i] > noise_db + 9.0)
        .collect();
    if active.len() < 24 {
        return Err(CalibrationError::NoSpeech);
    }
    let power: f32 = active
        .iter()
        .map(|&i| db_to_lin(speech_frames[i]).powi(2))
        .sum();
    let speech_db = lin_to_db((power / active.len() as f32).sqrt());
    let mut mags: Vec<f32> = active
        .iter()
        .flat_map(|&i| &speech[i * FRAME..(i + 1) * FRAME])
        .map(|s| s.abs())
        .collect();
    let peak_db = lin_to_db(percentile(&mut mags, 0.9995));
    let snr_db = speech_db - noise_db;

    // Gain staging: hardware first, digital trim for whatever is left.
    let want = TARGET_PEAK_DB - peak_db;
    let (hw_gain_db, hw_delta) = match hw {
        Some(h) => {
            let g = (h.current_db + want).clamp(h.min_db, h.max_db);
            (Some((g * 2.0).round() / 2.0), g - h.current_db)
        }
        None => (None, 0.0),
    };
    let trim = (want - hw_delta).clamp(-24.0, 18.0);
    let shift = hw_delta + trim;
    let (noise_now, speech_now) = (noise_db + shift, speech_db + shift);
    if speech_now < MIN_SPEECH_DB {
        return Err(CalibrationError::NoSpeech);
    }

    let mut c = *base;
    c.input_gain_db = if trim.abs() < 1.0 {
        0.0
    } else {
        (trim * 2.0).round() / 2.0
    };
    c.highpass.enabled = true;
    c.denoise.enabled = true;
    c.denoise.strength = match snr_db {
        s if s > 45.0 => 0.75,
        s if s > 30.0 => 0.9,
        _ => 1.0,
    };
    // The gate sits after noise suppression, so a third of the way up from the
    // raw noise floor is already clear of anything but voice.
    c.gate.enabled = true;
    c.gate.threshold_db = (noise_now + snr_db * 0.3)
        .min(speech_now - 14.0)
        .max(-70.0)
        .round();
    c.gate.range_db = 18.0;

    c.eq.enabled = true;
    c.eq.bands = ChainParams::default().eq.bands;
    for (b, g) in
        c.eq.bands
            .iter_mut()
            .zip(tone_correction(noise, speech, &active))
    {
        b.gain_db = g;
    }
    c.deesser.enabled = true;

    c.compressor.enabled = true;
    c.compressor.threshold_db = (speech_now - 4.0).clamp(-45.0, -10.0).round();
    c.compressor.ratio = 3.0;
    // The detector reads peak level, 3 dB above RMS.
    let reduced = crate::dsp::dynamics::reduction_db(&c.compressor, speech_now + 3.0);
    c.compressor.makeup_db = (TARGET_SPEECH_DB - (speech_now - reduced))
        .clamp(0.0, 18.0)
        .round();
    c.output_gain_db = 0.0;
    c.limiter.enabled = true;

    Ok(Calibration {
        noise_db,
        speech_db,
        peak_db,
        snr_db,
        hw_gain_db,
        chain: c.sanitized(),
    })
}

/// Long-term average speech spectrum (Byrne et al., 1994), in dB per
/// third-octave, interpolated at the centre of our eight EQ bands.
const LTASS: [f32; EQ_BANDS] = [56.0, 60.2, 62.1, 55.2, 48.7, 45.6, 43.9, 42.6];
const CENTRES: [f32; EQ_BANDS] = [125.0, 200.0, 400.0, 900.0, 2000.0, 4000.0, 7500.0, 11_000.0];

/// Gentle EQ that nudges this voice and microphone towards a balanced speech
/// spectrum: half the difference, at most 4 dB, with a touch of presence.
fn tone_correction(noise: &[f32], speech: &[f32], active: &[usize]) -> [f32; EQ_BANDS] {
    let voice = band_levels(active.iter().map(|&i| &speech[i * FRAME..(i + 1) * FRAME]));
    let room = band_levels(noise.as_chunks::<FRAME>().0.iter().map(|f| &f[..]));
    let mut diff = [None; EQ_BANDS];
    for i in 0..EQ_BANDS {
        let clean = voice[i] - room[i];
        // Boosting a band where the voice drowns in noise only adds noise.
        if clean > 0.0 && voice[i] > room[i] * 4.0 {
            diff[i] = Some(LTASS[i] - 10.0 * clean.log10());
        }
    }
    let known: Vec<f32> = diff.iter().flatten().copied().collect();
    let mean = known.iter().sum::<f32>() / known.len().max(1) as f32;
    const PRESENCE: [f32; EQ_BANDS] = [0.0, 0.0, -0.5, 0.0, 0.5, 1.5, 0.0, 1.0];
    std::array::from_fn(|i| match diff[i] {
        Some(d) => ((((d - mean) * 0.5).clamp(-4.0, 4.0) + PRESENCE[i]) * 2.0).round() / 2.0,
        None => 0.0,
    })
}

/// Mean power in the third-octave around each EQ band.
fn band_levels<'a>(frames: impl Iterator<Item = &'a [f32]>) -> [f32; EQ_BANDS] {
    let plan = RealFftPlanner::<f32>::new().plan_fft_forward(FRAME);
    let mut time = plan.make_input_vec();
    let mut freq = plan.make_output_vec();
    let mut acc = [0.0f32; EQ_BANDS];
    let mut n = 0;
    for f in frames {
        for (i, (t, s)) in time.iter_mut().zip(f).enumerate() {
            *t = s * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FRAME as f32).cos());
        }
        plan.process(&mut time, &mut freq)
            .expect("buffers come from the plan");
        for (a, c) in acc.iter_mut().zip(CENTRES) {
            let hz = SAMPLE_RATE / FRAME as f32;
            let lo = (c / 1.122 / hz).floor() as usize;
            let hi = (c * 1.122 / hz).ceil() as usize;
            let sum = freq[lo..=hi].iter().map(|z| z.norm_sqr()).sum::<f32>();
            // Whole bins cover more than a third-octave at low frequencies.
            *a += sum * (c * (1.122 - 1.0 / 1.122) / hz) / (hi - lo + 1) as f32;
        }
        n += 1;
    }
    acc.map(|a| a / n.max(1) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::*;

    const HW: HwGain = HwGain {
        current_db: 0.0,
        min_db: 0.0,
        max_db: 31.0,
    };

    /// Speech stand-in: syllable-like bursts of a few harmonics.
    fn voice(level: f32, seconds: f32) -> Vec<f32> {
        let n = (seconds * SAMPLE_RATE) as usize;
        let parts = [
            (130.0, 1.0),
            (390.0, 0.9),
            (910.0, 0.5),
            (2080.0, 0.25),
            (4030.0, 0.15),
        ];
        let mut x = vec![0.0; n];
        for (f, a) in parts {
            for (o, s) in x.iter_mut().zip(sine(f, a * level, n)) {
                *o += s;
            }
        }
        for (i, s) in x.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE;
            *s *= if t % 1.5 < 1.0 {
                (t * 25.0).sin().abs()
            } else {
                0.0
            };
        }
        x
    }

    fn mixed(level: f32, room: f32) -> (Vec<f32>, Vec<f32>) {
        let noise_part = noise(room, 48_000 * 3);
        let mut speech = voice(level, 8.0);
        for (s, n) in speech.iter_mut().zip(noise(room, 48_000 * 8)) {
            *s += n;
        }
        (noise_part, speech)
    }

    #[test]
    fn quiet_mic_gets_hardware_gain_first() {
        let (n, s) = mixed(0.01, 0.0003);
        let c = analyze(&n, &s, Some(HW), &ChainParams::default()).unwrap();
        let g = c.hw_gain_db.unwrap();
        assert!(g > 15.0 && g <= 31.0, "{g}");
        assert!((c.peak_db + g + c.chain.input_gain_db - TARGET_PEAK_DB).abs() < 1.5);
        assert!(c.chain.gate.threshold_db > c.noise_db + g);
        assert!(c.chain.gate.threshold_db < c.speech_db + g);
    }

    #[test]
    fn without_hardware_gain_it_uses_the_trim() {
        let (n, s) = mixed(0.05, 0.0003);
        let c = analyze(&n, &s, None, &ChainParams::default()).unwrap();
        assert_eq!(c.hw_gain_db, None);
        assert!(c.chain.input_gain_db > 3.0);
    }

    #[test]
    fn hot_mic_is_turned_down() {
        let (n, s) = mixed(0.35, 0.001);
        let hw = HwGain {
            current_db: 25.0,
            ..HW
        };
        let c = analyze(&n, &s, Some(hw), &ChainParams::default()).unwrap();
        assert!(c.hw_gain_db.unwrap() < 20.0);
    }

    #[test]
    fn refuses_to_guess() {
        let n = noise(0.001, 48_000 * 3);
        let s = noise(0.001, 48_000 * 8);
        let p = ChainParams::default();
        assert_eq!(analyze(&n, &s, None, &p), Err(CalibrationError::NoSpeech));
        assert_eq!(
            analyze(&n, &vec![0.0; 48_000 * 8], None, &p),
            Err(CalibrationError::Silent)
        );
        assert_eq!(
            analyze(&n, &s[..4800], None, &p),
            Err(CalibrationError::Interrupted)
        );
    }

    #[test]
    fn a_hopelessly_quiet_voice_is_an_error_not_a_crash() {
        let p = ChainParams::default();
        for level in [3e-5, 1e-4, 3e-4, 1e-3] {
            let (n, s) = mixed(level, level * 0.01);
            match analyze(&n, &s, None, &p) {
                Ok(c) => assert!(c.chain.gate.threshold_db < c.speech_db + c.chain.input_gain_db),
                Err(e) => assert_eq!(e, CalibrationError::NoSpeech),
            }
        }
    }

    #[test]
    fn eq_corrections_stay_gentle() {
        let (n, s) = mixed(0.1, 0.0003);
        let c = analyze(&n, &s, Some(HW), &ChainParams::default()).unwrap();
        assert!(c.chain.eq.bands.iter().all(|b| b.gain_db.abs() <= 5.5));
    }
}

//! High-pass plus eight-band parametric EQ with smoothed coefficients.

use super::Ramp;
use super::svf::{Coefs, Svf};
use crate::params::{BandKind, ChainParams, EQ_BANDS, Eq, EqBand, Highpass};

/// Coefficients are refreshed this often (in samples) while a knob moves.
const CONTROL_BLOCK: usize = 32;
/// Share of the remaining distance covered per control block (~10 ms glide).
const GLIDE: f32 = 0.07;
const XFADE_MS: f32 = 12.0;
/// Two cascaded second-order sections = 24 dB/oct Butterworth high-pass.
const BUTTERWORTH4_Q: [f32; 2] = [0.541_196_1, 1.306_563];

struct Band {
    svf: Svf,
    coefs: Coefs,
    /// Current, gliding settings.
    freq: f32,
    gain: f32,
    q: f32,
    kind: BandKind,
    target: EqBand,
    mix: Ramp,
    settled: bool,
}

impl Band {
    fn new(b: EqBand) -> Self {
        Self {
            svf: Svf::default(),
            coefs: Coefs::new(b.kind, b.freq_hz, b.gain_db, b.q),
            freq: b.freq_hz,
            gain: b.gain_db,
            q: b.q,
            kind: b.kind,
            target: b,
            mix: Ramp::new(wanted_mix(&b)),
            settled: true,
        }
    }

    fn set(&mut self, b: EqBand) {
        if b == self.target {
            return;
        }
        self.target = b;
        self.settled = false;
        // A different filter type cannot be reached by gliding: fade this band
        // out, switch while silent, fade back in (see `control`).
        let mix = if b.kind == self.kind {
            wanted_mix(&b)
        } else {
            0.0
        };
        self.mix.set(mix, XFADE_MS);
    }

    fn control(&mut self) {
        if self.settled {
            return;
        }
        let t = self.target;
        if self.mix.is_off() {
            // Inaudible: jump straight to the destination.
            (self.freq, self.gain, self.q, self.kind) = (t.freq_hz, t.gain_db, t.q, t.kind);
            self.svf.reset();
            self.mix.set(wanted_mix(&t), XFADE_MS);
            self.settled = true;
        } else if self.kind == t.kind {
            // Frequency and Q glide on a log scale so sweeps sound even.
            self.freq *= (t.freq_hz / self.freq).powf(GLIDE);
            self.q *= (t.q / self.q).powf(GLIDE);
            self.gain += (t.gain_db - self.gain) * GLIDE;
            if (self.freq / t.freq_hz - 1.0).abs() < 1e-4
                && (self.q / t.q - 1.0).abs() < 1e-3
                && (self.gain - t.gain_db).abs() < 0.005
            {
                (self.freq, self.gain, self.q) = (t.freq_hz, t.gain_db, t.q);
                self.settled = true;
            }
        } else {
            return; // still fading out before the type change
        }
        self.coefs = Coefs::new(self.kind, self.freq, self.gain, self.q);
    }

    fn process(&mut self, buf: &mut [f32]) {
        if self.mix.is_off() {
            return;
        }
        for s in buf.iter_mut() {
            let wet = self.svf.tick(&self.coefs, *s);
            *s += (wet - *s) * self.mix.tick();
        }
        self.svf.flush();
    }
}

/// Flat bands are skipped instead of burning CPU.
fn wanted_mix(b: &EqBand) -> f32 {
    let audible = !b.kind.uses_gain() || b.gain_db != 0.0;
    if b.enabled && audible { 1.0 } else { 0.0 }
}

pub struct Equalizer {
    bands: [Band; EQ_BANDS],
    phase: usize,
}

impl Equalizer {
    pub fn new(p: &Eq) -> Self {
        Self {
            bands: effective(p).map(Band::new),
            phase: 0,
        }
    }

    pub fn set(&mut self, p: &Eq) {
        for (band, b) in self.bands.iter_mut().zip(effective(p)) {
            band.set(b);
        }
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        let mut rest = buf;
        while !rest.is_empty() {
            if self.phase == 0 {
                self.bands.iter_mut().for_each(Band::control);
            }
            let n = (CONTROL_BLOCK - self.phase).min(rest.len());
            let (now, later) = rest.split_at_mut(n);
            for band in &mut self.bands {
                band.process(now);
            }
            self.phase = (self.phase + n) % CONTROL_BLOCK;
            rest = later;
        }
    }

    pub fn reset(&mut self) {
        self.bands.iter_mut().for_each(|b| b.svf.reset());
    }
}

/// The EQ master switch is applied by switching every band off.
fn effective(p: &Eq) -> [EqBand; EQ_BANDS] {
    p.bands.map(|mut b| {
        b.enabled &= p.enabled;
        b
    })
}

pub struct HighpassFilter {
    sections: [Band; 2],
    phase: usize,
}

fn highpass_bands(p: &Highpass) -> [EqBand; 2] {
    BUTTERWORTH4_Q.map(|q| EqBand {
        enabled: p.enabled,
        kind: BandKind::HighPass,
        freq_hz: p.freq_hz,
        gain_db: 0.0,
        q,
    })
}

impl HighpassFilter {
    pub fn new(p: &Highpass) -> Self {
        Self {
            sections: highpass_bands(p).map(Band::new),
            phase: 0,
        }
    }

    pub fn set(&mut self, p: &Highpass) {
        for (s, b) in self.sections.iter_mut().zip(highpass_bands(p)) {
            s.set(b);
        }
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        let mut rest = buf;
        while !rest.is_empty() {
            if self.phase == 0 {
                self.sections.iter_mut().for_each(Band::control);
            }
            let n = (CONTROL_BLOCK - self.phase).min(rest.len());
            let (now, later) = rest.split_at_mut(n);
            self.sections.iter_mut().for_each(|s| s.process(now));
            self.phase = (self.phase + n) % CONTROL_BLOCK;
            rest = later;
        }
    }

    pub fn reset(&mut self) {
        self.sections.iter_mut().for_each(|s| s.svf.reset());
    }
}

/// Combined response of high-pass and EQ at each frequency, for drawing the
/// curve. Uses the same coefficients as the audio path.
pub fn response_db(p: &ChainParams, freqs: &[f32]) -> Vec<f32> {
    let coefs: Vec<Coefs> = effective(&p.eq)
        .into_iter()
        .chain(highpass_bands(&p.highpass))
        .filter(|b| wanted_mix(b) > 0.0)
        .map(|b| Coefs::new(b.kind, b.freq_hz, b.gain_db, b.q))
        .collect();
    freqs
        .iter()
        .map(|&f| coefs.iter().map(|c| c.response_db(f)).sum())
        .collect()
}

/// Response of one band on its own, ignoring its enabled flag.
pub fn band_response_db(b: &EqBand, freqs: &[f32]) -> Vec<f32> {
    let c = Coefs::new(b.kind, b.freq_hz, b.gain_db, b.q);
    freqs.iter().map(|&f| c.response_db(f)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::testutil::*;

    #[test]
    fn flat_eq_is_bit_transparent() {
        let x = noise(0.5, 4800);
        let mut y = x.clone();
        Equalizer::new(&Eq::default()).process(&mut y);
        assert_eq!(x, y);
    }

    #[test]
    fn signal_matches_drawn_curve() {
        let mut p = ChainParams::default();
        p.eq.bands[1].gain_db = -4.0;
        p.eq.bands[5].gain_db = 6.0;
        for f in [50.0, 200.0, 1000.0, 4000.0, 9000.0] {
            let x = sine(f, 0.2, 48_000);
            let mut y = x.clone();
            HighpassFilter::new(&p.highpass).process(&mut y);
            Equalizer::new(&p.eq).process(&mut y);
            let got = rms_db(&y[24_000..]) - rms_db(&x[24_000..]);
            let want = response_db(&p, &[f])[0];
            assert!((got - want).abs() < 0.15, "{f} Hz: got {got} want {want}");
        }
    }

    #[test]
    fn dragging_and_retyping_a_band_does_not_click() {
        let mut p = Eq::default();
        p.bands[3] = EqBand {
            enabled: true,
            kind: BandKind::Bell,
            freq_hz: 300.0,
            gain_db: 9.0,
            q: 2.0,
        };
        let mut eq = Equalizer::new(&p);
        let x = sine(300.0, 0.2, 48_000);
        let mut y = x.clone();
        for (i, chunk) in y.chunks_mut(256).enumerate() {
            match i {
                40 => p.bands[3].freq_hz = 4000.0,
                80 => p.bands[3].gain_db = -15.0,
                110 => p.bands[3].kind = BandKind::LowPass,
                140 => p.enabled = false,
                _ => {}
            }
            eq.set(&p);
            eq.process(chunk);
        }
        // A 300 Hz tone at +9 dB moves at most ~0.022 per sample.
        assert!(max_step(&y) < 0.03, "step {}", max_step(&y));
        assert!(
            (rms_db(&y[44_000..]) - rms_db(&x[44_000..])).abs() < 0.01,
            "bypass is clean"
        );
    }
}

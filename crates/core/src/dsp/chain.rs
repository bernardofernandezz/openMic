//! The whole voice chain, in the order a studio would patch it:
//! trim → high-pass → noise suppression → gate → EQ → de-esser → compressor →
//! output gain → limiter.

use super::Ramp;
use super::denoise::{Backend, DenoiseStage};
use super::dynamics::{Comp, Deess, NoiseGate};
use super::eq::{Equalizer, HighpassFilter};
use super::limiter::Limit;
use super::meter::{LevelAcc, Meters};
use crate::params::{ChainParams, DenoiseEngine, db_to_lin};

/// Fade used to hide changes that shift the audio in time.
const DUCK_MS: f32 = 8.0;
const GAIN_MS: f32 = 20.0;
/// At or above this the converter is considered to be clipping.
const CLIP: f32 = 0.999;

pub struct Chain {
    params: ChainParams,
    enabled: bool,
    trim: Ramp,
    highpass: HighpassFilter,
    denoise: DenoiseStage,
    gate: NoiseGate,
    eq: Equalizer,
    deess: Deess,
    comp: Comp,
    out_gain: Ramp,
    limit: Limit,
    /// Master fade around latency-changing switches.
    duck: Ramp,
    /// Samples to stay silent after a switch, while delay lines refill.
    prime: usize,
    pending: Option<Pending>,
    acc_in: LevelAcc,
    acc_out: LevelAcc,
    meters: Meters,
}

enum Pending {
    Backend(Option<Box<dyn Backend>>),
    Enabled(bool),
}

impl Chain {
    pub fn new(params: &ChainParams) -> Self {
        let p = params.sanitized();
        Self {
            params: p,
            enabled: true,
            trim: Ramp::new(db_to_lin(p.input_gain_db)),
            highpass: HighpassFilter::new(&p.highpass),
            denoise: {
                let mut d = DenoiseStage::default();
                d.set_strength(p.denoise.strength);
                d
            },
            gate: NoiseGate::new(&p.gate),
            eq: Equalizer::new(&p.eq),
            deess: Deess::new(&p.deesser),
            comp: Comp::new(&p.compressor),
            out_gain: Ramp::new(db_to_lin(p.output_gain_db)),
            limit: Limit::new(&p.limiter),
            duck: Ramp::new(1.0),
            prime: 0,
            pending: None,
            acc_in: LevelAcc::default(),
            acc_out: LevelAcc::default(),
            meters: Meters::default(),
        }
    }

    /// Cheap when nothing changed; safe to call from the audio thread. Which
    /// denoiser backend runs is decided separately by [`Self::set_backend`],
    /// because creating one allocates.
    pub fn set_params(&mut self, params: &ChainParams) {
        if *params == self.params {
            return;
        }
        let p = *params;
        self.params = p;
        self.trim.set(db_to_lin(p.input_gain_db), GAIN_MS);
        self.highpass.set(&p.highpass);
        self.denoise.set_strength(p.denoise.strength);
        self.gate.set(&p.gate);
        self.eq.set(&p.eq);
        self.deess.set(&p.deesser);
        self.comp.set(&p.compressor);
        self.out_gain.set(db_to_lin(p.output_gain_db), GAIN_MS);
        self.limit.set(&p.limiter);
    }

    pub fn params(&self) -> &ChainParams {
        &self.params
    }

    pub fn backend_engine(&self) -> Option<DenoiseEngine> {
        match &self.pending {
            Some(Pending::Backend(b)) => b.as_ref().map(|b| b.engine()),
            _ => self.denoise.engine(),
        }
    }

    /// True while a switch is fading; wait before requesting another.
    pub fn is_switching(&self) -> bool {
        self.pending.is_some() || self.prime > 0
    }

    /// Queue a denoiser change. Fails (returning the backend) while another
    /// switch is in progress.
    pub fn set_backend(
        &mut self,
        backend: Option<Box<dyn Backend>>,
    ) -> Result<(), Option<Box<dyn Backend>>> {
        if self.is_switching() {
            return Err(backend);
        }
        self.pending = Some(Pending::Backend(backend));
        self.duck.set(0.0, DUCK_MS);
        Ok(())
    }

    /// Master bypass. Disabled means the raw microphone, sample for sample.
    pub fn set_enabled(&mut self, enabled: bool) {
        if !self.is_switching() && enabled != self.enabled {
            self.pending = Some(Pending::Enabled(enabled));
            self.duck.set(0.0, DUCK_MS);
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn latency(&self) -> usize {
        if self.enabled {
            self.denoise.latency() + Limit::latency()
        } else {
            0
        }
    }

    /// Process in place. If a denoiser was replaced it is returned, so the
    /// caller can dispose of it off the audio thread.
    #[must_use = "drop the old backend outside the audio thread"]
    pub fn process(&mut self, buf: &mut [f32]) -> Option<Box<dyn Backend>> {
        let mut retired = None;
        // Short slices bound how late a finished fade is noticed.
        for part in buf.chunks_mut(128) {
            if self.duck.is_off()
                && let Some(p) = self.pending.take()
            {
                match p {
                    Pending::Backend(b) => retired = self.denoise.swap(b),
                    Pending::Enabled(e) => {
                        self.enabled = e;
                        self.reset();
                    }
                }
                self.prime = self.latency();
                if self.prime == 0 {
                    self.duck.set(1.0, DUCK_MS);
                }
            }
            self.run(part);
            if self.prime > 0 {
                self.prime = self.prime.saturating_sub(part.len());
                if self.prime == 0 {
                    self.duck.set(1.0, DUCK_MS);
                }
            }
        }
        retired
    }

    fn run(&mut self, buf: &mut [f32]) {
        self.meters.clipping |= buf.iter().any(|s| s.abs() >= CLIP);
        if self.enabled {
            for s in buf.iter_mut() {
                *s *= self.trim.tick();
            }
        }
        self.acc_in.add(buf);

        if self.enabled {
            self.highpass.process(buf);
            self.denoise.process(buf);
            let (gate_db, open) = self.gate.process(buf);
            self.eq.process(buf);
            let deess_db = self.deess.process(buf);
            let comp_db = self.comp.process(buf);
            for s in buf.iter_mut() {
                *s *= self.out_gain.tick();
            }
            let limit_db = self.limit.process(buf);

            if !buf.iter().all(|s| s.is_finite()) {
                // Never let a blown-up filter reach a call; start over.
                buf.fill(0.0);
                self.reset();
            }
            self.meters.gate_db = gate_db;
            self.meters.gate_open = open;
            self.meters.deess_db = self.meters.deess_db.min(deess_db);
            self.meters.comp_db = self.meters.comp_db.min(comp_db);
            self.meters.limit_db = self.meters.limit_db.min(limit_db);
            self.meters.voice = self.denoise.voice();
        }

        if self.duck.value() != 1.0 || self.duck.target() != 1.0 {
            for s in buf.iter_mut() {
                *s *= self.duck.tick();
            }
        }
        self.acc_out.add(buf);
    }

    /// Levels since the previous call.
    pub fn take_meters(&mut self) -> Meters {
        let mut m = std::mem::take(&mut self.meters);
        (m.in_peak_db, m.in_rms_db) = self.acc_in.take();
        (m.out_peak_db, m.out_rms_db) = self.acc_out.take();
        m
    }

    pub fn reset(&mut self) {
        self.highpass.reset();
        self.denoise.reset();
        self.eq.reset();
        self.gate = NoiseGate::new(&self.params.gate);
        self.deess = Deess::new(&self.params.deesser);
        self.comp = Comp::new(&self.params.compressor);
        self.limit = Limit::new(&self.params.limiter);
    }
}

#[cfg(test)]
mod tests {
    use super::super::denoise::fake::Delay;
    use super::super::testutil::*;
    use super::*;

    fn run(c: &mut Chain, x: &[f32]) -> Vec<f32> {
        let mut y = x.to_vec();
        for b in y.chunks_mut(256) {
            let _ = c.process(b);
        }
        y
    }

    #[test]
    fn flat_chain_is_a_pure_delay_of_the_reported_latency() {
        let mut c = Chain::new(&ChainParams::flat());
        let x = noise(0.5, 9600);
        let y = run(&mut c, &x);
        let d = c.latency();
        for i in d..x.len() {
            assert!((y[i] - x[i - d]).abs() < 1e-6);
        }
    }

    #[test]
    fn bypass_is_sample_exact_after_the_fade() {
        let mut c = Chain::new(&ChainParams::default());
        c.set_enabled(false);
        let x = noise(0.5, 9600);
        let y = run(&mut c, &x);
        assert_eq!(x[2400..], y[2400..]);
        assert_eq!(c.latency(), 0);
    }

    #[test]
    fn switching_backend_and_bypass_is_click_free_and_returns_the_old_one() {
        let mut p = ChainParams::flat();
        p.denoise.strength = 1.0;
        let mut c = Chain::new(&p);
        let x = sine(200.0, 0.4, 48_000);
        let mut y = x.clone();
        let mut retired = 0;
        for (i, b) in y.chunks_mut(256).enumerate() {
            match i {
                20 => assert!(c.set_backend(Some(Box::new(Delay::new(480, 1.0)))).is_ok()),
                60 => assert!(c.set_backend(Some(Box::new(Delay::new(1900, 1.0)))).is_ok()),
                61 => assert!(c.set_backend(None).is_err(), "busy"),
                100 => c.set_enabled(false),
                140 => c.set_enabled(true),
                _ => {}
            }
            retired += c.process(b).is_some() as u32;
        }
        assert_eq!(retired, 1);
        // The tone itself moves 0.0105 per sample.
        assert!(max_step(&y) < 0.02, "step {}", max_step(&y));
    }

    #[test]
    fn survives_garbage_input() {
        let mut c = Chain::new(&ChainParams::default());
        let mut x = noise(0.5, 4800);
        x[1000] = f32::NAN;
        x[2000] = f32::INFINITY;
        let y = run(&mut c, &x);
        assert!(y.iter().all(|v| v.is_finite()));
        let y = run(&mut c, &noise(0.5, 9600));
        assert!(rms_db(&y[4800..]) > -40.0, "recovered");
    }

    #[test]
    fn output_never_passes_the_ceiling_with_everything_cranked() {
        let mut p = ChainParams {
            input_gain_db: 24.0,
            output_gain_db: 24.0,
            ..Default::default()
        };
        p.compressor.makeup_db = 30.0;
        p.eq.bands.iter_mut().for_each(|b| b.gain_db = 18.0);
        let mut c = Chain::new(&p);
        let y = run(&mut c, &noise(1.0, 48_000));
        assert!(peak(&y) <= db_to_lin(-1.0) + 1e-4);
    }

    #[test]
    fn meters_report_levels_and_reset() {
        let mut c = Chain::new(&ChainParams::flat());
        run(&mut c, &sine(500.0, 0.5, 9600));
        let m = c.take_meters();
        assert!((m.in_peak_db + 6.0).abs() < 0.1 && (m.in_rms_db + 9.0).abs() < 0.1);
        assert!((m.out_peak_db + 6.0).abs() < 0.1);
        assert_eq!(c.take_meters().in_peak_db, -120.0);
    }
}

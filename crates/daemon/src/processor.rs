//! The voice chain as it lives on the audio thread, and the handle the main
//! thread steers it with. The audio thread never waits for the main thread.

use openmic_core::dsp::chain::Chain;
use openmic_core::dsp::denoise::{Backend, FRAME};
use openmic_core::dsp::limiter::Limit;
use openmic_core::dsp::meter::Meters;
use openmic_core::params::{ChainParams, DenoiseEngine, SAMPLE_RATE};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use triple_buffer::{Input, Output, triple_buffer};

/// One meter reading every 1600 samples, 30 per second.
const METER_PERIOD: usize = 1600;
/// One second: survives a main thread that is busy for a while.
const TAP_CAPACITY: usize = SAMPLE_RATE as usize;

#[derive(Clone, Copy)]
struct Settings {
    chain: ChainParams,
    enabled: bool,
}

/// Replacements waiting for the audio thread, `None` = nothing new. Only the
/// newest of each kind is kept: a paused stream may not look for hours.
#[derive(Default)]
struct Mail {
    backend: Option<Option<Box<dyn Backend>>>,
    monitor: Option<Option<Producer<f32>>>,
}

/// What was replaced goes back to the main thread, because freeing memory on
/// the audio thread can stall it.
#[expect(dead_code, reason = "only carried to be dropped")]
enum Retired {
    Backend(Box<dyn Backend>),
    Monitor(Producer<f32>),
}

#[derive(Default)]
struct Shared {
    tap: AtomicBool,
    monitor_raw: AtomicBool,
    /// The main thread only holds this to swap a pointer, and the audio
    /// thread only ever tries.
    mail: Mutex<Mail>,
}

pub struct Processor {
    chain: Chain,
    settings: Output<Settings>,
    retired: Producer<Retired>,
    monitor: Option<Producer<f32>>,
    meters: Producer<Meters>,
    since_meters: usize,
    raw_tap: Producer<f32>,
    out_tap: Producer<f32>,
    shared: Arc<Shared>,
}

pub struct Handle {
    settings: Input<Settings>,
    enabled: bool,
    retired: Consumer<Retired>,
    meters: Consumer<Meters>,
    raw_tap: Consumer<f32>,
    out_tap: Consumer<f32>,
    shared: Arc<Shared>,
    /// Model installed (or about to be) and its delay in samples.
    model: Option<(DenoiseEngine, usize)>,
}

pub fn processor(chain: &ChainParams, enabled: bool) -> (Processor, Handle) {
    let (settings_in, settings_out) = triple_buffer(&Settings {
        chain: *chain,
        enabled,
    });
    let (retired_tx, retired_rx) = RingBuffer::new(32);
    let (meters_tx, meters_rx) = RingBuffer::new(32);
    let (raw_tx, raw_rx) = RingBuffer::new(TAP_CAPACITY);
    let (out_tx, out_rx) = RingBuffer::new(TAP_CAPACITY);
    let shared = Arc::new(Shared::default());
    (
        Processor {
            chain: Chain::new(chain),
            settings: settings_out,
            retired: retired_tx,
            monitor: None,
            meters: meters_tx,
            since_meters: 0,
            raw_tap: raw_tx,
            out_tap: out_tx,
            shared: shared.clone(),
        },
        Handle {
            settings: settings_in,
            enabled,
            retired: retired_rx,
            meters: meters_rx,
            raw_tap: raw_rx,
            out_tap: out_rx,
            shared,
            model: None,
        },
    )
}

/// Copy as much as fits; a reader that fell behind loses the newest samples.
fn feed(ring: &mut Producer<f32>, samples: &[f32]) {
    let n = samples.len().min(ring.slots());
    if let Ok(chunk) = ring.write_chunk_uninit(n) {
        chunk.fill_from_iter(samples.iter().copied());
    }
}

impl Processor {
    /// Process one block in place. Audio thread only.
    pub fn process(&mut self, buf: &mut [f32]) {
        let s = *self.settings.read();
        self.chain.set_params(&s.chain);
        self.chain.set_enabled(s.enabled);

        let (mut backend, mut monitor) = (None, None);
        if let Ok(mut mail) = self.shared.mail.try_lock() {
            monitor = mail.monitor.take();
            if !self.chain.is_switching() {
                backend = mail.backend.take();
            }
        }
        if let Some(m) = monitor
            && let Some(old) = std::mem::replace(&mut self.monitor, m)
        {
            self.retire(Retired::Monitor(old));
        }
        // Cannot be refused: no switch is in progress.
        if let Some(b) = backend
            && let Err(Some(b)) = self.chain.set_backend(b)
        {
            self.retire(Retired::Backend(b));
        }

        let tap = self.shared.tap.load(Relaxed);
        let monitor_raw = self.shared.monitor_raw.load(Relaxed);
        if tap {
            feed(&mut self.raw_tap, buf);
        }
        if let Some(m) = &mut self.monitor
            && monitor_raw
        {
            feed(m, buf);
        }

        if let Some(old) = self.chain.process(buf) {
            self.retire(Retired::Backend(old));
        }

        if tap {
            feed(&mut self.out_tap, buf);
            self.since_meters += buf.len();
            if self.since_meters >= METER_PERIOD {
                self.since_meters = 0;
                let _ = self.meters.push(self.chain.take_meters());
            }
        } else {
            // Nobody is looking: do not save up old peaks for whoever does.
            self.since_meters = 0;
            let _ = self.chain.take_meters();
        }
        if let Some(m) = &mut self.monitor
            && !monitor_raw
        {
            feed(m, buf);
        }
    }

    /// The stream was paused: forget old audio.
    pub fn reset(&mut self) {
        self.chain.reset();
    }

    fn retire(&mut self, old: Retired) {
        if let Err(rtrb::PushError::Full(old)) = self.retired.push(old) {
            // The main thread empties this every time it sends something, so
            // it cannot fill up. Leaking beats freeing memory here.
            std::mem::forget(old);
        }
    }
}

impl Handle {
    pub fn set(&mut self, chain: &ChainParams, enabled: bool) {
        self.enabled = enabled;
        self.settings.write(Settings {
            chain: *chain,
            enabled,
        });
    }

    pub fn engine(&self) -> Option<DenoiseEngine> {
        self.model.map(|(e, _)| e)
    }

    pub fn install(&mut self, backend: Option<Box<dyn Backend>>) {
        self.collect();
        self.model = backend.as_ref().map(|b| (b.engine(), b.delay()));
        // Drops an unclaimed predecessor after the lock is released.
        let _unused = self.mail(|m| m.backend.replace(backend));
    }

    pub fn set_monitor(&mut self, ring: Option<Producer<f32>>) {
        self.collect();
        let _unused = self.mail(|m| m.monitor.replace(ring));
    }

    fn mail<R>(&self, f: impl FnOnce(&mut Mail) -> R) -> R {
        f(&mut self
            .shared
            .mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner))
    }

    pub fn set_monitor_raw(&self, raw: bool) {
        self.shared.monitor_raw.store(raw, Relaxed);
    }

    /// Turn meters and sample taps on or off.
    pub fn set_tap(&mut self, on: bool) {
        if !self.shared.tap.swap(on, Relaxed) && on {
            // Whatever is left from last time is stale.
            while self.meters.pop().is_ok() {}
            drain(&mut self.raw_tap, |_| {});
            drain(&mut self.out_tap, |_| {});
        }
    }

    /// Delay of the chain in samples, known even while the stream is paused.
    pub fn latency(&self) -> usize {
        if self.enabled {
            self.model.map_or(0, |(_, delay)| FRAME + delay) + Limit::latency()
        } else {
            0
        }
    }

    pub fn latency_ms(&self) -> f32 {
        self.latency() as f32 / SAMPLE_RATE * 1000.0
    }

    /// Newest meter reading, holding on to the extremes of any skipped ones.
    pub fn meters(&mut self) -> Option<Meters> {
        let mut out: Option<Meters> = None;
        while let Ok(mut m) = self.meters.pop() {
            if let Some(p) = out {
                m.in_peak_db = m.in_peak_db.max(p.in_peak_db);
                m.out_peak_db = m.out_peak_db.max(p.out_peak_db);
                m.clipping |= p.clipping;
            }
            out = Some(m);
        }
        out
    }

    pub fn drain_raw(&mut self, f: impl FnMut(&[f32])) {
        drain(&mut self.raw_tap, f);
    }

    pub fn drain_output(&mut self, f: impl FnMut(&[f32])) {
        drain(&mut self.out_tap, f);
    }

    /// Free what the audio thread gave back.
    pub fn collect(&mut self) {
        while self.retired.pop().is_ok() {}
    }
}

fn drain(ring: &mut Consumer<f32>, mut f: impl FnMut(&[f32])) {
    if let Ok(chunk) = ring.read_chunk(ring.slots()) {
        let (a, b) = chunk.as_slices();
        f(a);
        f(b);
        chunk.commit_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends;

    #[test]
    fn settings_models_and_taps_cross_over() {
        let mut params = ChainParams::flat();
        let (mut p, mut h) = processor(&params, true);
        h.set_tap(true);
        h.install(Some(backends::load(DenoiseEngine::Rnnoise).unwrap()));
        assert_eq!(h.engine(), Some(DenoiseEngine::Rnnoise));
        let mut block = [0.1f32; 256];
        for _ in 0..60 {
            block.fill(0.1);
            p.process(&mut block);
        }
        // 10 ms of blocking + 20 ms of model + 1.5 ms of limiter
        assert!((h.latency_ms() - 31.5).abs() < 0.1, "{}", h.latency_ms());
        assert_eq!(h.latency(), p.chain.latency());

        params.input_gain_db = 6.0;
        h.set(&params, true);
        h.install(None);
        for _ in 0..60 {
            block.fill(0.1);
            p.process(&mut block);
        }
        assert!((block[255] - 0.1995).abs() < 0.001, "{}", block[255]);
        assert_eq!(h.latency(), p.chain.latency());
        assert!(matches!(h.retired.pop(), Ok(Retired::Backend(_))));
        assert!(h.meters().is_some_and(|m| m.in_peak_db > -20.1));
        let (mut raw, mut out) = (0, 0);
        h.drain_raw(|s| raw += s.len());
        h.drain_output(|s| out += s.len());
        assert_eq!((raw, out), (120 * 256, 120 * 256));
    }

    #[test]
    fn a_paused_stream_finds_only_the_newest_of_many_changes() {
        let (mut p, mut h) = processor(&ChainParams::flat(), true);
        for _ in 0..100 {
            h.install(Some(backends::load(DenoiseEngine::Rnnoise).unwrap()));
            h.install(None);
            h.set_monitor(None);
        }
        h.install(Some(backends::load(DenoiseEngine::Rnnoise).unwrap()));
        let (tx, mut rx) = RingBuffer::new(4096);
        h.set_monitor(Some(tx));
        for _ in 0..20 {
            p.process(&mut [0.1; 256]);
        }
        assert_eq!(p.chain.latency(), h.latency());
        assert!(h.latency() > FRAME);
        assert!(rx.pop().is_ok());
    }

    #[test]
    fn meters_start_clean_when_somebody_looks() {
        let (mut p, mut h) = processor(&ChainParams::flat(), true);
        p.process(&mut [1.0; 256]);
        h.set_tap(true);
        for _ in 0..10 {
            p.process(&mut [0.01; 256]);
        }
        let m = h.meters().unwrap();
        assert!(!m.clipping && m.in_peak_db < -39.0, "{m:?}");
    }

    #[test]
    fn monitor_hears_the_chosen_side() {
        let mut params = ChainParams::flat();
        params.input_gain_db = 6.0;
        let (mut p, mut h) = processor(&params, true);
        let (tx, mut rx) = RingBuffer::new(4096);
        h.set_monitor(Some(tx));
        let last = |rx: &mut Consumer<f32>| std::iter::from_fn(|| rx.pop().ok()).last().unwrap();
        for _ in 0..4 {
            p.process(&mut [0.1; 256]);
        }
        assert!((last(&mut rx) - 0.1995).abs() < 0.001);
        h.set_monitor_raw(true);
        p.process(&mut [0.1; 256]);
        assert_eq!(last(&mut rx), 0.1);
    }
}

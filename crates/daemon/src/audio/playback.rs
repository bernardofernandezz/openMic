//! What the user hears: the live microphone, or a recorded sample looping
//! through its own copy of the chain.

use super::pod;
use crate::processor::Processor;
use anyhow::Result;
use pipewire as pw;
use pw::properties::properties;
use pw::spa::utils::Direction;
use pw::stream::{StreamFlags, StreamListener, StreamRc};
use pw::sys;
use rtrb::Consumer;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const QUANTUM: usize = 256;

pub enum Feed {
    Live(LiveFeed),
    Sample {
        samples: Arc<[f32]>,
        position: usize,
        processor: Box<Processor>,
    },
}

/// Microphone and speakers run on different clocks. This keeps a small buffer
/// between them and nudges the playback speed (by at most 0.5 %) to hold it at
/// a constant level.
pub struct LiveFeed {
    ring: Consumer<f32>,
    /// Wanted fill level. Grows if the machine cannot keep up with it.
    target: usize,
    primed: bool,
    average: f64,
    integral: f64,
}

const MAX_CORRECTION: f64 = 0.005;

impl LiveFeed {
    pub fn new(ring: Consumer<f32>) -> Self {
        Self {
            ring,
            target: 720,
            primed: false,
            average: 0.0,
            integral: 0.0,
        }
    }

    fn resync(&mut self, n: usize) {
        let excess = self.ring.slots().saturating_sub(self.target + n);
        if let Ok(c) = self.ring.read_chunk(excess) {
            c.commit_all();
        }
        self.average = self.target as f64;
        self.integral = 0.0;
    }

    /// Returns the playback rate to use from now on.
    fn fill(&mut self, out: &mut [f32]) -> f64 {
        let n = out.len();
        if !self.primed && self.ring.slots() >= self.target + n {
            self.primed = true;
            self.resync(n);
        } else if self.primed && self.ring.slots() > self.target * 4 + n {
            self.resync(n);
        }
        if !self.primed || self.ring.slots() < n {
            if self.primed {
                self.primed = false;
                self.target = (self.target + 240).min(4800);
            }
            out.fill(0.0);
            return 1.0;
        }
        for o in out.iter_mut() {
            *o = self.ring.pop().unwrap_or(0.0);
        }
        let dt = n as f64 / 48_000.0;
        self.average += (self.ring.slots() as f64 - self.average) * (dt / 0.5).min(1.0);
        let error = (self.average - self.target as f64) / 48_000.0;
        self.integral = (self.integral + error * dt * 0.05).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        1.0 + (error * 0.4 + self.integral).clamp(-MAX_CORRECTION, MAX_CORRECTION)
    }
}

/// Perceptual 0..1 volume to linear gain.
pub fn volume_gain(volume: f32) -> f32 {
    volume.clamp(0.0, 1.0).powi(3)
}

pub struct Playback {
    listener: Option<StreamListener<()>>,
    stream: StreamRc,
    gain: Arc<AtomicU32>,
}

impl Playback {
    pub fn new(
        core: &pw::core::CoreRc,
        output: Option<&str>,
        volume: f32,
        mut feed: Feed,
    ) -> Result<Self> {
        let mut props = properties! {
            "node.name" => "openmic.monitor",
            "node.description" => "openMic (retorno)",
            "media.name" => "Retorno do microfone",
            "media.type" => "Audio",
            "media.category" => "Playback",
            "media.role" => "Production",
            "node.latency" => format!("{QUANTUM}/48000"),
            "state.restore-props" => "false",
            "state.restore-target" => "false",
        };
        if let Some(o) = output {
            props.insert("target.object", o);
            if matches!(feed, Feed::Live(_)) {
                // Never jump from headphones to speakers.
                props.insert("node.dont-fallback", "true");
                props.insert("node.linger", "true");
            }
        }
        let stream = StreamRc::new(core.clone(), "openmic monitor", props)?;
        let gain = Arc::new(AtomicU32::new(volume_gain(volume).to_bits()));
        let (wanted, ptr) = (gain.clone(), stream.as_raw_ptr());
        // Fade in from silence.
        let mut current = 0.0f32;
        let listener = stream
            .add_local_listener::<()>()
            // SAFETY: the stream outlives its listener, see `Drop`.
            .process(move |_, _| unsafe {
                let target = f32::from_bits(wanted.load(Relaxed));
                let mut rate = None;
                pod::fill_playback(ptr, QUANTUM, |out| {
                    match &mut feed {
                        Feed::Live(live) => rate = Some(live.fill(out)),
                        Feed::Sample {
                            samples,
                            position,
                            processor,
                        } => {
                            for o in out.iter_mut() {
                                *o = samples.get(*position).copied().unwrap_or(0.0);
                                *position = (*position + 1) % samples.len().max(1);
                            }
                            processor.process(out);
                        }
                    }
                    for o in out.iter_mut() {
                        current += (target - current) * 0.002;
                        *o *= current;
                    }
                });
                if let Some(r) = rate {
                    sys::pw_stream_set_rate(ptr, r);
                }
            })
            .register()?;
        stream.connect(
            Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut [pod::as_pod(&pod::format())],
        )?;
        Ok(Self {
            listener: Some(listener),
            stream,
            gain,
        })
    }

    pub fn set_volume(&self, volume: f32) {
        self.gain.store(volume_gain(volume).to_bits(), Relaxed);
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.stream.set_active(false);
        self.listener = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtrb::RingBuffer;

    /// Simulate a mic clock running 300 ppm fast against the speaker clock.
    #[test]
    fn follows_a_drifting_clock_without_gaps() {
        let (mut tx, rx) = RingBuffer::new(16_384);
        let mut live = LiveFeed::new(rx);
        let (mut produced, mut consumed, mut rate) = (0.0f64, 0.0f64, 1.0f64);
        let mut out = [0.0f32; QUANTUM];
        let mut gaps = 0;
        // Audio arrives in whole blocks, so the level (and with it the rate)
        // swings slowly as the two clocks slide past each other. Judge the
        // mean over many such swings.
        let mut settled = Vec::new();
        for cycle in 0..40_000 {
            let real = cycle as f64 * QUANTUM as f64;
            while produced < real * 1.0003 {
                for _ in 0..QUANTUM {
                    let _ = tx.push(1.0);
                }
                produced += QUANTUM as f64;
            }
            // The resampler pulls `rate` times as many samples as it plays.
            consumed += QUANTUM as f64 * rate;
            let n = consumed as usize;
            consumed -= n as f64;
            rate = live.fill(&mut out[..n.min(QUANTUM)]);
            if n > QUANTUM {
                live.fill(&mut [0.0; QUANTUM][..n - QUANTUM]);
            }
            if cycle > 100 && out[0] == 0.0 {
                gaps += 1;
            }
            if cycle >= 20_000 {
                settled.push(rate);
            }
        }
        assert_eq!(gaps, 0);
        let mean = settled.iter().sum::<f64>() / settled.len() as f64;
        assert!((mean - 1.0003).abs() < 0.0001, "settled at {mean}");
        assert!(
            settled.iter().all(|r| (r - mean).abs() < 0.002),
            "audible pitch swing"
        );
    }

    #[test]
    fn volume_curve_ends() {
        assert_eq!(
            (
                volume_gain(0.0),
                volume_gain(1.0),
                volume_gain(f32::INFINITY)
            ),
            (0.0, 1.0, 1.0)
        );
    }
}

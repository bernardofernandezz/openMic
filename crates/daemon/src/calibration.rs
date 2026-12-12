//! Collects the recordings for `openmic_core::calibrate`. Audio stays in memory
//! and is dropped as soon as the result is known.

use openmic_core::calibrate::{NOISE_SECONDS, SPEECH_SECONDS};
use openmic_core::params::SAMPLE_RATE;
use openmic_core::protocol::CalibrationStatus;
use std::time::{Duration, Instant};

/// Skipped at the start: streams opening, hand leaving the mouse.
const SETTLE: usize = SAMPLE_RATE as usize / 2;
const NOISE: usize = (NOISE_SECONDS * SAMPLE_RATE) as usize;
const SPEECH: usize = (SPEECH_SECONDS * SAMPLE_RATE) as usize;
/// Reaction time between "stay quiet" and "speak".
const PAUSE: usize = SAMPLE_RATE as usize / 2;
const STALLED: Duration = Duration::from_secs(4);

pub struct Recording {
    pub device: String,
    skip: usize,
    noise: Vec<f32>,
    speech: Vec<f32>,
    last_audio: Instant,
}

pub enum Progress {
    Running(CalibrationStatus),
    Finished,
    /// No audio is arriving.
    Stalled,
}

impl Recording {
    pub fn new(device: String) -> Self {
        Self {
            device,
            skip: SETTLE,
            noise: Vec::with_capacity(NOISE),
            speech: Vec::with_capacity(SPEECH),
            last_audio: Instant::now(),
        }
    }

    pub fn push(&mut self, mut samples: &[f32]) {
        if !samples.is_empty() {
            self.last_audio = Instant::now();
        }
        while !samples.is_empty() {
            let n;
            if self.skip > 0 {
                n = self.skip.min(samples.len());
                self.skip -= n;
            } else if self.noise.len() < NOISE {
                n = (NOISE - self.noise.len()).min(samples.len());
                self.noise.extend_from_slice(&samples[..n]);
                if self.noise.len() == NOISE {
                    self.skip = PAUSE;
                }
            } else if self.speech.len() < SPEECH {
                n = (SPEECH - self.speech.len()).min(samples.len());
                self.speech.extend_from_slice(&samples[..n]);
            } else {
                return;
            }
            samples = &samples[n..];
        }
    }

    pub fn progress(&self) -> Progress {
        if self.speech.len() == SPEECH {
            Progress::Finished
        } else if self.last_audio.elapsed() > STALLED {
            Progress::Stalled
        } else if self.noise.len() < NOISE {
            Progress::Running(CalibrationStatus::Noise {
                progress: self.noise.len() as f32 / NOISE as f32,
            })
        } else {
            Progress::Running(CalibrationStatus::Speech {
                progress: self.speech.len() as f32 / SPEECH as f32,
            })
        }
    }

    pub fn samples(&self) -> (&[f32], &[f32]) {
        (&self.noise, &self.speech)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_stream_into_room_and_voice() {
        let mut r = Recording::new("x".into());
        let total = SETTLE + NOISE + PAUSE + SPEECH;
        let tape: Vec<f32> = (0..total).map(|i| i as f32).collect();
        for c in tape.chunks(1001) {
            assert!(!matches!(r.progress(), Progress::Finished));
            r.push(c);
        }
        assert!(matches!(r.progress(), Progress::Finished));
        let (n, s) = r.samples();
        assert_eq!((n[0], n.len()), (SETTLE as f32, NOISE));
        assert_eq!((s[0], s.len()), ((SETTLE + NOISE + PAUSE) as f32, SPEECH));
        r.push(&[1.0; 10]);
        assert_eq!(r.samples().1.len(), SPEECH);
    }
}

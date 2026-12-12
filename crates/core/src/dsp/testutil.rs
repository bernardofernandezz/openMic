use std::f32::consts::TAU;

pub fn sine(freq: f32, amp: f32, n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| amp * ((i as f64 * freq as f64 / 48_000.0).fract() as f32 * TAU).sin())
        .collect()
}

/// Deterministic white noise in [-amp, amp].
pub fn noise(amp: f32, n: usize) -> Vec<f32> {
    let mut s = 0x1234_5678_u32;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            amp * (s as f32 / u32::MAX as f32 * 2.0 - 1.0)
        })
        .collect()
}

pub fn rms_db(x: &[f32]) -> f32 {
    let p = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64;
    (10.0 * p.max(1e-20).log10()) as f32
}

pub fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |m, v| m.max(v.abs()))
}

/// Largest sample-to-sample jump: a cheap click detector.
pub fn max_step(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0, |m, w| m.max((w[1] - w[0]).abs()))
}

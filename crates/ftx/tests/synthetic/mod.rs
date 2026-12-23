//! Made-up signals.
use qso_ftx::{FtxEncoder, FtxMode};

/// White noise at 12 kHz for one period, with each (tones, Hz) at -12 dB (2500 Hz) from 0.5 s.
pub fn noisy(mode: FtxMode, sigs: &[(Vec<u8>, f64)]) -> Vec<f32> {
    let n = (mode.period() * 12_000.0) as usize;
    let mut seed: u64 = 11;
    let mut rnd = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
    };
    let sigma = 0.03f64;
    let mut x: Vec<f32> = (0..n)
        .map(|_| {
            let (u1, u2) = (rnd(), rnd());
            (sigma * (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32
        })
        .collect();
    let amp = (2.0 * sigma * sigma * (2500.0 / 6000.0) * 10f64.powf(-12.0 / 10.0)).sqrt() as f32;
    let off = (FtxMode::TX_START * 12_000.0) as usize;
    for (tones, hz) in sigs {
        for (i, s) in FtxEncoder::audio(tones, mode, *hz, 12_000.0).iter().enumerate() {
            if off + i < n {
                x[off + i] += amp * s;
            }
        }
    }
    x
}

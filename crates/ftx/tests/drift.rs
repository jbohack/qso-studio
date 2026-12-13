mod recordings;

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};
use std::f64::consts::{PI, TAU};

const SAMPLE_RATE: f64 = 12_000.0;

fn noise(seed: u64) -> Vec<f32> {
    let mut state = seed;
    let mut uniform = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
    };
    (0..(FtxMode::Ft8.period() * SAMPLE_RATE) as usize)
        .map(|_| ((-2.0 * uniform().ln()).sqrt() * (TAU * uniform()).cos()) as f32)
        .collect()
}

fn add_drifting_ft8(samples: &mut [f32], text: &str, hz: f64, drift: f64, snr: f64) {
    let mode = FtxMode::Ft8;
    let (tones, _) = FtxEncoder::tones(text, mode).expect("valid FT8 message");
    let wave = FtxEncoder::audio(&tones, mode, 3000.0, SAMPLE_RATE);
    let off = (FtxMode::TX_START * SAMPLE_RATE) as usize;
    let center = 0.5 * wave.len() as f64 / SAMPLE_RATE;
    let amp = (2.0 * (2500.0 / 6000.0) * 10f64.powf(snr / 10.0)).sqrt() as f32;
    for i in 1..wave.len() - 1 {
        let t = i as f64 / SAMPLE_RATE;
        // At 3 kHz the neighboring samples are one quarter-cycle away. Their
        // difference approximates quadrature for the FT8 tones near the carrier.
        let q = 0.5 * (wave[i + 1] - wave[i - 1]);
        let phase = TAU * (hz - 3000.0) * t + PI * drift * (t - center).powi(2);
        samples[off + i] += amp * (wave[i] * phase.cos() as f32 + q * phase.sin() as f32);
    }
}

#[test]
fn deep_ft8_recovers_weak_signals_with_linear_drift() {
    let text = "CQ KD0TST DM79";
    let mut dec = FtxDecoder::new(FtxMode::Ft8);
    for drift in [-0.60, 0.55] {
        let mut samples = noise(7);
        add_drifting_ft8(&mut samples, text, 1300.0, drift, -20.0);
        let got = dec.decode(&samples, 3);
        assert!(
            got.iter()
                .any(|row| row.text == text && (row.freq - 1300).abs() <= 3 && row.ap == 0),
            "FT8 at {drift} Hz/s: {got:?}"
        );
    }
}

#[test]
fn deep_ft8_rejects_unmodulated_noise() {
    let mut dec = FtxDecoder::new(FtxMode::Ft8);
    for seed in [7, 13, 29] {
        let got = dec.decode(&noise(seed), 3);
        assert!(got.is_empty(), "noise seed {seed}: {got:?}");
    }
}

#[test]
fn deep_ft8_recovers_a_weak_signal_beneath_a_stronger_overlap() {
    let mode = FtxMode::Ft8;
    let fx = recordings::fixtures();
    let samples = recordings::load_wav(&fx[7].0); // 110645
    let rows =
        FtxDecoder::new(mode).decode(&samples[..(mode.decode_at() * SAMPLE_RATE) as usize], 3);
    for freq in [2111, 2092] {
        let text = recordings::reference_at(&fx[7].1, freq);
        let mut hits = rows.iter().filter(|r| r.text == text);
        let row = hits
            .next()
            .unwrap_or_else(|| panic!("missed reference at {freq} Hz"));
        assert!((row.freq - freq).abs() <= 5 && row.ap == 0, "incorrect decode at {freq} Hz");
        assert!(hits.next().is_none(), "duplicate at {freq} Hz");
    }
}

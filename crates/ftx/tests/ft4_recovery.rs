use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};
use std::f64::consts::TAU;

const MODE: FtxMode = FtxMode::Ft4;
const MESSAGE: &str = "CQ KD0TST DM79";
const FS: f64 = 12_000.0;

fn noise(seed: u64) -> Vec<f32> {
    let mut state = seed;
    let mut uniform = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((state >> 11) as f64 + 0.5) / (1_u64 << 53) as f64
    };
    (0..(MODE.decode_at() * FS) as usize / 2)
        .flat_map(|_| {
            let magnitude = 0.03 * (-2.0 * uniform().ln()).sqrt();
            let (sin, cos) = (TAU * uniform()).sin_cos();
            [(magnitude * cos) as f32, (magnitude * sin) as f32]
        })
        .collect()
}

fn add_signal(samples: &mut [f32], hz: f64, start: usize, snr: f64) {
    let (tones, _) = FtxEncoder::tones(MESSAGE, MODE).unwrap();
    let wave = FtxEncoder::audio(&tones, MODE, hz, FS);
    let gain = 0.03 * (2.0_f64 * 2500.0 / 6000.0).sqrt() * 10.0_f64.powf(snr / 20.0);
    for (dest, value) in samples[start..].iter_mut().zip(wave) {
        *dest += (gain * f64::from(value)) as f32;
    }
}

#[test]
fn deep_ft4_recovers_weak_signals_with_a_stable_carrier_phase() {
    // Both frames place a clean -18.5 dB signal between the coarse frequency
    // bins. The Costas pilots supply a phase estimate for the weak data tones.
    for (seed, hz) in [(32, 1292.374), (60, 1609.25)] {
        let mut samples = noise(seed);
        add_signal(&mut samples, hz, 5863, -18.5);
        let rows = FtxDecoder::new(MODE).decode(&samples, 3);
        assert_eq!(rows.len(), 1, "seed {seed}: {rows:?}");
        assert_eq!(rows[0].text, MESSAGE);
        assert_eq!(rows[0].ap, 0);
        assert!((f64::from(rows[0].freq) - hz).abs() <= 3.0, "{rows:?}");
    }
}

#[test]
fn ft4_recovers_a_missed_sync_candidate_without_history() {
    let mut samples = noise(63);
    add_signal(&mut samples, 1292.374, 5863, -18.5);
    for (depth, limit) in [(2, 16), (3, 60)] {
        let (rows, trace) = FtxDecoder::new(MODE).decode_traced(&samples, depth);
        assert_eq!(rows.len(), 1, "depth {depth}: {rows:?}");
        assert_eq!(rows[0].text, MESSAGE);
        assert_eq!(rows[0].ap, 0);
        assert!(rows[0].freq.abs_diff(1292) <= 3);
        let retries = trace.iter().filter(|c| c.kind == 3).count();
        assert!((1..=limit).contains(&retries));
        if depth == 3 {
            assert!(trace.iter().any(|c| c.pass == 0 && c.rank == 299));
            for c in trace.iter().filter(|c| c.kind == 0) {
                assert!(c.rank < 300 || c.score >= 8);
            }
        }
    }
}

#[test]
fn ft4_rejects_seeded_white_noise() {
    for depth in [2, 3] {
        for seed in [32, 60] {
            let rows = FtxDecoder::new(MODE).decode(&noise(seed), depth);
            assert!(rows.is_empty(), "depth {depth}, seed {seed}: {rows:?}");
        }
    }
}

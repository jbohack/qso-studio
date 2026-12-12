use super::{audio, decode, decode_frame, payload, polar};
use std::f32::consts::TAU;

// Observed 127 data symbols from the WSJT-X sfoxsim reference encoder.
// The STANDARD fixture uses a zero verification value.
const STANDARD: [usize; 127] = [
    63, 31, 115, 0, 63, 31, 6, 4, 59, 43, 66, 4, 110, 47, 7, 53, 15, 75, 119, 115, 15, 108, 126,
    28, 35, 20, 44, 12, 32, 97, 67, 70, 124, 56, 100, 64, 79, 75, 87, 119, 50, 71, 97, 30, 59, 95,
    13, 18, 20, 13, 56, 82, 39, 89, 119, 14, 114, 25, 87, 119, 45, 112, 17, 53, 12, 47, 64, 115,
    79, 105, 118, 52, 13, 30, 116, 114, 27, 92, 114, 55, 11, 76, 115, 55, 72, 45, 57, 27, 34, 22,
    45, 77, 98, 37, 1, 0, 60, 123, 36, 64, 76, 78, 84, 52, 119, 1, 36, 27, 61, 95, 11, 99, 99, 121,
    79, 101, 19, 107, 67, 122, 0, 104, 37, 69, 28, 71, 32,
];
const COMPOUND: [usize; 127] = [
    102, 74, 16, 11, 47, 65, 120, 4, 50, 40, 58, 87, 58, 127, 18, 16, 28, 86, 112, 89, 116, 47, 32,
    37, 85, 48, 73, 84, 28, 117, 57, 12, 75, 11, 88, 83, 80, 53, 3, 18, 60, 78, 108, 101, 22, 92,
    7, 20, 6, 31, 15, 9, 60, 83, 108, 59, 108, 94, 40, 110, 7, 94, 27, 11, 46, 3, 12, 51, 3, 59, 0,
    73, 60, 39, 96, 41, 80, 67, 44, 122, 53, 126, 13, 0, 57, 52, 57, 9, 58, 94, 114, 75, 23, 40,
    102, 19, 23, 86, 80, 127, 104, 91, 111, 75, 38, 85, 34, 15, 104, 116, 45, 106, 59, 35, 102, 68,
    101, 92, 97, 3, 23, 36, 7, 101, 24, 23, 80,
];

fn uniform(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    // Avoid zero for the Box-Muller transform.
    ((*seed >> 8).max(1) as f32) / (1 << 24) as f32
}

fn noise(seed: u32) -> Vec<f32> {
    let mut seed = seed;
    let mut samples = vec![0.0; 166_800];
    for pair in samples.as_chunks_mut::<2>().0 {
        let radius = (-2.0 * uniform(&mut seed).ln()).sqrt();
        let (sin, cos) = (TAU * uniform(&mut seed)).sin_cos();
        pair[0] = radius * sin;
        pair[1] = radius * cos;
    }
    samples
}

fn gfsk_step(sample: usize) -> f32 {
    // The positive half of the integral of a Gaussian with SuperFox BT=8.
    // This numerical approximation is only used to synthesize test audio.
    const STEPS: usize = 128;
    let band_time = 8.0 * std::f32::consts::PI * (2.0 / std::f32::consts::LN_2).sqrt();
    let x = sample as f32 * band_time / 1024.0;
    if x >= 4.0 {
        return 1.0;
    }
    let width = x / STEPS as f32;
    let integral: f32 = (0..STEPS)
        .map(|i| (-(width * (i as f32 + 0.5)).powi(2)).exp())
        .sum();
    0.5 + integral * width / std::f32::consts::PI.sqrt()
}

fn mix_frame(samples: &mut [f32], data: [usize; 127], start: usize, frequency: f32, snr: f32) {
    const SYNC_ONE_BASED: [usize; 24] = [
        1, 2, 4, 7, 11, 16, 22, 29, 37, 39, 42, 43, 45, 48, 52, 57, 63, 70, 78, 80, 83, 84, 86, 89,
    ];
    let mut data = data.into_iter();
    let tones: [f32; 151] = std::array::from_fn(|i| {
        if SYNC_ONE_BASED.contains(&(i + 1)) {
            0.0
        } else {
            (data.next().unwrap() + 1) as f32
        }
    });
    let amp = (2.0 * 2500.0 / 6000.0_f32).sqrt() * 10.0_f32.powf(snr / 20.0);
    let mut phase = 0.0;
    let steps: [f32; 512] = std::array::from_fn(gfsk_step);
    for (i, &tone) in tones.iter().enumerate() {
        let previous = tones.get(i.wrapping_sub(1)).copied().unwrap_or(tone);
        let next = tones.get(i + 1).copied().unwrap_or(tone);
        for n in 0..1024 {
            let offset = if n < 512 {
                tone + (previous - tone) * (1.0 - steps[n])
            } else {
                tone + (next - tone) * (1.0 - steps[1023 - n])
            };
            if let Some(sample) = samples.get_mut(start + i * 1024 + n) {
                *sample += amp * f32::sin(phase);
            }
            phase = (phase + TAU * (frequency / audio::SAMPLE_RATE + offset / 1024.0)) % TAU;
        }
    }
}

#[test]
fn reference_symbols_decode_from_noisy_13_9_second_slot() {
    let mut samples = noise(1729);
    mix_frame(&mut samples, STANDARD, 9_424, 775.0, -13.0);
    let (rows, verification) = decode_frame(&samples);
    assert!(verification.is_none());
    assert_eq!(
        rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
        [
            "W0AAA K1JT RR73",
            "W1BBB K1JT RR73",
            "W5FFF K1JT -18",
            "W6GGG K1JT -15",
            "CQ K1JT",
        ]
    );
    assert!(rows
        .iter()
        .all(|row| { (row.freq - 775).abs() <= 1 && row.dt == 0.3 && (row.snr + 13).abs() <= 3 }));
}

#[test]
fn compound_cq_uses_the_full_callsign_and_grid() {
    let mut samples = noise(7919);
    mix_frame(&mut samples, COMPOUND, 7_024, 701.5, -8.0);
    let (rows, verification) = decode_frame(&samples);
    assert!(verification.is_none());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "CQ KH1/K1ABC FN20");
    assert!((rows[0].freq - 702).abs() <= 1);
}

#[test]
fn rejects_noise_silence_carrier_and_malformed_capture() {
    for seed in [3, 21, 137, 2309] {
        assert!(decode(&noise(seed)).is_empty());
    }
    let mut samples = noise(371);
    for (index, sample) in samples.iter_mut().enumerate() {
        *sample += 2.0 * (TAU * 755.0 * index as f32 / audio::SAMPLE_RATE).sin();
    }
    assert!(decode(&samples).is_empty());
    samples.fill(0.0);
    assert!(decode(&samples).is_empty());
    samples[2] = f32::NAN;
    assert!(decode(&samples).is_empty());
    assert!(decode(&samples[..1200]).is_empty());
}

#[test]
fn checksum_and_verification_value_are_independent_of_display_rows() {
    let mut powers = vec![[0.0; polar::Q]; polar::WORD];
    for (row, symbol) in powers[1..].iter_mut().zip(STANDARD) {
        row[symbol] = 100.0;
    }
    let likelihoods = polar::likelihoods(&powers, 1.0);
    let (mut message, _) = polar::decode(&likelihoods);
    assert!(payload::checksum_matches(&message));
    let (before, absent) = payload::unpack(&message, -8, 0.3, 775).unwrap();
    assert!(absent.is_none());

    // Dummy value for this local test. A changed payload with the transmitted
    // checksum must be rejected before unpacking reaches the caller.
    let dummy = 42;
    for offset in 0..20 {
        let index = 306 + offset;
        message[index / 7] |= (((dummy >> (19 - offset)) & 1) as u8) << (6 - index % 7);
    }
    assert!(!payload::checksum_matches(&message));
    let (after, verification) = payload::unpack(&message, -8, 0.3, 775).unwrap();
    assert_eq!(after, before);
    assert!(verification.is_some_and(|(call, code)| call == "K1JT" && code == dummy));
}

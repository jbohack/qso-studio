use std::f64::consts::TAU;
use std::time::{Duration, Instant};

use qso_common::FtxMode;
use qso_ftx::{Ft2Decoder, Ft2Encoder};

const RATE: usize = 12_000;
const NOISE_RMS: f64 = 0.03;

struct Signal {
    text: &'static str,
    frequency: i32,
    start: f64,
    snr: f64,
}

struct Case {
    name: &'static str,
    audio: Vec<f32>,
    signals: Vec<Signal>,
    min_decodes: usize,
}

impl Case {
    fn new(name: &'static str, mut seed: u64, min_decodes: usize, signals: Vec<Signal>) -> Self {
        let mut uniform = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
        };
        let mut audio: Vec<_> = (0..(FtxMode::Ft2.decode_at() * RATE as f64).round() as usize)
            .map(|_| ((-2.0 * uniform().ln()).sqrt() * (TAU * uniform()).cos() * NOISE_RMS) as f32)
            .collect();
        for signal in &signals {
            let (tones, text) = Ft2Encoder::tones(signal.text).unwrap();
            assert_eq!(text, signal.text);
            let wave = Ft2Encoder::audio(&tones, f64::from(signal.frequency), RATE as f64);
            let offset = (signal.start * RATE as f64).round() as usize;
            let noise_power = NOISE_RMS.powi(2) * 2500.0 / (RATE as f64 / 2.0);
            let amplitude = (2.0 * noise_power * 10.0_f64.powf(signal.snr / 10.0)).sqrt() as f32;
            for (sample, value) in audio[offset..].iter_mut().zip(wave) {
                *sample += amplitude * value;
            }
        }
        Self {
            name,
            audio,
            signals,
            min_decodes,
        }
    }
}

#[test]
#[ignore = "release benchmark: run with --ignored --nocapture"]
fn ft2_receive_benchmark() {
    let cases = [
        Case::new("noise", 7, 0, vec![]),
        Case::new("noise", 31, 0, vec![]),
        Case::new(
            "weak",
            11,
            0,
            vec![
                Signal {
                    text: "CQ KD0TST DM79",
                    frequency: 163,
                    start: 0.476,
                    snr: -15.0,
                },
                Signal {
                    text: "CQ K1ABC FN42",
                    frequency: 2998,
                    start: 0.451,
                    snr: -15.0,
                },
            ],
        ),
        Case::new(
            "weak",
            23,
            0,
            vec![
                Signal {
                    text: "K1ABC KD0TST -11",
                    frequency: 511,
                    start: 0.583,
                    snr: -17.0,
                },
                Signal {
                    text: "KD0TST K1ABC R-09",
                    frequency: 1429,
                    start: 0.449,
                    snr: -16.0,
                },
                Signal {
                    text: "CQ K1ABC FN42",
                    frequency: 2523,
                    start: 0.510,
                    snr: -14.0,
                },
            ],
        ),
        Case::new(
            "crowded",
            59,
            3,
            vec![
                Signal {
                    text: "CQ KD0TST DM79",
                    frequency: 1202,
                    start: 0.476,
                    snr: 4.0,
                },
                Signal {
                    text: "CQ K1ABC FN42",
                    frequency: 1358,
                    start: 0.379,
                    snr: -14.0,
                },
                Signal {
                    text: "K1ABC KD0TST -11",
                    frequency: 1601,
                    start: 0.604,
                    snr: -9.0,
                },
                Signal {
                    text: "KD0TST K1ABC R-09",
                    frequency: 1721,
                    start: 0.649,
                    snr: -7.0,
                },
            ],
        ),
        Case::new(
            "cutoff",
            43,
            1,
            vec![
                Signal {
                    text: "KD0TST K1ABC R-09",
                    frequency: 489,
                    start: 0.752,
                    snr: -11.0,
                },
                Signal {
                    text: "CQ K1ABC FN42",
                    frequency: 2553,
                    start: 0.816,
                    snr: -10.0,
                },
            ],
        ),
    ];
    let repeats = 7;
    let mut decoder = Ft2Decoder::new();
    for depth in [2, 3] {
        let mut all_times = Vec::new();
        let mut total_found = 0;
        let mut total_expected = 0;
        for case in &cases {
            decoder.decode(&case.audio, depth);
            let mut times = Vec::new();
            let mut found = Vec::new();
            for repeat in 0..repeats {
                let start = Instant::now();
                let rows = decoder.decode(&case.audio, depth);
                times.push(start.elapsed());
                let mut texts = Vec::new();
                for row in &rows {
                    let signal = case
                        .signals
                        .iter()
                        .find(|signal| signal.text == row.text)
                        .unwrap_or_else(|| {
                            panic!("depth {depth} {} false decode: {row:?}", case.name)
                        });
                    assert!((signal.frequency - row.freq).abs() <= 6, "{row:?}");
                    assert!(
                        (signal.start - (row.dt + Ft2Decoder::NOMINAL_START)).abs() <= 0.04,
                        "{row:?}"
                    );
                    texts.push(row.text.clone());
                }
                texts.sort_unstable();
                assert!(
                    texts.windows(2).all(|pair| pair[0] != pair[1]),
                    "duplicate decodes: {texts:?}"
                );
                if repeat == 0 {
                    found = texts;
                } else {
                    assert_eq!(found, texts, "depth {depth} {}", case.name);
                }
            }
            assert!(
                found.len() >= case.min_decodes,
                "depth {depth} {}: {found:?}",
                case.name
            );
            times.sort_unstable();
            all_times.extend(&times);
            total_expected += case.signals.len();
            total_found += found.len();
            println!(
                "depth {depth} {} {}/{} median {:?}, max {:?}: {found:?}",
                case.name,
                found.len(),
                case.signals.len(),
                times[repeats / 2],
                times[repeats - 1]
            );
        }
        all_times.sort_unstable();
        let mean = all_times.iter().sum::<Duration>() / all_times.len() as u32;
        println!("depth {depth} {total_found}/{total_expected}, 0 false, mean {mean:?}, median {:?}, max {:?}",
            all_times[all_times.len() / 2], all_times.last().unwrap());
    }
}

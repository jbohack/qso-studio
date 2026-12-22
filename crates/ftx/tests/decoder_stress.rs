//! Deterministic FT8 and FT4 stress test. No recordings, radio or station data.
//! cargo test --locked --release -p qso-ftx --test decoder_stress -- --ignored --nocapture
//! QSO_STUDIO_STRESS_PASSES increases the seed sweep, QSO_STUDIO_REPLAY_DEPTH
//! selects depth 1–3 (default 2), and QSO_STUDIO_STRESS_JT9=1 compares offline jt9.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode, JT9Context, JT9Decoder, Raw};

const SAMPLE_RATE: f64 = 12_000.0;
const NOISE_RMS: f64 = 0.03;
const SNRS: [i32; 5] = [-10, -14, -18, -22, -26];
const MESSAGE_PAIRS: [(&str, &str); 4] = [
    ("CQ K1ABC FN42", "CQ KD0TST DM79"),
    ("CQ DX KD0TST DM79", "CQ DX K1ABC FN42"),
    ("K1ABC KD0TST -12", "KD0TST K1ABC R-08"),
    ("KD0TST K1ABC FN42", "K1ABC KD0TST 73"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Scenario {
    Clean,
    Fading,
    Drift,
    Overlap,
    NearFar,
    Noise,
}

#[derive(Clone, Copy)]
struct Signal {
    message: &'static str,
    snr: i32,
    hz: f64,
    dt: f64,
    fade_phase: Option<f64>,
    drift: f64,
}

struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f64 {
        // SplitMix64 with a separate reproducible seed for each mode and slot.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((x ^ (x >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn gaussian_pair(&mut self) -> [f64; 2] {
        let radius = (-2.0 * (1.0 - self.uniform()).ln()).sqrt();
        let (sin, cos) = (TAU * self.uniform()).sin_cos();
        [radius * sin, radius * cos]
    }
}

fn signals(mode: FtxMode, scenario: Scenario, snr: i32, pair: usize, rng: &mut Rng) -> Vec<Signal> {
    if scenario == Scenario::Noise {
        return Vec::new();
    }
    let (first, second) = MESSAGE_PAIRS[pair % MESSAGE_PAIRS.len()];
    let direction = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
    let primary = Signal {
        message: first,
        snr,
        hz: 300.0 + 2400.0 * rng.uniform(),
        dt: -0.20 + 0.70 * rng.uniform(),
        fade_phase: (scenario == Scenario::Fading).then(|| TAU * rng.uniform()),
        drift: if scenario == Scenario::Drift {
            direction * 12.0 / mode.tx_duration()
        } else {
            0.0
        },
    };
    let mut result = vec![primary];
    if matches!(scenario, Scenario::Overlap | Scenario::NearFar) {
        result.push(Signal {
            message: second,
            snr: if scenario == Scenario::NearFar {
                0
            } else {
                snr
            },
            // Shift by half the occupied bandwidth, ensuring time-frequency overlap.
            hz: primary.hz + direction * f64::from(mode.bandwidth()) / 2.0,
            dt: primary.dt + 0.13,
            ..primary
        });
    }
    result
}

fn synthesize(mode: FtxMode, signals: &[Signal], rng: &mut Rng) -> Vec<f32> {
    let len = (mode.decode_at() * SAMPLE_RATE) as usize;
    let mut samples: Vec<_> = std::iter::repeat_with(|| rng.gaussian_pair())
        .flatten()
        .take(len)
        .map(|noise| noise * NOISE_RMS)
        .collect();
    for signal in signals {
        let (tones, _) = FtxEncoder::tones(signal.message, mode).expect("valid synthetic message");
        let audio = FtxEncoder::audio(&tones, mode, signal.hz, SAMPLE_RATE);
        assert!(!audio.is_empty());
        let offset = ((FtxMode::TX_START + signal.dt) * SAMPLE_RATE).round() as usize;
        assert!(
            offset + audio.len() <= len,
            "synthetic transmission clipped"
        );
        // A real white noise source has NOISE_RMS² power over its 6 kHz
        // Nyquist bandwidth. Set mean signal power relative to 2.5 kHz of noise.
        let power =
            NOISE_RMS.powi(2) * (2500.0 / 6000.0) * 10_f64.powf(f64::from(signal.snr) / 10.0);
        let midpoint = mode.tx_duration() / 2.0;
        let waveform: Vec<_> = (0..audio.len())
            .map(|i| {
                let time = i as f64 / SAMPLE_RATE;
                // Time warp makes the carrier frequency linear in time. Its
                // midpoint frequency is the reference, with a 12 Hz full sweep.
                let at = (i as f64
                    + SAMPLE_RATE * signal.drift * time * (time - 2.0 * midpoint)
                        / (2.0 * signal.hz))
                    .clamp(0.0, (audio.len() - 1) as f64);
                let index = at as usize;
                let a = f64::from(audio[index]);
                let b = f64::from(audio[(index + 1).min(audio.len() - 1)]);
                let envelope = signal.fade_phase.map_or(1.0, |phase| {
                    // Two fades per transmission with roughly 20 dB peak-to-null depth.
                    0.55 + 0.45 * (phase + 2.0 * TAU * time / mode.tx_duration()).cos()
                });
                envelope * (a + (at - index as f64) * (b - a))
            })
            .collect();
        let mean_square = waveform.iter().map(|s| s * s).sum::<f64>() / waveform.len() as f64;
        let gain = (power / mean_square).sqrt();
        for (dest, sample) in samples[offset..].iter_mut().zip(waveform) {
            *dest += gain * sample;
        }
    }
    // The same PCM grid is used by both decoders. The jt9 wrapper appends
    // silent padding to the full nominal period for the WAV container.
    samples
        .into_iter()
        .map(|s| {
            assert!(s.abs() < 1.0, "synthetic sample clipped");
            (s * 32767.0).round() as f32 / 32767.0
        })
        .collect()
}

#[test]
fn ft4_snr_with_a_strong_neighbour() {
    let mode = FtxMode::Ft4;
    let mut sent = calibration_signals([710.0, 1200.0, 1870.0, 2170.0]);
    // Keep the same noise realization and three fixed signals. Raising the
    // fourth signal should not raise the fitted noise under its neighbours.
    sent[0].snr = -12;
    sent[1].snr = -6;
    let mut decoder = FtxDecoder::new(mode);
    for level in [0, 12, 23] {
        sent[2].snr = level;
        let samples = synthesize(mode, &sent, &mut Rng(492));
        let rows = decoder.decode(&samples, 2);
        for signal in &sent {
            let row = rows
                .iter()
                .find(|r| r.text == signal.message)
                .expect("FT4 signal");
            assert!(
                (row.snr - signal.snr).abs() <= 2,
                "neighbour {level} dB, expected {} dB at {} Hz, got {}",
                signal.snr,
                signal.hz,
                row.snr
            );
        }
    }
}

#[test]
fn ft4_snr_tracks_known_power_in_2500_hz() {
    let mode = FtxMode::Ft4;
    let mut decoder = FtxDecoder::new(mode);
    for (seed, snr) in [(2, -16), (4, -12), (7, -6), (9, 0), (11, 12), (13, 23)] {
        let mut rng = Rng(seed);
        let sent = signals(mode, Scenario::Clean, snr, 0, &mut rng);
        let samples = synthesize(mode, &sent, &mut rng);
        let rows = decoder.decode(&samples, 2);
        let row = rows
            .iter()
            .find(|r| r.text == sent[0].message)
            .expect("FT4 signal");
        assert!((row.snr - snr).abs() <= 1, "expected {snr} dB, got {row:?}");
    }
}

#[test]
fn ft8_snr_tracks_known_power_in_2500_hz() {
    let mode = FtxMode::Ft8;
    let mut decoder = FtxDecoder::new(mode);
    let mut rng = Rng(421);
    for (hz, snr) in [
        (412.0, -5),
        (869.0, -15),
        (1284.0, -20),
        (1702.0, 5),
        (2119.0, -10),
        (2652.0, 0),
    ] {
        let signal = Signal {
            message: "CQ KD0TST DM79",
            snr,
            hz,
            dt: 0.0,
            fade_phase: None,
            drift: 0.0,
        };
        let samples = synthesize(mode, &[signal], &mut rng);
        let rows = decoder.decode(&samples, 2);
        let row = rows
            .iter()
            .find(|r| r.text == signal.message)
            .expect("FT8 signal");
        assert!(
            (row.snr - snr).abs() <= 1,
            "{hz} Hz, expected {snr} dB, got {row:?}"
        );
    }
}

fn calibration_signals(frequencies: [f64; 4]) -> Vec<Signal> {
    MESSAGE_PAIRS
        .iter()
        .zip(frequencies)
        .map(|(&(message, _), hz)| Signal {
            message,
            hz,
            snr: -10,
            dt: 0.0,
            fade_phase: None,
            drift: 0.0,
        })
        .collect()
}

#[test]
fn ft8_snr_follows_the_local_noise_floor() {
    let mode = FtxMode::Ft8;
    let sent = calibration_signals([375.0, 1143.0, 1790.0, 2750.0]);
    let mut samples = synthesize(mode, &sent, &mut Rng(916));
    // A first difference attenuates the low end of the band by over 15 dB.
    // Filtering both signal and noise preserves the SNR local to each track.
    for i in (1..samples.len()).rev() {
        samples[i] -= samples[i - 1];
    }
    for depth in [1, 2, 3] {
        let rows = FtxDecoder::new(mode).decode(&samples, depth);
        for signal in &sent {
            let row = rows
                .iter()
                .find(|r| r.text == signal.message)
                .expect("FT8 signal");
            assert!((row.snr - signal.snr).abs() <= 2, "depth {depth}, {row:?}");
        }
    }
}

#[test]
fn ft8_snr_rejects_receiver_filter_skirts() {
    let mode = FtxMode::Ft8;
    let sent = calibration_signals([412.0, 869.0, 1702.0, 2652.0]);
    let samples = synthesize(mode, &sent, &mut Rng(721));
    // A windowed sinc bandpass with flat gain at all four signals and
    // sharp cuts inside the decoder's 100–3100 Hz search range.
    let taps: Vec<_> = (-120..=120)
        .map(|i| {
            let t = TAU * f64::from(i) / SAMPLE_RATE;
            let sinc = |hz: f64| if i == 0 { hz } else { (hz * t).sin() / t };
            let window = 0.5 + 0.5 * (TAU * f64::from(i) / 240.0).cos();
            (2.0 * (sinc(2850.0) - sinc(275.0)) * window / SAMPLE_RATE) as f32
        })
        .collect();
    let filtered: Vec<f32> = samples
        .windows(taps.len())
        .map(|v| v.iter().zip(&taps).map(|(a, b)| a * b).sum())
        .collect();
    let rows = FtxDecoder::new(mode).decode(&filtered, 2);
    for signal in &sent {
        let row = rows
            .iter()
            .find(|r| r.text == signal.message)
            .expect("FT8 signal");
        assert!((row.snr - signal.snr).abs() <= 2, "{row:?}");
    }
}

#[test]
fn overlapping_ft8_tracks_do_not_invent_a_third_transmitter() {
    // The longer coherent search previously accepted a spurious CRC-valid
    // message far from both signals in this seeded overlap.
    let mode = FtxMode::Ft8;
    let mut rng = Rng(93 * 0x10_0000);
    let sent = signals(mode, Scenario::Overlap, -14, 95, &mut rng);
    let samples = synthesize(mode, &sent, &mut rng);
    let rows = FtxDecoder::new(mode).decode(&samples, 3);
    assert_eq!(rows.len(), sent.len(), "{rows:?}");
    for signal in sent {
        assert!(
            rows.iter()
                .any(|r| r.text == signal.message && (f64::from(r.freq) - signal.hz).abs() <= 5.0),
            "{rows:?}"
        );
    }
}

#[test]
fn deep_ft8_recovers_a_faint_signal_in_a_shared_band() {
    // The weak packet overlaps half the stronger packet's occupied band.
    let mode = FtxMode::Ft8;
    let sent = [
        Signal {
            message: "CQ KD0TST DM79",
            snr: -22,
            hz: 1292.374,
            dt: -0.005,
            fade_phase: None,
            drift: 0.0,
        },
        Signal {
            message: "CQ K1ABC FN42",
            snr: -14,
            hz: 1314.25,
            dt: 0.124,
            fade_phase: None,
            drift: 0.0,
        },
    ];
    let samples = synthesize(mode, &sent, &mut Rng(13));
    let rows = FtxDecoder::new(mode).decode(&samples, 3);
    assert_eq!(rows.len(), sent.len(), "{rows:?}");
    for signal in sent {
        assert!(
            rows.iter().any(|r| {
                r.ap == 0
                    && r.text == signal.message
                    && (f64::from(r.freq) - signal.hz).abs() <= 5.0
            }),
            "{rows:?}"
        );
    }
}

#[test]
fn normal_ft4_resolves_coupled_time_and_frequency_offsets() {
    // The best frequency at the coarse start can lead away from the peak
    // that recovers the packet. The first three cases need the joint
    // search. The last two need the fixed-start retry after a competing peak.
    let mode = FtxMode::Ft4;
    for (seed, snr) in [(32, -16), (81, -16), (105, -16), (188, -17), (196, -17)] {
        let mut rng = Rng(seed);
        let sent = signals(mode, Scenario::Clean, snr, 0, &mut rng);
        let samples = synthesize(mode, &sent, &mut rng);
        let rows = FtxDecoder::new(mode).decode(&samples, 2);
        assert_eq!(rows.len(), 1, "seed {seed}: {rows:?}");
        assert_eq!(rows[0].text, sent[0].message);
        assert!((f64::from(rows[0].freq) - sent[0].hz).abs() <= 5.0);
    }
}

#[test]
fn normal_ft4_recovers_weak_uncued_signals() {
    // These clean signals fail ordinary LDPC at Normal. Ranking unreliable
    // bits and the coherent windows recover them without assumed message bits.
    let mode = FtxMode::Ft4;
    for (seed, snr) in [(2, -18), (3, -18), (3, -19), (12, -19)] {
        let mut rng = Rng(seed);
        let sent = signals(mode, Scenario::Clean, snr, 0, &mut rng);
        let samples = synthesize(mode, &sent, &mut rng);
        for depth in [2, 3] {
            let rows = FtxDecoder::new(mode).decode(&samples, depth);
            assert_eq!(rows.len(), 1, "seed {seed}, depth {depth}: {rows:?}");
            assert_eq!(rows[0].text, sent[0].message);
            assert_eq!(rows[0].ap, 0);
            assert!((f64::from(rows[0].freq) - sent[0].hz).abs() <= 5.0);
        }
        let noise = synthesize(mode, &[], &mut Rng(seed));
        assert!(FtxDecoder::new(mode).decode(&noise, 2).is_empty(), "seed {seed}");
    }
}

#[test]
fn deep_ft4_refines_frequency_between_coarse_bins() {
    let mode = FtxMode::Ft4;
    // The coarse 1/8-tone search can only report 1500 or 1503 Hz here.
    let signal = Signal {
        message: "CQ KD0TST DM79",
        snr: -6,
        hz: 1501.0,
        dt: 0.05,
        fade_phase: None,
        drift: 0.0,
    };
    let audio = synthesize(mode, &[signal], &mut Rng(2026));
    let rows = FtxDecoder::new(mode).decode(&audio, 3);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].text, signal.message);
    assert_eq!(rows[0].freq, 1501);
}

#[test]
fn deep_ft8_covers_the_highest_base_frequencies() {
    // Tone zero is in the search range, but the upper tones go past 3100 Hz.
    let mode = FtxMode::Ft8;
    let signal = Signal {
        message: "CQ KD0TST DM79",
        snr: -18,
        hz: 3070.25,
        dt: 0.05,
        fade_phase: None,
        drift: 0.0,
    };
    let audio = synthesize(mode, &[signal], &mut Rng(2026));
    let rows = FtxDecoder::new(mode).decode(&audio, 3);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].text, signal.message);
    assert_eq!(rows[0].ap, 0);
    assert!(rows[0].freq.abs_diff(3070) <= 3);
}

#[test]
fn recovers_weak_uncued_ft8_with_data_in_both_halves() {
    let mode = FtxMode::Ft8;
    let offset = 6339;
    let signal = Signal {
        message: "CQ K1ABC FN42",
        snr: -23,
        hz: 1605.14,
        dt: offset as f64 / SAMPLE_RATE - FtxMode::TX_START,
        fade_phase: None,
        drift: 0.0,
    };
    let complete = synthesize(mode, &[signal], &mut Rng(29_229));
    let noise = synthesize(mode, &[], &mut Rng(29_229));
    let mut sync_only = noise.clone();
    for block in 0..3 {
        let start = offset + block * 36 * 1920;
        let range = start..start + 7 * 1920;
        sync_only[range.clone()].copy_from_slice(&complete[range]);
    }

    for depth in [2, 3] {
        let rows = FtxDecoder::new(mode).decode(&complete, depth);
        assert_eq!(rows.len(), 1, "depth {depth}: {rows:?}");
        assert_eq!(rows[0].text, signal.message);
        assert_eq!(rows[0].ap, 0);
        assert!(rows[0].freq.abs_diff(signal.hz.round() as i32) <= 5);
        assert!(FtxDecoder::new(mode).decode(&noise, depth).is_empty());
        assert!(FtxDecoder::new(mode).decode(&sync_only, depth).is_empty());
    }
}

#[test]
fn ft8_history_requires_fresh_audio() {
    let mode = FtxMode::Ft8;
    let mut decoder = FtxDecoder::new(mode);
    let original = Signal {
        message: "CQ KD0TST DM79",
        snr: -8,
        hz: 1537.2,
        dt: 0.04,
        fade_phase: None,
        drift: 0.0,
    };
    let next = Signal {
        message: "K1ABC KD0TST DM79",
        snr: -18,
        ..original
    };
    let earlier = synthesize(mode, &[original], &mut Rng(27));
    let intervening = synthesize(mode, &[], &mut Rng(28));
    let noise = synthesize(mode, &[], &mut Rng(29));
    let fresh = synthesize(mode, &[next], &mut Rng(30));

    // Populate the same-parity history before each independent third-slot check.
    for (reset, samples, expected) in [
        (false, &noise, None),
        (false, &fresh, Some(next.message)),
        (true, &noise, None),
    ] {
        decoder.clear_history();
        assert!(decoder
            .decode(&earlier, 1)
            .iter()
            .any(|row| row.text == original.message));
        assert!(decoder.decode(&intervening, 1).is_empty());
        if reset {
            decoder.clear_history();
        }
        let rows = decoder.decode(samples, 3);
        if let Some(message) = expected {
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].text, message);
            assert_eq!(rows[0].ap, 0);
            assert!((rows[0].freq - 1537).abs() <= 5);
        } else {
            assert!(rows.is_empty(), "{rows:?}");
        }
    }
}

#[test]
fn ft8_history_recovers_a_new_report_and_a_return_to_cq() {
    let mode = FtxMode::Ft8;
    let previous = Signal {
        message: "K1ABC KD0TST -12",
        snr: -8,
        hz: 1537.2,
        dt: 0.04,
        fade_phase: None,
        drift: 0.0,
    };
    let earlier = synthesize(mode, &[previous], &mut Rng(100));
    let intervening = synthesize(mode, &[], &mut Rng(101));
    for (message, snr, seed) in [
        ("CQ KD0TST DM79", -24, 200),
        ("K1ABC KD0TST R-08", -25, 228),
    ] {
        let current = Signal {
            message,
            snr,
            ..previous
        };
        let samples = synthesize(mode, &[current], &mut Rng(seed));
        let mut decoder = FtxDecoder::supplemental(mode);
        assert_eq!(decoder.decode(&earlier, 1)[0].text, previous.message);
        assert!(decoder.decode(&intervening, 1).is_empty());
        let rows = decoder.decode(&samples, 3);
        assert_eq!(rows.len(), 1, "{message} {rows:?}");
        assert_eq!(rows[0].text, message);
        assert_eq!(rows[0].ap, Raw::NATIVE_HISTORY);
        decoder.clear_history();
        assert!(decoder.decode(&samples, 3).is_empty());
    }
}

#[test]
fn deep_history_reads_a_new_report_under_an_overlapping_station() {
    for (mode, snr, spacing) in [(FtxMode::Ft8, -23, 24.0), (FtxMode::Ft4, -18, 39.0)] {
        let previous = Signal {
            message: "K1ABC KD0TST -12",
            snr: -8,
            hz: 1537.2,
            dt: 0.04,
            fade_phase: None,
            drift: 0.0,
        };
        let weak = Signal {
            message: "K1ABC KD0TST R-08",
            snr,
            ..previous
        };
        let neighbor = Signal {
            message: "CQ K1ABC FN42",
            hz: weak.hz + spacing,
            dt: 0.16,
            snr: -9,
            ..previous
        };
        let earlier = synthesize(mode, &[previous], &mut Rng(100));
        let intervening = synthesize(mode, &[], &mut Rng(101));
        let current = synthesize(mode, &[weak, neighbor], &mut Rng(102));
        let mut decoder = FtxDecoder::supplemental(mode);
        let seed_history = |decoder: &mut FtxDecoder| {
            decoder.clear_history();
            assert_eq!(decoder.decode(&earlier, 1)[0].text, previous.message);
            assert!(decoder.decode(&intervening, 1).is_empty());
        };
        seed_history(&mut decoder);
        let rows = decoder.decode(&current, 3);
        assert_eq!(rows.len(), 2, "{mode} {rows:?}");
        assert!(rows.iter().any(|r| r.text == neighbor.message && r.ap == 0));
        assert!(
            rows.iter().any(|r| {
                r.text == weak.message && r.ap == Raw::NATIVE_HISTORY && r.freq.abs_diff(1537) <= 3
            }),
            "{mode} {rows:?}"
        );

        seed_history(&mut decoder);
        decoder.clear_history();
        let reset = decoder.decode(&current, 3);
        assert_eq!(reset.len(), 1, "{mode} {reset:?}");
        assert_eq!(reset[0].text, neighbor.message);

        // Supply all the known call symbols but none of the new report,
        // CRC or parity. The previous message must not be replayed.
        seed_history(&mut decoder);
        let mut truncated = earlier;
        let end = match mode {
            FtxMode::Ft8 => 26 * 1920,
            FtxMode::Ft4 => 34 * 576,
            FtxMode::Ft2 => unreachable!(),
        };
        let start = ((FtxMode::TX_START + previous.dt) * SAMPLE_RATE).round() as usize;
        truncated[start + end..].copy_from_slice(&intervening[start + end..]);
        assert!(decoder.decode(&truncated, 3).is_empty());
    }
}

#[derive(Default)]
struct Recovery {
    sent: usize,
    found: usize,
}

#[derive(Default)]
struct Stats {
    recovery: BTreeMap<(Scenario, i32), Recovery>,
    elapsed_ms: Vec<f64>,
    unexpected: usize,
    frequency_errors: usize,
    noise_slots: usize,
    noise_decodes: usize,
    failures: usize,
}

impl Stats {
    fn record(
        &mut self,
        label: &str,
        slot: usize,
        scenario: Scenario,
        sent: &[Signal],
        got: &[Raw],
    ) {
        let tolerance = 8.0;
        if scenario == Scenario::Noise {
            self.noise_slots += 1;
            self.noise_decodes += got.len();
        }
        for signal in sent {
            let tally = self.recovery.entry((scenario, signal.snr)).or_default();
            tally.sent += 1;
            tally.found += usize::from(got.iter().any(|row| {
                row.text == signal.message && (f64::from(row.freq) - signal.hz).abs() <= tolerance
            }));
        }
        for row in got {
            match sent.iter().find(|signal| row.text == signal.message) {
                None => {
                    self.unexpected += 1;
                    println!(
                        "{label} slot {slot} {scenario:?}: unexpected {:?} at {} Hz",
                        row.text, row.freq
                    );
                }
                Some(signal) if (f64::from(row.freq) - signal.hz).abs() > tolerance => {
                    self.frequency_errors += 1;
                    println!(
                        "{label} slot {slot} {scenario:?}: {:?} at {} Hz, expected {:.1} Hz",
                        row.text, row.freq, signal.hz
                    );
                }
                Some(_) => {}
            }
        }
    }

    fn report(&mut self, label: &str) {
        self.elapsed_ms.sort_unstable_by(f64::total_cmp);
        let times = &self.elapsed_ms;
        let n = times.len();
        let mean = times.iter().sum::<f64>() / n as f64;
        let median = (times[(n - 1) / 2] + times[n / 2]) / 2.0;
        let p95 = times[(n * 95).div_ceil(100) - 1];
        println!("{label}, {n} slots: mean {mean:.1} ms, median {median:.1} ms, p95 {p95:.1} ms, worst {:.1} ms, failures {}", times[n - 1], self.failures);
        for ((scenario, snr), tally) in &self.recovery {
            println!("  {scenario:?} {snr:>3} dB: {}/{}", tally.found, tally.sent);
        }
        println!("  unexpected messages: {}, frequency errors (>8 Hz): {}, noise-only decodes: {} in {} slots",
            self.unexpected, self.frequency_errors, self.noise_decodes, self.noise_slots);
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("qso-decoder-stress-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).expect("create isolated jt9 scratch directory");
        // This integration test runs in its own process and is its only test.
        std::env::set_var("QSO_STUDIO_DATA", &path);
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("could not remove jt9 scratch directory: {error}");
        }
    }
}

#[test]
#[ignore = "measures decoder latency on synthetic FT8 and FT4 slots"]
fn decoder_stress() {
    let passes = std::env::var("QSO_STUDIO_STRESS_PASSES")
        .map(|s| {
            s.parse::<usize>()
                .expect("expected a positive stress pass count")
        })
        .unwrap_or(1);
    assert!(passes > 0);
    let depth = std::env::var("QSO_STUDIO_REPLAY_DEPTH")
        .map(|s| s.parse::<i32>().expect("expected a depth from 1 to 3"))
        .unwrap_or(2);
    assert!((1..=3).contains(&depth));
    let compare = std::env::var("QSO_STUDIO_STRESS_JT9").as_deref() == Ok("1");
    let _scratch = compare.then(Scratch::new);
    let jt9 = compare.then(|| JT9Decoder::new().expect("install WSJT-X or set QSO_STUDIO_JT9"));
    let context = JT9Context::default();

    println!("Synthetic FT8/FT4 stress, depth {depth}, {passes} passes");
    let mut problems = Vec::new();
    for mode in [FtxMode::Ft8, FtxMode::Ft4] {
        let local_label = format!("{mode} built-in");
        let jt9_label = format!("{mode} jt9 offline");
        let mut decoder = FtxDecoder::new(mode);
        let (mut local, mut offline) = (Stats::default(), Stats::default());
        let cases = SNRS
            .into_iter()
            .flat_map(|snr| {
                [
                    Scenario::Clean,
                    Scenario::Fading,
                    Scenario::Drift,
                    Scenario::NearFar,
                ]
                .map(|scenario| (scenario, snr))
            })
            .chain([
                (Scenario::Overlap, -14),
                (Scenario::Overlap, -18),
                (Scenario::Noise, 0),
                (Scenario::Noise, 0),
            ])
            .collect::<Vec<_>>();
        for slot in 0..passes * cases.len() {
            let (scenario, snr) = cases[slot % cases.len()];
            let seed = ((slot as u64 + 1) * 0x10_0000) | ((mode.proto() as u64) << 56);
            let mut rng = Rng(seed);
            let sent = signals(mode, scenario, snr, slot + slot / cases.len(), &mut rng);
            let samples = synthesize(mode, &sent, &mut rng);

            let start = Instant::now();
            let got = decoder.decode(&samples, depth);
            local
                .elapsed_ms
                .push(start.elapsed().as_secs_f64() * 1000.0);
            local.record(&local_label, slot, scenario, &sent, &got);

            if let Some(jt9) = &jt9 {
                let start = Instant::now();
                let got = jt9.decode(&samples, mode, depth, &context, 10.0);
                offline
                    .elapsed_ms
                    .push(start.elapsed().as_secs_f64() * 1000.0);
                if let Some(got) = got {
                    offline.record(&jt9_label, slot, scenario, &sent, &got);
                } else {
                    offline.failures += 1;
                    offline.record(&jt9_label, slot, scenario, &sent, &[]);
                    println!("{jt9_label} slot {slot} {scenario:?}: process failed or timed out");
                }
            }
        }
        local.report(&local_label);
        if compare {
            offline.report(&jt9_label);
        }
        if local.unexpected + offline.unexpected > 0 {
            problems.push(format!("{mode}: unexpected messages"));
        }
        if local.recovery[&(Scenario::Clean, -10)].found == 0 {
            problems.push(format!(
                "{mode}: built-in did not recover any clean -10 dB signal"
            ));
        }
        if offline.failures > 0 {
            problems.push(format!("{mode}: {} jt9 failures", offline.failures));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("; "));
}

#[test]
fn ft8_recovers_weak_signal_next_to_a_loud_track() {
    // Seeded near-far fixture: the two FT8 transmissions overlap by 38 Hz
    // and their signal powers differ by 37 dB.
    let mut rng = Rng(19_768 + 2 * 0x10_0000);
    let separation = (8.0 + 30.0 * rng.uniform()) as f32;
    let strong_hz = (710.0 + 1600.0 * rng.uniform()) as f32;
    let start = 3500 + (5900.0 * rng.uniform()) as usize;
    let neighbor_start = start as isize + ((rng.uniform() - 0.5) * 2400.0) as isize;
    let mode = FtxMode::Ft8;
    let len = (mode.decode_at() * SAMPLE_RATE) as usize;
    let noise_rms = 0.006;
    let mut samples: Vec<_> = std::iter::repeat_with(|| {
        let [sin, cos] = rng.gaussian_pair();
        [cos, sin]
    })
    .flatten()
    .take(len)
    .map(|v| (noise_rms * v) as f32)
    .collect();

    let signals = [
        (
            "CQ KD0TST DM79",
            strong_hz + separation,
            neighbor_start as usize,
            -19.0,
        ),
        ("CQ K1ABC FN42", strong_hz, start, 18.0),
    ];
    for (message, freq, start, snr) in signals {
        let (tones, _) = FtxEncoder::tones(message, mode).unwrap();
        let wave = FtxEncoder::audio(&tones, mode, f64::from(freq), SAMPLE_RATE);
        let gain = noise_rms * (2.0_f64 * 2500.0 / 6000.0).sqrt() * 10.0_f64.powf(snr / 20.0);
        for (sample, v) in samples[start..].iter_mut().zip(wave) {
            *sample = (f64::from(*sample) + gain * f64::from(v)) as f32;
        }
    }
    for sample in &mut samples {
        *sample = (*sample * 32768.0).round() / 32768.0;
    }

    let rows = FtxDecoder::new(mode).decode(&samples, 3);
    assert_eq!(rows.len(), signals.len(), "{rows:?}");
    for (message, freq, _, _) in signals {
        assert!(
            rows.iter()
                .any(|row| { row.text == message && (row.freq - freq.round() as i32).abs() <= 5 }),
            "missing {message} near {freq:.1} Hz: {rows:?}"
        );
    }
}

#[test]
fn deep_ft8_aligns_a_strong_neighbor_before_subtraction() {
    // Two stations only 11.5 Hz apart, starting 1 ms apart at a 26 dB power difference.
    let mode = FtxMode::Ft8;
    let sent = [
        Signal {
            message: "CQ K1ABC FN42",
            snr: -20,
            hz: 538.410,
            dt: 3656.0 / SAMPLE_RATE,
            fade_phase: None,
            drift: 0.0,
        },
        Signal {
            message: "CQ KD0TST DM79",
            snr: 6,
            hz: 549.891,
            dt: 3644.0 / SAMPLE_RATE,
            fade_phase: None,
            drift: 0.0,
        },
    ];
    let samples = synthesize(mode, &sent, &mut Rng(1_270_865_510_875_446_915));
    let rows = FtxDecoder::new(mode).decode(&samples, 3);
    assert_eq!(rows.len(), sent.len());
    for signal in sent {
        assert!(rows.iter().any(|row| {
            row.text == signal.message
                && row.ap == 0
                && (f64::from(row.freq) - signal.hz).abs() <= 5.0
        }));
    }
}

#[test]
fn deep_ft8_checks_a_marginal_fading_signal_against_the_received_tones() {
    let mode = FtxMode::Ft8;
    let signal = Signal {
        message: "CQ K1ABC FN42",
        snr: -21,
        hz: 400.0,
        dt: 0.01,
        fade_phase: Some(1.5),
        drift: 0.0,
    };
    // A CRC-valid candidate just outside the ordinary OSD limits.
    let samples = synthesize(mode, &[signal], &mut Rng(64));
    let rows = FtxDecoder::new(mode).decode(&samples, 3);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, signal.message);
    assert_eq!(rows[0].ap, 0);
    assert!(rows[0].freq.abs_diff(400) <= 5);

    // Retain all three sync blocks but remove each data half in turn.
    let noise = synthesize(mode, &[], &mut Rng(64));
    let start = ((FtxMode::TX_START + signal.dt) * SAMPLE_RATE).round() as usize;
    for symbol in [7, 43] {
        let mut partial = samples.clone();
        let first = start + symbol * 1920;
        let range = first..first + 29 * 1920;
        partial[range.clone()].copy_from_slice(&noise[range]);
        assert!(FtxDecoder::new(mode).decode(&partial, 3).is_empty());
    }
}

#[test]
fn deep_ft8_subtraction_keeps_a_weak_station_under_a_strong_one() {
    // A window much shorter than a symbol follows the weaker station's
    // energy as well as the strong one's, and subtracts both.
    let signal = |message, snr, hz, dt| Signal {
        message,
        snr,
        hz,
        dt,
        fade_phase: None,
        drift: 0.0,
    };
    for (seed, weak, strong) in [
        (
            34,
            signal("KD0TST K1ABC -06", -20, 974.0, -0.1),
            signal("K1ABC KD0TST -07", -3, 964.0, 0.0),
        ),
        (
            74,
            signal("KD0TST K1ABC R-08", -21, 871.0, 0.2),
            signal("KD0TST K1ABC -06", 0, 879.0, 0.2),
        ),
        (
            5241,
            signal("KD0TST K1ABC R-05", -21, 718.0, 0.1),
            signal("K1ABC KD0TST -01", -5, 737.0, 0.4),
        ),
    ] {
        let samples = synthesize(FtxMode::Ft8, &[strong, weak], &mut Rng(seed));
        let rows = FtxDecoder::new(FtxMode::Ft8).decode(&samples, 3);
        assert_eq!(rows.len(), 2, "seed {seed}: {rows:?}");
        for sent in [weak, strong] {
            assert!(
                rows.iter().any(|row| row.text == sent.message
                    && row.ap == 0
                    && (f64::from(row.freq) - sent.hz).abs() <= 5.0),
                "seed {seed}: missed {} at {} dB",
                sent.message,
                sent.snr
            );
        }
    }
}

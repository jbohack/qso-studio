use std::f64::consts::TAU;

use qso_common::FtxMode;
use qso_ftx::{Decode, EngineContext, Event, Ft2Decoder, Ft2Encoder, FtxDecoder, FtxEncoder, OpMode, QSOEngine};

const RATE: usize = 12_000;

// Extracted by correlating 24 ms symbols in the independent JTDX CE benchmark frame
// 260829_233923.wav, where the truth manifest identifies CQ KG4OJT FM18 at 736 Hz.
// The zero-valued ramps are implicit in JTDX's waveform generator.
const REFERENCE_TONES: &[u8] =
    b"001321033112330313100001202133132210231201010331200230103302202023223103232333110102222112230121113032010";

fn noise() -> Vec<f32> {
    let mut seed = 7u64;
    let mut uniform = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
    };
    (0..45_000)
        .map(|_| ((-2.0 * uniform().ln()).sqrt() * (TAU * uniform()).cos()) as f32 * 0.03)
        .collect()
}

#[test]
fn decodes_ft2_signals_in_one_slot() {
    let mut samples = noise();
    let signals = [
        ("CQ KD0TST DM79", 153, 0.19),
        ("K1ABC KD0TST RR73", 1501, 0.42),
        ("CQ KG4OJT FM18", 2981, 0.68),
    ];
    for (message, hz, start) in signals {
        let (tones, normalized) = Ft2Encoder::tones(message).unwrap();
        assert_eq!(normalized, message);
        let audio = Ft2Encoder::audio(&tones, hz as f64, RATE as f64);
        assert_eq!(audio.len(), 105 * 288);
        let offset = (start * RATE as f64) as usize;
        for (slot, sample) in samples[offset..].iter_mut().zip(audio) {
            *slot += 0.012 * sample;
        }
    }
    let got = Ft2Decoder::new().decode(&samples[..38_400], 2);
    assert_eq!(got.len(), signals.len(), "unexpected decodes: {got:?}");
    for (message, hz, start) in signals {
        let decode = got
            .iter()
            .find(|decode| decode.text == message)
            .unwrap_or_else(|| panic!("{message} missing from {got:?}"));
        assert!((decode.freq - hz).abs() <= 5, "{decode:?}");
        let dt = start - Ft2Decoder::NOMINAL_START;
        assert!((decode.dt - dt).abs() <= 0.04, "{decode:?}, want {dt}");
    }
}

#[test]
fn decodes_ft2_when_the_capture_omits_the_final_costas_array() {
    let mut samples = noise();
    let start = 0.8;
    let hz = 1987;
    let (tones, message) = Ft2Encoder::tones("CQ KD0TST DM79").unwrap();
    let audio = Ft2Encoder::audio(&tones, f64::from(hz), RATE as f64);
    let offset = (start * RATE as f64).round() as usize;
    let capture_end = (FtxMode::Ft2.decode_at() * RATE as f64).round() as usize;
    assert_eq!(capture_end - offset, 100 * 288);
    for (slot, sample) in samples[offset..capture_end].iter_mut().zip(audio) {
        *slot += 0.018 * sample;
    }

    let got = Ft2Decoder::new().decode(&samples[..capture_end], 2);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].text, message);
    assert!((got[0].freq - hz).abs() <= 5, "{got:?}");
    assert!((got[0].dt - (start - Ft2Decoder::NOMINAL_START)).abs() <= 0.04, "{got:?}");
}

#[test]
fn estimated_snr_tracks_powers_in_a_2500_hz_reference_band() {
    let mut decoder = Ft2Decoder::new();
    let (tones, text) = Ft2Encoder::tones("CQ KG4OJT FM18").unwrap();
    let mut errors = Vec::new();
    for (frequency, snr_db) in [(355.0, -10.0), (1027.0, -12.0), (1788.0, -8.0), (2734.0, -6.0)] {
        let mut samples = noise();
        let waveform = Ft2Encoder::audio(&tones, frequency, RATE as f64);
        let start = (Ft2Decoder::NOMINAL_START * RATE as f64) as usize;
        let noise_power = 0.03_f64.powi(2) * 2500.0 / (RATE as f64 / 2.0);
        let amplitude = (2.0 * noise_power * 10.0_f64.powf(snr_db / 10.0)).sqrt() as f32;
        for (sample, signal) in samples[start..].iter_mut().zip(waveform) {
            *sample += signal * amplitude;
        }
        let decodes = decoder.decode(&samples[..38_400], 2);
        let got = decodes.iter().find(|row| row.text == text).unwrap();
        errors.push(got.snr as f64 - snr_db);
    }
    assert!(errors.iter().all(|db| db.abs() <= 3.0), "SNR errors {errors:?}");
}

#[test]
fn rejects_short_silent_and_noise_frames() {
    let mut decoder = Ft2Decoder::new();
    assert!(decoder.decode(&[], 3).is_empty());
    assert!(decoder.decode(&[0.0; 10], 3).is_empty());
    assert!(decoder.decode(&[0.0; 45_000], 3).is_empty());
    assert!(decoder.decode(&noise(), 3).is_empty());
}

#[test]
fn matches_independent_ft2_tone_vector() {
    let tones: Vec<_> = REFERENCE_TONES.iter().map(|tone| tone - b'0').collect();
    let (encoded, normalized) = Ft2Encoder::tones("CQ KG4OJT FM18").unwrap();
    assert_eq!(normalized, "CQ KG4OJT FM18");
    assert_eq!(encoded, tones);

    // Generate an independent continuous-phase test signal directly from the channel tones.
    let mut audio = noise();
    let start = 3_552;
    let mut phase: f64 = 0.0;
    for (symbol, tone) in audio[start..]
        .as_chunks_mut::<288>()
        .0
        .iter_mut()
        .zip(tones)
    {
        let step = TAU * (736.0 / RATE as f64 + f64::from(tone) / 288.0);
        for sample in symbol {
            *sample += 0.025 * phase.sin() as f32;
            phase = (phase + step).rem_euclid(TAU);
        }
    }
    let got = Ft2Decoder::new().decode(&audio[..38_400], 2);
    let decoded = got.iter().find(|decode| decode.text == normalized).unwrap();
    assert!((decoded.freq - 736).abs() <= 5, "{decoded:?}");
    assert!((decoded.dt - (0.296 - Ft2Decoder::NOMINAL_START)).abs() < 0.04);
}

#[test]
fn matches_decodium_ft2_waveform() {
    let tones: Vec<_> = REFERENCE_TONES.iter().map(|tone| tone - b'0').collect();
    let waveform = Ft2Encoder::audio(&tones, 736.0, 12_000.0);
    assert_eq!(waveform.len(), 30_240);
    // Reference values from Nexus's vendored Decodium gen_ft2wave.f90, invoked with the
    // 103 sync/data tones at 736 Hz; Decodium's routine adds the two cosine ramp symbols.
    let reference = [
        (73, 0.021_336_8),
        (139, -0.074_930_7),
        (261, 0.049_161_9),
        (972, -0.999_741_2),
        (2172, -0.822_821_1),
        (6033, 0.150_029_9),
        (12_007, 0.691_464_3),
        (18_377, 0.736_213_6),
        (24_431, 0.576_134),
        (29_555, -0.962_998_2),
        (29_970, 0.734_524_3),
        (30_121, 0.173_689),
    ];
    for (index, expected) in reference {
        assert!(
            (waveform[index] - expected).abs() < 0.01,
            "sample {index}: {} != {expected}",
            waveform[index]
        );
    }
    assert_eq!(Ft2Encoder::audio(&tones, 736.0, 48_000.0).len(), 120_960);
}

#[test]
#[ignore = "requires the independently synthesized JTDX CE FT2 benchmark WAVs"]
fn decodes_jtdx_reference() {
    let directory = std::env::var("QSO_STUDIO_FT2_REFERENCE").unwrap();
    let directory = std::path::Path::new(&directory);
    let mut decoder = Ft2Decoder::new();
    let capture_samples = std::env::var("QSO_STUDIO_FT2_CAPTURE_SAMPLES")
        .ok()
        .map_or(45_000, |n| n.parse::<usize>().unwrap());
    let depth = std::env::var("QSO_STUDIO_FT2_DEPTH")
        .ok()
        .map_or(2, |depth| depth.parse::<i32>().unwrap());
    let truth = std::fs::read_to_string(directory.join("ft2_periods_truth.tsv")).unwrap();
    let mut total = 0;
    let mut found = 0;
    let mut errors = Vec::new();
    let mut extras = 0;
    let mut measurement_errors = 0;
    let mut slots = 0;
    let mut elapsed = std::time::Duration::ZERO;
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_str().unwrap();
        if !name.ends_with(".wav") {
            continue;
        }
        slots += 1;
        let wav = std::fs::read(entry.path()).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[36..40], b"data");
        let audio: Vec<f32> = wav[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&bytes| i16::from_le_bytes(bytes) as f32 / 32768.0)
            .collect();
        assert_eq!(audio.len(), 45_000);
        let start = std::time::Instant::now();
        let decodes = decoder.decode(&audio[..capture_samples], depth);
        elapsed += start.elapsed();
        let expected: Vec<_> = truth
            .lines()
            .filter_map(|line| {
                let mut columns = line.split('\t');
                (columns.next()? == name).then(|| {
                    let text = columns.next().unwrap();
                    let frequency = columns.nth(1).unwrap().parse::<f64>().unwrap() as i32;
                    // The generator encoded this one entry as 13-character free text.
                    // Confirmed by decoding the time-doubled WAV with WSJT-X jt9 -5.
                    let text = match (name, frequency) {
                        ("260829_235100.wav", 1280) if text.ends_with(" R 23D DE") => {
                            println!("{name} reference correction at {frequency} Hz");
                            text.trim_end_matches(" R 23D DE")
                        }
                        _ => text,
                    };
                    let snr = columns.nth(1).unwrap().parse::<f64>().unwrap();
                    let dt = columns.next().unwrap().parse::<f64>().unwrap();
                    (text, frequency, snr, dt, columns.next().unwrap())
                })
            })
            .collect();
        for (text, frequency, snr, dt, status) in &expected {
            if *status != "kept" || !(100..=3100).contains(frequency) {
                continue;
            }
            total += 1;
            if let Some(got) = decodes.iter().find(|d| d.text == *text) {
                // JTDX positions its synthetic first Costas 0.15 s into the slot at DT zero.
                let expected_dt = dt + 0.15 - 0.5;
                if (got.freq - frequency).abs() > 8 || !got.dt.is_finite() || (got.dt - expected_dt).abs() >= 0.04 {
                    measurement_errors += 1;
                    println!("{name} expected {frequency} Hz, DT {expected_dt}, decoded {got:?}");
                }
                errors.push(got.snr as f64 - snr);
                found += 1;
            } else {
                println!("{name} missing {text} frequency={frequency} snr={snr} dt={dt}");
            }
        }
        for got in &decodes {
            if !expected.iter().any(|(text, _, _, _, _)| got.text == *text) {
                extras += 1;
                println!("{name} unexpected {got:?}");
            }
        }
    }
    assert!(slots > 0 && total > 0);
    println!("depth {depth}, {capture_samples} samples: {found}/{total} messages, {extras} extra, {measurement_errors} measurement errors, mean {:?}", elapsed / slots);
    assert!(found > 0);
    errors.sort_by(f64::total_cmp);
    let average = errors.iter().sum::<f64>() / found as f64;
    let rms = (errors.iter().map(|e| e * e).sum::<f64>() / found as f64).sqrt();
    println!("SNR mean error {average:.2} dB, median {:.1} dB, RMS {rms:.2} dB", errors[found / 2]);
    assert_eq!((extras, measurement_errors), (0, 0), "unexpected decodes and measurement errors");
}

/// Two sequencers exchange native FT2 audio. Only the decoded results reach their engines.
#[test]
fn native_ft2_audio_completes_manual_and_automatic_qsos() {
    let mode = FtxMode::Ft2;
    let dial = 14_084_000;
    let mut longest = std::time::Duration::ZERO;
    for manual in [true, false] {
        let start_slot = 1200;
        let now = mode.start_of_slot(start_slot);
        let mut stations = [
            (QSOEngine::new(now), FtxDecoder::new(mode), EngineContext::new("20m", dial, mode, 1150)),
            (QSOEngine::new(now), FtxDecoder::new(mode), EngineContext::new("20m", dial, mode, 1700)),
        ];
        let mut logs = [Vec::new(), Vec::new()];
        let mut manually_called = false;
        stations[0].0.settings.my_call = "K1ABC".into();
        stations[0].0.settings.my_grid = "FN42".into();
        stations[0].0.settings.mode = OpMode::Hunt;
        stations[1].0.settings.my_call = "DL1XYZ".into();
        stations[1].0.settings.my_grid = "JO31".into();
        stations[1].0.settings.mode = OpMode::Run;
        stations[1].0.settings.cq_parity = 1;
        stations[1].0.start(now, false);
        if !manual {
            stations[0].0.start(now, false);
        }

        for slot in start_slot..start_slot + 14 {
            let at = mode.start_of_slot(slot) + mode.decode_at();
            let plans = stations.each_ref().map(|(engine, _, _)| engine.plan().filter(|p| p.slot == slot).cloned());
            assert!(plans.iter().filter(|p| p.is_some()).count() <= 1, "both stations transmitted in {slot}");
            let signal = plans.iter().enumerate().find_map(|(i, plan)| {
                let plan = plan.as_ref()?;
                let freq = stations[i].2.tx_freq;
                let (tones, normalized) = FtxEncoder::tones(&plan.message, mode).unwrap();
                let frame = FtxEncoder::audio(&tones, mode, f64::from(freq), RATE as f64);
                assert_eq!(frame.len(), (mode.tx_duration() * RATE as f64).round() as usize);
                let mut capture = noise();
                let offset = (mode.tx_start() * RATE as f64).round() as usize;
                for (out, audio) in capture[offset..].iter_mut().zip(frame) {
                    *out += 0.06 * audio;
                }
                capture.truncate((mode.decode_at() * RATE as f64).round() as usize);
                Some((normalized, capture))
            });
            for (i, (engine, decoder, context)) in stations.iter_mut().enumerate() {
                let rx = plans[i].is_none();
                let mut rows = Vec::new();
                if let Some((expected, capture)) = signal.as_ref().filter(|_| rx) {
                    let call = engine.settings.my_call.as_str();
                    let target = engine.target();
                    decoder.set_ap(call, target.map_or("", |t| &t.call), target.map(|t| t.freq));
                    let tick = std::time::Instant::now();
                    let decoded = decoder.decode(capture, 2);
                    longest = longest.max(tick.elapsed());
                    let found = decoded.iter().find(|d| &d.text == expected)
                        .unwrap_or_else(|| panic!("slot {slot}: expected {expected}, decoded {decoded:?}"));
                    let mut decode = Decode::new(slot, mode, found.snr, found.dt, found.freq, found.text.clone(), dial);
                    decode.ap = found.ap;
                    rows.push(decode);
                }
                let events = if manual && i == 0 && !manually_called && rows.first().is_some_and(|d| d.message.starts_with("CQ ")) {
                    manually_called = true;
                    engine.call_manually(&rows[0], context, at, Some(slot + 1))
                } else {
                    engine.process(slot, &rows, rx, context, at)
                };
                logs[i].extend(events.into_iter().filter_map(|e| match e {
                    Event::Logged(qso) => Some(qso),
                    _ => None,
                }));
            }
            if logs.iter().all(|log| !log.is_empty()) && (!manual || !stations[0].0.running()) {
                break;
            }
        }
        assert_eq!(logs[0].len(), 1, "caller (manual={manual})");
        assert_eq!(logs[1].len(), 1, "answerer (manual={manual})");
        assert_eq!(logs[0][0].call, "DL1XYZ");
        assert_eq!(logs[1][0].call, "K1ABC");
        assert_eq!(logs[0][0].sent, logs[1][0].rcvd);
        assert_eq!(logs[1][0].sent, logs[0][0].rcvd);
        assert_eq!(logs[0][0].manual, manual);
        assert!(logs.iter().all(|log| log[0].mode == FtxMode::Ft2 && log[0].dial_hz == dial));
        if manual {
            assert!(!stations[0].0.running());
        }
    }
    println!("Slowest native FT2 decode in the two QSO exchanges: {longest:?}");
}

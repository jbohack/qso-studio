//! The engine through its Rust bindings (FtxDecoder, FtxEncoder) on the recordings in Tests/wav
//! (WSJT-X's decodes of each are in the .txt beside it), and JT9Decoder's parsing, WAV writing
//! and merging (jt9 itself: jt9_tests.rs).

mod recordings;
use recordings::{fixtures, load_wav};

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode, JT9Decoder, Raw};

/// A message without its hashed calls: how they show depends on the calls heard before (the
/// hash table is shared by everything in the process).
fn key(text: &str) -> Vec<&str> {
    text.split(' ')
        .filter(|t| !t.is_empty() && !t.starts_with('<'))
        .collect()
}

#[test]
fn decodes_recordings_like_wsjtx() {
    let fx = fixtures();
    assert_eq!(fx.len(), 9);
    let mut dec = FtxDecoder::new(FtxMode::Ft8);
    let (mut total, mut found, mut extra) = (0, 0, 0);
    for (wav, refs) in &fx {
        let samples = load_wav(wav);
        let got = dec.decode(&samples, 2);
        // The engine reports a message once (WSJT-X may list a splattering signal's copies): the
        // strongest copy.
        let mut uniq: Vec<&Raw> = Vec::new();
        for r in refs {
            match uniq.iter_mut().find(|u| key(&u.text) == key(&r.text)) {
                Some(u) if u.snr < r.snr => *u = r,
                Some(_) => {}
                None => uniq.push(r),
            }
        }
        total += uniq.len();
        for r in uniq {
            if let Some(g) = got.iter().find(|g| key(&g.text) == key(&r.text)) {
                found += 1;
                assert!(
                    (g.freq - r.freq).abs() <= 5,
                    "{}: {} at {} Hz, WSJT-X {} Hz",
                    wav.display(),
                    g.text,
                    g.freq,
                    r.freq
                );
                assert!(
                    (g.dt - r.dt).abs() <= 0.3,
                    "{}: {} dt {}, WSJT-X {}",
                    wav.display(),
                    g.text,
                    g.dt,
                    r.dt
                );
                assert!(
                    (-30..=40).contains(&g.snr),
                    "{}: {} snr {}",
                    wav.display(),
                    g.text,
                    g.snr
                );
                assert_eq!(g.ap, 0);
            }
        }
        for g in got
            .iter()
            .filter(|g| !refs.iter().any(|r| key(&r.text) == key(&g.text)))
        {
            eprintln!(
                "{}: not in WSJT-X's: {g:?}",
                wav.file_name().unwrap().to_string_lossy()
            );
            extra += 1;
        }
        for g in &got {
            assert_eq!(g.text, g.text.trim(), "trimmed");
        }
    }
    eprintln!("found {found} of WSJT-X's {total} distinct decodes, {extra} more");
    assert!(found * 100 >= total * 85, "found {found} of {total}");
    assert!(extra <= 5, "{extra} decodes WSJT-X doesn't have");
}

#[test]
fn weak_ft8_at_live_cutoff() {
    let mode = FtxMode::Ft8;
    let mut dec = FtxDecoder::new(mode);
    let fx = fixtures();
    // These messages need a second likelihood scale on the shortened
    // recording. Neither a guessed call nor a full 15 seconds is available.
    for (index, freq) in [(1, 2479), (4, 2059)] {
        let text = recordings::reference_at(&fx[index].1, freq);
        let samples = load_wav(&fx[index].0);
        let rows = dec.decode(&samples[..(mode.decode_at() * 12_000.0) as usize], 2);
        assert!(
            rows.iter()
                .any(|r| r.text == text && (r.freq - freq).abs() <= 3 && r.ap == 0),
            "missing reference at {freq} Hz"
        );
    }
}

#[test]
fn recovers_overlap_and_weak_reply_without_repeating_the_strong_station() {
    let mode = FtxMode::Ft8;
    let fx = fixtures();
    let samples = load_wav(&fx[5].0);
    let mut dec = FtxDecoder::new(mode);
    let x = &samples[..(mode.decode_at() * 12_000.0) as usize];
    for depth in [2, 3] {
        let rows = dec.decode(x, depth);
        for freq in [906, 1049, 2727] {
            let text = recordings::reference_at(&fx[5].1, freq);
            let mut hits = rows.iter().filter(|row| row.text == text);
            let row = hits.next().unwrap_or_else(|| panic!("depth {depth} missed reference at {freq} Hz"));
            assert!((row.freq - freq).abs() <= 5 && row.ap == 0, "incorrect decode at {freq} Hz");
            assert!(hits.next().is_none(), "duplicate at {freq} Hz at depth {depth}");
        }
    }
}

#[test]
fn deeper_finds_more() {
    let (wav, _) = &fixtures()[5]; // 110615: a busy period
    let s = load_wav(wav);
    let mut dec = FtxDecoder::new(FtxMode::Ft8);
    let n1 = dec.decode(&s, 1).len();
    let n3 = dec.decode(&s, 3).len();
    assert!(n3 >= n1 && n1 > 5, "depth 1: {n1}, depth 3: {n3}");
}

#[test]
fn decoders_run_in_parallel() {
    let fx = fixtures();
    let s = load_wav(&fx[6].0);
    let one = FtxDecoder::new(FtxMode::Ft8).decode(&s, 2);
    let handles: Vec<_> = (0..3)
        .map(|_| {
            let s = s.clone();
            std::thread::spawn(move || {
                let mut d = FtxDecoder::new(FtxMode::Ft8);
                d.decode(&s, 2)
            })
        })
        .collect();
    for h in handles {
        let got = h.join().unwrap();
        let a: Vec<_> = got.iter().map(|r| (&r.text, r.freq)).collect();
        let b: Vec<_> = one.iter().map(|r| (&r.text, r.freq)).collect();
        assert_eq!(a, b);
    }
}

/// Encode, synthesize into noise at 12 kHz with a 0.5 s start, decode back (both modes).
#[test]
fn round_trip() {
    for (mode, msgs) in [
        (FtxMode::Ft8, ["CQ KD0TST DM79", "K1ABC KD0TST R-07"]),
        (FtxMode::Ft4, ["CQ KD0TST DM79", "K1ABC KD0TST RR73"]),
    ] {
        let n = (mode.period() * 12_000.0) as usize;
        let mut x = vec![0f32; n];
        let mut seed: u64 = 7;
        let mut rnd = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
        };
        let sigma = 0.03f64;
        for v in x.iter_mut() {
            let (u1, u2) = (rnd(), rnd());
            *v = (sigma * (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32;
        }
        for (k, m) in msgs.iter().enumerate() {
            let (tones, norm) = FtxEncoder::tones(m, mode).expect("encodes");
            assert_eq!(tones.len(), if mode == FtxMode::Ft8 { 79 } else { 105 });
            assert_eq!(norm, *m);
            let freq = 1000.0 + 700.0 * k as f64;
            let a = FtxEncoder::audio(&tones, mode, freq, 12_000.0);
            assert_eq!(
                a.len(),
                tones.len() * if mode == FtxMode::Ft8 { 1920 } else { 576 }
            );
            // -12 dB in 2500 Hz.
            let amp =
                (2.0 * sigma * sigma * (2500.0 / 6000.0) * 10f64.powf(-12.0 / 10.0)).sqrt() as f32;
            let off = (FtxMode::TX_START * 12_000.0) as usize;
            for (i, s) in a.iter().enumerate() {
                if off + i < n {
                    x[off + i] += amp * s;
                }
            }
        }
        let mut dec = FtxDecoder::new(mode);
        let got = dec.decode(&x, 2);
        for (k, m) in msgs.iter().enumerate() {
            let g = got
                .iter()
                .find(|g| g.text == *m)
                .unwrap_or_else(|| panic!("{mode}: {m} not decoded: {got:?}"));
            assert!(
                (g.freq - (1000 + 700 * k as i32)).abs() <= 3,
                "{mode}: {m} at {}",
                g.freq
            );
            assert!(g.dt.abs() <= 0.2, "{mode}: {m} dt {}", g.dt);
            // On white noise the engine reads a few dB high (its baseline is the quietest bins).
            assert!((-16..=0).contains(&g.snr), "{mode}: {m} snr {}", g.snr);
        }
    }
}

#[test]
fn audio_buffer_fits_44k1() {
    // FT4 at 44.1 kHz: 2116.8 samples per symbol, rounded up by qs_synth (a buffer of the exact
    // length was too short: no audio at all).
    let (tones, _) = FtxEncoder::tones("CQ KD0TST DM79", FtxMode::Ft4).unwrap();
    let a = FtxEncoder::audio(&tones, FtxMode::Ft4, 1500.0, 44_100.0);
    assert_eq!(a.len(), 105 * 2117);
    assert!(a.iter().all(|s| s.abs() <= 1.0001));
    assert!(FtxEncoder::tones("THIS IS NOT A VALID FT8 MESSAGE AT ALL", FtxMode::Ft8).is_none());
    assert!(FtxEncoder::tones("CQ K1\0ABC", FtxMode::Ft8).is_none());
}

#[test]
fn hashed_calls() {
    FtxEncoder::remember("VP2V/WE9G");
    // A compound call goes out in full, the other hashed: resolved from the table on the way back.
    let (_, norm) =
        FtxEncoder::tones("KD0TST VP2V/WE9G", FtxMode::Ft8).expect("sends a compound call");
    assert_eq!(norm, "KD0TST <VP2V/WE9G>");
}

#[test]
fn ap_decoding_setting() {
    let (wav, _) = &fixtures()[1];
    let s = load_wav(wav);
    let mut dec = FtxDecoder::new(FtxMode::Ft8);
    dec.set_ap("kd0tst", "", None);
    let plain = dec.decode(&s, 2);
    assert!(plain.iter().any(|r| r.text == "CQ R7IW LN35"));
    dec.set_ap("KD0TST", "R7IW", Some(1291));
    assert!(dec.decode(&s, 2).iter().any(|r| r.text == "CQ R7IW LN35"));
}

#[test]
fn period_depth_only_backs_off_while_operating() {
    assert_eq!(JT9Decoder::period_depth(3, true, 600), 3);
    assert_eq!(JT9Decoder::period_depth(3, true, 601), 2);
    assert_eq!(JT9Decoder::period_depth(3, false, 1200), 3);
    assert_eq!(JT9Decoder::period_depth(1, true, 1200), 1);
    assert_eq!(JT9Decoder::period_timeout(FtxMode::Ft8), 1.1);
    assert_eq!(JT9Decoder::period_timeout(FtxMode::Ft4), 0.75);
}

#[test]
fn jt9_parse() {
    let r = JT9Decoder::parse("000000 -12  0.1 1234 ~  CQ K1ABC FN42                          a1")
        .unwrap();
    assert_eq!(
        r,
        Raw {
            text: "CQ K1ABC FN42".into(),
            freq: 1234,
            dt: 0.1,
            snr: -12,
            ap: 1
        }
    );
    let r = JT9Decoder::parse("000000   3 -0.4  987 +  KD0TST <...> -05           ? a3").unwrap();
    assert_eq!(
        r,
        Raw {
            text: "KD0TST <...> -05".into(),
            freq: 987,
            dt: -0.4,
            snr: 3,
            ap: 3
        }
    );
    let r = JT9Decoder::parse("000000 -20  1.0  400 ~  K1ABC W9XYZ RR73").unwrap();
    assert_eq!(r.ap, 0);
    assert_eq!(r.text, "K1ABC W9XYZ RR73");
    assert!(JT9Decoder::parse("<DecodeFinished>   0   1        0").is_none());
    assert!(JT9Decoder::parse("00000 -12  0.1 1234 ~  CQ K1ABC FN42").is_none()); // 5-digit time
    assert!(JT9Decoder::parse("000000 -12  0.1 1234 X  CQ K1ABC FN42").is_none()); // unknown mode mark
    assert!(JT9Decoder::parse("000000 -12  0.1 1234 ~").is_none());
}

#[test]
fn jt9_merge() {
    let raw = |t: &str, f: i32| Raw {
        text: t.into(),
        freq: f,
        dt: 0.1,
        snr: -10,
        ap: 0,
    };
    let jt9 = vec![raw("KD0TST <...> -05", 1000), raw("CQ K1ABC FN42", 1500)];
    let own = vec![
        raw("KD0TST <PJ4/K1XYZ> -05", 1004),
        raw("CQ K1ABC FN42", 1512),
        raw("CQ W9AAA EN52", 2000),
    ];
    let named = JT9Decoder::resolve_hashes(&jt9, &own);
    assert_eq!(named[0].text, "KD0TST <PJ4/K1XYZ> -05");
    assert_eq!(named[0].freq, 1000);
    let m = JT9Decoder::merge(&jt9, &own);
    let texts: Vec<_> = m.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(
        texts,
        ["KD0TST <PJ4/K1XYZ> -05", "CQ K1ABC FN42", "CQ W9AAA EN52"]
    );
    // Too far apart (> 10 Hz): left as <...>.
    let far = JT9Decoder::resolve_hashes(&jt9, &[raw("KD0TST <PJ4/K1XYZ> -05", 1020)]);
    assert_eq!(far[0].text, "KD0TST <...> -05");
}

#[test]
fn hash_resolution_requires_consistent_calls_in_the_same_positions() {
    let raw = |text: &str| Raw { text: text.into(), freq: 1150, dt: 0.1, snr: -12, ap: 0 };
    let unknown = raw("<...> KD0TST DM79");
    let first = raw("<W1AW/4> KD0TST DM79");
    let other = raw("<W1AW/3> KD0TST DM79");
    for candidates in [
        vec![raw("KD0TST <W1AW/4> DM79")],
        vec![first.clone(), other.clone()],
        vec![other.clone(), first.clone()],
    ] {
        assert_eq!(
            JT9Decoder::resolve_hashes(std::slice::from_ref(&unknown), &candidates),
            std::slice::from_ref(&unknown)
        );
    }
    let merged = JT9Decoder::merge(std::slice::from_ref(&first), std::slice::from_ref(&other));
    assert_eq!(merged, [first, other]);
}

#[test]
fn jt9_wav_format() {
    let dir = std::env::temp_dir().join(format!("qso-ftx-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("000000.wav");
    assert!(JT9Decoder::write_wav(&[0.5, -2.0, 1.0], 5, &path));
    let b = std::fs::read(&path).unwrap();
    assert_eq!(b.len(), 44 + 10);
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 36 + 10);
    assert_eq!(&b[8..16], b"WAVEfmt ");
    assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 12_000);
    assert_eq!(u32::from_le_bytes(b[28..32].try_into().unwrap()), 24_000);
    assert_eq!(&b[36..40], b"data");
    let pcm: Vec<i16> = (0..5)
        .map(|k| i16::from_le_bytes([b[44 + 2 * k], b[45 + 2 * k]]))
        .collect();
    assert_eq!(pcm, [16383, -32767, 32767, 0, 0]);
    let _ = std::fs::remove_dir_all(&dir);
}

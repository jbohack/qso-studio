//! The engine through its Rust bindings (FtxDecoder, FtxEncoder) on the recordings in Tests/wav
//! (WSJT-X's decodes of each are in the .txt beside it), and JT9Decoder's parsing, WAV writing
//! and merging (jt9 itself: jt9_tests.rs).

mod recordings;
use recordings::{fixtures, load_wav};

use qso_ftx::diag::Prober;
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
    let mut prober = Prober::new(FtxMode::Ft8).expect("prober");
    let (mut total, mut found, mut extra, mut unsupported) = (0, 0, 0, 0);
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
        // WSJT-X's list is incomplete. Exempt an extra message only when its
        // whole codeword, sync and data tones, stands out in the original audio.
        prober.load(&samples);
        for g in got
            .iter()
            .filter(|g| !refs.iter().any(|r| key(&r.text) == key(&g.text)))
        {
            let supported = prober
                .probe(&g.text, g.freq as f32, 5.0)
                .is_some_and(|p| p.sync_contrast >= 2.0 && p.data_contrast >= 2.0);
            if !supported {
                unsupported += 1;
                eprintln!(
                    "{}: unconfirmed at {} Hz",
                    wav.file_name().unwrap().to_string_lossy(),
                    g.freq
                );
            }
            extra += 1;
        }
        for g in &got {
            assert_eq!(g.text, g.text.trim(), "trimmed");
        }
    }
    eprintln!("found {found} of WSJT-X's {total} distinct decodes, {extra} more, {unsupported} unconfirmed");
    assert!(found * 100 >= total * 95, "found {found} of {total}");
    assert!(unsupported <= 2, "{unsupported} of {extra} extras lack audio support");
}

#[test]
fn normal_ft8_limits_rescans_to_busy_periods() {
    let fx = fixtures();
    let mode = FtxMode::Ft8;
    let cutoff = (mode.decode_at() * 12_000.0) as usize;
    for (index, busy) in [(0, false), (5, true)] {
        let samples = load_wav(&fx[index].0);
        let (rows, trace) = FtxDecoder::new(mode).decode_traced(&samples[..cutoff], 2);
        assert!(rows.iter().all(|r| r.ap == 0));
        // Normal runs two passes, plus one rescan of a busy period's residual.
        assert!(trace.iter().all(|c| c.pass <= 2 && c.kind == 0));
        let rescan = trace.iter().filter(|c| c.pass == 2).count();
        assert_eq!(rescan > 0, busy, "fixture {index}");
        assert!(rescan <= 120, "fixture {index}: {rescan} rescan candidates");
    }
}

#[test]
fn deep_ft8_keeps_the_full_first_pass_on_a_busy_band() {
    let mode = FtxMode::Ft8;
    let samples = load_wav(&fixtures()[5].0);
    let cutoff = (mode.decode_at() * 12_000.0) as usize;
    let (_, trace) = FtxDecoder::new(mode).decode_traced(&samples[..cutoff], 3);
    assert_eq!(trace.iter().filter(|c| c.pass == 0).count(), 700);
    // After subtraction keep the AP search and any stronger candidates beyond it.
    assert!(trace.iter().any(|c| c.pass == 1 && c.rank == 299));
    for c in trace.iter().filter(|c| c.kind == 0 && c.pass > 0) {
        assert!(c.rank < 300 || c.score >= 8);
    }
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
        if depth == 2 {
            assert!(rows.iter().all(|row| row.ap == 0));
        }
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
            assert!((-13..=-11).contains(&g.snr), "{mode}: {m} snr {}", g.snr);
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

/// FT4 shapes its whole first and last (ramp) symbol, as WSJT-X's gen_ft4wave; FT8 an eighth of
/// a symbol. The frame keeps its length.
#[test]
fn transmissions_ramp_up_and_down() {
    let peak = |s: &[f32]| s.iter().fold(0f32, |m, v| m.max(v.abs()));
    for (mode, nsym, n) in [(FtxMode::Ft4, 576, 105), (FtxMode::Ft8, 1920, 79)] {
        let (tones, _) = FtxEncoder::tones("CQ KD0TST DM79", mode).unwrap();
        let a = FtxEncoder::audio(&tones, mode, 1500.0, 12_000.0);
        assert_eq!(a.len(), n * nsym, "{mode}");
        assert!(a[0].abs() < 1e-3 && a[a.len() - 1].abs() < 0.01, "{mode}");
        let (head, tail) = (peak(&a[..nsym / 8]), peak(&a[a.len() - nsym / 8..]));
        if mode == FtxMode::Ft4 {
            // An eighth of the way into the cosine ramp over the symbol: under 4%.
            assert!(head < 0.04 && tail < 0.04, "{mode}: {head} {tail}");
            assert!(peak(&a[nsym / 2..nsym]) > 0.5 && peak(&a[nsym..2 * nsym]) > 0.99, "{mode}");
        } else {
            assert!(head > 0.9 && tail > 0.9, "{mode}: {head} {tail}");
        }
    }
}

#[test]
fn hashed_calls() {
    FtxEncoder::remember("VP2V/WE9G");
    FtxEncoder::remember("KD0TST");
    // A compound call goes out in full (type 4), the other hashed: resolved from the table on the
    // way back.
    let (_, norm) =
        FtxEncoder::tones("KD0TST VP2V/WE9G", FtxMode::Ft8).expect("sends a compound call");
    assert_eq!(norm, "<KD0TST> VP2V/WE9G");
    let (_, norm) = FtxEncoder::tones("VP2V/WE9G KD0TST", FtxMode::Ft8).unwrap();
    assert_eq!(norm, "VP2V/WE9G <KD0TST>");
    // Bracketed, it's hashed in a standard message, which can carry a report.
    let (_, norm) = FtxEncoder::tones("KD0TST <VP2V/WE9G> -05", FtxMode::Ft8).unwrap();
    assert_eq!(norm, "KD0TST <VP2V/WE9G> -05");
    // 11 characters, the most a call can have: 13 with its brackets.
    for m in ["CQ KD0TST/ABCD", "KD0TST <KD0TST/ABCD> -05", "<KD0TST/ABCD> KD0TST R-05", "<KD0TST> KD0TST/ABCD RR73"] {
        let (_, norm) = FtxEncoder::tones(m, FtxMode::Ft8).unwrap_or_else(|| panic!("{m} can't be sent"));
        assert_eq!(norm, m);
    }
}

/// A message no field can carry whole is refused (None), never sent cut short or with a part
/// silently dropped.
#[test]
fn unsendable_messages_are_refused() {
    for m in [
        // A nonstandard call in a standard message must be bracketed (WSJT-X: the reports of a
        // nonstandard-call QSO go with it hashed)...
        "K1ABC KD0TST/4 -05",
        // ...and a type 4 message, which carries it in full, has no room for a report or grid.
        "<K1ABC> KD0TST/4 R-05",
        "<KD0TST/4> K1ABC/P FN42 X",
        "CQ KD0TST/4 DM79",
        "CQ DX KD0TST/4",
        // 12 characters: more than a call field holds (it used to go out as KD0TST/ABCD).
        "K1ABC KD0TST/ABCDE",
        "CQ KD0TST/ABCDE",
        "K1ABC <KD0TST/ABCDE> -05",
        // 20 characters after the calls.
        "K1ABC KD0TST ABCDEFGHIJKLMNOPQRST",
        "K1ABC KD0TST R",
        "K1ABC KD0TST FN42X",
        // Neither grid, report nor sign-off, and too long for free text: these went out as a
        // bogus report or even a grid ("+00", "R AC46", "AA00").
        "K1ABC W9XYZ TNX",
        "K1ABC W9XYZ 579",
        "K1ABC W9XYZ -51",
        "K1ABC W9XYZ R+5X",
        "K1ABC W9XYZ -100",
    ] {
        assert!(FtxEncoder::tones(m, FtxMode::Ft8).is_none(), "{m} was sent");
    }
    // A single word of 12 or 13 characters still goes as free text, and so do words that aren't
    // calls (they used to go as two hashed "calls", <HELLO> <WORLD>).
    for m in ["KD0TST/ABCDE", "HELLO WORLD", "TNX 73 GL"] {
        let (_, norm) = FtxEncoder::tones(m, FtxMode::Ft8).unwrap();
        assert_eq!(norm, m);
    }
    // Reports span WSJT-X's -50 to +49; -50 to -31 are carried wrapped and read back as sent.
    for m in ["K1ABC W9XYZ -50", "K1ABC W9XYZ R-35", "K1ABC W9XYZ -30", "K1ABC W9XYZ R+49", "K1ABC W9XYZ +00"] {
        let (_, norm) = FtxEncoder::tones(m, FtxMode::Ft8).unwrap_or_else(|| panic!("{m} can't be sent"));
        assert_eq!(norm, m);
    }
    assert!(FtxEncoder::is_standard_call("K1ABC"));
    assert!(FtxEncoder::is_standard_call("kd0tst/p"));
    assert!(!FtxEncoder::is_standard_call("KD0TST/4"));
    assert!(!FtxEncoder::is_standard_call("VP2V/WE9G"));
    assert!(!FtxEncoder::is_standard_call("<K1ABC>"));
}

/// White noise at 12 kHz for one period, with each (tones, Hz) at -12 dB (2500 Hz) from 0.5 s.
fn noisy(mode: FtxMode, sigs: &[(Vec<u8>, f64)]) -> Vec<f32> {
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

/// WSJT-X's QSO with a nonstandard call (genStdMsgs), from both ends: KD0TST/4 works K1ABC, and
/// KD0TST works VP2V/WE9G. Each message encodes, reads back as sent, goes on the air and decodes
/// as sent (the hashed calls resolved from the calls heard).
#[test]
fn nonstandard_call_qsos_round_trip() {
    for call in ["K1ABC", "KD0TST", "KD0TST/4", "VP2V/WE9G"] {
        FtxEncoder::remember(call);
    }
    let msgs = [
        "CQ KD0TST/4",               // type 4: the full call, no grid
        "<KD0TST/4> K1ABC FN42",     // K1ABC answers: type 1, KD0TST/4 hashed
        "<K1ABC> KD0TST/4",          // Tx1 calling K1ABC: type 4
        "K1ABC <KD0TST/4> -05",      // Tx2: type 1
        "<KD0TST/4> K1ABC R-07",     // their R-report: type 1
        "K1ABC <KD0TST/4> R-05",     // Tx3: type 1
        "<K1ABC> KD0TST/4 RR73",     // Tx4: type 4
        "<K1ABC> KD0TST/4 73",       // Tx5: type 4
        "KD0TST/4 <K1ABC> RR73",     // K1ABC's sign-off: type 4, the full call first
        "CQ VP2V/WE9G",
        "<VP2V/WE9G> KD0TST DM79",
        "KD0TST <VP2V/WE9G> -05",
        "<VP2V/WE9G> KD0TST R-05",
        "<KD0TST> VP2V/WE9G RR73",
        "VP2V/WE9G <KD0TST> 73",
    ];
    for mode in [FtxMode::Ft8, FtxMode::Ft4] {
        let mut sent = vec![];
        for m in msgs {
            let (tones, norm) = FtxEncoder::tones(m, mode).unwrap_or_else(|| panic!("{mode}: {m} can't be sent"));
            assert_eq!(norm, m, "{mode}");
            sent.push((m, tones));
        }
        // On the air, a few at a time (well apart in frequency).
        for group in sent.chunks(5) {
            let sigs: Vec<(Vec<u8>, f64)> =
                group.iter().enumerate().map(|(k, (_, t))| (t.clone(), 500.0 + 500.0 * k as f64)).collect();
            let mut dec = FtxDecoder::new(mode);
            // As the station does (and another test here may pin it, with a colliding call heard).
            dec.set_ap("KD0TST", "", None);
            let got = dec.decode(&noisy(mode, &sigs), 2);
            for (k, (m, _)) in group.iter().enumerate() {
                let hz = 500 + 500 * k as i32;
                assert!(
                    got.iter().any(|g| g.text == *m && (g.freq - hz).abs() <= 3),
                    "{mode}: {m} not decoded at {hz} Hz: {got:?}"
                );
            }
        }
    }
}

/// WSJT-X's hash of a call (ihashcall), 22 bits.
fn hash22(call: &str) -> u32 {
    const C: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
    let mut n: u64 = 0;
    for i in 0..11 {
        let c = call.as_bytes().get(i).copied().unwrap_or(b' ');
        n = 38 * n + C.iter().position(|&x| x == c).unwrap() as u64;
    }
    (n.wrapping_mul(47_055_833_459) >> 42) as u32
}

/// Portable forms of the test call (A/KD0TST..999/KD0TST, KD0TST/A..KD0TST/ZZZZ) whose 12-bit
/// hash is `target`'s.
fn collisions(target: &str) -> impl Iterator<Item = String> + '_ {
    let n12 = hash22(target) >> 10;
    let word = |alphabet: &'static [u8], len: u32, i: u32| -> String {
        let n = alphabet.len() as u32;
        (0..len).rev().map(|k| alphabet[(i / n.pow(k) % n) as usize] as char).collect()
    };
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let prefixed = (1..=3u32).flat_map(move |len| (0..36u32.pow(len)).map(move |i| format!("{}/KD0TST", word(ALNUM, len, i))));
    let suffixed = (1..=4u32).flat_map(move |len| (0..26u32.pow(len)).map(move |i| format!("KD0TST/{}", word(ALPHA, len, i))));
    prefixed.chain(suffixed).filter(move |c| c != target && hash22(c) >> 10 == n12)
}

/// A 12-bit hash shared by several calls heard reads as the latest of them, and always as our own
/// call when it's ours (as WSJT-X: an RR73 to us never reads as someone else's).
#[test]
fn hash_collisions_prefer_our_call_then_the_latest() {
    FtxEncoder::remember("VP2V/WE9G");
    let mode = FtxMode::Ft8;
    // Two calls that collide, and not with those this binary's other tests hash in 12 bits (or
    // pin: our KD0TST, their R7IW).
    let others = ["KD0TST", "R7IW", "K1ABC"].map(|c| hash22(c) >> 10);
    let a = "KD0TST/A".to_string();
    assert!(!others.contains(&(hash22(&a) >> 10)));
    let b = collisions(&a).next().unwrap();
    let (tones, norm) = FtxEncoder::tones(&format!("<{a}> VP2V/WE9G RR73"), mode).unwrap();
    assert_eq!(norm, format!("<{a}> VP2V/WE9G RR73"));
    let x = noisy(mode, &[(tones, 1200.0)]);
    let mut dec = FtxDecoder::new(mode);
    FtxEncoder::remember(&b);
    assert!(dec.decode(&x, 2).iter().any(|g| g.text == format!("<{b}> VP2V/WE9G RR73")), "latest: {b}");
    FtxEncoder::remember(&a);
    assert!(dec.decode(&x, 2).iter().any(|g| g.text == format!("<{a}> VP2V/WE9G RR73")), "latest: {a}");

    // A call colliding with ours, heard after our call was sent: the RR73 is still to us.
    let other = collisions("KD0TST").next().unwrap();
    let (tones, _) = FtxEncoder::tones("<KD0TST> VP2V/WE9G RR73", mode).unwrap();
    FtxEncoder::remember(&other);
    dec.set_ap("KD0TST", "", None);
    let got = dec.decode(&noisy(mode, &[(tones, 1200.0)]), 2);
    assert!(got.iter().any(|g| g.text == "<KD0TST> VP2V/WE9G RR73"), "{other}: {got:?}");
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

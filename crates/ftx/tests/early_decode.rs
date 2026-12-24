//! The early, display-only FT8 pass on the recordings in Tests/wav, cut where the station runs it.

mod recordings;
use recordings::{fixtures, load_wav};

use std::time::Instant;

use qso_ftx::{EarlyDecoder, FtxDecoder, FtxMode, Raw};

const RATE: f64 = 12_000.0;

/// A message without its hashed calls (they depend on what the process heard before).
fn key(text: &str) -> Vec<&str> {
    text.split(' ').filter(|t| !t.is_empty() && !t.starts_with('<')).collect()
}

fn early_cut(samples: &[f32]) -> &[f32] {
    &samples[..(EarlyDecoder::at(FtxMode::Ft8).unwrap() * RATE) as usize]
}

fn full_cut(samples: &[f32]) -> &[f32] {
    &samples[..(FtxMode::Ft8.decode_at() * RATE) as usize]
}

#[test]
fn early_pass_is_ft8_only_and_runs_at_wsjtx_half_symbol_41() {
    let at = EarlyDecoder::at(FtxMode::Ft8).unwrap();
    assert!((at - 11.808).abs() < 1e-9);
    assert!(at < FtxMode::Ft8.decode_at());
    assert!(EarlyDecoder::new(FtxMode::Ft4).is_none() && EarlyDecoder::at(FtxMode::Ft4).is_none());
    assert!(EarlyDecoder::new(FtxMode::Ft2).is_none());
}

/// The recordings' signals start late (DT about 0.9 s), so these also run with the audio
/// advanced 0.8 s, nearer the usual DT. Both must decode most signals from 11.8 s of audio
/// and nothing the full decode at 13.9 s doesn't.
#[test]
fn early_pass_decodes_strong_signals_and_nothing_the_final_decode_lacks() {
    for advance in [0.0, 0.8] {
        let (mut total, mut early_found, mut strong, mut strong_found) = (0, 0, 0, 0);
        let mut times = Vec::new();
        for (wav, _) in fixtures() {
            let all = load_wav(&wav);
            let samples = &all[(advance * RATE) as usize..];
            let full = FtxDecoder::new(FtxMode::Ft8).decode(full_cut(samples), 2);
            let mut early = EarlyDecoder::new(FtxMode::Ft8).unwrap();
            let t = Instant::now();
            let got = early.decode(early_cut(samples));
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            for g in &got {
                assert_eq!(g.ap, 0, "{}: {} used a-priori hints", wav.display(), g.text);
                assert!(
                    full.iter().any(|f| key(&f.text) == key(&g.text)),
                    "{} (+{advance} s): early {} at {} Hz is not in the full decode",
                    wav.display(),
                    g.text,
                    g.freq
                );
            }
            total += full.len();
            early_found += got.len();
            for f in full.iter().filter(|f| f.snr >= -10) {
                strong += 1;
                strong_found += got.iter().any(|g| key(&g.text) == key(&f.text)) as usize;
            }
        }
        times.sort_by(f64::total_cmp);
        eprintln!(
            "advance {advance} s: early {early_found}/{total} of the final decodes, {strong_found}/{strong} at -10 dB or better; \
             median {:.1} ms, max {:.1} ms",
            times[times.len() / 2],
            times[times.len() - 1]
        );
        assert!(early_found * 10 >= total * 6, "only {early_found} of {total}");
        assert!(strong_found * 10 >= strong * 8, "only {strong_found} of {strong} strong signals");
    }
}

/// The same decoder serves every period. Its result must not depend on the audio it decoded
/// before (the spectrum's first frame overlaps the previous call's audio unless cleared). Hashed
/// calls are left out: the tests beside this one add to the calls heard.
#[test]
fn early_pass_never_reads_audio_from_an_earlier_period() {
    let fx = fixtures();
    let periods: Vec<Vec<f32>> = fx.iter().map(|(wav, _)| load_wav(wav)).collect();
    let rows = |r: Vec<Raw>| {
        let mut v: Vec<_> = r.iter().map(|r| (key(&r.text).join(" "), r.freq, r.snr, (r.dt * 100.0).round() as i64)).collect();
        v.sort();
        v
    };
    let mut shared = EarlyDecoder::new(FtxMode::Ft8).unwrap();
    for pair in periods.windows(2) {
        // A loud previous period, its tail in the decoder's spectrum overlap.
        let loud: Vec<f32> = pair[0].iter().map(|x| x * 8.0).collect();
        shared.decode(early_cut(&loud));
        let reused = shared.decode(early_cut(&pair[1]));
        let fresh = EarlyDecoder::new(FtxMode::Ft8).unwrap().decode(early_cut(&pair[1]));
        assert_eq!(rows(reused), rows(fresh));
    }
}

/// All nine recordings mixed into one crowded period: the early pass's cost on a busy band,
/// next to the final decode it must never hold up. Run with --ignored --nocapture.
#[test]
#[ignore = "release timing of the early pass on a crowded period"]
fn early_pass_timing_on_a_crowded_band() {
    let periods: Vec<Vec<f32>> = fixtures().iter().map(|(wav, _)| load_wav(wav)).collect();
    let len = periods.iter().map(Vec::len).min().unwrap();
    let mixed: Vec<f32> = (0..len).map(|i| periods.iter().map(|p| p[i]).sum::<f32>() / 3.0).collect();
    let mut early = EarlyDecoder::new(FtxMode::Ft8).unwrap();
    let mut final_decoder = FtxDecoder::new(FtxMode::Ft8);
    let (mut early_ms, mut final_ms) = (Vec::new(), Vec::new());
    let (mut got, mut full) = (Vec::new(), Vec::new());
    for _ in 0..10 {
        let t = Instant::now();
        got = early.decode(early_cut(&mixed));
        early_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        full = final_decoder.decode(full_cut(&mixed), 2);
        final_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    early_ms.sort_by(f64::total_cmp);
    final_ms.sort_by(f64::total_cmp);
    let missing = got.iter().filter(|g| !full.iter().any(|f| key(&f.text) == key(&g.text))).count();
    eprintln!(
        "crowded period: early {} decodes (median {:.1} ms, max {:.1} ms); Normal at 13.9 s {} decodes (median {:.1} ms); {missing} early not in final",
        got.len(), early_ms[5], early_ms[9], full.len(), final_ms[5]
    );
    assert!(early_ms[9] < 400.0);
}

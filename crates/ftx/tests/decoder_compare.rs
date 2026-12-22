//! The offline QSO Studio and WSJT-X runners for scripts/decoder_compare.py.

#[allow(dead_code)]
mod recordings;

use qso_ftx::{FtxMode, JT9Context, JT9Decoder};
use recordings::recording_slot;
use std::{env, fs, time::Instant};

#[test]
fn replay_distinguishes_a_missing_ft4_period_from_consecutive_ft8() {
    let slot = |stamp, mode| recording_slot(stamp, mode).unwrap().1;
    let ft4 = FtxMode::Ft4;
    assert_eq!(slot("260101_000007", ft4), 1);
    assert_eq!(slot("260101_000008", ft4), 1);
    assert_eq!(slot("260101_000015", ft4), 2);
    assert_eq!(slot("260101_000015", FtxMode::Ft8), 1);
    assert!(recording_slot("ft4_16_000000", ft4).is_none());
}

#[test]
fn native_replay_can_apply_generic_cq_without_a_station_call() {
    use qso_ftx::FtxEncoder;

    let mode = FtxMode::Ft8;
    let message = "CQ KD0TST DM79";
    let (mut tones, _) = FtxEncoder::tones(message, mode).unwrap();
    // Corrupt the first six data symbols in the CQ prefix, leaving sync intact.
    for tone in &mut tones[7..13] {
        *tone = (*tone + 7) % 8;
    }
    let mut samples = vec![0.0; (FtxMode::TX_START * 12_000.0) as usize];
    samples.extend(FtxEncoder::audio(&tones, mode, 1500.0, 12_000.0));
    samples.resize((mode.decode_at() * 12_000.0) as usize, 0.0);

    let baseline = recordings::native_replay_decoder(mode, false).decode(&samples, 2);
    assert!(baseline.iter().all(|row| row.text != message));
    let rows = recordings::native_replay_decoder(mode, true).decode(&samples, 2);
    assert!(rows.iter().any(|row| row.text == message && row.ap == 1));
}

#[test]
#[ignore = "requires the prepared WAV directory from scripts/decoder_compare.py"]
fn replay() {
    let mode: FtxMode = env::var("QSOSTUDIO_COMPARE_MODE").unwrap().parse().unwrap();
    assert!(matches!(mode, FtxMode::Ft8 | FtxMode::Ft4));
    let depth: i32 = env::var("QSOSTUDIO_COMPARE_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=3).contains(&depth));
    let jt9 = match env::var("QSOSTUDIO_COMPARE_DECODER").as_deref() {
        Ok("qso") => None,
        Ok("wsjtx") => Some(JT9Decoder::new().expect("WSJT-X jt9 is unavailable")),
        _ => panic!("expected qso or wsjtx"),
    };
    let cq_ap = jt9.is_none() && recordings::native_cq_ap_enabled();
    let mut native = recordings::native_replay_decoder(mode, cq_ap);
    let mut files: Vec<_> = fs::read_dir(env::var_os("QSOSTUDIO_COMPARE_WAVS").unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "wav"))
        .collect();
    files.sort_by(|a, b| {
        let key = |path: &std::path::Path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.starts_with(|ch: char| ch.is_ascii_digit()))
        };
        key(a).cmp(&key(b)).then_with(|| a.cmp(b))
    });
    assert!(!files.is_empty(), "no prepared WAVs");
    let cutoff = (mode.decode_at() * 12_000.0) as usize;
    println!("\nI\t{mode}\t{cutoff}");
    if jt9.is_none() {
        println!("Q\t{}", u8::from(cq_ap));
    }
    let mut previous = None;
    let mut history_rows = 0;
    let mut resets = 0;
    for file in files {
        let name = file.file_stem().unwrap().to_str().unwrap();
        let current = recording_slot(name, mode);
        if current.is_none() || previous != current.map(|(day, slot)| (day, slot - 1)) {
            native.clear_history();
            resets += 1;
        }
        previous = current;
        let mut samples = recordings::load_wav(&file);
        samples.resize(cutoff, 0.0);
        let start = Instant::now();
        let rows = match &jt9 {
            Some(decoder) => decoder
                .decode(&samples, mode, depth, &JT9Context::default(), 20.0)
                .unwrap_or_else(|| panic!("WSJT-X failed or timed out for {name}")),
            None => native.decode(&samples, depth),
        };
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if jt9.is_none() {
            history_rows += rows
                .iter()
                .filter(|r| r.ap == qso_ftx::Raw::NATIVE_HISTORY)
                .count();
        }
        println!("T\t{name}\t{ms:.3}\t{}", rows.len());
        for row in rows {
            println!("R\t{name}\t{}\t{}\t{}", row.freq, row.snr, row.text);
        }
    }
    if jt9.is_none() {
        println!(
            "Native history resets including first file {resets}, display-only rows {history_rows}"
        );
    }
}

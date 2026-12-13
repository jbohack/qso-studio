//! The offline QSO Studio and WSJT-X runners for scripts/decoder_compare.py.

#[allow(dead_code)]
mod recordings;

use qso_ftx::{FtxDecoder, FtxMode, JT9Context, JT9Decoder};
use std::{env, fs, time::Instant};

// WAV names round FT4's half-second boundaries to whole UTC seconds.
// Keep the date separate so unrelated days cannot share a signal track.
fn recording_slot(name: &str, mode: FtxMode) -> Option<(u32, i64)> {
    let (day, time) = name.split_once('_')?;
    if day.len() != 6 || time.len() != 6 || !name.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
        return None;
    }
    let time: u32 = time.parse().ok()?;
    let (h, m, s) = (time / 10000, time / 100 % 100, time % 100);
    if h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    let seconds = f64::from(3600 * h + 60 * m + s);
    Some((day.parse().ok()?, mode.slot(seconds + 0.5)))
}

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
#[ignore = "requires the prepared WAV directory from scripts/decoder_compare.py"]
fn replay() {
    let mode: FtxMode = env::var("QSOSTUDIO_COMPARE_MODE").unwrap().parse().unwrap();
    assert!(matches!(mode, FtxMode::Ft8 | FtxMode::Ft4));
    let depth: i32 = env::var("QSOSTUDIO_COMPARE_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=3).contains(&depth));
    let mut native = FtxDecoder::new(mode);
    let jt9 = match env::var("QSOSTUDIO_COMPARE_DECODER").as_deref() {
        Ok("qso") => None,
        Ok("wsjtx") => Some(JT9Decoder::new().expect("WSJT-X jt9 is unavailable")),
        _ => panic!("expected qso or wsjtx"),
    };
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

//! The offline QSO Studio and WSJT-X runners for scripts/decoder_compare.py.

#[allow(dead_code)]
mod recordings;

use qso_ftx::{FtxDecoder, FtxMode, JT9Context, JT9Decoder};
use std::{env, fs, time::Instant};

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
    let mut previous_on_air = false;
    for file in files {
        let name = file.file_stem().unwrap().to_str().unwrap();
        let on_air = name.starts_with(|ch: char| ch.is_ascii_digit());
        if !previous_on_air || !on_air {
            native.clear_history();
        }
        previous_on_air = on_air;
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
        println!("T\t{name}\t{ms:.3}\t{}", rows.len());
        for row in rows {
            println!("R\t{name}\t{}\t{}\t{}", row.freq, row.snr, row.text);
        }
    }
}

//! The nine recorded FT8 periods and corresponding WSJT-X reference decodes.
use qso_ftx::{FtxDecoder, FtxMode, JT9Decoder, Raw};
use std::path::{Path, PathBuf};

/// Compare against the station's generic CQ template without injecting callsign hints.
#[allow(dead_code)] // Shared by several independent integration test binaries.
pub fn native_replay_decoder(mode: FtxMode, cq_ap: bool) -> FtxDecoder {
    let mut decoder = FtxDecoder::new(mode);
    if cq_ap {
        decoder.set_ap("", "", None);
    }
    decoder
}

#[allow(dead_code)] // Shared by several independent integration test binaries.
pub fn native_cq_ap_enabled() -> bool {
    std::env::var("QSOSTUDIO_NATIVE_CQ_AP").as_deref() != Ok("0")
}

fn wav_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Tests/wav")
}

/// 16-bit mono PCM at 12 kHz. Allow metadata chunks before fmt or data.
pub fn load_wav(path: &Path) -> Vec<f32> {
    assert!(
        path.metadata().unwrap().len() <= 2_000_000,
        "expected a single period"
    );
    let b = std::fs::read(path).unwrap();
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(&b[8..12], b"WAVE");
    let mut pcm = false;
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        assert!(len <= b.len() - i - 8, "truncated WAV chunk");
        let data = &b[i + 8..i + 8 + len];
        if &b[i..i + 4] == b"fmt " {
            assert!(len >= 16);
            assert_eq!(&data[..4], &[1, 0, 1, 0], "PCM mono");
            assert_eq!(
                u32::from_le_bytes(data[4..8].try_into().unwrap()),
                12_000,
                "12 kHz"
            );
            assert_eq!(&data[12..16], &[2, 0, 16, 0], "16-bit samples");
            pcm = true;
        } else if &b[i..i + 4] == b"data" {
            assert!(pcm && len > 0 && len & 1 == 0, "invalid PCM data");
            let (samples, _) = data.as_chunks::<2>();
            return samples
                .iter()
                .map(|s| i16::from_le_bytes(*s) as f32 / 32768.0)
                .collect();
        }
        i += 8 + len + (len & 1);
    }
    panic!("no data chunk in {}", path.display());
}

/// (wav, WSJT-X's decodes) for every fixture.
pub fn fixtures() -> Vec<(PathBuf, Vec<Raw>)> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(wav_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wav"))
        .collect();
    v.sort();
    v.into_iter()
        .map(|w| {
            let txt = std::fs::read_to_string(w.with_extension("txt")).unwrap();
            let refs: Vec<Raw> = txt.lines().filter_map(|line| {
                // In these WSJT-X exports the country starts in column 44.
                // A directed CQ can leave only two spaces before it.
                let message = match line.get(..43) {
                    Some(prefix) if prefix.contains("~  CQ ") && prefix.ends_with("  ") => prefix,
                    _ => line,
                };
                JT9Decoder::parse(message)
            }).collect();
            assert_eq!(
                refs.len(),
                txt.lines().filter(|l| !l.trim().is_empty()).count(),
                "every reference line parses"
            );
            (w, refs)
        })
        .collect()
}

/// Use the reference message from the recording without copying on-air calls into tests.
#[allow(dead_code)] // Shared by several independent integration test binaries.
pub fn reference_at(rows: &[Raw], freq: i32) -> &str {
    rows.iter()
        .find(|r| r.freq == freq)
        .unwrap_or_else(|| panic!("missing reference at {freq} Hz"))
        .text
        .as_str()
}

// WAV names round FT4's half-second boundaries to whole UTC seconds.
// Keep the date separate so unrelated days cannot share a signal track.
#[allow(dead_code)] // Shared by several independent integration test binaries.
pub fn recording_slot(name: &str, mode: FtxMode) -> Option<(u32, i64)> {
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

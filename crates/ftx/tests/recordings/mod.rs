//! The nine recorded FT8 periods and corresponding WSJT-X reference decodes.
use qso_ftx::{JT9Decoder, Raw};
use std::path::{Path, PathBuf};

fn wav_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Tests/wav")
}

/// 16-bit mono PCM at 12 kHz (the fixtures), as floats.
pub fn load_wav(path: &Path) -> Vec<f32> {
    let b = std::fs::read(path).unwrap();
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(b[24..28].try_into().unwrap()),
        12_000,
        "12 kHz"
    );
    assert_eq!(u16::from_le_bytes(b[22..24].try_into().unwrap()), 1, "mono");
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"data" {
            let data = &b[i + 8..(i + 8 + len).min(b.len())];
            return (0..data.len() / 2)
                .map(|k| i16::from_le_bytes([data[2 * k], data[2 * k + 1]]) as f32 / 32768.0)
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

//! JT9Decoder with WSJT-X's jt9, when it's installed (skipped otherwise): the recordings in
//! Tests/wav decode as WSJT-X decoded them, a timeout stops jt9, and work folders of processes
//! that are gone are removed. In a test binary of its own: it sets QSO_STUDIO_DATA, which nothing
//! else may read meanwhile.

use std::path::PathBuf;

use qso_ftx::{FtxEncoder, FtxMode, JT9Context, JT9Decoder, Raw};

fn wav_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Tests/wav")
}

/// 16-bit mono PCM at 12 kHz (the fixtures), as floats.
fn load_wav(path: &PathBuf) -> Vec<f32> {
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
fn fixtures() -> Vec<(PathBuf, Vec<Raw>)> {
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
            let refs: Vec<Raw> = txt.lines().filter_map(JT9Decoder::parse).collect();
            assert_eq!(
                refs.len(),
                txt.lines().filter(|l| !l.trim().is_empty()).count(),
                "every reference line parses"
            );
            (w, refs)
        })
        .collect()
}

fn check_compound_history(jt9: &JT9Decoder) {
    let mode = FtxMode::Ft4;
    let audio = |message| {
        let (tones, _) = FtxEncoder::tones(message, mode).unwrap();
        let mut samples = vec![0.0; (FtxMode::TX_START * 12_000.0) as usize];
        samples.extend(FtxEncoder::audio(&tones, mode, 1500.0, 12_000.0));
        samples
    };
    let prior = audio("CQ W1AW/4");
    let ctx = JT9Context { my_call: "W1AW/4".into(), dx_call: "KD0TST".into(), ..Default::default() };
    let replay = |message| jt9.decode_with_history(&audio(message), mode, 3, &ctx, 10.0, Some(&prior)).unwrap();
    let reply = replay("W1AW/4 KD0TST DM79");
    assert!(reply.iter().any(|r| r.text == "<W1AW/4> KD0TST DM79"), "{reply:?}");
    assert!(!reply.iter().any(|r| r.text.starts_with("CQ ")), "{reply:?}");

    // The same sender and grid with a different hash must never become a reply to us.
    let other = replay("W1AW/3 KD0TST DM79");
    assert!(other.iter().any(|r| r.text.ends_with(" KD0TST DM79")), "{other:?}");
    assert!(other.iter().all(|r| !r.text.contains("W1AW/4")), "{other:?}");
}

/// With WSJT-X's jt9 installed: the recordings decode as WSJT-X decoded them.
#[test]
fn jt9_decodes_recordings() {
    // Work folders under a scratch data folder, not the user's cache (only this test reads paths).
    let data = std::env::temp_dir().join(format!("qso-ftx-jt9-{}", std::process::id()));
    std::env::set_var("QSO_STUDIO_DATA", &data);
    // A folder left by a process that's gone is cleaned up; ours is made.
    let stale = qso_common::paths::cache_dir().join("jt9").join("999999");
    std::fs::create_dir_all(&stale).unwrap();
    let Some(jt9) = JT9Decoder::new() else {
        eprintln!("jt9 not found: skipped");
        let _ = std::fs::remove_dir_all(&data);
        return;
    };
    assert!(!stale.exists(), "dead process's folder removed");
    assert!(jt9.dir().ends_with(std::process::id().to_string()));
    let ctx = JT9Context {
        my_call: "KD0TST".into(),
        my_grid: "DM79lv".into(),
        ..Default::default()
    };
    for (wav, refs) in fixtures().iter().take(3) {
        let got = jt9
            .decode(&load_wav(wav), FtxMode::Ft8, 2, &ctx, 30.0)
            .expect("jt9 ran");
        for r in refs {
            assert!(
                got.iter()
                    .any(|g| g.text == r.text && (g.freq - r.freq).abs() <= 2),
                "{}: {} missing: {got:?}",
                wav.display(),
                r.text
            );
        }
    }
    // Out of time: None (and jt9 is stopped).
    assert!(jt9
        .decode(&load_wav(&fixtures()[5].0), FtxMode::Ft8, 3, &ctx, 0.0)
        .is_none());
    check_compound_history(&jt9);
    let _ = std::fs::remove_dir_all(&data);
}

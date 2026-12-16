//! JT9Decoder with WSJT-X's jt9, when it's installed (skipped otherwise): the recordings in
//! Tests/wav decode as WSJT-X decoded them, a timeout stops jt9, and work folders of processes
//! that are gone are removed. In a test binary of its own: it sets QSO_STUDIO_DATA, which nothing
//! else may read meanwhile.

mod recordings;
use recordings::{fixtures, load_wav};

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode, JT9Context, JT9Decoder};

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
    // A nonstandard call goes hashed in a standard message (bracketed: unbracketed, it can only
    // go in full, in a type 4 message).
    let reply = replay("<W1AW/4> KD0TST DM79");
    assert!(reply.iter().any(|r| r.text == "<W1AW/4> KD0TST DM79"), "{reply:?}");
    assert!(!reply.iter().any(|r| r.text.starts_with("CQ ")), "{reply:?}");

    // The same sender and grid with a different hash must never become a reply to us.
    let other = replay("<W1AW/3> KD0TST DM79");
    assert!(other.iter().any(|r| r.text.ends_with(" KD0TST DM79")), "{other:?}");
    assert!(other.iter().all(|r| !r.text.contains("W1AW/4")), "{other:?}");
}

/// The built-in decoder reports the DT jt9 reports for the same signal, FT4 included. jt9
/// prints one decimal: DT 0.03 shows as 0.0 and 0.08 as 0.1, so a 48 ms FT4 offset shows.
fn check_dt_agrees(jt9: &JT9Decoder) {
    for mode in [FtxMode::Ft8, FtxMode::Ft4] {
        let (tones, _) = FtxEncoder::tones("K1ABC W9XYZ RR73", mode).unwrap();
        for dt in [-0.2, 0.03, 0.08, 0.3] {
            // Sent at the mode's own start plus DT.
            let mut samples = vec![0.0; ((mode.tx_start() + dt) * 12_000.0).round() as usize];
            samples.extend(FtxEncoder::audio(&tones, mode, 1500.0, 12_000.0).iter().map(|x| 0.1 * x));
            samples.resize((mode.decode_at() * 12_000.0) as usize, 0.0);
            let theirs = jt9.decode(&samples, mode, 1, &JT9Context::default(), 30.0).expect("jt9 ran");
            let ours = FtxDecoder::new(mode).decode(&samples, 1);
            let find = |rows: &[qso_ftx::Raw]| rows.iter().find(|r| r.text == "K1ABC W9XYZ RR73").map(|r| r.dt);
            let (theirs, ours) = (find(&theirs).expect("jt9 decode"), find(&ours).expect("native decode"));
            assert!((theirs - dt).abs() <= 0.05 + 1e-9, "{mode} sent at DT {dt}: jt9 measured {theirs}");
            assert!((theirs - ours).abs() <= 0.05 + 1e-9, "{mode} sent at DT {dt}: jt9 {theirs}, ours {ours}");
        }
    }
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
    // The display extension keeps the real live flags and can finish a weak slot.
    let (wav, refs) = &fixtures()[0];
    let extended = jt9.try_decode_station(&load_wav(wav), FtxMode::Ft8, 3, &ctx, true).unwrap();
    assert!(refs.iter().all(|r| extended.iter().any(|g| g.text == r.text && g.freq.abs_diff(r.freq) <= 2)));
    // Out of time: None (and jt9 is stopped).
    assert!(jt9
        .decode(&load_wav(&fixtures()[5].0), FtxMode::Ft8, 3, &ctx, 0.0)
        .is_none());
    check_compound_history(&jt9);
    check_dt_agrees(&jt9);

    // Failure to write jt9's input still returns the built-in live decodes.
    std::fs::remove_dir_all(jt9.dir()).unwrap();
    let mode = FtxMode::Ft8;
    let mut own = FtxDecoder::new(mode);
    let (tones, _) = FtxEncoder::tones("CQ KD0TST DM79", mode).unwrap();
    let mut samples = vec![0.0; (FtxMode::TX_START * 12_000.0) as usize];
    samples.extend(FtxEncoder::audio(&tones, mode, 1500.0, 12_000.0));
    samples.resize((mode.decode_at() * 12_000.0) as usize, 0.0);
    let mut first = Vec::new();
    let (got, completed) = jt9.decode_period_with_preview(&mut own, &samples, 2, 2, &ctx, |rows| {
        first = rows.to_vec();
    });
    assert!(!completed);
    assert_eq!(first, got);
    assert!(got.iter().any(|r| r.text == "CQ KD0TST DM79"), "{got:?}");

    let _ = std::fs::remove_dir_all(&data);
}

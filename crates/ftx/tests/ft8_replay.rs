//! Repeat the same recordings through the live FT8 decode path, starting with
//! an empty jt9 cache. No simulated peer runs between periods to warm the cache.
//! cargo test --release -p qso-ftx --test ft8_replay -- --ignored --nocapture
//! Set QSO_STUDIO_REPLAY_PASSES for a longer run (nine periods per pass).
//! Set QSO_STUDIO_REPLAY_DEPTH to 1, 2 or 3 to compare the station's depth settings.

mod recordings;

use qso_ftx::{FtxDecoder, FtxMode, JT9Context, JT9Decoder, Raw};
use std::time::Instant;

fn same_message(a: &str, b: &str) -> bool {
    // Hearing the full call can turn <...> into a name between passes.
    // Two different known calls must still be counted as different messages.
    let mut other = b.split_whitespace();
    for word in a.split_whitespace() {
        let Some(peer) = other.next() else {
            return false;
        };
        if word != peer
            && !(word == "<...>" && peer.starts_with('<') && peer.ends_with('>'))
            && !(peer == "<...>" && word.starts_with('<') && word.ends_with('>'))
        {
            return false;
        }
    }
    other.next().is_none()
}

fn matches(a: &Raw, b: &Raw) -> bool {
    (a.freq - b.freq).abs() <= 5 && same_message(&a.text, &b.text)
}

#[test]
fn comparison_preserves_known_calls_and_message_order() {
    let reply = "<W1AW/4> KD0TST DM79";
    assert!(same_message(reply, "<...> KD0TST DM79"));
    assert!(!same_message(reply, "<W1AW/3> KD0TST DM79"));
    assert!(!same_message(reply, "KD0TST <...> DM79"));
    assert!(!same_message(reply, "<...> KD0TST"));
    assert!(!same_message("<...> KD0TST", reply));
}

#[test]
#[ignore = "timed replay of recorded FT8 periods with WSJT-X installed"]
fn ft8_replay() {
    let passes = std::env::var("QSO_STUDIO_REPLAY_PASSES")
        .map(|s| s.parse::<usize>().expect("expected a positive pass count"))
        .unwrap_or(3);
    assert!(passes > 0);
    let requested = std::env::var("QSO_STUDIO_REPLAY_DEPTH")
        .map(|s| s.parse::<i32>().expect("expected a depth from 1 to 3"))
        .unwrap_or(3);
    assert!((1..=3).contains(&requested));
    let mode = FtxMode::Ft8;
    let ctx = JT9Context {
        my_call: "KD0TST".into(),
        my_grid: "DM79".into(),
        ..Default::default()
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let data = std::env::temp_dir().join(format!("qso-ft8-replay-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&data).unwrap();
    std::env::set_var("QSO_STUDIO_DATA", &data);
    let jt9 = JT9Decoder::new().expect("install WSJT-X or set QSO_STUDIO_JT9 for this replay");
    let mut own = FtxDecoder::new(mode);
    let recordings = recordings::fixtures();
    assert_eq!(recordings.len(), 9);
    let mut last_ms = 0;
    let limit_ms = (JT9Decoder::period_timeout(mode) * 1000.0) as i64;
    let mut total_fallbacks = 0;
    for pass in 1..=passes {
        let mut times = Vec::new();
        let (mut expected, mut found, mut extra, mut fallbacks) = (0, 0, 0, 0);
        for (path, refs) in &recordings {
            let samples = recordings::load_wav(path);
            let x = &samples[..(mode.decode_at() * 12_000.0) as usize];
            let depth = JT9Decoder::period_depth(requested, true, last_ms);
            let start = Instant::now();
            own.set_ap(&ctx.my_call, "", None);
            let (rows, completed) = jt9.decode_period(&mut own, x, depth, &ctx);
            last_ms = start.elapsed().as_millis() as i64;
            times.push(last_ms);
            fallbacks += usize::from(!completed);
            let hits = refs
                .iter()
                .filter(|r| rows.iter().any(|g| matches(g, r)))
                .count();
            expected += refs.len();
            found += hits;
            extra += rows
                .iter()
                .filter(|g| !refs.iter().any(|r| matches(g, r)))
                .count();
            let source = if completed {
                "jt9 + local"
            } else {
                "local fallback"
            };
            println!(
                "{} depth {depth} {last_ms} ms {source} matched {hits}/{}",
                path.file_stem().unwrap().to_string_lossy(),
                refs.len()
            );
        }
        times.sort_unstable();
        let late = times.iter().filter(|&&ms| ms > limit_ms).count();
        println!("Pass {pass}: median {} ms, worst {} ms, over budget {late}, fallbacks {fallbacks}, matched {found}/{expected}, additional {extra}",
                 times[times.len()/2], times.last().unwrap());
        total_fallbacks += fallbacks;
        // Timing varies by machine. Check that the fallback still produces
        // useful results even on a machine where every external run times out.
        assert!(
            found * 100 >= expected * 85,
            "pass {pass} matched only {found}/{expected}"
        );
    }
    println!(
        "{total_fallbacks} fallbacks in {} recorded periods",
        passes * recordings.len()
    );
    std::fs::remove_dir_all(data).unwrap();
}

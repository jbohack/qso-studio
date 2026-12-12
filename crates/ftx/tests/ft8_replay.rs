//! Repeat the same recordings through the live FT8 decode path, starting with
//! an empty jt9 cache. No simulated peer runs between periods to warm the cache.
//! cargo test --release -p qso-ftx --test ft8_replay -- --ignored --nocapture
//! Set QSO_STUDIO_REPLAY_PASSES for a longer run (nine periods per pass).
//! Set QSO_STUDIO_REPLAY_DEPTH to 1, 2 or 3 to compare the station's depth settings.
//! QSO_STUDIO_REPLAY_LOCAL_DEPTH overrides only the built-in decoder in this experiment.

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
    a.freq.abs_diff(b.freq) <= 5 && same_message(&a.text, &b.text)
}

// Pair each decode with at most one reference, preferring the closest
// frequency. A repeated decode must not inflate the reference hit count.
fn compare<'a>(refs: &'a [Raw], rows: &'a [Raw]) -> (Vec<&'a Raw>, Vec<&'a Raw>) {
    let mut extra: Vec<_> = rows.iter().collect();
    let mut missed = Vec::new();
    for r in refs {
        let matched = extra.iter().enumerate()
            .filter(|(_, g)| matches(g, r))
            .min_by_key(|(_, g)| g.freq.abs_diff(r.freq));
        if let Some((i, _)) = matched {
            extra.remove(i);
        } else {
            missed.push(r);
        }
    }
    (missed, extra)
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
fn exported_country_is_not_part_of_the_transmitted_message() {
    let recordings = recordings::fixtures();
    let (_, rows) = recordings.iter().find(|(p, _)| p.ends_with("191111_110615.wav")).unwrap();
    let cq = rows.iter().find(|r| r.freq == 2656).unwrap();
    assert_eq!(cq.text, "CQ JA OH1LWZ KP11");
}

#[test]
fn one_decode_cannot_cover_two_reference_signals() {
    let raw = |freq| Raw { freq, text: "CQ W1AW FN31".into(), dt: 0.1, snr: -12, ap: 0 };
    let refs = [raw(1200), raw(1207)];
    let rows = [raw(1202), raw(1300)];
    let (missed, extra) = compare(&refs, &rows);
    assert_eq!(missed, [&refs[1]]);
    assert_eq!(extra, [&rows[1]]);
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
    let local_depth = std::env::var("QSO_STUDIO_REPLAY_LOCAL_DEPTH")
        .ok().map(|s| s.parse::<i32>().expect("expected a local depth from 1 to 3"));
    if let Some(d) = local_depth {
        assert!((1..=3).contains(&d));
        println!("Experimental local depth {d}");
    }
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
            let (rows, completed) = if let Some(d) = local_depth {
                jt9.decode_period_with_depths(&mut own, x, depth, d, &ctx)
            } else {
                jt9.decode_period(&mut own, x, depth, &ctx)
            };
            last_ms = start.elapsed().as_millis() as i64;
            times.push(last_ms);
            fallbacks += usize::from(!completed);
            let (missed, additional) = compare(refs, &rows);
            let hits = refs.len() - missed.len();
            expected += refs.len();
            found += hits;
            extra += additional.len();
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
            if pass == 1 {
                for (label, signals) in [("missed", missed), ("additional", additional)] {
                    for row in signals {
                        println!("  {label} {} Hz {}", row.freq, row.text);
                    }
                }
            }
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

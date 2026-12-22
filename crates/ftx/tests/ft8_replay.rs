//! Repeat the same recordings through the live FT8 decode path, starting with
//! an empty jt9 cache. No simulated peer runs between periods to warm the cache.
//! cargo test --release -p qso-ftx --test ft8_replay -- --ignored --nocapture
//! Set QSO_STUDIO_REPLAY_PASSES for a longer run (nine periods per pass).
//! Set QSO_STUDIO_REPLAY_DEPTH to 1, 2 or 3 to compare the station's depth settings.
//! QSO_STUDIO_REPLAY_LOCAL_DEPTH overrides only the built-in decoder in this experiment.
//! Set QSO_STUDIO_REPLAY_LOCAL=1 to time the built-in decoder alone at fixed depth.
//! QSO_STUDIO_REPLAY_DIR selects a folder of individual periods for an offline
//! comparison with jt9. Set QSO_STUDIO_REPLAY_MODE to FT8 (default) or FT4.

mod recordings;

use qso_ftx::{FtxDecoder, FtxMode, JT9Context, JT9Decoder, Raw};
use std::path::Path;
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

// Pair one-to-one. Prefer an exact callsign over an unresolved hash.
fn compare<'a>(refs: &'a [Raw], rows: &'a [Raw], tolerance: u32) -> (Vec<&'a Raw>, Vec<&'a Raw>) {
    let mut available: Vec<_> = refs.iter().collect();
    let mut paired = vec![false; rows.len()];
    for exact in [true, false] {
        for (slot, row) in rows.iter().enumerate() {
            if paired[slot] {
                continue;
            }
            if let Some((i, _)) = available
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    row.freq.abs_diff(r.freq) <= tolerance
                        && if exact {
                            row.text == r.text
                        } else {
                            same_message(&row.text, &r.text)
                        }
                })
                .min_by_key(|(_, r)| row.freq.abs_diff(r.freq))
            {
                available.swap_remove(i);
                paired[slot] = true;
            }
        }
    }
    let additional = rows
        .iter()
        .zip(paired)
        .filter_map(|(row, used)| (!used).then_some(row))
        .collect();
    (available, additional)
}

fn matched_count(rows: &[Raw], refs: &[Raw], tolerance: u32) -> usize {
    refs.len() - compare(refs, rows, tolerance).0.len()
}

fn report_times(label: &str, times: &mut [f64]) {
    times.sort_unstable_by(f64::total_cmp);
    let n = times.len();
    let mean = times.iter().sum::<f64>() / n as f64;
    let median = (times[(n - 1) / 2] + times[n / 2]) / 2.0;
    let p95 = times[(n * 95).div_ceil(100) - 1];
    println!(
        "{label} mean {mean:.1} ms, median {median:.1} ms, p95 {p95:.1} ms, worst {:.1} ms",
        times[n - 1]
    );
}

// Offline corpus comparison. Both decoders receive the same audio, no AP
// context and a fixed depth. Extra rows on either side require adjudication.
fn replay_directory(dir: &Path, depth: i32, local_depth: Option<i32>, jt9: Option<&JT9Decoder>) {
    let mode = std::env::var("QSO_STUDIO_REPLAY_MODE")
        .unwrap_or_else(|_| "FT8".into())
        .parse::<FtxMode>()
        .expect("expected FT8 or FT4");
    assert!(
        matches!(mode, FtxMode::Ft8 | FtxMode::Ft4),
        "expected FT8 or FT4"
    );
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("read replay directory")
        .map(|f| f.unwrap().path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")))
        .collect();
    assert!(!files.is_empty(), "no WAV files in replay directory");
    files.sort();
    let cq_ap = recordings::native_cq_ap_enabled();
    let mut own = recordings::native_replay_decoder(mode, cq_ap);
    let mut native = Vec::new();
    let mut external = Vec::new();
    let (mut total, mut shared, mut reference) = (0, 0, 0);
    for path in &files {
        let mut audio = recordings::load_wav(path);
        // Short recordings get trailing silence, as in jt9's WAV wrapper.
        audio.resize((mode.decode_at() * 12_000.0) as usize, 0.0);
        let now = Instant::now();
        let rows = own.decode(&audio, local_depth.unwrap_or(depth));
        native.push(now.elapsed().as_secs_f64() * 1000.0);
        total += rows.len();
        if let Some(jt9) = jt9 {
            let now = Instant::now();
            let refs = jt9
                .decode(&audio, mode, depth, &JT9Context::default(), 20.0)
                .expect("offline jt9 failed or timed out");
            external.push(now.elapsed().as_secs_f64() * 1000.0);
            reference += refs.len();
            shared += matched_count(&rows, &refs, if mode == FtxMode::Ft8 { 5 } else { 8 });
        }
    }
    println!(
        "{mode} depth {depth}, {} slots, {total} built-in messages",
        files.len()
    );
    println!("Native generic CQ AP {cq_ap}");
    report_times("Built-in", &mut native);
    if jt9.is_some() {
        report_times("Offline jt9", &mut external);
        println!(
            "{shared} shared, {} built-in only, {} jt9 only",
            total - shared,
            reference - shared
        );
    }
}

#[test]
fn comparison_preserves_known_calls_and_message_order() {
    let reply = "<K1ABC/4> KD0TST DM79";
    assert!(same_message(reply, "<...> KD0TST DM79"));
    assert!(!same_message(reply, "<K1ABC/3> KD0TST DM79"));
    assert!(!same_message(reply, "KD0TST <...> DM79"));
    assert!(!same_message(reply, "<...> KD0TST"));
    assert!(!same_message("<...> KD0TST", reply));
    let row = JT9Decoder::parse("110615  -2  1.0  431 ~  K1ABC KD0TST R-17").unwrap();
    let pair = [row.clone(), row];
    assert_eq!(matched_count(&pair, &pair[..1], 5), 1);
    assert_eq!(matched_count(&pair[..1], &pair, 5), 1);
}

#[test]
fn exported_country_is_not_part_of_the_transmitted_message() {
    let recordings = recordings::fixtures();
    let (path, rows) = recordings
        .iter()
        .find(|(p, _)| p.ends_with("191111_110615.wav"))
        .unwrap();
    let cq = rows.iter().find(|r| r.freq == 2656).unwrap();
    let export = std::fs::read_to_string(path.with_extension("txt")).unwrap();
    let line = export.lines().find(|s| s.split_whitespace().nth(3) == Some("2656")).unwrap();
    let (_, fields) = line.split_once('~').unwrap();
    // This directed CQ has four fields followed by a one-word country.
    let (expected, _) = fields.trim().rsplit_once(' ').unwrap();
    assert!(cq.text == expected.trim_end(), "incorrect directed CQ at 2656 Hz");
}

#[test]
fn one_decode_cannot_cover_two_reference_signals() {
    let raw = |freq| Raw {
        freq,
        text: "CQ KD0TST DM79".into(),
        dt: 0.1,
        snr: -12,
        ap: 0,
    };
    let refs = [raw(1200), raw(1207)];
    let rows = [raw(1202), raw(1300)];
    let (missed, extra) = compare(&refs, &rows, 5);
    assert_eq!(missed, [&refs[1]]);
    assert_eq!(extra, [&rows[1]]);
}

#[test]
#[ignore = "timed replay of recorded FT8 periods"]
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
        .ok()
        .map(|s| {
            s.parse::<i32>()
                .expect("expected a local depth from 1 to 3")
        });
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
    let local_only = std::env::var("QSO_STUDIO_REPLAY_LOCAL").as_deref() == Ok("1");
    let jt9 = (!local_only).then(|| {
        JT9Decoder::new()
            .expect("install WSJT-X, set QSO_STUDIO_JT9 or use QSO_STUDIO_REPLAY_LOCAL=1")
    });
    if let Some(dir) = std::env::var_os("QSO_STUDIO_REPLAY_DIR") {
        replay_directory(Path::new(&dir), requested, local_depth, jt9.as_ref());
        std::fs::remove_dir_all(data).unwrap();
        return;
    }
    let mut own = FtxDecoder::new(mode);
    let recordings = recordings::fixtures();
    assert_eq!(recordings.len(), 9);
    let mut last_ms = 0;
    let limit_ms = (JT9Decoder::period_timeout(mode) * 1000.0) as i64;
    let mut total_fallbacks = 0;
    for pass in 1..=passes {
        let mut times = Vec::new();
        let mut preview = Vec::new();
        let (mut early, mut supplemental) = (0, 0);
        let (mut distinct, mut distinct_found) = (0, 0);
        let (mut expected, mut found, mut extra, mut fallbacks) = (0, 0, 0, 0);
        for (path, refs) in &recordings {
            let samples = recordings::load_wav(path);
            let x = &samples[..(mode.decode_at() * 12_000.0) as usize];
            let depth = JT9Decoder::period_depth(requested, !local_only, last_ms);
            let start = Instant::now();
            own.set_ap(&ctx.my_call, "", None);
            let (rows, source) = if let Some(jt9) = &jt9 {
                let mut first = Vec::new();
                let (rows, completed) = jt9.decode_period_with_preview(
                    &mut own,
                    x,
                    depth,
                    local_depth.unwrap_or(depth.min(2)),
                    &ctx,
                    |rows| {
                        preview.push(start.elapsed().as_secs_f64() * 1000.0);
                        first = rows.to_vec();
                    },
                );
                early += first.len();
                supplemental += rows.len() - matched_count(&rows, &first, 5);
                if completed {
                    (rows, "jt9 + local")
                } else {
                    fallbacks += 1;
                    (rows, "local fallback")
                }
            } else {
                (own.decode(x, local_depth.unwrap_or(depth)), "local")
            };
            last_ms = start.elapsed().as_millis() as i64;
            times.push(last_ms);
            let (missed, additional) = compare(refs, &rows, 5);
            let hits = refs.len() - missed.len();
            let mut unique: Vec<Raw> = Vec::new();
            for r in refs {
                match unique.iter_mut().find(|u| u.text == r.text) {
                    Some(u) if r.snr > u.snr => *u = r.clone(),
                    Some(_) => {}
                    None => unique.push(r.clone()),
                }
            }
            distinct += unique.len();
            distinct_found += matched_count(&rows, &unique, 5);
            expected += refs.len();
            found += hits;
            extra += additional.len();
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
        let mean = times.iter().sum::<i64>() as f64 / times.len() as f64;
        println!("Pass {pass}: mean {mean:.1} ms, median {} ms, worst {} ms, over budget {late}, fallbacks {fallbacks}, matched {found}/{expected}, additional {extra}",
                 times[times.len()/2], times.last().unwrap());
        total_fallbacks += fallbacks;
        println!("Distinct messages matched {distinct_found}/{distinct}");
        if !preview.is_empty() {
            report_times("Built-in ready", &mut preview);
            println!("{early} early rows, {supplemental} additional rows in final batches");
        }
        // Timing varies by machine. Check that the fallback still produces
        // useful results even on a machine where every external run times out.
        // The fast local search does only one pass, without subtraction or AP.
        let minimum = if local_only && local_depth.unwrap_or(requested) == 1 {
            80
        } else {
            85
        };
        assert!(
            found * 100 >= expected * minimum,
            "pass {pass} matched only {found}/{expected}"
        );
    }
    println!(
        "{total_fallbacks} fallbacks in {} recorded periods",
        passes * recordings.len()
    );
    std::fs::remove_dir_all(data).unwrap();
}

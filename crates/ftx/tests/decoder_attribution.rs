//! Raw data for scripts/decoder_attribution.py: Native output, every search candidate,
//! and a known-message probe of each reference decode with its soft bits against the
//! true codeword, for a directory of recordings.
//! The output names real stations, so it goes to a file the caller keeps private.

#[allow(dead_code)]
mod recordings;

use qso_ftx::diag::Prober;
use qso_ftx::FtxMode;
use recordings::recording_slot;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs, time::Instant};

const LOW_HZ: i32 = 100;
const HIGH_HZ: i32 = 3100;

/// Reference rows by recording name: (Hz, message) from decoder_compare.py's T/R format.
fn read_references(path: &Path) -> HashMap<String, Vec<(i32, String)>> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut refs: HashMap<String, Vec<(i32, String)>> = HashMap::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["T", name, ..] => {
                refs.entry((*name).to_string()).or_default();
            }
            ["R", name, hz, _snr, message] => refs.entry((*name).to_string()).or_default().push((
                hz.parse().unwrap_or_else(|_| panic!("{}: bad frequency {hz}", path.display())),
                message.split_whitespace().collect::<Vec<_>>().join(" "),
            )),
            _ => {}
        }
    }
    refs
}

fn recordings_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "wav"))
        .collect();
    files.sort();
    files
}

#[test]
#[ignore = "requires recordings and reference decodes; see scripts/decoder_attribution.py"]
fn attribution() {
    let mode: FtxMode = env::var("QSOSTUDIO_ATTRIB_MODE").unwrap().parse().unwrap();
    assert!(matches!(mode, FtxMode::Ft8 | FtxMode::Ft4), "FT8 or FT4");
    let depth: i32 = env::var("QSOSTUDIO_ATTRIB_DEPTH").map_or(3, |s| s.parse().unwrap());
    assert!((1..=3).contains(&depth));
    let output = PathBuf::from(env::var_os("QSOSTUDIO_ATTRIB_OUT").expect("QSOSTUDIO_ATTRIB_OUT"));
    let files = recordings_in(Path::new(&env::var_os("QSOSTUDIO_ATTRIB_WAVS").unwrap()));
    let limit = env::var("QSOSTUDIO_ATTRIB_LIMIT").map_or(usize::MAX, |s| s.parse().unwrap());
    let mut references = Vec::new();
    if let Some(paths) = env::var_os("QSOSTUDIO_ATTRIB_REFS") {
        references.extend(env::split_paths(&paths).map(|p| read_references(&p)));
    }
    // Match the pairing tolerance: the reference frequency is rounded to whole Hz.
    let radius = if mode == FtxMode::Ft8 { 5.0 } else { 8.0 };

    let cutoff = (mode.decode_at() * 12_000.0) as usize;
    let cq_ap = recordings::native_cq_ap_enabled();
    let mut decoder = recordings::native_replay_decoder(mode, cq_ap);
    let mut prober = Prober::new(mode).unwrap();
    let mut out = String::new();
    writeln!(out, "I\t{mode}\t{cutoff}\t{depth}\t{}", u8::from(cq_ap)).unwrap();
    let mut previous = None;
    let (mut slots, mut probes, mut candidates) = (0, 0, 0);
    for file in files.iter().take(limit) {
        let name = file.file_stem().unwrap().to_str().unwrap();
        // Probe only recordings that some reference covers, when references are given.
        if !references.is_empty() && !references.iter().any(|r| r.contains_key(name)) {
            continue;
        }
        let current = recording_slot(name, mode);
        if current.is_none() || previous != current.map(|(day, slot)| (day, slot - 1)) {
            decoder.clear_history();
        }
        previous = current;
        let mut samples = recordings::load_wav(file);
        samples.resize(cutoff, 0.0);

        let start = Instant::now();
        let (rows, traces) = decoder.decode_traced(&samples, depth);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        writeln!(out, "T\t{name}\t{ms:.3}\t{}\t{}", rows.len(), traces.len()).unwrap();
        for r in &rows {
            writeln!(out, "N\t{name}\t{}\t{}\t{}\t{}", r.freq, r.snr, r.ap, r.text).unwrap();
        }
        for t in &traces {
            writeln!(
                out,
                "C\t{name}\t{}\t{}\t{}\t{}\t{:.3}\t{:.4}\t{}\t{}\t{}\t{}\t{}\t{}",
                t.pass, t.kind, t.rank, t.score, t.freq, t.start, t.stage, t.method, t.gated,
                t.output, t.rejected, t.text
            )
            .unwrap();
        }
        candidates += traces.len();

        prober.load(&samples);
        let wanted: BTreeSet<(i32, &str)> = references
            .iter()
            .filter_map(|r| r.get(name))
            .flatten()
            .filter(|(hz, _)| (LOW_HZ..=HIGH_HZ).contains(hz))
            .map(|(hz, message)| (*hz, message.as_str()))
            .collect();
        for (hz, message) in wanted {
            let Some(p) = prober.probe(message, hz as f32, radius) else {
                writeln!(out, "P\t{name}\t{hz}\t0\t0\t0\t0\t0\t0\t0\t0\t{message}").unwrap();
                probes += 1;
                continue;
            };
            writeln!(
                out,
                "P\t{name}\t{hz}\t1\t{:.3}\t{:.4}\t{:.3}\t{:.3}\t{}\t{}\t{}\t{message}",
                p.freq, p.start, p.sync_contrast, p.data_contrast, u8::from(p.sync_ok), p.level,
                u8::from(p.same)
            )
            .unwrap();
            if let Some(soft) = p.soft {
                // One field per metric: errors, block errors, information, best scale and
                // information there, and whether LDPC then finds the codeword; "-" if unmeasured.
                let fields: Vec<String> = soft
                    .metrics
                    .iter()
                    .map(|m| match m {
                        Some(m) => format!(
                            "{},{},{},{},{:.4},{:.2},{:.4},{}",
                            m.hard_errors, m.block_errors[0], m.block_errors[1], m.block_errors[2],
                            m.info, m.best_scale, m.best_info, u8::from(m.rescaled_decodes)
                        ),
                        None => "-".to_string(),
                    })
                    .collect();
                // FT4: the method that decodes from the probe's exact alignment, and the
                // information there per metric at the decoder's and the best scale.
                let forced = soft.forced.map_or("-".to_string(), |f| {
                    let info: Vec<String> = (0..5)
                        .map(|m| format!("{:.4}/{:.4}", f.info[m], f.best_info[m]))
                        .collect();
                    format!("{},{}", f.level, info.join(","))
                });
                writeln!(
                    out,
                    "S\t{name}\t{hz}\t{:.3}\t{:.4}\t{}\t{forced}\t{message}",
                    soft.freq, soft.start, fields.join("\t")
                )
                .unwrap();
            }
            probes += 1;
        }
        slots += 1;
    }
    assert!(slots > 0, "no recordings matched the references");
    fs::write(&output, out).unwrap_or_else(|e| panic!("{}: {e}", output.display()));
    println!("{mode} depth {depth}: {slots} slots, {candidates} candidates, {probes} probes");
}

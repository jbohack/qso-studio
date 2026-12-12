//! Station's files: ALL.TXT (every decode and transmission, as WSJT-X writes it), grids heard
//! before (from both ALL.TXTs), following WSJT-X's band and mode, the LoTW user list, and the
//! one-time copy of WSJT-X's log.

use chrono::{TimeZone, Utc};
use qso_common::{paths, Calls, Locator};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;

pub use paths::simulate;

pub fn support_dir() -> PathBuf {
    let d = paths::data_dir();
    let _ = fs::create_dir_all(&d);
    d
}

/// QSO Studio's own log (QSOSTUDIO_SIM_LOG in a dry run).
pub fn log_path() -> PathBuf {
    if simulate() {
        if let Ok(p) = std::env::var("QSOSTUDIO_SIM_LOG") {
            return PathBuf::from(p);
        }
    }
    support_dir().join("qsostudio_log.adi")
}

/// Replace a station file only after all new contents have been written.
pub(crate) fn replace_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), seq));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let written = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The logs read for what's been worked: ours and, outside a dry run, WSJT-X's.
pub fn logs_read() -> Vec<PathBuf> {
    if simulate() {
        vec![log_path()]
    } else {
        vec![log_path(), paths::wsjtx_log()]
    }
}

/// "yyMMdd_HHmmss" UTC, as in ALL.TXT.
pub fn all_stamp(t: f64) -> String {
    Utc.timestamp_opt(t.floor() as i64, 0).single().map(|d| d.format("%y%m%d_%H%M%S").to_string()).unwrap_or_default()
}

pub fn parse_all_stamp(s: &str) -> Option<f64> {
    chrono::NaiveDateTime::parse_from_str(s, "%y%m%d_%H%M%S").ok().map(|d| d.and_utc().timestamp() as f64)
}

/// "yyyyMMdd" UTC: no repeat QSOs the same UTC day.
pub fn utc_day(t: f64) -> String {
    Utc.timestamp_opt(t.floor() as i64, 0).single().map(|d| d.format("%Y%m%d").to_string()).unwrap_or_default()
}

/// Appends lines to ALL.TXT on a thread of its own (file writes never hold anything up).
pub fn all_log(lines: Vec<String>) {
    let sim_all = std::env::var("QSOSTUDIO_SIM_ALL").ok();
    if lines.is_empty() || (simulate() && sim_all.is_none()) {
        return;
    }
    static W: OnceLock<Sender<Vec<String>>> = OnceLock::new();
    let w = W.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Vec<String>>();
        std::thread::Builder::new()
            .name("all.txt".into())
            .spawn(move || {
                let path = std::env::var("QSOSTUDIO_SIM_ALL").map(PathBuf::from).unwrap_or_else(|_| support_dir().join("ALL.TXT"));
                for lines in rx {
                    if let Some(d) = path.parent() {
                        let _ = fs::create_dir_all(d);
                    }
                    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                        let _ = f.write_all((lines.join("\n") + "\n").as_bytes());
                    }
                }
            })
            .expect("all.txt thread");
        tx
    });
    let _ = w.send(lines);
}

/// The last `keep` bytes of a file, from the first whole line.
fn tail(path: &Path, keep: u64) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(size.saturating_sub(keep))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    if size > keep {
        if let Some(nl) = data.iter().position(|&b| b == b'\n') {
            data.drain(..=nl); // drop the cut-off first line
        }
    }
    Some(String::from_utf8_lossy(&data).into_owned())
}

/// Grids of every station heard before, from QSO Studio's and WSJT-X's ALL.TXT (a CQ or a reply
/// carrying a grid), so stations heard now without one can still be placed on the map. Only the
/// last 16 MB of each file is read (WSJT-X never trims its ALL.TXT).
pub fn grid_history() -> HashMap<String, String> {
    let files = if simulate() {
        std::env::var_os("QSOSTUDIO_SIM_ALL").map(PathBuf::from).into_iter().collect()
    } else {
        vec![support_dir().join("ALL.TXT"), paths::wsjtx_data().join("ALL.TXT")]
    };
    let mut grids = HashMap::new();
    for path in files.iter().rev() {
        // WSJT-X's (older) first: QSO Studio's wins
        let Some(text) = tail(path, 16 << 20) else { continue };
        for line in text.lines() {
            let mut t: Vec<&str> = line.split(' ').filter(|s| !s.is_empty()).collect();
            if let Some(last) = t.last() {
                let b = last.as_bytes();
                if b.len() == 2 && b[0] == b'a' && b[1].is_ascii_digit() {
                    t.pop(); // AP mark
                }
            }
            if t.len() < 3 {
                continue;
            }
            let g = t[t.len() - 1];
            if g.len() != 4 || !Locator::is_grid(g) {
                continue;
            }
            let call = t[t.len() - 2];
            if call.starts_with('<') || !Calls::is_callsign(call) {
                continue;
            }
            grids.insert(Calls::clean(call), g.to_string());
        }
    }
    grids
}

/// WSJT-X's latest ALL.TXT line: its dial frequency and mode, if written in the last 5 minutes.
pub fn wsjtx_following() -> Option<(u64, String)> {
    let text = tail(&paths::wsjtx_data().join("ALL.TXT"), 2048)?;
    let last = text.lines().rfind(|l| !l.trim().is_empty())?;
    let f: Vec<&str> = last.split(' ').filter(|s| !s.is_empty()).collect();
    if f.len() < 4 {
        return None;
    }
    let mhz: f64 = f[1].parse().ok()?;
    if let Some(t) = parse_all_stamp(f[0]) {
        if qso_common::now() - t > 300.0 {
            return None;
        }
    }
    let hz = (mhz * 1000.0).round() as u64 * 1000;
    Some((hz, f[3].to_string()))
}

/// LoTW users active in the last year, from ARRL's list (downloaded weekly) or WSJT-X's copy.
/// Downloads ARRL's list of LoTW users when the copy here is over a week old. True if a new one
/// came.
pub fn refresh_lotw_users() -> bool {
    let own = support_dir().join("lotw-user-activity.csv");
    let fresh = fs::metadata(&own)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs() < 7 * 86_400)
        .unwrap_or(false);
    if !fresh && !simulate() {
        if let Ok(resp) = ureq::get("https://lotw.arrl.org/lotw-user-activity.csv")
            .timeout(std::time::Duration::from_secs(60))
            .set("User-Agent", "QSO Studio")
            .call()
        {
            let mut body = Vec::new();
            if resp.into_reader().take(64 << 20).read_to_end(&mut body).is_ok() && !body.is_empty() {
                let tmp = own.with_extension("csv.tmp");
                if fs::write(&tmp, &body).is_ok() && fs::rename(&tmp, &own).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

/// The LoTW users (active in the last year), from the copy here (or WSJT-X's).
pub fn lotw_users() -> HashSet<String> {
    let own = support_dir().join("lotw-user-activity.csv");
    let path = if simulate() || own.exists() { own } else { paths::wsjtx_data().join("lotw-user-activity.csv") };
    let Ok(text) = fs::read_to_string(path) else { return HashSet::new() };
    let cutoff = Utc
        .timestamp_opt(qso_common::now() as i64 - 365 * 86_400, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut f = l.split(',');
            let call = f.next()?;
            let date = f.next()?;
            (date >= cutoff.as_str()).then(|| call.to_uppercase())
        })
        .collect()
}

/// The first time: copy WSJT-X's log into QSO Studio's own, so the log, worked-before and LoTW
/// all work without WSJT-X. Returns the number of QSOs copied.
pub fn import_wsjtx_log() -> Option<usize> {
    let own = log_path();
    if !own.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return None;
    }
    let data = fs::read(paths::wsjtx_log()).ok()?;
    let text = String::from_utf8_lossy(&data);
    // ASCII-only lowercasing keeps byte offsets the same as in `text`.
    let lower = text.to_ascii_lowercase();
    let body = match lower.find("<eoh>") {
        Some(i) => &text[i + 5..],
        None => &text[..],
    };
    let n = qso_common::adif::parse(body.as_bytes()).len();
    // Never replace an existing, empty or unreadable station log.
    let mut out = OpenOptions::new().write(true).create_new(true).open(&own).ok()?;
    out.write_all(qso_common::adif::HEADER.as_bytes()).ok()?;
    out.write_all(body.trim_start_matches(['\r', '\n']).as_bytes()).ok()?;
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stamps() {
        assert_eq!(all_stamp(1_700_000_000.4), "231114_221320");
        assert_eq!(parse_all_stamp("231114_221320"), Some(1_700_000_000.0));
        assert_eq!(utc_day(1_700_000_000.0), "20231114");
    }
}

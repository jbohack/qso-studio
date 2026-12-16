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
    write_staged(path, contents, |tmp| fs::rename(tmp, path))
}

fn write_staged(path: &Path, contents: &[u8], publish: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), seq));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let written = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| publish(&tmp));
    let _ = fs::remove_file(&tmp);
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

/// File identity and version used to validate a cached ADIF view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    identity: (u32, u64),
}

impl FileStamp {
    pub(crate) fn read(path: &Path) -> io::Result<Option<Self>> {
        match fs::File::open(path) {
            Ok(file) => Self::of(&file).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn of(file: &fs::File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a regular log file"));
        }
        #[cfg(unix)]
        let (identity, changed) = {
            use std::os::unix::fs::MetadataExt;
            ((meta.dev(), meta.ino()), (meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(windows)]
        let identity = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
            let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
            // The live File owns the handle and the API initializes info on success.
            let info = unsafe {
                if GetFileInformationByHandle(file.as_raw_handle().cast(), info.as_mut_ptr()) == 0 {
                    return Err(io::Error::last_os_error());
                }
                info.assume_init()
            };
            (info.dwVolumeSerialNumber, (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
        };
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(any(unix, windows))]
            identity,
            #[cfg(unix)]
            changed,
        })
    }

    pub(crate) fn matches_open(file: &fs::File, expected: &Option<Self>) -> bool {
        Self::of(file).is_ok_and(|actual| expected.as_ref().map_or(actual.len == 0, |expected| actual == *expected))
    }

    fn same_file(&self, other: &Self) -> bool {
        #[cfg(any(unix, windows))]
        {
            self.identity == other.identity
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = other;
            false
        }
    }
}

/// A write receipt usable only if its predecessor and successor still match the index
/// and the file. Byte length covers the exact inserted header/separator and records.
pub(crate) struct LogAppend {
    pub(crate) path: PathBuf,
    pub(crate) before: Option<FileStamp>,
    pub(crate) after: FileStamp,
    pub(crate) bytes: String,
}

impl LogAppend {
    pub(crate) fn verify(
        path: &Path,
        before: Option<FileStamp>,
        bytes: String,
    ) -> io::Result<Self> {
        let mut file = fs::File::open(path)?;
        let after = FileStamp::of(&file)?;
        let start = before.as_ref().map_or(0, |stamp| stamp.len);
        if start.checked_add(bytes.len() as u64) != Some(after.len)
            || before.as_ref().is_some_and(|stamp| !stamp.same_file(&after))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "log changed during append"));
        }
        file.seek(SeekFrom::Start(start))?;
        let mut written = vec![0; bytes.len()];
        file.read_exact(&mut written)?;
        if written != bytes.as_bytes() || FileStamp::read(path)?.as_ref() != Some(&after) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "log changed during append"));
        }
        Ok(Self { path: path.into(), before, after, bytes })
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
            if resp.into_reader().take(64 << 20).read_to_end(&mut body).is_ok() && lotw_user_list(&body) {
                let tmp = own.with_extension("csv.tmp");
                if fs::write(&tmp, &body).is_ok() && fs::rename(&tmp, &own).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

/// ARRL's list starts "CALL,YYYY-MM-DD,HH:MM:SS". A captive portal or error page also arrives as
/// a success, and saving it would drop every LoTW marker for a week.
fn lotw_user_list(body: &[u8]) -> bool {
    let Some(first) = body.split(|b| *b == b'\n').next() else { return false };
    let mut fields = first.split(|b| *b == b',');
    let (Some(call), Some(date)) = (fields.next(), fields.next()) else { return false };
    let date_ok = date.len() == 10
        && date.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
    !call.is_empty() && call.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'/') && date_ok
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
/// all work without WSJT-X. Ok(None) when there's nothing to copy (no WSJT-X log, or a log here
/// already); otherwise the number of QSOs copied.
pub fn import_wsjtx_log() -> io::Result<Option<usize>> {
    let own = log_path();
    match own.symlink_metadata() {
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let data = match fs::read(paths::wsjtx_log()) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    seed_log(&own, &data)
}

/// Writes `own` from WSJT-X's log `data`: its records under our header, byte for byte (a lossy
/// text conversion would change the byte counts of any non-UTF-8 field). The copy appears whole
/// or not at all, and never replaces a log already there.
fn seed_log(own: &Path, data: &[u8]) -> io::Result<Option<usize>> {
    let body = match data.windows(5).position(|w| w.eq_ignore_ascii_case(b"<eoh>")) {
        Some(i) => &data[i + 5..],
        None => data,
    };
    let start = body.iter().position(|b| !matches!(b, b'\r' | b'\n')).unwrap_or(body.len());
    let body = &body[start..];
    let n = qso_common::adif::parse(body).len();
    let mut contents = qso_common::adif::HEADER.as_bytes().to_vec();
    contents.extend_from_slice(body);

    match write_staged(own, &contents, |tmp| publish_new_log(tmp, own)) {
        Ok(()) => Ok(Some(n)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && own.symlink_metadata().is_ok() => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
fn publish_new_log(staged: &Path, own: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let staged: Vec<u16> = staged.as_os_str().encode_wide().chain(Some(0)).collect();
    let own: Vec<u16> = own.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both pointers reference live, NUL-terminated paths. MoveFileW fails if the
    // destination exists and works on Windows filesystems that do not support hard links.
    if unsafe { MoveFileW(staged.as_ptr(), own.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new_log(staged: &Path, own: &Path) -> io::Result<()> {
    // Publish without the replacement behavior of rename.
    fs::hard_link(staged, own)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeding_keeps_bytes_and_never_replaces_a_log() {
        let dir = std::env::temp_dir().join(format!("qso-seed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let own = dir.join("log.adi");
        // A Latin-1 comment (not UTF-8): its length counts bytes, which must survive the copy.
        let wsjtx = b"WSJT-X ADIF Export<EOH>\r\n<call:5>K1ABC <comment:4>caf\xe9 <eor>\n<call:6>KD0TST <eor>\n";
        assert_eq!(seed_log(&own, wsjtx).unwrap(), Some(2));
        let copy = fs::read(&own).unwrap();
        assert!(copy.starts_with(qso_common::adif::HEADER.as_bytes()));
        assert!(copy.ends_with(b"<call:5>K1ABC <comment:4>caf\xe9 <eor>\n<call:6>KD0TST <eor>\n"));
        let records = qso_common::adif::records(&own);
        assert_eq!(records.iter().map(|r| r["call"].as_str()).collect::<Vec<_>>(), ["K1ABC", "KD0TST"]);
        // A log already there is kept as it is, and no staging file is left behind.
        assert_eq!(seed_log(&own, b"<call:5>K1ABC <eor>\n").unwrap(), None);
        assert_eq!(fs::read(&own).unwrap(), copy);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_real_lotw_user_list_is_saved() {
        assert!(lotw_user_list(b"K1ABC,2026-01-02,03:04:05\nW9XYZ,2025-12-31,23:59:59\n"));
        assert!(lotw_user_list(b"VP2E/K1ABC,2026-01-02,03:04:05\n"));
        assert!(!lotw_user_list(b""));
        assert!(!lotw_user_list(b"<!DOCTYPE html><html>Sign in to this network</html>"));
        assert!(!lotw_user_list(b"K1ABC,yesterday,03:04:05\n"));
    }

    #[test]
    fn stamps() {
        assert_eq!(all_stamp(1_700_000_000.4), "231114_221320");
        assert_eq!(parse_all_stamp("231114_221320"), Some(1_700_000_000.0));
        assert_eq!(utc_day(1_700_000_000.0), "20231114");
    }
}

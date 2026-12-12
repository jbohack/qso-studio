//! Read-only SuperFox reception from an explicitly selected WSJT-X ALL.TXT.

use crate::files::parse_all_stamp;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const READ_LIMIT: u64 = 32 * 1024;
const ROW_LIMIT: usize = 120;
const MAX_LINE: usize = 256;
const LIVE_WINDOW: i64 = 90;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SuperFoxRow {
    #[serde(skip)]
    slot: i64,
    mode: &'static str,
    source: &'static str,
    utc_ms: u32,
    snr: i32,
    dt: f64,
    freq: u32,
    dial_hz: u64,
    message: String,
    low_confidence: bool,
    off_air: Option<bool>,
}

impl SuperFoxRow {
    fn parse(line: &[u8], now: i64) -> Option<Self> {
        if line.len() > MAX_LINE {
            return None;
        }
        let mut fields = std::str::from_utf8(line).ok()?.split_ascii_whitespace();
        let slot = parse_all_stamp(fields.next()?)? as i64;
        let dial_mhz: f64 = fields.next()?.parse().ok()?;
        // WSJT-X tags both periods in Super Hound as FT8_SH. Its decoder uses SuperFox
        // exclusively in even periods (00 and 30 seconds), and normal FT8 in odd periods.
        // https://github.com/WSJTX/wsjtx/blob/ccdfaf/widgets/mainwindow.cpp#L14523
        // https://github.com/WSJTX/wsjtx/blob/ccdfaf/lib/decoder.f90
        if fields.next()? != "Rx"
            || fields.next()? != "FT8_SH"
            || slot.rem_euclid(30) != 0
            || !(0..=LIVE_WINDOW).contains(&(now - slot))
            || !(0.001..=100_000.0).contains(&dial_mhz)
        {
            return None;
        }
        let snr = fields.next()?.parse::<i32>().ok()?;
        let dt = fields.next()?.parse::<f64>().ok()?;
        let freq = fields.next()?.parse::<u32>().ok()?;
        if !(-99..=99).contains(&snr) || !(-60.0..=60.0).contains(&dt) || freq > 6000 {
            return None;
        }
        let message = fields.collect::<Vec<_>>().join(" ");
        if message.is_empty()
            || message.contains("$VERIFY$")
            || message.ends_with(" verified")
            || message.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            slot,
            mode: "SuperFox",
            source: "WSJT-X ALL.TXT",
            utc_ms: slot.rem_euclid(86_400) as u32 * 1_000,
            snr,
            dt,
            freq,
            dial_hz: (dial_mhz * 1_000_000.0).round() as u64,
            message,
            low_confidence: false,
            // ALL.TXT does not mark playback separately. Freshness excludes old
            // recordings, but a recording from the current period is ambiguous.
            off_air: None,
        })
    }
}

#[derive(Default)]
struct Tail {
    offset: Option<u64>,
    skip_prefix: bool,
}

impl Tail {
    fn read(&mut self, path: &Path, now: i64) -> io::Result<Vec<SuperFoxRow>> {
        let metadata = match path.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.offset = Some(0);
                self.skip_prefix = false;
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let size = metadata.len();
        let Some(mut start) = self.offset else {
            // Start at EOF, even when the existing file has very recent records.
            if size != 0 {
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(size - 1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                self.skip_prefix = last[0] != b'\n';
            }
            self.offset = Some(size);
            return Ok(Vec::new());
        };
        if size < start {
            start = 0;
            self.skip_prefix = false;
        }
        if size == start {
            return Ok(Vec::new());
        }
        if size - start > READ_LIMIT {
            start = size - READ_LIMIT;
            self.skip_prefix = true;
        }
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut data = Vec::new();
        file.take(READ_LIMIT).read_to_end(&mut data)?;
        let Some(end) = data.iter().rposition(|&b| b == b'\n') else {
            return Ok(Vec::new());
        };
        let mut lines = data[..end].split(|&b| b == b'\n');
        if self.skip_prefix {
            lines.next();
        }
        self.offset = Some(start + end as u64 + 1);
        self.skip_prefix = false;
        Ok(lines
            .filter_map(|line| SuperFoxRow::parse(line, now))
            .collect())
    }
}

#[derive(Default)]
struct Snapshot {
    version: u64,
    rows: VecDeque<SuperFoxRow>,
    private: bool,
}

impl Snapshot {
    fn extend(&mut self, rows: Vec<SuperFoxRow>) {
        if self.private {
            return;
        }
        for row in rows {
            if self.rows.contains(&row) {
                continue;
            }
            if self.rows.len() == ROW_LIMIT {
                self.rows.pop_front();
            }
            self.rows.push_back(row);
            self.version += 1;
        }
    }
}

pub(crate) struct SuperFoxRx(Arc<Mutex<Snapshot>>);

impl SuperFoxRx {
    pub(crate) fn from_env(private: bool) -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("QSOSTUDIO_SUPERFOX_ALL")?);
        if !path.is_absolute() {
            return None;
        }
        let state = Arc::new(Mutex::new(Snapshot {
            private,
            ..Snapshot::default()
        }));
        let weak = Arc::downgrade(&state);
        std::thread::Builder::new()
            .name("superfox-rx".into())
            .spawn(move || {
                let mut tail = Tail::default();
                while let Some(snapshot) = weak.upgrade() {
                    if let Ok(rows) = tail.read(&path, qso_common::now() as i64) {
                        if !rows.is_empty() {
                            snapshot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .extend(rows);
                        }
                    }
                    drop(snapshot);
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .ok()?;
        Some(Self(state))
    }

    pub(crate) fn version(&self) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).version
    }

    pub(crate) fn set_privacy(&self, private: bool) {
        let mut snapshot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.private = private;
        if private && !snapshot.rows.is_empty() {
            snapshot.rows.clear();
            snapshot.version += 1;
        }
    }

    pub(crate) fn rows(&self) -> Vec<SuperFoxRow> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rows
            .iter()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    const EVEN: &str = "261212_174500    14.090 Rx FT8_SH -12  0.1  775  CQ K8R AP09";
    const ODD: &str = "261212_174515    14.090 Rx FT8_SH -07  0.0 1975  CQ K1ABC FN42";

    fn recent() -> i64 {
        parse_all_stamp("261212_174545").unwrap() as i64
    }

    #[test]
    fn accepts_only_recent_superfox_decodes() {
        let row = SuperFoxRow::parse(EVEN.as_bytes(), recent()).unwrap();
        assert_eq!(row.mode, "SuperFox");
        assert_eq!(row.source, "WSJT-X ALL.TXT");
        assert_eq!(row.dial_hz, 14_090_000);
        assert_eq!(row.utc_ms, 63_900_000);
        assert_eq!(row.freq, 775);
        assert_eq!(row.message, "CQ K8R AP09");
        assert!(SuperFoxRow::parse(ODD.as_bytes(), recent()).is_none());
        assert!(SuperFoxRow::parse(EVEN.as_bytes(), recent() + 90).is_none());
        assert!(SuperFoxRow::parse(EVEN.as_bytes(), recent() - 46).is_none());
        for line in [
            EVEN.replace("Rx", "Tx"),
            EVEN.replace("Rx", "Vf"),
            EVEN.replace("FT8_SH", "FT8   "),
            EVEN.replace("FT8_SH", "FT8_SF"),
            EVEN.replace("0.1", "NaN"),
            EVEN.replace("CQ K8R AP09", "$VERIFY$ K8R 920749"),
            EVEN.replace("CQ K8R AP09", "K8R verified"),
            EVEN.replace("775", "****"),
        ] {
            assert!(
                SuperFoxRow::parse(line.as_bytes(), recent()).is_none(),
                "{line}"
            );
        }
    }

    #[test]
    fn privacy_clears_rows_and_ignores_new_ones() {
        let row = SuperFoxRow::parse(EVEN.as_bytes(), recent()).unwrap();
        let rx = SuperFoxRx(Arc::new(Mutex::new(Snapshot::default())));
        rx.0.lock().unwrap().extend(vec![row.clone()]);
        rx.set_privacy(true);
        let version = rx.version();
        rx.0.lock().unwrap().extend(vec![row.clone()]);
        assert!(rx.rows().is_empty());
        assert_eq!(rx.version(), version);
        rx.set_privacy(false);
        rx.0.lock().unwrap().extend(vec![row]);
        assert_eq!(rx.rows().len(), 1);
    }

    #[test]
    fn tails_complete_new_rows_and_deduplicates() {
        let path =
            std::env::temp_dir().join(format!("qsostudio-superfox-{}.txt", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(file, "{EVEN}").unwrap();
        write!(file, "initial partial").unwrap();
        let mut tail = Tail::default();
        assert!(tail.read(&path, recent()).unwrap().is_empty());
        writeln!(file, " old line").unwrap();
        writeln!(file, "{ODD}").unwrap();
        write!(file, "{EVEN}\r").unwrap();
        assert!(tail.read(&path, recent()).unwrap().is_empty());
        writeln!(file).unwrap();
        writeln!(file, "{EVEN}").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.extend(tail.read(&path, recent()).unwrap());
        assert_eq!(snapshot.rows.len(), 1);
        assert_eq!(snapshot.version, 1);
        assert!(tail.read(&path, recent()).unwrap().is_empty());
        let next_day = EVEN.replace("261212_", "261213_");
        writeln!(file, "{next_day}").unwrap();
        snapshot.extend(tail.read(&path, recent() + 86_400).unwrap());
        assert_eq!(snapshot.rows.len(), 2);
        drop(file);
        fs::remove_file(path).unwrap();
    }
}

use crate::files::{replace_file, FileStamp, LogAppend};
use qso_common::adif::HEADER;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

pub(crate) enum Update {
    Saved { count: usize, recovered: bool, appends: Vec<LogAppend> },
    Warning(String),
}

enum Job {
    Append(String, Option<(PathBuf, String)>),
    Flush(Sender<()>),
}

#[derive(Clone)]
pub(crate) struct LocalLog(Sender<Job>);

impl LocalLog {
    pub(crate) fn start(
        path: PathBuf,
        notify: impl Fn(Update) + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("station-log".into())
            .spawn(move || {
                let mut log = Log::new(path);
                let mut previous_error = None;
                let mut ack: Option<Sender<()>> = None;
                let mut mirror_append = None;
                loop {
                    let recovering = log.in_memory.is_empty() || previous_error.is_some();
                    match log.retry() {
                        Ok(count) => {
                            let cleared_warning = previous_error.take().is_some();
                            let mut appends = Vec::new();
                            if let Some(append) = log.append.take() {
                                appends.push(append);
                            }
                            appends.extend(mirror_append.take());
                            if count > 0 || cleared_warning || !appends.is_empty() {
                                notify(Update::Saved { count, recovered: recovering, appends });
                            }
                        }
                        Err(message) => {
                            if let Some(append) = mirror_append.take() {
                                notify(Update::Saved { count: 0, recovered: false, appends: vec![append] });
                            }
                            if previous_error.as_ref() != Some(&message) {
                                notify(Update::Warning(message.clone()));
                                previous_error = Some(message);
                            }
                        }
                    }
                    if let Some(reply) = ack.take() {
                        let _ = reply.send(());
                    }
                    let job = if previous_error.is_some() {
                        rx.recv_timeout(Duration::from_secs(15))
                    } else {
                        rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    };
                    match job {
                        Ok(Job::Append(record, mirror)) => {
                            log.in_memory.push(record);
                            mirror_append = mirror.and_then(|(path, record)| append_mirror(&path, &record).ok());
                        }
                        Ok(Job::Flush(reply)) => ack = Some(reply),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self(tx))
    }

    #[cfg(test)]
    pub(crate) fn append(&self, record: String) -> bool {
        self.append_with_mirror(record, None)
    }

    pub(crate) fn append_with_mirror(&self, record: String, mirror: Option<(PathBuf, String)>) -> bool {
        match self.0.send(Job::Append(record, mirror)) {
            Ok(()) => true,
            Err(mpsc::SendError(Job::Append(_, mirror))) => {
                if let Some((path, record)) = mirror {
                    let _ = append_mirror(&path, &record);
                }
                false
            }
            Err(_) => unreachable!("only append is sent here"),
        }
    }

    /// Allow queued writes to finish on exit, with a bound for unavailable storage.
    pub(crate) fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.0.send(Job::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// Write the optional WSJT-X copy once for a live contact. Journal recovery
/// affects only the local log. Neither destination is replayed through LoTW.
pub(crate) fn append_mirror(path: &Path, record: &str) -> io::Result<LogAppend> {
    let before = FileStamp::read(path);
    let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    let offset = file.seek(SeekFrom::End(0))?;
    let prefix = append_prefix(&mut file, offset)?;
    let expected = format!("{prefix}{record}");
    let tracked = before.as_ref().is_ok_and(|stamp| FileStamp::matches_open(&file, stamp));
    file.write_all(expected.as_bytes())?;
    file.flush()?;
    // Close the writer before reading modified time, including on Windows.
    drop(file);
    let before = before?;
    if !tracked {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "mirror changed during append"));
    }
    LogAppend::verify(path, before, expected)
}

fn append_prefix(file: &mut File, offset: u64) -> io::Result<&'static str> {
    if offset == 0 {
        return Ok(HEADER);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(if last[0] == b'\n' { "" } else { "\n" })
}

struct Log {
    path: PathBuf,
    journal: PathBuf,
    in_memory: Vec<String>,
    append: Option<LogAppend>,
}

#[derive(Default, Deserialize, Serialize)]
struct Journal {
    records: Vec<String>,
    attempt: Option<Attempt>,
}

/// Record the intended append before modifying the log. A retry can match the bytes at this
/// offset against the original attempt, so even an interrupted append can be resumed once.
#[derive(Deserialize, Serialize)]
struct Attempt {
    offset: u64,
    prefix: String,
    count: usize,
}

impl Log {
    fn new(path: PathBuf) -> Self {
        let journal = path.with_extension("pending.json");
        Self {
            path,
            journal,
            in_memory: Vec::new(),
            append: None,
        }
    }

    fn retry(&mut self) -> Result<usize, String> {
        self.flush().map_err(|e| {
            let action = if self.in_memory.is_empty() {
                format!("Keep {}. QSO Studio will retry automatically after the log or folder is repaired.", self.journal.display())
            } else if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) {
                format!("{} new QSO(s) are only in memory. Keep QSO Studio open and check the log and recovery file {}.",
                    self.in_memory.len(), self.journal.display())
            } else {
                format!("{} new QSO(s) are only in memory. Keep QSO Studio open and restore write access to {}.",
                    self.in_memory.len(), self.journal.display())
            };
            format!("Couldn't save the local log at {} ({e}). {action}", self.path.display())
        })
    }

    fn flush(&mut self) -> io::Result<usize> {
        self.append = None;
        if self.in_memory.is_empty()
            && self
                .journal
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Ok(0);
        }

        // QSO Studio owns this log. Coordinate log recovery if another instance uses the same path.
        let lock_path = self.path.with_extension("lock");
        if let Some(dir) = lock_path.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock().map_err(io::Error::from)?;

        let mut fresh = false;
        let mut journal = match fs::read(&self.journal) {
            Ok(bytes) => serde_json::from_slice::<Journal>(&bytes)?,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && self
                        .journal
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                fresh = true;
                Journal::default()
            }
            Err(e) => return Err(e),
        };
        // Validate against the persisted records alone. A new contact must
        // never fill a missing slot in an interrupted batch.
        if let Some(attempt) = &journal.attempt {
            if attempt.count == 0 || attempt.count > journal.records.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid QSO count in recovery file",
                ));
            }
        }
        if !self.in_memory.is_empty() {
            journal.records.extend(self.in_memory.iter().cloned());
            self.write_journal(&journal)?;
            self.in_memory.clear();
        }

        let mut saved = 0;
        while !journal.records.is_empty() {
            // A nonzero append offset requires the original log. Leave its
            // path free for restoration instead of creating a blank log.
            let needs_original = journal.attempt.as_ref().is_some_and(|a| a.offset > 0);
            let before = fresh.then(|| FileStamp::read(&self.path).ok()).flatten();
            let opened = OpenOptions::new()
                .read(true)
                .append(true)
                .create(!needs_original)
                .open(&self.path);
            let mut log = match opened {
                Err(e) if needs_original && e.kind() == io::ErrorKind::NotFound => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "the original log is missing. Restore it to resume the pending append",
                    ));
                }
                result => result?,
            };
            if journal.attempt.is_none() {
                let offset = log.seek(SeekFrom::End(0))?;
                let prefix = append_prefix(&mut log, offset)?;
                journal.attempt = Some(Attempt {
                    offset,
                    prefix: prefix.into(),
                    count: journal.records.len(),
                });
                self.write_journal(&journal)?;
            }
            let attempt = journal.attempt.take().expect("append attempt");
            let records = &journal.records[..attempt.count];
            let mut expected = attempt.prefix;
            for record in records {
                expected.push_str(record);
            }
            let before = before.filter(|stamp| {
                stamp.as_ref().map_or(0, |stamp| stamp.len) == attempt.offset && FileStamp::matches_open(&log, stamp)
            });
            Self::finish_append(&mut log, attempt.offset, expected.as_bytes())?;
            drop(log);
            journal.records.drain(..attempt.count);
            saved += attempt.count;
            if journal.records.is_empty() {
                fs::remove_file(&self.journal)?;
                if let Some(before) = before {
                    self.append = LogAppend::verify(&self.path, before, expected).ok();
                }
            } else {
                self.write_journal(&journal)?;
            }
        }
        Ok(saved)
    }

    fn finish_append(log: &mut File, offset: u64, expected: &[u8]) -> io::Result<()> {
        let end = log.seek(SeekFrom::End(0))?;
        let changed = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "log changed while an append was pending. Restore the original log before retrying",
            )
        };
        let available = end.checked_sub(offset).ok_or_else(changed)?;
        let mut existing = vec![0; available.min(expected.len() as u64) as usize];
        if !existing.is_empty() {
            log.seek(SeekFrom::Start(offset))?;
            log.read_exact(&mut existing)?;
            if !expected.starts_with(&existing) {
                return Err(changed());
            }
        }
        log.write_all(&expected[existing.len()..])?;
        log.sync_data()
    }

    fn write_journal(&self, journal: &Journal) -> io::Result<()> {
        replace_file(&self.journal, &serde_json::to_vec(journal)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qso-local-log-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn record(call: &str) -> String {
        qso_common::adif::record(&[("call", call.into())])
    }

    #[test]
    fn mirror_writes_one_header_for_new_and_existing_empty_files() {
        let dir = fixture("mirror-header");
        let first = record("K1ABC");
        let second = record("W9XYZ");
        let empty = dir.join("empty.adi");
        fs::File::create(&empty).unwrap();

        for path in [dir.join("new.adi"), empty] {
            let initial = append_mirror(&path, &first).unwrap();
            let next = append_mirror(&path, &second).unwrap();
            assert_eq!(initial.bytes, format!("{HEADER}{first}"), "{}", path.display());
            assert_eq!(next.bytes, second);
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("{HEADER}{first}{second}"));
            assert_eq!(qso_common::adif::records(&path).len(), 2);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_append_survives_restart() {
        let dir = fixture("restart");
        let path = dir.join("log.adi");
        fs::create_dir(&path).unwrap();
        let mut log = Log::new(path.clone());
        log.in_memory.push(record("K1ABC"));
        assert!(log.retry().is_err());
        assert!(log.in_memory.is_empty());
        assert!(log.journal.is_file());

        fs::remove_dir(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        let restarted = LocalLog::start(path.clone(), move |update| {
            let _ = tx.send(update);
        })
        .unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Update::Saved {
                count: 1,
                recovered: true, ..
            }
        ));
        restarted.flush();
        let records = qso_common::adif::records(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["call"], "K1ABC");
        assert!(!log.journal.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_append_finishes_without_duplicates() {
        let dir = fixture("interrupted");
        let path = dir.join("log.adi");
        let original = format!("{HEADER}{}", record("K1ABC"));
        let pending = record("W9XYZ");

        for written in [pending.len() / 2, pending.len()] {
            fs::write(&path, format!("{original}{}", &pending[..written])).unwrap();
            let log = Log::new(path.clone());
            log.write_journal(&Journal {
                records: vec![pending.clone()],
                attempt: Some(Attempt {
                    offset: original.len() as u64,
                    prefix: String::new(),
                    count: 1,
                }),
            })
            .unwrap();

            let mut restarted = Log::new(path.clone());
            // A new QSO may arrive while the old attempt is waiting for recovery.
            restarted.in_memory.push(record("N0CALL"));
            assert_eq!(restarted.retry().unwrap(), 2);
            let actual: Vec<_> = qso_common::adif::records(&path)
                .into_iter()
                .map(|r| r["call"].clone())
                .collect();
            assert_eq!(actual, ["K1ABC", "W9XYZ", "N0CALL"]);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn journal_write_failure_keeps_qso_in_memory_without_changing_log() {
        let dir = fixture("memory");
        let path = dir.join("log.adi");
        let original = format!("{HEADER}{}", record("K1ABC"));
        fs::write(&path, &original).unwrap();
        let mut log = Log::new(path.clone());
        fs::create_dir(&log.journal).unwrap();

        log.in_memory.push(record("W9XYZ"));
        assert!(log.retry().unwrap_err().contains("only in memory"));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(log.in_memory.len(), 1);

        fs::remove_dir(&log.journal).unwrap();
        assert_eq!(log.retry().unwrap(), 1);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{original}{}", record("W9XYZ"))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_original_is_left_absent_until_restored() {
        let dir = fixture("missing-original");
        let path = dir.join("log.adi");
        let original = format!("{HEADER}{}", record("K1ABC"));
        let mut log = Log::new(path.clone());
        log.write_journal(&Journal {
            records: vec![record("W9XYZ")],
            attempt: Some(Attempt {
                offset: original.len() as u64,
                prefix: String::new(),
                count: 1,
            }),
        })
        .unwrap();

        assert!(log.retry().unwrap_err().contains("original log is missing"));
        assert!(!path.exists(), "recovery created an empty replacement log");
        assert!(log.journal.is_file());
        fs::write(&path, &original).unwrap();
        assert_eq!(log.retry().unwrap(), 1);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original + &record("W9XYZ")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_contact_cannot_complete_a_damaged_journal() {
        let dir = fixture("invalid-count");
        let path = dir.join("log.adi");
        let mut log = Log::new(path.clone());
        let mut journal = Journal {
            records: vec![record("W9XYZ")],
            attempt: Some(Attempt {
                offset: 0,
                prefix: HEADER.into(),
                count: 2,
            }),
        };
        log.write_journal(&journal).unwrap();
        let damaged = fs::read(&log.journal).unwrap();
        log.in_memory.push(record("N0CALL"));
        assert!(log.retry().unwrap_err().contains("only in memory"));
        assert_eq!(fs::read(&log.journal).unwrap(), damaged);
        assert!(!path.exists());
        assert_eq!(log.in_memory, [record("N0CALL")]);

        journal.attempt.as_mut().unwrap().count = 1;
        log.write_journal(&journal).unwrap();
        assert_eq!(log.retry().unwrap(), 2);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{HEADER}{}{}", record("W9XYZ"), record("N0CALL"))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn truncated_journal_survives_retries_by_the_log_worker() {
        let dir = fixture("truncated");
        let path = dir.join("log.adi");
        let journal = path.with_extension("pending.json");
        let truncated = br#"{"records": ["#;
        fs::write(&journal, truncated).unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = LocalLog::start(path.clone(), move |update| {
            let _ = tx.send(update);
        })
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(next(), Update::Warning(_)));
        assert!(worker.append(record("W9XYZ")));
        assert!(matches!(next(), Update::Warning(text) if text.contains("only in memory")));
        worker.flush();
        assert_eq!(fs::read(&journal).unwrap(), truncated);
        assert!(!path.exists());

        // Restore the older contact and retry without waiting for the periodic timer.
        Log::new(path.clone())
            .write_journal(&Journal {
                records: vec![record("K1ABC")],
                attempt: None,
            })
            .unwrap();
        worker.flush();
        assert!(matches!(
            next(),
            Update::Saved {
                count: 2,
                recovered: true, ..
            }
        ));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{HEADER}{}{}", record("K1ABC"), record("W9XYZ"))
        );
        assert!(!journal.exists());
        drop(worker);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_contention_retains_a_session_in_order() {
        let dir = fixture("contended");
        let path = dir.join("log.adi");
        let lock = File::create(path.with_extension("lock")).unwrap();
        lock.try_lock().unwrap();
        let mut log = Log::new(path.clone());
        let mut expected = HEADER.to_owned();
        for i in 0..256 {
            let contact = record(&format!("K{i}ABC"));
            expected.push_str(&contact);
            log.in_memory.push(contact);
            assert!(log.retry().unwrap_err().contains("only in memory"));
        }
        assert!(!path.exists());
        drop(lock);
        assert_eq!(log.retry().unwrap(), 256);
        assert_eq!(Log::new(path.clone()).retry().unwrap(), 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert!(!log.journal.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changed_log_is_preserved_when_resuming_an_append() {
        let dir = fixture("external");
        let path = dir.join("log.adi");
        let original = format!("{HEADER}{}", record("K1ABC"));
        let replaced = format!("{original}{}", record("N0CALL"));
        fs::write(&path, &replaced).unwrap();
        let mut log = Log::new(path.clone());
        log.write_journal(&Journal {
            records: vec![record("W9XYZ")],
            attempt: Some(Attempt {
                offset: original.len() as u64,
                prefix: String::new(),
                count: 1,
            }),
        })
        .unwrap();
        assert!(log.retry().unwrap_err().contains("log changed"));
        assert_eq!(fs::read_to_string(&path).unwrap(), replaced);
        assert!(log.journal.is_file());
        fs::remove_dir_all(dir).unwrap();
    }
}

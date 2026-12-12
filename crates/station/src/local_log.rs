use crate::files::replace_file;
use qso_common::adif::HEADER;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

pub(crate) enum Update {
    Saved { count: usize, recovered: bool },
    Warning(String),
}

enum Job {
    Append(String),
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
                loop {
                    let recovering = log.in_memory.is_empty() || previous_error.is_some();
                    match log.retry() {
                        Ok(count) => {
                            let cleared_warning = previous_error.take().is_some();
                            if count > 0 || cleared_warning {
                                notify(Update::Saved {
                                    count,
                                    recovered: recovering,
                                });
                            }
                        }
                        Err(message) => {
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
                        Ok(Job::Append(record)) => log.in_memory.push(record),
                        Ok(Job::Flush(reply)) => ack = Some(reply),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self(tx))
    }

    pub(crate) fn append(&self, record: String) -> bool {
        self.0.send(Job::Append(record)).is_ok()
    }

    /// Allow queued writes to finish on exit, with a bound for unavailable storage.
    pub(crate) fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.0.send(Job::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

struct Log {
    path: PathBuf,
    journal: PathBuf,
    in_memory: Vec<String>,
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
        }
    }

    fn retry(&mut self) -> Result<usize, String> {
        self.flush().map_err(|e| {
            let action = if self.in_memory.is_empty() {
                format!("Keep {}. QSO Studio will retry automatically after the log or folder is repaired.", self.journal.display())
            } else {
                format!("{} new QSO(s) are only in memory. Keep QSO Studio open and restore write access to {}.",
                    self.in_memory.len(), self.journal.display())
            };
            format!("Couldn't save the local log at {} ({e}). {action}", self.path.display())
        })
    }

    fn flush(&mut self) -> io::Result<usize> {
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

        let mut journal = match fs::read(&self.journal) {
            Ok(bytes) => serde_json::from_slice::<Journal>(&bytes)?,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && self
                        .journal
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                Journal::default()
            }
            Err(e) => return Err(e),
        };
        if !self.in_memory.is_empty() {
            journal.records.extend(self.in_memory.iter().cloned());
            self.write_journal(&journal)?;
            self.in_memory.clear();
        }

        let mut saved = 0;
        while !journal.records.is_empty() {
            let mut log = OpenOptions::new()
                .read(true)
                .append(true)
                .create(true)
                .open(&self.path)?;
            if journal.attempt.is_none() {
                let offset = log.seek(SeekFrom::End(0))?;
                let prefix = if offset == 0 {
                    HEADER
                } else {
                    log.seek(SeekFrom::End(-1))?;
                    let mut last = [0];
                    log.read_exact(&mut last)?;
                    if last[0] == b'\n' {
                        ""
                    } else {
                        "\n"
                    }
                };
                journal.attempt = Some(Attempt {
                    offset,
                    prefix: prefix.into(),
                    count: journal.records.len(),
                });
                self.write_journal(&journal)?;
            }
            let attempt = journal.attempt.take().expect("append attempt");
            let records = journal
                .records
                .get(..attempt.count)
                .filter(|records| !records.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid QSO count in recovery file",
                    )
                })?;
            let mut expected = attempt.prefix;
            for record in records {
                expected.push_str(record);
            }
            Self::finish_append(&mut log, attempt.offset, expected.as_bytes())?;
            journal.records.drain(..attempt.count);
            saved += attempt.count;
            if journal.records.is_empty() {
                fs::remove_file(&self.journal)?;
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
                recovered: true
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

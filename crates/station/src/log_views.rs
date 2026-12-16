//! Background index for the ADIF-derived station views. The local journal remains
//! authoritative for durable writes.
use crate::awards::LogStamp;
use crate::core::{Inner, Job};
use crate::files::{self, LogAppend};
use crate::pota;
use qso_common::adif;
use qso_data::{
    goal_log::{GoalLog, GoalLogIndex},
    stats::LogStatsIndex,
    CountryFile, LogEntry, LogStats,
};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const MAX_PENDING_APPENDS: usize = 64;
type Request = Box<dyn FnOnce(&mut Index, Vec<LogAppend>, bool) + Send>;

struct Refresh {
    appends: Vec<LogAppend>,
    full: bool,
    work: Request,
}

#[derive(Default)]
struct Pending {
    refresh: Option<Refresh>,
    retired: Vec<Box<dyn Send>>,
}

impl Pending {
    fn push(&mut self, mut next: Refresh) {
        if let Some(mut previous) = self.refresh.take() {
            next.full |= previous.full || previous.appends.len() + next.appends.len() > MAX_PENDING_APPENDS;
            if !next.full {
                previous.appends.append(&mut next.appends);
                next.appends = previous.appends;
            }
        }
        next.full |= next.appends.len() > MAX_PENDING_APPENDS;
        if next.full {
            next.appends.clear();
        }
        self.refresh = Some(next);
    }
}

pub(crate) struct Worker {
    pending: Arc<Mutex<Pending>>,
    wake: mpsc::SyncSender<()>,
}

impl Worker {
    pub(crate) fn start(jobs: mpsc::Sender<Job>, paths: Vec<PathBuf>) -> io::Result<Self> {
        let (wake, rx) = mpsc::sync_channel::<()>(1);
        let pending = Arc::new(Mutex::new(Pending::default()));
        let incoming = pending.clone();
        std::thread::Builder::new().name("log-views".into()).spawn(move || {
            let mut index = Index::new(paths.clone());
            let mut poll_requested = false;
            loop {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(()) => {
                        let Pending { refresh, retired } = std::mem::take(&mut *incoming.lock().unwrap_or_else(|e| e.into_inner()));
                        drop(retired);
                        if let Some(Refresh { appends, full, work }) = refresh {
                            let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&mut index, appends, full)));
                            if worked.is_err() {
                                // A log this index can't read must not stop every later view
                                // update: start over, so the next refresh rebuilds in full.
                                index = Index::new(paths.clone());
                                let note: Job = Box::new(|me: &mut Inner| me.log("Couldn't read the log for the Log, Goals and Awards views. Check the log file, then reload it."));
                                if jobs.send(note).is_err() {
                                    break;
                                }
                            }
                            poll_requested = false;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if !poll_requested && index.changed() => {
                        if jobs.send(Box::new(Inner::refresh_changed_logs)).is_err() {
                            break;
                        }
                        poll_requested = true;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })?;
        Ok(Self { pending, wake })
    }

    /// The newest settings and generation supersede any pending request. Keep
    /// their committed append receipts in order, or rebuild if the burst is large.
    pub(crate) fn refresh(
        &self,
        appends: Vec<LogAppend>,
        full: bool,
        work: impl FnOnce(&mut Index, Vec<LogAppend>, bool) + Send + 'static,
    ) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).push(Refresh { appends, full, work: Box::new(work) });
        let _ = self.wake.try_send(());
    }

    pub(crate) fn retire(&self, value: impl Send + 'static) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).retired.push(Box::new(value));
        let _ = self.wake.try_send(());
    }
}

pub(crate) struct Index {
    paths: Vec<PathBuf>,
    observed: Option<LogStamp>,
    stamp: Option<LogStamp>,
    complete: Vec<bool>,
    stats: LogStatsIndex,
    goals: GoalLogIndex,
    goal_error: bool,
    pota: Result<Arc<pota::Index>, ()>,
    today: String,
}

pub(crate) struct Snapshot {
    pub(crate) stamp: Option<LogStamp>,
    pub(crate) stats: Arc<LogStats>,
    pub(crate) goals: Option<GoalLog>,
    pub(crate) pota: Result<Arc<pota::Index>, ()>,
    pub(crate) worked: Worked,
}

pub(crate) enum Worked {
    Replace(Vec<Arc<LogEntry>>),
    Append(Vec<Arc<LogEntry>>),
}

impl Index {
    pub(crate) fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            goals: GoalLogIndex::new("", "", paths.len()),
            paths,
            observed: None,
            stamp: None,
            complete: Vec::new(),
            stats: LogStatsIndex::default(),
            goal_error: false,
            pota: Ok(Arc::new(pota::Index::default())),
            today: String::new(),
        }
    }

    fn changed(&self) -> bool {
        self.today != files::utc_day(qso_common::now()) || LogStamp::read_paths(&self.paths).ok() != self.observed
    }

    pub(crate) fn refresh(
        &mut self,
        appends: Vec<LogAppend>,
        force_rebuild: bool,
        cty: &CountryFile,
        station: &(String, String),
        now: f64,
    ) -> Snapshot {
        let today = files::utc_day(now);
        let observed = LogStamp::read_paths(&self.paths).ok();
        let mut added = Vec::new();
        let incremental = !force_rebuild
            && self.today == today
            && self.goals.scope_matches(&station.0, &station.1)
            && self.apply_appends(appends, observed.as_ref(), cty, &mut added);
        if !incremental {
            self.today = today;
            self.rebuild(observed, cty, station);
        }
        let stats = Arc::new(self.stats.snapshot(now));
        let worked = if incremental { Worked::Append(added) } else { Worked::Replace(stats.entries.clone()) };
        Snapshot {
            stamp: self.stamp.clone(),
            stats,
            goals: (!self.goal_error || !GoalLog::valid_scope(&station.0, &station.1)).then(|| self.goals.snapshot(cty)),
            pota: self.pota.clone(),
            worked,
        }
    }

    fn rebuild(&mut self, before: Option<LogStamp>, cty: &CountryFile, station: &(String, String)) {
        self.stats = LogStatsIndex::default();
        self.goals = GoalLogIndex::new(&station.0, &station.1, self.paths.len());
        self.pota = Ok(Arc::new(pota::Index::default()));
        self.goal_error = false;
        self.complete.clear();
        for source in 0..self.paths.len() {
            let complete = match fs::read(&self.paths[source]) {
                Ok(bytes) => self.add(source, &bytes, cty, &mut Vec::new()).unwrap_or(false),
                Err(err) if err.kind() == io::ErrorKind::NotFound => true,
                Err(_) => {
                    self.goal_error = true;
                    if source == 0 {
                        self.pota = Err(());
                    }
                    false
                }
            };
            self.complete.push(complete);
        }
        let after = LogStamp::read_paths(&self.paths).ok();
        self.stamp = before.clone().filter(|expected| after.as_ref() == Some(expected) && !self.goal_error);
        // Remember the version read at the start, so polling detects a change during this read.
        self.observed = before;
    }

    fn apply_appends(
        &mut self,
        appends: Vec<LogAppend>,
        observed: Option<&LogStamp>,
        cty: &CountryFile,
        added: &mut Vec<Arc<LogEntry>>,
    ) -> bool {
        let (Some(mut expected), Some(observed)) = (self.stamp.clone(), observed) else { return false };
        if &expected == observed {
            return true;
        }
        let mut batches = Vec::with_capacity(appends.len());
        for append in appends {
            let Some(source) = self.paths.iter().position(|path| *path == append.path) else { return false };
            let stamp = &mut expected.0[source].1;
            if *stamp != append.before || !self.complete[source] {
                return false;
            }
            *stamp = Some(append.after);
            batches.push((source, append.bytes));
        }
        if &expected != observed {
            return false;
        }
        // Keep the local log ahead of newly appended mirror records.
        batches.sort_by_key(|(source, _)| *source);
        for (source, bytes) in batches {
            if self.add(source, bytes.as_bytes(), cty, added) != Some(true) {
                return false;
            }
        }
        self.stamp = Some(expected.clone());
        self.observed = Some(expected);
        true
    }

    /// None means source order can no longer be reconstructed from these deltas.
    fn add(&mut self, source: usize, bytes: &[u8], cty: &CountryFile, added: &mut Vec<Arc<LogEntry>>) -> Option<bool> {
        let (loose, loose_complete) = adif::parse_bounded(bytes, false);
        for record in loose {
            if let Some(entry) = LogEntry::from_record(&record, cty).map(Arc::new) {
                if self.stats.append(source, entry.clone())? {
                    added.push(entry);
                }
            }
        }
        let (strict, strict_complete) = adif::parse_bounded(bytes, true);
        for record in strict {
            if !self.goals.append(source, &record, cty) {
                return None;
            }
            if source == 0 && ["my_sig", "sig", "my_pota_ref", "pota_ref", "my_sota_ref", "sota_ref"]
                .iter().any(|key| record.contains_key(*key))
            {
                if let Ok(index) = &mut self.pota {
                    Arc::make_mut(index).insert(&record, &self.today);
                }
            }
        }
        Some(loose_complete && strict_complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        local_log::{LocalLog, Update},
        settings::Settings,
    };
    use std::time::Instant;

    const NOW: f64 = 1_704_153_600.0; // 2024-01-02 00:00:00 UTC

    struct Fixture {
        paths: Vec<PathBuf>,
        dir: PathBuf,
        cty: CountryFile,
        station: (String, String),
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("qso-log-views-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self {
                paths: vec![dir.join("local.adi"), dir.join("wsjtx.adi")],
                dir,
                cty: CountryFile::from_bytes(crate::CTY),
                station: ("K1ABC".into(), "FN42".into()),
            }
        }

        fn index(&self) -> Index {
            Index::new(self.paths.clone())
        }

        fn writer(&self) -> (LocalLog, mpsc::Receiver<Update>) {
            let (tx, rx) = mpsc::channel();
            let writer = LocalLog::start(self.paths[0].clone(), move |update| tx.send(update).unwrap()).unwrap();
            (writer, rx)
        }

        fn refresh(&self, index: &mut Index, appends: Vec<LogAppend>, full: bool) -> Snapshot {
            index.refresh(appends, full, &self.cty, &self.station, NOW)
        }

        fn matching_rebuild(&self, result: &Snapshot) {
            assert_eq!(*result.stats, LogStats::load_at(&self.paths, &self.cty, NOW));
            assert_eq!(result.goals.as_ref().unwrap(), &GoalLog::load(&self.paths, &self.cty, &self.station.0, &self.station.1).unwrap());
            let settings = Settings { my_call: self.station.0.clone(), my_grid: self.station.1.clone(), ..Settings::default() };
            let mut current = pota::Pota::default();
            let _ = current.install_log(result.pota.clone());
            let mut rebuilt = pota::Pota::default();
            let _ = rebuilt.install_log(pota::Index::load(&self.paths[0]).map(Arc::new));
            // Compare the whole portable index independently of the process-wide simulation flag.
            let snapshot = |pota: &pota::Pota| {
                let mut view = pota.view(&settings, NOW);
                view.as_object_mut().unwrap().remove("simulate");
                view
            };
            assert_eq!(snapshot(&current), snapshot(&rebuilt));
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for path in [&self.paths[0], &self.paths[1], &self.paths[0].with_extension("lock")] {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }

    fn contact(call: &str, grid: &str) -> String {
        adif::record(&[
            ("call", call.into()),
            ("gridsquare", grid.into()),
            ("band", "20m".into()),
            ("mode", "FT8".into()),
            ("station_callsign", "K1ABC".into()),
            ("my_gridsquare", "FN42".into()),
            ("qso_date", "20240101".into()),
            ("time_on", "121500".into()),
            ("my_pota_ref", "US-0123".into()),
        ])
    }

    fn committed(rx: &mpsc::Receiver<Update>) -> Vec<LogAppend> {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Update::Saved { count: 1, recovered: false, appends } => appends,
            _ => panic!("expected one ordinary commit"),
        }
    }

    #[test]
    fn hunter_only_and_chaser_only_appends_reach_the_portable_index() {
        let _alone = crate::TEST_CHILDREN.write().unwrap_or_else(|e| e.into_inner());
        let fixture = Fixture::new("chaser");
        let (writer, rx) = fixture.writer();
        let mut index = fixture.index();
        fixture.refresh(&mut index, Vec::new(), true);
        for (call, key, reference) in [("K2ABC", "pota_ref", "US-1234"), ("K3ABC", "sota_ref", "W1/HA-001")] {
            let record = adif::record(&[
                ("call", call.into()), ("band", "20m".into()), ("mode", "FT8".into()),
                ("station_callsign", "K1ABC".into()), ("my_gridsquare", "FN42".into()),
                ("qso_date", "20240101".into()), ("time_on", "121500".into()), (key, reference.into()),
            ]);
            assert!(writer.append(record));
            let result = fixture.refresh(&mut index, committed(&rx), false);
            fixture.matching_rebuild(&result);
        }
        writer.flush();
    }

    #[test]
    fn committed_local_and_mirror_advances_views_in_source_order() {
        let fixture = Fixture::new("incremental");
        let (writer, rx) = fixture.writer();
        let mut index = fixture.index();
        fixture.refresh(&mut index, Vec::new(), true);
        for (position, call) in ["W2XYZ", "N3ABC", "N4ABC"].iter().enumerate() {
            let record = contact(call, "FN20");
            assert!(writer.append_with_mirror(record.clone(), Some((fixture.paths[1].clone(), record))));
            let appends = committed(&rx);
            assert_eq!(appends.len(), 2);
            let result = fixture.refresh(&mut index, appends, false);
            assert!(matches!(result.worked, Worked::Append(ref entries) if entries.len() == 1));
            assert_eq!(result.stats.total, position + 1);
            assert_eq!(result.stats.entries[position].call, *call);
            fixture.matching_rebuild(&result);
        }
        assert_eq!(adif::records(&fixture.paths[0]).len(), 3);
        assert_eq!(adif::records(&fixture.paths[1]).len(), 3);
    }

    #[test]
    fn external_edits_truncation_replacement_and_torn_tail_rebuild() {
        let fixture = Fixture::new("external");
        let (writer, rx) = fixture.writer();
        let mut index = fixture.index();
        let original = format!("{}{}", adif::HEADER, contact("W2XYZ", "FN20"));
        fs::write(&fixture.paths[0], &original).unwrap();
        fixture.refresh(&mut index, Vec::new(), true);
        // Replace with the same number of bytes. Identity changes independently of size.
        files::replace_file(&fixture.paths[0], original.replace("W2XYZ", "W3XYZ").as_bytes()).unwrap();
        assert!(writer.append(contact("K4XYZ", "EM74")));
        let result = fixture.refresh(&mut index, committed(&rx), false);
        assert!(matches!(result.worked, Worked::Replace(_)));
        fixture.matching_rebuild(&result);
        assert_eq!(result.stats.entries[0].call, "W3XYZ");

        fs::write(&fixture.paths[0], format!("{}<call:100>", adif::HEADER)).unwrap();
        let result = fixture.refresh(&mut index, Vec::new(), false);
        assert!(matches!(result.worked, Worked::Replace(_)));
        fixture.matching_rebuild(&result);
        assert_eq!(result.stats.total, 0);
        assert!(writer.append(contact("W5XYZ", "EM12")));
        let result = fixture.refresh(&mut index, committed(&rx), false);
        assert!(matches!(result.worked, Worked::Replace(_)));
        fixture.matching_rebuild(&result);

        fs::write(&fixture.paths[1], format!("{}{}", adif::HEADER, contact("N6ABC", "DM12"))).unwrap();
        let result = fixture.refresh(&mut index, Vec::new(), false);
        assert!(matches!(result.worked, Worked::Replace(_)));
        fixture.matching_rebuild(&result);
    }

    #[test]
    fn earlier_source_collision_and_scope_change_keep_clean_rebuild_parity() {
        let mut fixture = Fixture::new("scope");
        let (writer, rx) = fixture.writer();
        let mut index = fixture.index();
        fs::write(&fixture.paths[1], format!("{}{}", adif::HEADER, contact("W2ABC", "FN20"))).unwrap();
        fixture.refresh(&mut index, Vec::new(), true);
        assert!(writer.append(contact("W2ABC", "EM12")));
        let result = fixture.refresh(&mut index, committed(&rx), false);
        assert!(matches!(result.worked, Worked::Replace(_)));
        fixture.matching_rebuild(&result);
        assert_eq!(result.stats.entries[0].grid, "EM12");
        assert!(result.goals.unwrap().entries[0].grid.is_empty());

        fixture.station.1 = "FN43".into();
        let result = fixture.refresh(&mut index, Vec::new(), false);
        fixture.matching_rebuild(&result);
        assert!(result.goals.unwrap().entries.is_empty());
    }

    #[test]
    fn a_refresh_that_panics_leaves_later_refreshes_working() {
        let dir = std::env::temp_dir().join(format!("qso-log-views-panic-{}", std::process::id()));
        let (jobs, notes) = mpsc::channel();
        let worker = Worker::start(jobs, vec![dir.join("log.adi"), dir.join("other.adi")]).unwrap();
        worker.refresh(Vec::new(), true, |_, _, _| panic!("unreadable log (expected by this test)"));
        assert!(notes.recv_timeout(Duration::from_secs(5)).is_ok(), "the failure is reported");
        let (done, finished) = mpsc::channel();
        worker.refresh(Vec::new(), true, move |index, _, full| {
            let _ = done.send((full, index.stamp.is_none()));
        });
        assert_eq!(finished.recv_timeout(Duration::from_secs(5)).unwrap(), (true, true));
    }

    #[test]
    fn pending_refresh_keeps_latest_work_and_bounds_receipts() {
        let fixture = Fixture::new("coalesce");
        let path = &fixture.paths[1];
        let first = crate::local_log::append_mirror(path, &contact("N1ABC", "FN42")).unwrap();
        let second = crate::local_log::append_mirror(path, &contact("N2ABC", "FN31")).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut pending = Pending::default();
        pending.push(Refresh { appends: vec![first], full: false, work: Box::new(|_, _, _| panic!("superseded refresh")) });
        pending.push(Refresh {
            appends: vec![second],
            full: false,
            work: Box::new(move |_, receipts, full| {
                assert!(!full);
                assert!(receipts[0].bytes.contains("N1ABC"));
                assert!(receipts[1].bytes.contains("N2ABC"));
                tx.send(()).unwrap();
            }),
        });
        let Refresh { appends, full, work } = pending.refresh.take().unwrap();
        work(&mut fixture.index(), appends, full);
        rx.try_recv().unwrap();

        let stamp = files::FileStamp::read(path).unwrap().unwrap();
        let receipts = (0..MAX_PENDING_APPENDS)
            .map(|_| LogAppend { path: path.clone(), before: None, after: stamp.clone(), bytes: String::new() })
            .collect();
        pending.push(Refresh { appends: receipts, full: false, work: Box::new(|_, _, _| {}) });
        pending.push(Refresh {
            appends: vec![LogAppend { path: path.clone(), before: None, after: stamp, bytes: String::new() }],
            full: false,
            work: Box::new(|_, _, _| {}),
        });
        let overflow = pending.refresh.unwrap();
        assert!(overflow.full);
        assert!(overflow.appends.is_empty());
    }

    fn generated(i: usize) -> String {
        let suffix: String = (0..4).rev().map(|place| (b'A' + ((i / 26usize.pow(place)) % 26) as u8) as char).collect();
        contact(&format!("K2{suffix}"), "EN52")
    }

    fn p95(samples: &mut [Duration]) -> f64 {
        samples.sort_unstable();
        samples[(samples.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1e3
    }

    #[test]
    #[ignore = "writes and reads three synthetic logs for the release timing comparison"]
    fn log_view_latency() {
        let fixture = Fixture::new("benchmark");
        let (writer, rx) = fixture.writer();
        for size in [1_000, 10_000, 100_000] {
            let mut body = adif::HEADER.to_string();
            for i in 0..size {
                body.push_str(&generated(i));
            }
            fs::write(&fixture.paths[0], &body).unwrap();
            fs::write(&fixture.paths[1], body).unwrap();
            let mut incremental = fixture.index();
            let mut rebuild = fixture.index();
            // The real station retains its previous snapshot until a new one arrives.
            let mut previous = fixture.refresh(&mut incremental, Vec::new(), true);
            let mut delta_samples = Vec::new();
            let mut full_samples = Vec::new();
            for i in 0..20 {
                let record = generated(size + i);
                // Include a physical append on both paths without a station or radio.
                let mirror = Some((fixture.paths[1].clone(), record.clone()));
                let start = Instant::now();
                assert!(writer.append_with_mirror(record, mirror));
                let appends = committed(&rx);
                let saved = start.elapsed();
                let result = fixture.refresh(&mut incremental, appends, false);
                assert!(matches!(result.worked, Worked::Append(_)));
                delta_samples.push(start.elapsed());
                let compare_start = Instant::now();
                let expected = fixture.refresh(&mut rebuild, Vec::new(), true);
                full_samples.push(saved + compare_start.elapsed());
                assert_eq!(result.stats, expected.stats);
                assert_eq!(result.goals, expected.goals);
                drop(previous);
                previous = result;
            }
            println!(
                "{size} QSOs: committed append and view construction p95 {:.1} ms incremental, {:.1} ms full",
                p95(&mut delta_samples),
                p95(&mut full_samples)
            );
        }
    }
}

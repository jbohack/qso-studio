//! Bounded asynchronous WSPR receive history, independent of the contact log.

use crate::files;
use qso_common::{Bands, Calls, Geo, Locator};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::Duration,
};

pub(crate) const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;
const RETENTION: i64 = 7 * DAY;
const MAX_ROWS: usize = 200;
const MAX_PER_HOUR: usize = 3_840;
const MAX_HOUR_BYTES: u64 = 2 * 1024 * 1024;
const QUEUE_SIZE: usize = 256;
const FOLDER: &str = "wspr-history-v1";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Observation {
    pub utc: i64,
    pub call: String,
    pub grid: String,
    pub dbm: i32,
    pub snr: i32,
    pub dt: f64,
    pub hz: f64,
    pub drift: i32,
    pub band: String,
    pub dial_hz: u64,
}

pub(crate) fn call(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix('<')
        .and_then(|raw| raw.strip_suffix('>'))
        .unwrap_or(raw);
    if raw.len() > 12 || !raw.is_ascii() {
        return None;
    }
    let call = raw.to_ascii_uppercase();
    (Calls::is_callsign(&call) && call.split('/').all(|part| !part.is_empty())).then_some(call)
}

pub(crate) fn grid(raw: &str) -> Option<String> {
    let raw = raw.trim();
    Locator::is_grid(raw).then(|| raw.to_ascii_uppercase())
}

pub(crate) fn valid_power(dbm: i32) -> bool {
    qso_ftx::wspr::POWERS.contains(&dbm)
}

pub(crate) fn valid_frequency(hz: f64) -> bool {
    (100_000.0..=1_300_000_000.0).contains(&hz)
}

pub(crate) fn observation(mut obs: Observation) -> Option<Observation> {
    if obs.utc <= 0
        || obs.utc % 120 != 0
        || !valid_frequency(obs.hz)
        || !valid_frequency(obs.dial_hz as f64)
        || !(100.0..=3_500.0).contains(&(obs.hz - obs.dial_hz as f64))
        || !valid_power(obs.dbm)
        || !(-60..=60).contains(&obs.snr)
        || !(-10.0..=10.0).contains(&obs.dt)
        || !(-10..=10).contains(&obs.drift)
    {
        return None;
    }
    obs.call = call(&obs.call)?;
    if !obs.grid.is_empty() {
        obs.grid = grid(&obs.grid)?;
    }
    obs.band = Bands::name(obs.hz.round() as u64);
    Some(obs)
}

type SlotKey = (i64, u64, String);
type Hour = BTreeMap<SlotKey, Observation>;
type Hours = BTreeMap<i64, Hour>;

fn hour_at(utc: i64) -> i64 {
    utc.div_euclid(HOUR) * HOUR
}

fn insert(hour: &mut Hour, obs: Observation) -> bool {
    let key = (obs.utc, obs.dial_hz, obs.call.clone());
    let full = hour.len() >= MAX_PER_HOUR;
    match hour.get_mut(&key) {
        Some(previous) if previous.grid.is_empty() && !obs.grid.is_empty() => {
            *previous = obs;
        }
        Some(_) => return false,
        None if full => return false,
        None => {
            hour.insert(key, obs);
        }
    }
    true
}

#[derive(Default)]
struct Shared {
    value: Mutex<Option<Arc<Value>>>,
    version: AtomicU64,
    dropped: AtomicU64,
}

pub(crate) struct History {
    queue: Option<SyncSender<Observation>>,
    shared: Arc<Shared>,
}

impl History {
    pub(crate) fn new(dir: PathBuf) -> Self {
        let (send, receive) = mpsc::sync_channel(QUEUE_SIZE);
        let shared = Arc::new(Shared::default());
        let worker_shared = shared.clone();
        let queue = std::thread::Builder::new()
            .name("wspr-history".into())
            .spawn(move || work(dir, &receive, &worker_shared))
            .ok()
            .map(|_| send);
        if queue.is_none() {
            shared.publish(Value::Null, true);
        }
        Self { queue, shared }
    }

    pub(crate) fn record(&self, obs: Observation) {
        if !self.queue.as_ref().is_some_and(|queue| queue.try_send(obs).is_ok()) {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            self.shared.version.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Acquire)
    }

    pub(crate) fn snapshot(&self) -> Value {
        let stored = self.shared.value.lock().unwrap().clone();
        let mut stored = stored
            .as_deref()
            .cloned()
            .unwrap_or_else(|| summarize(&BTreeMap::new(), qso_common::now() as i64));
        stored["dropped"] = json!(self.shared.dropped.load(Ordering::Relaxed));
        stored
    }
}

impl Shared {
    fn publish(&self, mut value: Value, error: bool) {
        if value.is_null() {
            value = summarize(&BTreeMap::new(), qso_common::now() as i64);
        }
        value["error"] = json!(error);
        let mut current = self.value.lock().unwrap();
        if current.as_deref() != Some(&value) {
            *current = Some(Arc::new(value));
            self.version.fetch_add(1, Ordering::Release);
        }
    }
}

fn summarize(hours: &Hours, now: i64) -> Value {
    let first = now - DAY;
    let mut total = 0;
    let mut stations = BTreeSet::new();
    let mut summaries = Vec::new();
    let mut rows = Vec::new();
    for start in (first.div_euclid(HOUR)..=now.div_euclid(HOUR))
        .rev()
        .map(|hour| hour * HOUR)
    {
        let mut hourly_stations = BTreeSet::new();
        let mut count = 0;
        if let Some(hour) = hours.get(&start) {
            for row in hour
                .values()
                .rev()
                .filter(|row| row.utc > first && row.utc <= now)
            {
                if rows.len() < MAX_ROWS {
                    let point = Geo::coordinate(&row.grid);
                    let mut value = json!(row);
                    value["lat"] = json!(point.map(|c| c.lat));
                    value["lon"] = json!(point.map(|c| c.lon));
                    rows.push(value);
                }
                hourly_stations.insert(row.call.as_str());
                count += 1;
            }
        }
        stations.extend(hourly_stations.iter().copied());
        total += count;
        summaries.push(json!({ "utc": start, "count": count, "stations": hourly_stations.len() }));
    }
    summaries.reverse();
    json!({ "rows": rows, "hours": summaries, "total": total, "stations": stations.len() })
}

struct Store {
    dir: PathBuf,
    _lock: File,
}

impl Store {
    fn open(base: &Path) -> io::Result<Self> {
        fs::create_dir_all(base)?;
        let lock_path = base.join("wspr-history-v1.lock");
        if lock_path
            .symlink_metadata()
            .is_ok_and(|meta| !meta.is_file())
        {
            return Err(io::Error::other("Invalid WSPR history lock"));
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock().map_err(io::Error::from)?;
        let dir = base.join(FOLDER);
        fs::create_dir_all(&dir)?;
        if !dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("Invalid WSPR history directory"));
        }
        Ok(Self { dir, _lock: lock })
    }

    fn path(&self, hour: i64) -> PathBuf {
        self.dir.join(format!("{hour}.json"))
    }

    fn read(&self, start: i64) -> io::Result<Hour> {
        let path = self.path(start);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_HOUR_BYTES => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Hour::new()),
            Err(err) => return Err(err),
            Ok(_) => return Err(io::Error::other("Invalid WSPR history shard")),
        }
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(MAX_HOUR_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_HOUR_BYTES {
            return Err(io::Error::other("WSPR history shard is too large"));
        }
        let rows: Vec<Observation> = serde_json::from_slice(&bytes)?;
        if rows.len() > MAX_PER_HOUR {
            return Err(io::Error::other(
                "Too many WSPR observations in history shard",
            ));
        }
        let mut hour = Hour::new();
        for obs in rows {
            let obs = observation(obs)
                .filter(|obs| hour_at(obs.utc) == start)
                .ok_or_else(|| io::Error::other("Invalid WSPR observation in history shard"))?;
            insert(&mut hour, obs);
        }
        Ok(hour)
    }

    fn write(&self, start: i64, hour: &Hour) -> io::Result<()> {
        let rows: Vec<_> = hour.values().collect();
        files::replace_file(&self.path(start), &serde_json::to_vec(&rows)?)
    }

    fn retire(&self, now: i64) -> io::Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            // Staging files (`<hour>.<pid>.<seq>.tmp`) a crash left behind. An hour old is
            // long past any write still in flight.
            if name.to_str().is_some_and(|s| s.ends_with(".tmp") && s.split('.').next().is_some_and(|h| h.parse::<i64>().is_ok())) {
                let stale = entry.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).is_some_and(|t| {
                    std::time::SystemTime::now().duration_since(t).is_ok_and(|age| age > Duration::from_secs(3600))
                });
                if stale {
                    let _ = fs::remove_file(entry.path());
                }
                continue;
            }
            let Some(start) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| s.parse::<i64>().ok())
            else {
                continue;
            };
            if start < hour_at(now - RETENTION) && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Worker {
    store: Option<Store>,
    hours: Hours,
    dirty: BTreeSet<i64>,
    pending: Vec<Observation>,
    retired_at: Option<i64>,
}

impl Worker {
    fn update(&mut self, dir: &Path, now: i64) -> io::Result<()> {
        if self.store.is_none() {
            self.store = Some(Store::open(dir)?);
        }
        let store = self.store.as_ref().unwrap();
        let first = hour_at(now - DAY);
        let last = hour_at(now);
        let mut failure = None;
        for start in (first..=last).step_by(HOUR as usize) {
            if let std::collections::btree_map::Entry::Vacant(entry) = self.hours.entry(start) {
                match store.read(start) {
                    Ok(hour) => {
                        entry.insert(hour);
                    }
                    Err(err) => failure = Some(err),
                }
            }
        }
        self.pending.retain(|obs| {
            let start = hour_at(obs.utc);
            if obs.utc < now - RETENTION || obs.utc > now + 120 {
                return false;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = self.hours.entry(start) {
                match store.read(start) {
                    Ok(hour) => {
                        entry.insert(hour);
                    }
                    Err(err) => {
                        failure = Some(err);
                        return true;
                    }
                }
            }
            if insert(self.hours.get_mut(&start).unwrap(), obs.clone()) {
                self.dirty.insert(start);
            }
            false
        });
        self.dirty
            .retain(|start| match store.write(*start, &self.hours[start]) {
                Ok(()) => false,
                Err(err) => {
                    failure = Some(err);
                    true
                }
            });
        // Keep only the display window and unsaved shards open. Retry unsaved data while retained.
        self.dirty
            .retain(|start| *start >= hour_at(now - RETENTION));
        self.hours
            .retain(|start, _| (*start >= first && *start <= last) || self.dirty.contains(start));
        if self.retired_at != Some(last) {
            match store.retire(now) {
                Ok(()) => self.retired_at = Some(last),
                Err(err) => failure = Some(err),
            }
        }
        failure.map_or(Ok(()), Err)
    }

    fn enqueue(&mut self, obs: Observation, shared: &Shared) {
        let Some(obs) = observation(obs) else { return };
        if self.pending.len() < QUEUE_SIZE {
            self.pending.push(obs);
        } else {
            shared.dropped.fetch_add(1, Ordering::Relaxed);
            shared.version.fetch_add(1, Ordering::Release);
        }
    }
}

fn work(dir: PathBuf, receive: &Receiver<Observation>, shared: &Shared) {
    let mut worker = Worker::default();
    loop {
        let now = qso_common::now() as i64;
        let error = worker.update(&dir, now).is_err();
        shared.publish(summarize(&worker.hours, now), error);
        match receive.recv_timeout(Duration::from_secs(30)) {
            Ok(obs) => {
                worker.enqueue(obs, shared);
                // A decoder completes a whole period at once. Queue a batch before rewriting its shard.
                for _ in 1..QUEUE_SIZE {
                    match receive.recv_timeout(Duration::from_millis(10)) {
                        Ok(obs) => worker.enqueue(obs, shared),
                        Err(_) => break,
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic UTC timestamp on a two-minute WSPR boundary.
    const UTC: i64 = 1_750_000_080;

    fn spot(utc: i64, call: &str) -> Observation {
        Observation {
            utc,
            call: call.into(),
            grid: "fn42".into(),
            dbm: 37,
            snr: -20,
            dt: 0.3,
            hz: 14_097_105.0,
            drift: 1,
            band: String::new(),
            dial_hz: 14_095_600,
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "qso-wspr-history-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            // A killed run with a recycled pid can leave shards behind.
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saves_normalized_observations_and_deduplicates_across_restart() {
        let dir = TempDir::new();
        {
            let mut first = Worker::default();
            let shared = Shared::default();
            first.enqueue(spot(UTC, " <w1abc> "), &shared);
            first.enqueue(spot(UTC, "W1ABC"), &shared);
            first.enqueue(spot(UTC - 120, "W1ABC"), &shared);
            first.enqueue(spot(UTC - 120, "W1ABD"), &shared);
            first.enqueue(spot(UTC - DAY, "W1ABX"), &shared);
            first.enqueue(spot(UTC + 1, "W1ABY"), &shared);
            first.enqueue(spot(UTC, "<...>"), &shared);
            first.update(&dir.0, UTC).unwrap();
            assert!(Store::open(&dir.0).is_err());
        }

        let mut reloaded = Worker::default();
        reloaded.enqueue(spot(UTC, "w1abc"), &Shared::default());
        reloaded.update(&dir.0, UTC).unwrap();
        let summary = summarize(&reloaded.hours, UTC);
        assert_eq!(summary["total"], 3);
        assert_eq!(summary["stations"], 2);
        assert_eq!(summary["rows"][0]["grid"], "FN42");
        assert_eq!(summary["rows"][0]["band"], "20m");
        assert_eq!(summary["rows"][0]["dialHz"], 14_095_600);
        assert_eq!(summary["rows"][0]["lat"], 42.5);
        let hours = summary["hours"].as_array().unwrap();
        assert_eq!(
            hours
                .iter()
                .map(|hour| hour["count"].as_u64().unwrap())
                .sum::<u64>(),
            3
        );
        assert_eq!(hours.len(), 25);
        assert_eq!(hours.last().unwrap()["utc"], hour_at(UTC));
    }

    #[test]
    fn surviving_history_can_be_used_when_a_shard_is_unreadable() {
        let dir = TempDir::new();
        let store = Store::open(&dir.0).unwrap();
        let bad = store.path(hour_at(UTC));
        fs::write(&bad, b"interrupted backup").unwrap();
        let good = UTC - HOUR;
        let mut hour = Hour::new();
        insert(&mut hour, observation(spot(good, "W1ABD")).unwrap());
        store.write(hour_at(good), &hour).unwrap();
        drop(store);

        let mut worker = Worker::default();
        worker.enqueue(spot(UTC, "W1ABC"), &Shared::default());
        assert!(worker.update(&dir.0, UTC).is_err());
        assert_eq!(summarize(&worker.hours, UTC)["total"], 1);
        assert_eq!(fs::read(&bad).unwrap(), b"interrupted backup");
        fs::remove_file(&bad).unwrap();
        worker.update(&dir.0, UTC).unwrap();
        assert_eq!(summarize(&worker.hours, UTC)["total"], 2);
        assert!(worker.pending.is_empty());
    }

    #[test]
    fn exposes_recent_rows_through_background_worker_and_retires_old_shards() {
        let dir = TempDir::new();
        let now = qso_common::now() as i64;
        let slot = now.div_euclid(120) * 120;
        {
            let store = Store::open(&dir.0).unwrap();
            let retired = hour_at(now - RETENTION - DAY);
            store.write(retired, &Hour::new()).unwrap();
        }
        let history = History::new(dir.0.clone());
        history.record(spot(slot, "W1ABC"));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while history.snapshot()["total"] == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(history.snapshot()["total"], 1);
        assert_eq!(history.snapshot()["error"], false);
        assert!(history.version() > 0);
        assert_eq!(fs::read_dir(dir.0.join(FOLDER)).unwrap().count(), 1);
    }

    #[test]
    fn retire_removes_only_stale_staging_files() {
        let dir = TempDir::new();
        let store = Store::open(&dir.0).unwrap();
        let now = qso_common::now() as i64;
        let old = store.dir.join("1750000000.123.4.tmp");
        let fresh = store.dir.join("1750000000.123.5.tmp");
        let other = store.dir.join("notes.tmp");
        for p in [&old, &fresh, &other] {
            fs::write(p, b"x").unwrap();
        }
        let hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
        fs::File::options().write(true).open(&old).unwrap().set_modified(hours_ago).unwrap();
        fs::File::options().write(true).open(&other).unwrap().set_modified(hours_ago).unwrap();
        store.retire(now).unwrap();
        assert!(!old.exists());
        assert!(fresh.exists());
        assert!(other.exists());
    }

    #[test]
    fn supported_observation_shapes_validate_without_fabricating_grid() {
        let mut obs = spot(UTC, "W1ABC/P");
        obs.grid.clear();
        assert!(observation(obs.clone()).unwrap().grid.is_empty());
        obs.grid = "FN42YY".into();
        assert!(observation(obs.clone()).is_none());
        obs.grid = "FN42".into();
        obs.hz = f64::NAN;
        assert!(observation(obs).is_none());
    }
}

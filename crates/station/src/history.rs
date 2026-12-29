//! Receive-period history. The station queues bounded packets. The worker classifies observations,
//! owns the history writer and publishes immutable snapshots for the web API.

pub(crate) mod analysis;
pub(crate) mod outlook;
mod store;

#[cfg(test)]
mod tests;

use crate::{core::Inner, settings::Settings, web::ActionResult};
use qso_common::{Bands, Calls, CqInfo, FtxMode, Locator};
use qso_data::{cq_is_for, CountryFile};
use qso_ftx::{Decode, QSOEngine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

const RULE_VERSION: u32 = 1;
const MAX_DECODES: usize = 256;
const MAX_RECENT: usize = 480; // At most fifteen minutes of actual FT2 listening plus retunes.
const RECENT_SECONDS: f64 = 900.0;
const FLUSH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ReceiveSource {
    Operator,
    Scout,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Scope {
    call: String,
    grid: String,
}

impl Scope {
    fn from_settings(s: &Settings) -> Scope {
        Scope {
            call: Calls::clean(s.my_call.trim()),
            grid: s.operating_grid().trim().to_ascii_uppercase(),
        }
    }

    fn ready(&self) -> bool {
        Calls::is_callsign(&self.call) && Locator::is_grid(&self.grid)
    }
}

struct Packet {
    scope: Scope,
    mode: FtxMode,
    dial: u64,
    slot: i64,
    source: ReceiveSource,
    epoch: u64,
    result: Result<Vec<Decode>, &'static str>,
    fallback: bool,
    truncated: bool,
    generation: u64,
    record: bool,
}

#[derive(Debug)]
struct StationFact {
    call: String,
    country: String,
    grid: Option<String>,
    snr: i32,
    cq: bool,
    eligible_cq: bool,
}

struct Period {
    scope: Scope,
    mode: FtxMode,
    dial: u64,
    slot: i64,
    source: ReceiveSource,
    epoch: u64,
    result: Result<Vec<StationFact>, &'static str>,
    fallback: bool,
    truncated: bool,
}

impl Period {
    fn from_packet(p: Packet, cty: &CountryFile) -> Period {
        let result = p.result.map(|decodes| {
            let mut facts = BTreeMap::<String, StationFact>::new();
            for d in decodes {
                if d.ap != 0 || d.slot != p.slot || d.mode != p.mode || d.dial_hz != p.dial {
                    continue;
                }
                let (call, grid, cq, eligible_cq) = if let Some(cq) = CqInfo::parse(&d.message) {
                    let eligible = cq.directed.as_deref().is_none_or(|word| {
                        !CqInfo::is_contest_word(word)
                            && cq_is_for(cty, &p.scope.call, word, &cq.call)
                    });
                    (cq.call, cq.grid, true, eligible)
                } else if let Some(directed) = QSOEngine::directed(&d.message).into_iter().next() {
                    let grid = directed.grid();
                    (directed.from, grid, false, false)
                } else {
                    continue;
                };
                if !Calls::is_callsign(&call) || Calls::same(&p.scope.call, &call) {
                    continue;
                }
                let station = Calls::station(&call);
                let f = facts.entry(station).or_insert_with(|| StationFact {
                    country: cty.entity(&call).map_or_else(String::new, |e| e.name),
                    call,
                    grid: None,
                    snr: d.snr,
                    cq: false,
                    eligible_cq: false,
                });
                f.grid = grid.or(f.grid.take());
                f.snr = f.snr.max(d.snr);
                f.cq |= cq;
                f.eligible_cq |= eligible_cq;
            }
            facts.into_values().collect()
        });
        Period {
            scope: p.scope,
            mode: p.mode,
            dial: p.dial,
            slot: p.slot,
            source: p.source,
            epoch: p.epoch,
            result,
            fallback: p.fallback,
            truncated: p.truncated,
        }
    }

    fn at(&self) -> f64 {
        self.mode.start_of_slot(self.slot)
    }

    fn same_slot(&self, other: &Period) -> bool {
        self.scope == other.scope
            && self.mode == other.mode
            && self.dial == other.dial
            && self.slot == other.slot
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Config {
    enabled: bool,
    retention_days: u16,
    revision: u64,
    generation: u64,
    clear: u64,
}

#[derive(Clone, Copy)]
enum Status {
    Ready,
    Unavailable,
    Loading,
    Clearing,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unavailable => "unavailable",
            Self::Loading => "loading",
            Self::Clearing => "clearing",
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    recent: Arc<VecDeque<Arc<Period>>>,
    days: Arc<store::Days>,
    storage: store::Usage,
    version: u64,
    latest_operator: Option<(u64, f64)>,
    cleared: u64,
    status: Status,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            recent: Arc::default(),
            days: Arc::default(),
            storage: store::Usage::default(),
            version: 0,
            latest_operator: None,
            cleared: 0,
            status: Status::Loading,
        }
    }
}

enum Work {
    Observation(Packet),
    Flush(SyncSender<()>),
}

#[derive(Clone)]
pub(crate) struct History {
    input: SyncSender<Work>,
    config: Arc<Mutex<Config>>,
    shared: Arc<Mutex<Snapshot>>,
    dropped: Arc<AtomicU64>,
}

impl History {
    pub(crate) fn start(dir: PathBuf, settings: &Settings, cty: Arc<CountryFile>) -> History {
        let (input, work) = mpsc::sync_channel(32);
        let me = History {
            input,
            config: Arc::new(Mutex::new(Config {
                enabled: settings.record_listening_history,
                retention_days: settings.history_retention_days.clamp(1, 90),
                revision: 0,
                generation: 0,
                clear: 0,
            })),
            shared: Arc::new(Mutex::new(Snapshot::default())),
            dropped: Arc::new(AtomicU64::new(0)),
        };
        let config = me.config.clone();
        let shared = me.shared.clone();
        if std::thread::Builder::new()
            .name("listening history".into())
            .spawn(move || run_worker(dir, &cty, work, &config, &shared))
            .is_err()
        {
            me.shared.lock().unwrap().status = Status::Unavailable;
        }
        me
    }

    pub(crate) fn version(&self, now: f64, epoch: u64) -> u64 {
        let snapshot = self.shared.lock().unwrap();
        let fresh = snapshot
            .latest_operator
            .is_some_and(|(observed_epoch, expires)| observed_epoch == epoch && now < expires);
        snapshot
            .version
            .wrapping_add(self.dropped.load(Ordering::Relaxed))
            .wrapping_add(epoch)
            .wrapping_mul(2)
            .wrapping_add(u64::from(fresh))
    }

    pub(crate) fn flush(&self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        let (send, receive) = mpsc::sync_channel(1);
        let mut request = Work::Flush(send);
        loop {
            match self.input.try_send(request) {
                Ok(()) => {
                    let _ =
                        receive.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                    break;
                }
                Err(TrySendError::Full(item)) if Instant::now() < deadline => {
                    request = item;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    }

    fn clear_pending(config: Config, snap: &Snapshot) -> bool {
        config.clear != snap.cleared
    }

    fn summary(config: Config, snap: &Snapshot, private: bool) -> Value {
        let clearing = Self::clear_pending(config, snap);
        let status = if clearing {
            Status::Clearing
        } else {
            snap.status
        };
        let usage = (!private && !clearing).then_some(&snap.storage);
        json!({
            "enabled": config.enabled,
            "retentionDays": config.retention_days,
            "revision": config.revision,
            "status": status.name(),
            "bytes": usage.map(|u| u.bytes),
            "firstDay": usage.and_then(|u| u.first_day.as_deref()),
            "lastDay": usage.and_then(|u| u.last_day.as_deref()),
        })
    }

    pub(crate) fn web_summary(&self, private: bool) -> Value {
        let config = *self.config.lock().unwrap();
        Self::summary(config, &self.shared.lock().unwrap(), private)
    }
}

fn publish(history: &mut Snapshot, shared: &Mutex<Snapshot>) {
    history.version = history.version.wrapping_add(1);
    let previous = std::mem::replace(&mut *shared.lock().unwrap(), history.clone());
    drop(previous);
}

fn update_disk(history: &mut Snapshot, disk: &mut store::Disk, config: Config) {
    let result = disk.flush(config.retention_days, store::day_at(qso_common::now()));
    history.status = if result.is_ok() {
        Status::Ready
    } else {
        Status::Unavailable
    };
    history.storage = disk.usage();
    if result.is_ok() {
        history.days = disk.days();
    }
}

fn run_worker(
    dir: PathBuf,
    cty: &CountryFile,
    work: Receiver<Work>,
    config: &Mutex<Config>,
    shared: &Mutex<Snapshot>,
) {
    let mut applied = *config.lock().unwrap();
    let mut disk = store::Disk::new(dir);
    let mut history = Snapshot::default();
    let mut last_flush = Instant::now();
    update_disk(&mut history, &mut disk, applied);
    publish(&mut history, shared);
    loop {
        let item = work.recv_timeout(Duration::from_millis(200));
        let next = *config.lock().unwrap();
        let config_changed = next != applied;
        let cleared = next.clear != history.cleared;
        if cleared {
            history.recent = Arc::default();
            history.latest_operator = None;
            history.status = if disk.clear().is_ok() {
                Status::Ready
            } else {
                Status::Unavailable
            };
            history.storage = disk.usage();
            history.days = disk.days();
            history.cleared = next.clear;
        }
        if config_changed || cleared {
            applied = next;
            publish(&mut history, shared);
        }
        let mut disconnected = false;
        let mut flush_requested = None;
        match item {
            Ok(Work::Observation(packet)) if packet.generation == applied.generation => {
                let record = packet.record;
                let period = Arc::new(Period::from_packet(packet, cty));
                let recent = Arc::make_mut(&mut history.recent);
                if !recent.iter().any(|old| old.same_slot(&period)) {
                    let cutoff = qso_common::now() - RECENT_SECONDS;
                    recent.retain(|p| p.at() >= cutoff);
                    if period.at() >= cutoff {
                        recent.push_back(period.clone());
                        if period.source == ReceiveSource::Operator && period.result.is_ok() {
                            let expires =
                                period.at() + period.mode.decode_at() + 2.0 * period.mode.period();
                            if history
                                .latest_operator
                                .is_none_or(|(epoch, at)| period.epoch != epoch || expires >= at)
                            {
                                history.latest_operator = Some((period.epoch, expires));
                            }
                        }
                        if recent.len() > MAX_RECENT {
                            recent.pop_front();
                        }
                    }
                    if record
                        && applied.enabled
                        && period.scope.ready()
                        && matches!(history.status, Status::Ready)
                        && disk
                            .record(&period, store::day_at(qso_common::now()))
                            .is_err()
                    {
                        history.status = Status::Unavailable;
                    }
                    publish(&mut history, shared);
                }
            }
            Ok(Work::Flush(reply)) => flush_requested = Some(reply),
            Ok(Work::Observation(_)) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => disconnected = true,
        }
        if disconnected
            || flush_requested.is_some()
            || last_flush.elapsed() >= FLUSH_INTERVAL
            || config_changed && applied.retention_days < disk.retention_days()
        {
            update_disk(&mut history, &mut disk, applied);
            publish(&mut history, shared);
            last_flush = Instant::now();
        }
        if let Some(reply) = flush_requested {
            let _ = reply.try_send(());
        }
        if disconnected {
            break;
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetHistory {
    enabled: bool,
    retention_days: u16,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearHistory {
    confirm: bool,
    revision: u64,
}

impl Inner {
    pub(crate) fn observe_receive(
        &mut self,
        mode: FtxMode,
        dial: u64,
        slot: i64,
        source: ReceiveSource,
        result: Result<&[Decode], &'static str>,
        fallback: bool,
    ) {
        if dial == 0 {
            return;
        }
        let config = *self.history.config.lock().unwrap();
        let packet = Packet {
            scope: Scope::from_settings(&self.s),
            mode,
            dial,
            slot,
            source,
            epoch: self.receive_epoch(),
            truncated: result.is_ok_and(|ds| ds.len() > MAX_DECODES),
            result: result.map(|ds| ds.iter().take(MAX_DECODES).cloned().collect()),
            fallback,
            generation: config.generation,
            record: config.enabled && !crate::files::simulate(),
        };
        if let Err(error) = self.history.input.try_send(Work::Observation(packet)) {
            if matches!(error, TrySendError::Disconnected(_)) {
                self.history.shared.lock().unwrap().status = Status::Unavailable;
            }
            self.history.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn history_action(&mut self, action: &str, value: Option<&str>) -> ActionResult {
        let text = value.unwrap_or("");
        let config = *self.history.config.lock().unwrap();
        const STALE: &str = "History settings changed. Reload and try again.";
        if action == "historySet" {
            let Ok(request) = serde_json::from_str::<SetHistory>(text) else {
                return ActionResult::fail("Invalid listening history settings");
            };
            if request.revision != config.revision {
                return ActionResult::fail(STALE);
            }
            if !(1..=90).contains(&request.retention_days) {
                return ActionResult::fail("Choose a retention period between 1 and 90 days");
            }
            if !self.save_history_settings(request.enabled, request.retention_days) {
                return ActionResult::fail("Couldn't save listening history settings");
            }
            *self.history.config.lock().unwrap() = Config {
                enabled: request.enabled,
                retention_days: request.retention_days,
                revision: config.revision.wrapping_add(1),
                ..config
            };
            ActionResult::ok()
        } else {
            let Ok(request) = serde_json::from_str::<ClearHistory>(text) else {
                return ActionResult::fail("Invalid clear history request");
            };
            if request.revision != config.revision {
                return ActionResult::fail(STALE);
            }
            if !request.confirm {
                return ActionResult::fail("Confirm that you want to clear listening history");
            }
            *self.history.config.lock().unwrap() = Config {
                revision: config.revision.wrapping_add(1),
                generation: config.generation.wrapping_add(1),
                clear: config.clear.wrapping_add(1),
                ..config
            };
            self.settings_version += 1;
            ActionResult::ok_with("Clearing listening history")
        }
    }

    pub(crate) fn path_stamp(&self) -> (String, String, u64, u64, u64) {
        let config = *self.history.config.lock().unwrap();
        (
            self.s.my_call.clone(),
            self.s.operating_grid().to_owned(),
            self.receive_epoch(),
            config.generation,
            self.goals.evidence_version(),
        )
    }

    pub(crate) fn path_request(&self, q: &HashMap<String, String>) -> Option<analysis::Request> {
        if self.s.privacy_mode {
            return None;
        }
        let now = qso_common::now();
        let config = *self.history.config.lock().unwrap();
        let mut snapshot = self.history.shared.lock().unwrap().clone();
        let history = History::summary(config, &snapshot, false);
        if History::clear_pending(config, &snapshot) {
            snapshot.recent = Arc::default();
            snapshot.days = Arc::default();
        }
        let mode = q
            .get("mode")
            .and_then(|mode| mode.parse().ok())
            .unwrap_or_else(|| self.mode());
        let current_dial = self.dial_hz();
        let current_band = Bands::name(current_dial);
        let band = q
            .get("band")
            .filter(|band| {
                band.as_str() == current_band
                    || Bands::all().iter().any(|b| b.name == band.as_str())
            })
            .cloned()
            .unwrap_or_else(|| current_band.clone());
        Some(analysis::Request {
            now,
            scope: Scope::from_settings(&self.s),
            band,
            mode,
            current_band,
            current_dial,
            current_mode: self.mode(),
            history,
            snapshot,
            current_epoch: self.receive_epoch(),
            destination: q
                .get("destination")
                .map(|d| d.trim())
                .filter(|d| !d.is_empty() && d.len() <= 100)
                .map(str::to_owned),
            psk: self.psk.snapshot_for(&self.s.my_call),
            cty: self.cty.clone(),
            goal: Some(self.path_goal_snapshot()),
            log: self.goals.evidence().0,
            entities: self.goals.award_entities(),
            dropped: self.history.dropped.load(Ordering::Relaxed),
            retention_days: config.retention_days,
        })
    }
}

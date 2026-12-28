//! Compare time-scoped listening evidence with previously monitored UTC hours.

use super::{store, Period, ReceiveSource, Scope, Snapshot, StationFact, RULE_VERSION};
use qso_common::{Bands, Calls, FtxMode};
use qso_data::{CountryFile, PskSnapshot};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const LIVE_SECONDS: f64 = 300.0;
const BASELINE_DAYS: i64 = 30;
const MIN_ACTIVE_SECONDS: f64 = 60.0;
const MIN_HISTORY_SECONDS: f64 = 300.0;
const MAX_DESTINATIONS: usize = 30;
const MAX_STATIONS: usize = 30;

pub(crate) struct Request {
    pub(super) now: f64,
    pub(super) scope: Scope,
    pub(super) band: String,
    pub(super) mode: FtxMode,
    pub(super) current_band: String,
    pub(super) current_dial: u64,
    pub(super) current_mode: FtxMode,
    pub(super) current_epoch: u64,
    pub(super) history: Value,
    pub(super) snapshot: Snapshot,
    pub(super) destination: Option<String>,
    pub(super) psk: PskSnapshot,
    pub(super) cty: Arc<CountryFile>,
    pub(super) goal: Option<Arc<crate::goals::Snapshot>>,
    pub(super) log: Option<Arc<qso_data::goal_log::GoalLog>>,
    pub(super) entities: Arc<BTreeSet<String>>,
    pub(super) dropped: u64,
    pub(super) retention_days: u16,
}

#[derive(Default)]
struct Window<'a> {
    monitored: usize,
    fallback: usize,
    truncated: usize,
    exclusions: BTreeMap<&'static str, usize>,
    heard: BTreeMap<String, Heard<'a>>,
}

struct Heard<'a> {
    latest: &'a StationFact,
    at: f64,
    snr: Vec<i32>,
    cq: f64,
}

impl<'a> Window<'a> {
    fn add(&mut self, p: &'a Period) {
        let Ok(facts) = &p.result else {
            *self
                .exclusions
                .entry(p.result.as_ref().unwrap_err())
                .or_default() += 1;
            return;
        };
        self.monitored += 1;
        self.fallback += usize::from(p.fallback);
        self.truncated += usize::from(p.truncated);
        for fact in facts {
            let heard = self.heard.entry(Calls::station(&fact.call)).or_insert(Heard {
                latest: fact,
                at: p.at(),
                snr: Vec::new(),
                cq: f64::NEG_INFINITY,
            });
            if p.at() >= heard.at {
                heard.at = p.at();
                heard.latest = fact;
            }
            heard.snr.push(fact.snr);
            if fact.eligible_cq {
                heard.cq = heard.cq.max(p.at());
            }
        }
    }
}

#[derive(Default)]
struct Hour<'a> {
    seconds: f64,
    exclusions: u32,
    heard: BTreeMap<&'a str, u32>,
}

type HistoricalHours<'a> = BTreeMap<(i64, u16), Hour<'a>>;

fn baseline_data(r: &Request) -> HistoricalHours<'_> {
    let today = store::day_at(r.now);
    let cutoff = (today - BASELINE_DAYS).max(today - i64::from(r.retention_days) + 1);
    let mut hours = BTreeMap::new();
    for (&day, shard) in r.snapshot.days.range(cutoff..today) {
        for (key, bin) in &shard.bins {
            if key.source != ReceiveSource::Operator
                || key.mode != r.mode.proto()
                || key.scope != r.scope
                || Bands::name(key.dial) != r.band
            {
                continue;
            }
            let hour: &mut Hour<'_> = hours.entry((day, key.minute / 60)).or_default();
            hour.seconds += bin.equivalent_seconds(r.mode);
            hour.exclusions += bin.excluded_periods();
            for (name, f) in &bin.destinations {
                *hour.heard.entry(name.as_str()).or_default() += u32::from(f.periods);
            }
        }
    }
    hours
}

fn last_recorded(r: &Request) -> Option<(f64, ReceiveSource)> {
    let today = store::day_at(r.now);
    let cutoff = today - i64::from(r.retention_days) + 1;
    for (&day, shard) in r.snapshot.days.range(cutoff..=today).rev() {
        let newest = shard
            .bins
            .iter()
            .filter_map(|(key, bin)| {
                if key.mode != r.mode.proto()
                    || key.scope != r.scope
                    || Bands::name(key.dial) != r.band
                {
                    return None;
                }
                let period = bin.latest_period()?;
                let start = (day * 86_400 + i64::from(key.minute) * 60) as f64;
                let completion = start + f64::from(period) * r.mode.period() + r.mode.decode_at();
                (completion <= r.now).then_some((completion, key.source))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if newest.is_some() {
            return newest;
        }
    }
    None
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Baseline {
    days_heard: u32,
    days_monitored: u32,
    equivalent_seconds: f64,
}

impl Baseline {
    fn add(&mut self, hour: &Hour<'_>, heard: bool) {
        self.days_heard += u32::from(heard);
        self.days_monitored += 1;
        self.equivalent_seconds += hour.seconds;
    }
}

fn baseline(
    hours: &HistoricalHours<'_>,
    hour_now: u16,
    destination: &str,
    detailed: bool,
) -> (Baseline, Vec<Value>) {
    let mut sums: BTreeMap<u16, Baseline> = BTreeMap::new();
    let mut details: BTreeMap<u16, Vec<Value>> = BTreeMap::new();
    for (&(day, time), hour) in hours {
        let qualifies = hour.seconds >= MIN_HISTORY_SECONDS;
        let heard = hour.heard.get(destination).is_some_and(|count| *count >= 2);
        if qualifies {
            sums.entry(time).or_default().add(hour, heard);
        }
        if detailed {
            details.entry(time).or_default().push(json!({
                "day": store::label(day),
                "heard": heard,
                "qualifies": qualifies,
                "excludedPeriods": hour.exclusions,
                "equivalentSeconds": hour.seconds,
            }));
        }
    }
    let reference = sums.get(&hour_now).cloned().unwrap_or_default();
    let list = sums
        .into_iter()
        .map(|(hour, b)| {
            json!({
                "hour": hour,
                "daysHeard": b.days_heard,
                "daysMonitored": b.days_monitored,
                "equivalentSeconds": b.equivalent_seconds,
                "dates": details.remove(&hour),
            })
        })
        .collect();
    (reference, list)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

fn trend(now: &Window<'_>, previous: &Window<'_>, mode: FtxMode, destination: &str) -> Option<f64> {
    if [now, previous]
        .iter()
        .any(|window| window.monitored as f64 * mode.period() < MIN_ACTIVE_SECONDS)
    {
        return None;
    }
    let changes: Vec<_> = now
        .heard
        .iter()
        .filter_map(|(call, heard)| {
            let past = previous.heard.get(call)?;
            (heard.latest.country == destination && past.latest.country == destination).then(|| {
                median(heard.snr.iter().map(|&snr| f64::from(snr)).collect())
                    - median(past.snr.iter().map(|&snr| f64::from(snr)).collect())
            })
        })
        .collect();
    (changes.len() >= 3).then(|| median(changes))
}

fn reports(r: &Request) -> BTreeMap<String, BTreeMap<String, f64>> {
    let mut out = BTreeMap::<String, BTreeMap<String, f64>>::new();
    for spot in r.psk.spots.iter().filter(|s| {
        s.band == r.band
            && s.mode.parse().ok() == Some(r.mode)
            && (r.now - 900.0..=r.now).contains(&s.time)
    }) {
        let call = Calls::clean(&spot.receiver);
        let Some(entity) = r.cty.entity(&call) else {
            continue;
        };
        let time = out
            .entry(entity.name)
            .or_default()
            .entry(call)
            .or_insert(spot.time);
        *time = time.max(spot.time);
    }
    out
}

struct Path<'a> {
    name: String,
    heard: Vec<&'a Heard<'a>>,
    cq: usize,
    periods: usize,
    last_at: Option<f64>,
    history: u32,
    matches_goal: bool,
    reports: Option<&'a BTreeMap<String, f64>>,
}

impl<'a> Path<'a> {
    fn new(name: &str) -> Self {
        Path {
            name: name.to_owned(),
            heard: Vec::new(),
            cq: 0,
            periods: 0,
            last_at: None,
            history: 0,
            matches_goal: false,
            reports: None,
        }
    }
}

impl Request {
    pub(crate) fn json(self) -> Value {
        let matches = |p: &&Arc<Period>| {
            p.scope == self.scope
                && p.mode == self.mode
                && Bands::name(p.dial) == self.band
                && p.at() >= self.now - super::RECENT_SECONDS
                && p.at() <= self.now
        };
        let periods: Vec<_> = self.snapshot.recent.iter().filter(matches).collect();
        let latest = periods
            .iter()
            .filter(|p| p.result.is_ok())
            .max_by(|a, b| a.at().total_cmp(&b.at()))
            .copied();
        let fresh_until = latest.map(|p| p.at() + p.mode.decode_at() + 2.0 * p.mode.period());
        let current = latest.is_some_and(|p| {
            p.source == ReceiveSource::Operator
                && self.band == self.current_band
                && p.dial == self.current_dial
                && p.mode == self.current_mode
                && p.epoch == self.current_epoch
                && fresh_until.is_some_and(|deadline| self.now < deadline)
        });
        let end = if current {
            self.now
        } else {
            latest.map_or(self.now, |p| p.at() + self.mode.decode_at())
        };
        let selected = latest.or_else(|| {
            periods
                .iter()
                .max_by(|a, b| a.at().total_cmp(&b.at()))
                .copied()
        });
        let mut live = Window::default();
        let mut previous = Window::default();
        let mut presence = BTreeMap::<&str, usize>::new();
        for p in periods.iter().copied().filter(|p| {
            selected.is_none_or(|last| {
                p.source == last.source
                    && p.dial == last.dial
                    && (!current || p.epoch == last.epoch)
            })
        }) {
            let at = p.at() + p.mode.decode_at();
            if at > end - LIVE_SECONDS
                && (at <= end || !current && at <= self.now && p.result.is_err())
            {
                live.add(p);
                if let Ok(facts) = &p.result {
                    let countries: BTreeSet<_> = facts
                        .iter()
                        .map(|f| f.country.as_str())
                        .filter(|c| !c.is_empty())
                        .collect();
                    for c in countries {
                        *presence.entry(c).or_default() += 1;
                    }
                }
            } else if p.at() + p.mode.decode_at() > end - LIVE_SECONDS * 2.0 {
                previous.add(p);
            }
        }
        let history = baseline_data(&self);
        let reports = reports(&self);
        let mut paths = BTreeMap::<String, Path<'_>>::new();
        for heard in live.heard.values().filter(|h| !h.latest.country.is_empty()) {
            let name = &heard.latest.country;
            let path = paths
                .entry(name.to_owned())
                .or_insert_with(|| Path::new(name));
            path.heard.push(heard);
            if current
                && self.goal.as_ref().is_some_and(|goal| {
                    goal.matches(
                        qso_data::goals::Candidate {
                            call: &heard.latest.call,
                            grid: heard.latest.grid.as_deref(),
                            entity: Some(name),
                            band: &self.band,
                            mode: self.mode,
                            reliable: true,
                        },
                        self.now as i64,
                    )
                })
            {
                path.matches_goal = true;
            }
            path.last_at = Some(path.last_at.map_or(heard.at, |at| at.max(heard.at)));
            if current && latest.is_some_and(|p| p.at() == heard.cq) {
                path.cq += 1;
            }
        }
        for (name, count) in presence {
            paths
                .entry(name.to_owned())
                .or_insert_with(|| Path::new(name))
                .periods = count;
        }
        for hour in history.values() {
            for (&name, count) in &hour.heard {
                paths
                    .entry(name.to_owned())
                    .or_insert_with(|| Path::new(name))
                    .history += count;
            }
        }
        for (name, receivers) in &reports {
            paths
                .entry(name.to_owned())
                .or_insert_with(|| Path::new(name))
                .reports = Some(receivers);
        }
        // A contact is evidence of a past QSO, never of current reception. Keep
        // log-only destinations out of the default ranking and opening tests.
        let mut contacts = BTreeMap::<&str, crate::awards::Cell>::new();
        if let Some(log) = &self.log {
            for fact in &log.entries {
                if fact.mode == self.mode && fact.band == self.band && !fact.entity.is_empty() {
                    contacts.entry(&fact.entity).or_default().add(fact);
                }
            }
        }
        let choices: BTreeSet<_> = self
            .entities
            .iter()
            .map(String::as_str)
            .chain(paths.keys().map(String::as_str))
            .chain(contacts.keys().copied())
            .map(str::to_owned)
            .collect();
        if let Some(requested) = &self.destination {
            if let Some(name) = choices.iter().find(|e| e.eq_ignore_ascii_case(requested)) {
                paths.entry(name.clone()).or_insert_with(|| Path::new(name));
            }
        }
        let mut paths: Vec<_> = paths.into_values().collect();
        paths.sort_by(|a, b| {
            b.matches_goal
                .cmp(&a.matches_goal)
                .then(b.heard.len().cmp(&a.heard.len()))
                .then(b.cq.cmp(&a.cq))
                .then(
                    b.last_at
                        .unwrap_or(f64::NEG_INFINITY)
                        .total_cmp(&a.last_at.unwrap_or(f64::NEG_INFINITY)),
                )
                .then(b.history.cmp(&a.history))
                .then(a.name.cmp(&b.name))
        });
        let last_sample = latest
            .map(|p| (p.at() + p.mode.decode_at(), p.source))
            .or_else(|| last_recorded(&self));
        let at_hour = ((self.now.floor() as i64).rem_euclid(86400) / 3600) as u16;
        let monitored_seconds = live.monitored as f64 * self.mode.period();
        let is_active = |path: &Path<'_>| {
            current
                && monitored_seconds >= MIN_ACTIVE_SECONDS
                && path.heard.len() >= 3
                && path.periods >= 2
        };
        // Keep other openings visible even when the operator inspects one path.
        let openings: Vec<_> = paths
            .iter()
            .filter(|path| is_active(path))
            .map(
                |path| json!({"name": path.name, "calls": path.heard.len(), "currentCqs": path.cq}),
            )
            .collect();
        let destinations: Vec<_> = paths.into_iter()
            .filter(|p| self.destination.as_ref().is_none_or(|q| q.eq_ignore_ascii_case(&p.name)))
            .take(MAX_DESTINATIONS).map(|mut path| {
            let name = path.name.as_str();
            let (baseline, hours) = baseline(&history, at_hour, name, self.destination.is_some());
            let active = is_active(&path);
            let uncommon = active && baseline.days_monitored >= 10 && baseline.days_heard <= 2;
            let trend_db = current.then(|| trend(&live, &previous, self.mode, name)).flatten();
            let receivers = path.reports;
            path.heard.sort_by(|a,b| b.cq.total_cmp(&a.cq).then(b.at.total_cmp(&a.at)).then(a.latest.call.cmp(&b.latest.call)));
            let stations: Vec<_> = path.heard.iter().take(MAX_STATIONS).map(|h| json!({
                "call": h.latest.call,
                "watchlists": self.goal.as_ref().map(|g| g.watchlists(&h.latest.call, &self.band, self.mode, self.now as i64)).unwrap_or_default(),
                "grid": h.latest.grid,
                "snr": h.latest.snr,
                "cq": h.latest.cq,
                "lastHeardAt": h.at,
                "heardYouAt": receivers.and_then(|rx| rx.get(&h.latest.call)),
            })).collect();
            json!({
                "name": name, "uniqueCalls": path.heard.len(), "qualifyingPeriods": path.periods,
                "currentCqs": path.cq, "lastHeardAt": path.last_at, "active": active,
                "uncommon": uncommon, "matchesGoal": path.matches_goal, "trendDb": trend_db, "baseline": baseline, "hours": hours,
                "stations": stations,
                "log": self.log.as_ref().map(|log| contacts.get(name).copied().unwrap_or_default().json(log.has_confirmations)),
                "heardYou": {
                    "receivers": receivers.map_or(0, BTreeMap::len),
                    "latestAt": receivers.and_then(|rx| rx.values().copied().max_by(f64::total_cmp)),
                },
            })
        }).collect();
        let exclusions: Vec<_> = live
            .exclusions
            .iter()
            .map(|(reason, periods)| json!({"reason": reason, "periods": periods}))
            .collect();
        json!({
            "asOf": self.now, "ruleVersion": RULE_VERSION, "band": self.band, "mode": self.mode.name(),
            "status": if current { "current" } else if last_sample.is_some() { "lastSampled" } else { "noCoverage" },
            "source": last_sample.map(|(_, source)| source),
            "latestSampleAt": last_sample.map(|(at, _)| at),
            "monitoredPeriods": live.monitored, "equivalentSeconds": monitored_seconds,
            "excludedPeriods": live.exclusions.values().sum::<usize>(), "exclusions": exclusions,
            "fallbackPeriods": live.fallback, "incompletePeriods": live.truncated, "droppedPeriods": self.dropped,
            "choices": choices, "openings": openings, "freshUntil": fresh_until,
            "uniqueCalls": live.heard.len(), "destinations": destinations, "history": self.history,
            "psk": {"lastFetchAt": self.psk.last_fetch, "delayMinutes": 10},
        })
    }
}

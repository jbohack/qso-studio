//! The log and its statistics (`LogEntry`, `Count`, `DayCount`, `LogStats`), the log scopes and
//! search (`LogScope`, `log_entries`), and the web page's log and statistics JSON (`log_json`,
//! `stats_json`).

use crate::country::{CountryFile, Entity};
use crate::goal_log::{contact_mode, utc_start, GoalLog};
use crate::util::{self, distance_text, start_of_utc_day};
use chrono::{NaiveDate, Timelike};
use qso_common::{adif, Bands, Locator, Maidenhead};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

const DAY: f64 = 86_400.0;

/// One logged QSO, with its country and distance worked out.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub call: String,
    /// UTC start time, seconds since 1970.
    pub date: f64,
    pub band: String,
    pub mode: String,
    pub grid: String,
    pub sent: String,
    pub rcvd: String,
    pub entity: Option<Entity>,
    pub km: Option<f64>,
    evidence: Option<LogEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogEvidence {
    station_call: String,
    station_grid: String,
    utc: i64,
    minute_precision: bool,
}

impl LogEntry {
    /// Stable across reloads (a new UUID each time made the log tables rebuild every row). Unique:
    /// merge keeps one entry per call, band and two minutes.
    pub fn id(&self) -> String {
        format!("{}|{}|{}", self.call, self.band, self.date as i64)
    }

    /// From an ADIF record (lowercased field names, as `qso_common::adif::records` gives them).
    pub fn from_record(r: &HashMap<String, String>, cty: &CountryFile) -> Option<LogEntry> {
        let call = r.get("call")?.to_uppercase();
        if call.is_empty() {
            return None;
        }
        let d = r.get("qso_date")?;
        if d.chars().count() != 8 {
            return None;
        }
        // A malformed date can't be placed: skip it (it would become year 1). A malformed time
        // ("12:34:56", "2460") keeps the QSO, at what's readable of it: dropping it would hide a
        // contact from worked-before, and the same station could be worked again that day.
        let mut t: String = r.get("time_on").map(String::as_str).unwrap_or("").chars().filter(char::is_ascii_digit).take(6).collect();
        while t.len() < 6 {
            t.push('0');
        }
        let (mut h, mut mi, mut sec): (i64, i64, i64) =
            (t[0..2].parse().unwrap_or(0), t[2..4].parse().unwrap_or(0), t[4..6].parse().unwrap_or(0));
        if !(0..=23).contains(&h) {
            (h, mi, sec) = (0, 0, 0);
        } else if !(0..=59).contains(&mi) {
            (mi, sec) = (0, 0);
        } else if !(0..=59).contains(&sec) {
            sec = 0;
        }
        let y: i32 = util::prefix(d, 4).parse().ok()?;
        let mo: u32 = d.chars().skip(4).take(2).collect::<String>().parse().ok()?;
        let dd: i64 = d.chars().skip(6).collect::<String>().parse().ok()?;
        if !(1..=12).contains(&mo) || !(1..=31).contains(&dd) {
            return None;
        }
        // Like Calendar.date(from:), a day past the month's end runs into the next month.
        let first = NaiveDate::from_ymd_opt(y, mo, 1)?;
        let day0 = first.and_hms_opt(0, 0, 0)?.and_utc().timestamp() as f64;
        let date = day0 + (dd - 1) as f64 * DAY + (h * 3600 + mi * 60 + sec) as f64;

        let get = |k: &str| r.get(k).cloned().unwrap_or_default();
        let grid = get("gridsquare").to_uppercase();
        let km = match (Maidenhead::coordinate(&get("my_gridsquare")), Maidenhead::coordinate(&grid)) {
            (Some(a), Some(b)) => Some(Maidenhead::distance_km(a, b)),
            _ => None,
        };
        // Prefer ADIF submodes such as FT4 and FT2.
        let mode = adif::mode(r).to_uppercase();
        let evidence = match (contact_mode(&get("mode"), &get("submode")), utc_start(d, &get("time_on"))) {
            (Some(_), Some((utc, minute_precision))) => Some(LogEvidence {
                station_call: get("station_callsign").trim().to_ascii_uppercase(),
                station_grid: get("my_gridsquare").trim().to_ascii_uppercase(),
                utc,
                minute_precision,
            }),
            _ => None,
        };
        Some(LogEntry {
            entity: cty.entity(&call),
            call,
            date,
            band: get("band").to_lowercase(),
            mode,
            grid,
            sent: get("rst_sent"),
            rcvd: get("rst_rcvd"),
            km,
            evidence,
        })
    }

    /// Same call and band within this many seconds is one QSO logged twice.
    const DUPLICATE_WINDOW: f64 = 120.0;

    fn merge_key(&self) -> (String, String) {
        (self.call.clone(), self.band.clone())
    }

    /// Combines logs (QSO Studio's own and WSJT-X's), dropping the same QSO logged twice.
    pub fn merge(all: Vec<LogEntry>) -> Vec<LogEntry> {
        // Compare real timestamps: fixed buckets split a pair across a boundary.
        let mut seen: HashMap<(String, String), Vec<f64>> = HashMap::new();
        all.into_iter()
            .filter(|e| {
                let dates = seen.entry(e.merge_key()).or_default();
                if dates.iter().any(|d| (d - e.date).abs() <= Self::DUPLICATE_WINDOW) {
                    return false;
                }
                dates.push(e.date);
                true
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    pub label: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayCount {
    /// Midnight UTC.
    pub day: f64,
    pub count: usize,
}

/// NA → "North America"…
pub const CONTINENT_NAMES: [(&str, &str); 7] = [
    ("NA", "North America"),
    ("SA", "South America"),
    ("EU", "Europe"),
    ("AF", "Africa"),
    ("AS", "Asia"),
    ("OC", "Oceania"),
    ("AN", "Antarctica"),
];

/// A continent's name from its code (the code itself if it isn't one).
pub fn continent_name(code: &str) -> String {
    continent_label(code).into()
}

fn continent_label(code: &str) -> &str {
    CONTINENT_NAMES.iter().find(|(c, _)| *c == code).map_or(code, |(_, name)| *name)
}

/// Biggest first; ties by label (a stable order).
fn by_count(m: HashMap<String, usize>) -> Vec<Count> {
    let mut v: Vec<Count> = m.into_iter().map(|(label, count)| Count { label, count }).collect();
    v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    v
}

/// The bands in band-plan order; others after them, by name.
pub(crate) fn band_order(label: &str) -> usize {
    Bands::all().iter().position(|b| b.name == label).unwrap_or(99)
}

/// Totals and breakdowns of the whole log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogStats {
    /// newest first
    pub entries: Vec<Arc<LogEntry>>,
    pub total: usize,
    pub today: usize,
    pub last7: usize,
    pub entities: usize,
    pub continents: Vec<Count>,
    pub grids: usize,
    pub best: Option<LogEntry>,
    /// up to 30 UTC days, oldest first, zeros included
    pub per_day: Vec<DayCount>,
    pub by_band: Vec<Count>,
    /// "00"..."23" UTC
    pub by_hour: Vec<Count>,
    pub top_countries: Vec<Count>,
}

/// Incremental first-source-wins merge with a stable newest-first order.
#[derive(Default)]
pub struct LogStatsIndex {
    /// (date, source) of each kept entry per (call, band).
    seen: HashMap<(String, String), Vec<(f64, usize)>>,
    ordered: BTreeMap<(Reverse<i64>, usize, usize), Arc<LogEntry>>,
}

impl LogStatsIndex {
    /// None means a new entry in an earlier file would displace a previously
    /// indexed external entry. Rebuild in source order in that case.
    pub fn append(&mut self, source: usize, entry: Arc<LogEntry>) -> Option<bool> {
        let group = self.seen.entry(entry.merge_key()).or_default();
        let mut duplicate = false;
        for &(date, previous_source) in group.iter() {
            if (date - entry.date).abs() <= LogEntry::DUPLICATE_WINDOW {
                if previous_source > source {
                    return None;
                }
                duplicate = true;
            }
        }
        if duplicate {
            return Some(false);
        }
        group.push((entry.date, source));
        self.ordered.insert((Reverse(entry.date as i64), source, self.ordered.len()), entry);
        Some(true)
    }

    pub fn snapshot(&self, now: f64) -> LogStats {
        LogStats::from_sorted(self.ordered.values().cloned().collect(), now)
    }
}

impl LogStats {
    /// Every QSO of these ADIF logs (QSO Studio's own and WSJT-X's), as of now.
    pub fn load(paths: &[PathBuf], cty: &CountryFile) -> LogStats {
        Self::load_at(paths, cty, qso_common::now())
    }

    pub fn load_at(paths: &[PathBuf], cty: &CountryFile, now: f64) -> LogStats {
        let all: Vec<LogEntry> = paths
            .iter()
            .flat_map(|p| adif::records(p))
            .filter_map(|r| LogEntry::from_record(&r, cty))
            .collect();
        LogStats::new(LogEntry::merge(all), now)
    }

    /// From one ADIF file's bytes (tests, imports).
    pub fn from_adif(bytes: &[u8], cty: &CountryFile, now: f64) -> LogStats {
        let all = adif::parse(bytes).iter().filter_map(|r| LogEntry::from_record(r, cty)).collect();
        LogStats::new(LogEntry::merge(all), now)
    }

    pub fn new(raw: Vec<LogEntry>, now: f64) -> LogStats {
        let mut entries: Vec<_> = raw.into_iter().map(Arc::new).collect();
        entries.sort_by(|a, b| b.date.total_cmp(&a.date));
        Self::from_sorted(entries, now)
    }

    fn from_sorted(entries: Vec<Arc<LogEntry>>, now: f64) -> LogStats {
        let mut s = LogStats::default();
        let today0 = start_of_utc_day(now);
        let week0 = today0 - 6.0 * DAY;
        s.total = entries.len();
        let mut grid_squares = HashSet::new();
        let mut by_cont = HashMap::new();
        let mut by_day = HashMap::new();
        let mut bands = HashMap::new();
        let mut hours = [0usize; 24];
        let mut countries = HashMap::new();
        let mut best: Option<&LogEntry> = None;
        for e in &entries {
            s.today += usize::from(e.date >= today0 && e.date < today0 + DAY);
            s.last7 += usize::from(e.date >= week0 && e.date <= now);
            // Only real locators count, however the log cased them.
            if let Some(g) = e.grid.get(..4).filter(|_| Locator::is_grid(&e.grid) && Locator::is_grid(&e.grid[..4])) {
                grid_squares.insert(g.to_ascii_uppercase());
            }
            if e.km.is_some() && best.is_none_or(|previous| e.km >= previous.km) {
                best = Some(e);
            }
            if let Some(entity) = &e.entity {
                *by_cont.entry(continent_label(&entity.continent)).or_default() += 1;
                *countries.entry(entity.name.as_str()).or_default() += 1;
            }
            *by_day.entry(start_of_utc_day(e.date) as i64).or_default() += 1;
            if !e.band.is_empty() {
                *bands.entry(e.band.as_str()).or_default() += 1;
            }
            let h = chrono::DateTime::from_timestamp(e.date.floor() as i64, 0).map(|d| d.hour()).unwrap_or(0);
            hours[h as usize] += 1;
        }
        s.best = best.cloned();
        s.grids = grid_squares.len();
        s.entities = countries.len();
        s.continents = by_count(by_cont.into_iter().map(|(name, count)| (name.into(), count)).collect());
        // From the first QSO, at least a week and at most 30 days.
        let first = entries.last().map(|e| start_of_utc_day(e.date)).unwrap_or(today0);
        let days = ((today0 - first) / DAY).round() as i64;
        let span = (days + 1).clamp(7, 30);
        s.per_day = (0..span)
            .rev()
            .map(|back| {
                let d = today0 - back as f64 * DAY;
                DayCount { day: d, count: by_day.get(&(d as i64)).copied().unwrap_or(0) }
            })
            .collect();

        let mut by_band: Vec<Count> = bands.into_iter().map(|(label, count)| Count { label: label.into(), count }).collect();
        // bands we don't list: stable order
        by_band.sort_by(|a, b| band_order(&a.label).cmp(&band_order(&b.label)).then_with(|| a.label.cmp(&b.label)));
        s.by_band = by_band;
        s.by_hour = (0..24).map(|h| Count { label: format!("{h:02}"), count: hours[h] }).collect();
        s.top_countries = by_count(countries.into_iter().map(|(name, count)| (name.into(), count)).collect()).into_iter().take(8).collect();
        s.entries = entries;
        s
    }
}

// MARK: Scopes and search

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogScope {
    Session,
    #[default]
    Today,
    All,
}

impl LogScope {
    pub fn raw(self) -> &'static str {
        match self {
            LogScope::Session => "session",
            LogScope::Today => "today",
            LogScope::All => "all",
        }
    }
    pub fn parse(s: &str) -> Option<LogScope> {
        match s {
            "session" => Some(LogScope::Session),
            "today" => Some(LogScope::Today),
            "all" => Some(LogScope::All),
            _ => None,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            LogScope::Session => "This Session",
            LogScope::Today => "Today",
            LogScope::All => "All",
        }
    }
}

/// The session as the web page's statistics show it (Station's counters).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionInfo {
    pub session_start: f64,
    /// Every QSO logged this session: call and start time.
    pub qsos: Vec<(String, f64)>,
    pub run_qsos: usize,
    pub hunt_qsos: usize,
    pub manual_qsos: usize,
    pub last_hour_qsos: usize,
    pub answers_sent: usize,
}

/// The log as a scope and a search show it, newest first.
pub fn log_entries<'a>(stats: &'a LogStats, scope: LogScope, search: &str, session: &SessionInfo, now: f64) -> Vec<&'a LogEntry> {
    let all: Vec<&LogEntry> = match scope {
        LogScope::All => stats.entries.iter().map(Arc::as_ref).collect(),
        // Entries are newest first: read only as far back as the scope goes (the log page redraws
        // often, and a whole log can be many thousands).
        LogScope::Today => {
            let d0 = start_of_utc_day(now);
            stats.entries.iter().take_while(|e| e.date >= d0).map(Arc::as_ref).collect()
        }
        LogScope::Session => {
            let calls: HashSet<String> =
                session.qsos.iter().map(|(c, start)| format!("{}|{}", c, (start / 60.0) as i64)).collect();
            let since = session.session_start - 180.0;
            if calls.is_empty() {
                Vec::new()
            } else {
                stats
                    .entries
                    .iter()
                    .take_while(|e| e.date >= since)
                    .filter(|e| (-2..=2).any(|k| calls.contains(&format!("{}|{}", e.call, (e.date / 60.0) as i64 + k))))
                    .map(Arc::as_ref)
                    .collect()
            }
        }
    };
    let q = search.trim().to_uppercase();
    if q.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|e| {
            e.call.contains(&q)
                || e.grid.to_uppercase().contains(&q)
                || e.entity.as_ref().is_some_and(|x| x.name.to_uppercase().contains(&q))
                || e.band.to_uppercase() == q
        })
        .collect()
}

// MARK: The web page's JSON

/// The log's order for `/api/log`: a column (time, call, country, grid, band, mode, sent, rcvd,
/// dist), `-` first for descending. Ties keep the newest first; a missing value (no grid, no
/// distance) goes last either way. Anything else: newest first.
fn sort_entries(list: &mut [&LogEntry], sort: &str) {
    use std::cmp::Ordering;
    let (desc, key) = match sort.strip_prefix('-') {
        Some(k) => (true, k),
        None => (false, sort),
    };
    // An unknown column is newest first whatever its "-".
    let desc = desc && matches!(key, "time" | "call" | "country" | "grid" | "band" | "mode" | "sent" | "rcvd" | "dist");
    /// A report as a number ("-07", "+05", "R-12"); unreadable ones aren't values.
    fn report(s: &str) -> Option<i64> {
        s.trim_start_matches('R').trim_start_matches('+').parse().ok()
    }
    /// The band's wavelength in metres ("40m", "70cm"): lower bands are longer.
    fn wavelength(b: &str) -> Option<f64> {
        let b = b.to_ascii_lowercase();
        if let Some(n) = b.strip_suffix("cm") {
            n.parse::<f64>().ok().map(|v| v / 100.0)
        } else if let Some(n) = b.strip_suffix("mm") {
            n.parse::<f64>().ok().map(|v| v / 1000.0)
        } else {
            b.strip_suffix('m').and_then(|n| n.parse().ok())
        }
    }
    let text = |a: &str, b: &str| -> Option<Ordering> {
        match (a.is_empty(), b.is_empty()) {
            (false, false) => Some(a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase())),
            _ => None,
        }
    };
    let num = |a: Option<f64>, b: Option<f64>| -> Option<Ordering> { a?.partial_cmp(&b?) };
    let cmp = |a: &&LogEntry, b: &&LogEntry| -> Option<Ordering> {
        match key {
            "time" => a.date.partial_cmp(&b.date),
            "call" => text(&a.call, &b.call),
            "country" => text(a.entity.as_ref().map_or("", |e| &e.name), b.entity.as_ref().map_or("", |e| &e.name)),
            "grid" => text(&a.grid, &b.grid),
            // Up the bands: 160m first.
            "band" => num(wavelength(&b.band), wavelength(&a.band)),
            "mode" => text(&a.mode, &b.mode),
            "sent" => num(report(&a.sent).map(|v| v as f64), report(&b.sent).map(|v| v as f64)),
            "rcvd" => num(report(&a.rcvd).map(|v| v as f64), report(&b.rcvd).map(|v| v as f64)),
            "dist" => num(a.km, b.km),
            _ => b.date.partial_cmp(&a.date),
        }
    };
    let missing = |e: &&LogEntry| -> bool {
        match key {
            "country" => e.entity.is_none(),
            "grid" => e.grid.is_empty(),
            "band" => wavelength(&e.band).is_none(),
            "sent" => report(&e.sent).is_none(),
            "rcvd" => report(&e.rcvd).is_none(),
            "dist" => e.km.is_none(),
            "call" => e.call.is_empty(),
            "mode" => e.mode.is_empty(),
            _ => false,
        }
    };
    // Newest first underneath, so equal values stay in time order.
    list.sort_by(|a, b| b.date.partial_cmp(&a.date).unwrap_or(Ordering::Equal));
    list.sort_by(|a, b| match (missing(a), missing(b)) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => {
            let o = cmp(a, b).unwrap_or(Ordering::Equal);
            if desc { o.reverse() } else { o }
        }
    });
}

/// `/api/log?scope=&q=&sort=`: `scope` as the page sent it ("today" if missing or unknown),
/// `sort` as for `sort_entries`.
pub fn log_json(stats: &LogStats, scope: &str, search: &str, sort: &str, session: &SessionInfo, now: f64) -> Value {
    log_json_with_evidence(stats, scope, search, sort, session, now, None)
}

pub fn log_json_with_evidence(
    stats: &LogStats,
    scope: &str,
    search: &str,
    sort: &str,
    session: &SessionInfo,
    now: f64,
    evidence: Option<&GoalLog>,
) -> Value {
    let confirmations: HashMap<_, _> = evidence.filter(|log| log.has_confirmations).into_iter()
        .flat_map(|log| &log.entries)
        .map(|fact| {
            ((fact.call.as_str(), fact.band.as_str(), fact.mode.name(), fact.utc, fact.minute_precision), fact.confirmed)
        })
        .collect();
    let s = LogScope::parse(scope).unwrap_or_default();
    let mut list = log_entries(stats, s, search, session, now);
    sort_entries(&mut list, sort);
    let entries: Vec<Value> = list
        .iter()
        .take(2000)
        .map(|e| {
            let confirmed = evidence.zip(e.evidence.as_ref()).and_then(|(log, key)| {
                if key.station_call != log.station_call || key.station_grid != log.station_grid {
                    return None;
                }
                confirmations.get(&(e.call.as_str(), e.band.as_str(), e.mode.as_str(), key.utc, key.minute_precision)).copied()
            });
            json!({
                "time": util::utc_date_time(e.date), "call": e.call, "confirmed": confirmed,
                "country": e.entity.as_ref().map(|x| x.name.as_str()).unwrap_or(""), "grid": e.grid,
                "band": e.band, "mode": e.mode, "sent": e.sent, "rcvd": e.rcvd,
                "dist": e.km.map(distance_text).unwrap_or_default(),
            })
        })
        .collect();
    json!({ "scope": s.raw(), "count": list.len(), "entries": entries })
}

fn counts(c: &[Count]) -> Value {
    Value::Array(c.iter().map(|x| json!({ "label": x.label, "count": x.count })).collect())
}

/// `/api/stats`.
pub fn stats_json(st: &LogStats, session: &SessionInfo, now: f64) -> Value {
    let up = ((now - session.session_start) / 60.0) as i64;
    let tiles = json!([
        { "title": "Total QSOs", "value": st.total.to_string(), "detail": "in your logs" },
        { "title": "Today", "value": st.today.to_string(), "detail": "UTC" },
        { "title": "Last 7 days", "value": st.last7.to_string(), "detail": "QSOs" },
        { "title": "Countries", "value": st.entities.to_string(), "detail": "DXCC entities" },
        { "title": "Continents", "value": format!("{} of 6", st.continents.len()),
          "detail": st.continents.iter().take(3).map(|c| c.label.as_str()).collect::<Vec<_>>().join(", ") },
        { "title": "Grids", "value": st.grids.to_string(), "detail": "4-character squares" },
        { "title": "Best DX", "value": st.best.as_ref().and_then(|b| b.km).map(distance_text).unwrap_or_else(|| "—".into()),
          "detail": st.best.as_ref().map(|b| format!("{} · {}", b.call, b.entity.as_ref().map(|e| e.name.as_str()).unwrap_or(&b.grid))).unwrap_or_default() },
    ]);
    let answered = if session.answers_sent == 0 {
        "—".to_string()
    } else {
        format!(
            "{}, {}% logged",
            session.answers_sent,
            (session.hunt_qsos as f64 / session.answers_sent as f64 * 100.0).round() as i64
        )
    };
    let session_rows = json!([
        ["Started", util::short_time(session.session_start)],
        ["Running for", if up >= 60 { format!("{} hr {} min", up / 60, up % 60) } else { format!("{up} min") }],
        ["QSOs logged", format!("{}  ({} calling CQ, {} answering, {} by hand)", session.qsos.len(), session.run_qsos, session.hunt_qsos, session.manual_qsos)],
        ["Last hour", format!("{} QSOs", session.last_hour_qsos)],
        ["Stations answered", answered],
    ]);
    json!({
        "total": st.total, "tiles": tiles,
        "perDay": st.per_day.iter().map(|d| json!({ "day": util::utc_day(d.day), "count": d.count })).collect::<Vec<_>>(),
        "byBand": counts(&st.by_band), "continents": counts(&st.continents), "byHour": counts(&st.by_hour),
        "topCountries": counts(&st.top_countries), "session": session_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn cty() -> CountryFile {
        CountryFile::open(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/cty.dat")])
    }

    const ADIF: &str = "QSO Studio log\n<adif_ver:5>3.1.4 <programid:10>QSO Studio <eoh>\n\
<call:5>K1ABC <qso_date:8>20240501 <time_on:6>134500 <band:3>20M <mode:4>MFSK <submode:3>FT4 <gridsquare:4>fn42 <my_gridsquare:4>FN31 <rst_sent:3>-10 <rst_rcvd:3>-12 <eor>\n\
<call:6>JA1XYZ <qso_date:8>20240501 <time_on:4>0915 <band:3>20m <mode:3>FT8 <gridsquare:4>PM95 <my_gridsquare:4>FN31 <eor>\n\
<call:6>VE3XYZ <qso_date:8>20240430 <time_on:6>235959 <band:3>40m <mode:3>FT8 <gridsquare:4>FN03 <eor>\n\
<call:6>DL1ABC <qso_date:8>20240425 <time_on:8>12:34:56 <band:5>2190m <mode:3>FT8 <eor>\n\
<call:5>K1ABC <qso_date:8>20240501 <time_on:6>134530 <band:3>20m <mode:3>FT8 <eor>\n\
<call:5>W9XYZ <qso_date:8>2024051 <time_on:6>120000 <band:3>20m <eor>\n\
<call:5>W9XYZ <qso_date:8>20240231 <time_on:6>996000 <band:3>17m <eor>\n";

    // 2024-05-01 18:00 UTC
    const NOW: f64 = 1_714_586_400.0;

    #[test]
    fn log_recognizes_ft2_adif_submode() {
        let adif = b"<adif_ver:5>3.1.7 <eoh> <call:5>K1ABC <qso_date:8>20240501 \
            <time_on:6>134500 <band:3>20m <mode:4>MFSK <submode:3>FT2 <eor>";
        let stats = LogStats::from_adif(adif, &cty(), NOW);
        assert_eq!(stats.total, 1);
        assert_eq!(stats.entries[0].mode, "FT2");
    }

    #[test]
    fn stats_on_a_small_log() {
        let st = LogStats::from_adif(ADIF.as_bytes(), &cty(), NOW);
        // The second K1ABC (same call, band, two minutes) is a duplicate; the bad date is skipped.
        assert_eq!(st.total, 5);
        assert_eq!(st.entries[0].call, "K1ABC");
        assert_eq!(st.entries[0].mode, "FT4");
        assert_eq!(st.entries[0].band, "20m");
        assert_eq!(st.entries[0].grid, "FN42");
        assert_eq!(st.entries[0].id(), "K1ABC|20m|1714571100");
        // Feb 31 runs into March (as Calendar did); "996000" becomes midnight.
        let feb = st.entries.iter().find(|e| e.band == "17m").unwrap();
        assert_eq!(util::utc_date_time(feb.date), "2024-03-02 00:00");
        // "12:34:56" -> 123456
        let dl = st.entries.iter().find(|e| e.call == "DL1ABC").unwrap();
        assert_eq!(util::utc_date_time(dl.date), "2024-04-25 12:34");
        assert_eq!(st.today, 2);
        assert_eq!(st.last7, 4);
        assert_eq!(st.entities, 4);
        assert_eq!(st.grids, 3);
        assert_eq!(st.best.as_ref().unwrap().call, "JA1XYZ");
        assert_eq!(st.continents[0], Count { label: "North America".into(), count: 3 });
        assert_eq!(st.by_band.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["40m", "20m", "17m", "2190m"]);
        assert_eq!(st.by_hour[13].count, 1);
        assert_eq!(st.by_hour[0].count, 1);
        assert_eq!(st.by_hour.len(), 24);
        assert_eq!(st.per_day.len(), 30);
        assert_eq!(st.per_day.last().unwrap().count, 2);
        assert_eq!(util::utc_day(st.per_day.last().unwrap().day), "2024-05-01");
        assert_eq!(st.top_countries[0].label, "United States");

        let session = SessionInfo {
            session_start: NOW - 5.0 * 3600.0,
            qsos: vec![("K1ABC".into(), 1_714_571_100.0 + 30.0)],
            hunt_qsos: 1,
            answers_sent: 3,
            ..Default::default()
        };
        assert_eq!(log_entries(&st, LogScope::Today, "", &session, NOW).len(), 2);
        assert_eq!(log_entries(&st, LogScope::Session, "", &session, NOW).len(), 1);
        assert_eq!(log_entries(&st, LogScope::All, "japan", &session, NOW).len(), 1);
        assert_eq!(log_entries(&st, LogScope::All, "40M", &session, NOW).len(), 1);
        // A grid matches in any case, six characters included, whatever case the entry kept.
        let mut six = LogStats::from_adif(b"<call:6>KD0TST <qso_date:8>20240501 <time_on:4>1345 <band:3>20m <mode:3>FT8 <gridsquare:6>DM79lv <eor>", &cty(), NOW);
        Arc::make_mut(&mut six.entries[0]).grid = "DM79lv".into();
        assert_eq!(log_entries(&six, LogScope::All, "dm79LV", &session, NOW).len(), 1);
        assert_eq!(log_entries(&six, LogScope::All, "DM79LV", &session, NOW).len(), 1);

        // Sorted by a column: up the bands, by call, farthest first (no distance last).
        let col = |sort: &str, k: &str| -> Vec<String> {
            let j = log_json(&st, "all", "", sort, &session, NOW);
            j["entries"].as_array().unwrap().iter().map(|e| e[k].as_str().unwrap().to_string()).collect()
        };
        assert_eq!(col("band", "band"), ["2190m", "40m", "20m", "20m", "17m"]);
        assert_eq!(col("-band", "band"), ["17m", "20m", "20m", "40m", "2190m"]);
        let calls = col("call", "call");
        let mut sorted = calls.clone();
        sorted.sort();
        assert_eq!(calls, sorted);
        assert_eq!(col("-call", "call"), sorted.iter().rev().cloned().collect::<Vec<_>>());
        assert_eq!(col("-dist", "call")[0], "JA1XYZ");
        let dist = col("dist", "dist");
        assert!(dist.iter().skip_while(|d| !d.is_empty()).all(|d| d.is_empty()), "no distance goes last: {dist:?}");
        assert_eq!(col("", "time"), col("-time", "time"));
        assert_eq!(col("-bogus", "time"), col("-time", "time"), "an unknown column is newest first, with or without -");

        let j = log_json(&st, "bogus", "", "", &session, NOW);
        assert_eq!(j["scope"], "today");
        assert_eq!(j["count"], 2);
        assert_eq!(j["entries"][0]["time"], "2024-05-01 13:45");
        assert_eq!(j["entries"][0]["country"], "United States");
        assert!(j["entries"][0]["dist"].as_str().unwrap().ends_with(" mi"));

        let s = stats_json(&st, &session, NOW);
        assert_eq!(s["total"], 5);
        assert_eq!(s["tiles"][4]["value"], "3 of 6");
        assert_eq!(s["session"][1][1], "5 hr 0 min");
        assert_eq!(s["session"][2][1], "1  (0 calling CQ, 1 answering, 0 by hand)");
        assert_eq!(s["session"][4][1], "3, 33% logged");
        assert_eq!(s["perDay"][29]["day"], "2024-05-01");
        assert_eq!(s["byHour"][0]["label"], "00");
    }

    #[test]
    fn short_log_shows_a_week() {
        let st = LogStats::new(Vec::new(), NOW);
        assert_eq!(st.per_day.len(), 7);
        assert!(st.best.is_none());
    }

    fn qso(call: &str, time: &str, extra: &str) -> String {
        format!("<call:{}>{call} <qso_date:8>20240501 <time_on:6>{time} <band:3>20m <mode:3>FT8 {extra}<eor>\n", call.len())
    }

    #[test]
    fn duplicates_use_a_sliding_window_not_buckets() {
        // 120 s apart across a 2-minute boundary: one QSO.
        let log = qso("K1ABC", "120159", "") + &qso("K1ABC", "120201", "");
        assert_eq!(LogStats::from_adif(log.as_bytes(), &cty(), NOW).total, 1);
        // 3 minutes apart: two QSOs.
        let log = qso("K1ABC", "120000", "") + &qso("K1ABC", "120300", "");
        assert_eq!(LogStats::from_adif(log.as_bytes(), &cty(), NOW).total, 2);
        // 121 s apart: two QSOs.
        let log = qso("K1ABC", "120000", "") + &qso("K1ABC", "120201", "");
        assert_eq!(LogStats::from_adif(log.as_bytes(), &cty(), NOW).total, 2);
    }

    #[test]
    fn index_append_dedupes_across_bucket_edges() {
        let entry = |t: &str| {
            let adif = qso("K1ABC", t, "");
            Arc::new(LogEntry::from_record(&adif::parse(adif.as_bytes())[0], &cty()).unwrap())
        };
        let mut index = LogStatsIndex::default();
        assert_eq!(index.append(1, entry("120159")), Some(true));
        assert_eq!(index.append(1, entry("120201")), Some(false));
        assert_eq!(index.append(1, entry("120500")), Some(true));
        // An earlier source landing on a kept later-source entry needs a rebuild.
        assert_eq!(index.append(0, entry("120210")), None);
        assert_eq!(index.snapshot(NOW).total, 2);
    }

    #[test]
    fn future_qsos_and_bad_grids_are_not_counted() {
        let log = qso("K1ABC", "120000", "<gridsquare:4>fn42 ")
            + &qso("W1AAA", "120100", "<gridsquare:4>FN42 ")
            + &qso("W2BBB", "120200", "<gridsquare:4>ZZ99 ")
            + &qso("W3CCC", "120300", "<gridsquare:4>1234 ")
            + "<call:5>W4DDD <qso_date:8>20240502 <time_on:6>120000 <band:3>20m <mode:3>FT8 <eor>\n";
        let st = LogStats::from_adif(log.as_bytes(), &cty(), NOW);
        assert_eq!(st.total, 5);
        assert_eq!(st.today, 4);
        assert_eq!(st.last7, 4);
        assert_eq!(st.grids, 1);
    }
}

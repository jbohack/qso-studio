//! Who hears you, from PSK Reporter (`PskReporter`, `PskSummary`, and `PSK_WINDOWS`,
//! `psk_summary`, `compare_text` and `ago`, free functions taking the station's data), and the web
//! page's PSK JSON.

use crate::country::CountryFile;
use crate::propagation::Status;
use crate::stats::{band_order, continent_name, Count};
use crate::util::{self, distance_text, http_get, num, parse_xml, HttpError, XmlEvent};
use qso_common::{Bands, Calls, Coord, FtxMode, Geo, Locator, Maidenhead};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

// MARK: - Data

/// One reception report: a station that decoded you.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    /// "RECEIVER|time|frequency"
    pub id: String,
    pub receiver: String,
    pub grid: String,
    pub band: String,
    pub mode: String,
    pub snr: Option<i32>,
    pub time: f64,
    pub country: String,
    pub region: String,
    pub continent: String,
    pub coordinate: Option<Coord>,
    pub km: Option<f64>,
    pub bearing: Option<f64>,
}

/// Your call and grid, and whether you've transmitted in the last hour (from the Station).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PskContext {
    pub call: String,
    pub grid: String,
    pub active: bool,
    pub background_paused: bool,
}

/// What PskReporter knows, at one moment.
#[derive(Debug, Clone, Default)]
pub struct PskSnapshot {
    /// newest first
    pub spots: Arc<Vec<Spot>>,
    pub last_fetch: Option<f64>,
    pub loading: bool,
    pub error: Option<String>,
}

pub type Fetcher = Arc<dyn Fn(&str) -> Result<Vec<u8>, HttpError> + Send + Sync>;

struct State {
    snap: PskSnapshot,
    for_call: String,
    last_attempt: f64,
    last_success: Option<f64>,
    viewed_at: f64,
}

/// Who hears you: reception reports of your call from PSK Reporter (pskreporter.info), uploaded
/// there by WSJT-X, JTDX, skimmers and the like. The query sends only your call sign.
/// PSK Reporter asks for no more than one query every five minutes, and only when someone will
/// look at the answer: so it's asked while you've transmitted in the last hour, or while the page
/// is open on the computer or a phone. After the first answer (the last 6 hours), each query asks
/// only for what's new, and the reports are kept for 24 hours.
pub struct PskReporter {
    cty: Arc<CountryFile>,
    state: Mutex<State>,
    context: Mutex<Arc<dyn Fn() -> PskContext + Send + Sync>>,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    fetcher: Fetcher,
    version: AtomicU64,
    started: AtomicBool,
}

pub const INTERVAL: f64 = 300.0;
/// After PSK Reporter says it is busy or limiting us, wait this long (in addition to INTERVAL)
/// before asking again, so retries don't keep us throttled.
const BUSY_BACKOFF: f64 = 600.0;
pub const KEEP: f64 = 24.0 * 3600.0;
const FIRST_WINDOW: i64 = 6 * 3600;
const QUERY_URL: &str = "https://retrieve.pskreporter.info/query";

impl PskReporter {
    pub fn new(cty: Arc<CountryFile>) -> PskReporter {
        Self::with_fetcher(cty, Arc::new(|url: &str| http_get(url, Duration::from_secs(45))))
    }

    /// With another way of fetching a URL (tests).
    pub fn with_fetcher(cty: Arc<CountryFile>, fetcher: Fetcher) -> PskReporter {
        PskReporter {
            cty,
            state: Mutex::new(State {
                snap: PskSnapshot::default(),
                for_call: String::new(),
                last_attempt: f64::NEG_INFINITY,
                last_success: None,
                viewed_at: f64::NEG_INFINITY,
            }),
            context: Mutex::new(Arc::new(PskContext::default)),
            on_change: Mutex::new(None),
            fetcher,
            version: AtomicU64::new(0),
            started: AtomicBool::new(false),
        }
    }

    /// Your call and grid, and whether you've transmitted in the last hour (set by Station).
    /// Called from PskReporter's own threads, never while it holds a lock.
    pub fn set_context(&self, f: Arc<dyn Fn() -> PskContext + Send + Sync>) {
        *self.context.lock().unwrap() = f;
    }

    /// Called (on a background thread, no lock held) after anything changed.
    pub fn set_on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap() = Some(f);
    }

    pub fn snapshot(&self) -> PskSnapshot {
        self.state.lock().unwrap().snap.clone()
    }

    /// Cached reports for the current sender context, without starting a fetch.
    pub fn snapshot_for(&self, call: &str) -> PskSnapshot {
        let st = self.state.lock().unwrap();
        if !call.is_empty() && st.for_call.eq_ignore_ascii_case(call) {
            st.snap.clone()
        } else {
            PskSnapshot::default()
        }
    }

    /// Bumped on every change.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// When the reports were last fetched.
    pub fn last_fetch(&self) -> Option<f64> {
        self.state.lock().unwrap().snap.last_fetch
    }

    /// The earliest the next query may go.
    pub fn next_fetch(&self) -> f64 {
        self.state.lock().unwrap().last_attempt + INTERVAL
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        let f = self.on_change.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    /// Checks every 20 seconds whether to ask. Safe to call more than once.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<PskReporter> = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("psk-reporter".into())
            .spawn(move || loop {
                match weak.upgrade() {
                    Some(p) => p.tick(),
                    None => return,
                }
                std::thread::sleep(Duration::from_secs(20));
            })
            .ok();
    }

    /// A page showing the reports is open: keep them fresh for the next 10 minutes. Returns at
    /// once: the check runs on a thread of its own (it asks the Station for the context).
    pub fn viewed(self: &Arc<Self>) {
        self.state.lock().unwrap().viewed_at = qso_common::now();
        let this = Arc::clone(self);
        std::thread::Builder::new().name("psk-viewed".into()).spawn(move || this.tick()).ok();
    }

    /// Asks PSK Reporter if it's time to (and someone will look): see `start`.
    pub fn tick(self: &Arc<Self>) {
        self.check_for_refresh(false);
    }

    /// An operator-requested refresh uses the same service rate limit without extending the view lease.
    pub fn refresh(self: &Arc<Self>) {
        self.check_for_refresh(true);
    }

    fn check_for_refresh(self: &Arc<Self>, manual: bool) {
        let ctx = (self.context.lock().unwrap().clone())();
        let call = ctx.call.to_uppercase();
        let now = qso_common::now();
        let mut reset = false;
        let window;
        {
            let mut st = self.state.lock().unwrap();
            if call.is_empty() || st.snap.loading {
                return;
            }
            if call != st.for_call {
                st.snap = PskSnapshot::default();
                st.last_success = None;
                st.for_call = call.clone();
                reset = true;
            }
            let background_due = !ctx.background_paused && (ctx.active || now - st.viewed_at < 600.0);
            if now < st.last_attempt + INTERVAL || !(manual || background_due) {
                drop(st);
                if reset {
                    self.changed();
                }
                return;
            }
            st.snap.loading = true;
            st.last_attempt = now;
            // What's new since the last answer, with 10 minutes' overlap (receivers upload late).
            window = st.last_success.map(|t| FIRST_WINDOW.min((now - t) as i64 + 600)).unwrap_or(FIRST_WINDOW);
        }
        self.changed();
        let this = Arc::clone(self);
        let grid = ctx.grid;
        let spawned = std::thread::Builder::new()
            .name("psk-fetch".into())
            .spawn(move || this.fetch(&call, &grid, window));
        if spawned.is_err() {
            self.state.lock().unwrap().snap.loading = false;
            self.changed();
        }
    }

    fn fetch(&self, call: &str, grid: &str, window: i64) {
        let url = query_url(call, window);
        let home = Maidenhead::coordinate(grid);
        let result = (self.fetcher)(&url).and_then(|data| {
            parse_reports(&data, home, &self.cty).map_err(|e| HttpError::Transport(format!("parse: {e}")))
        });
        {
            let mut st = self.state.lock().unwrap();
            st.snap.loading = false;
            match result {
                Ok(new) => {
                    if call == st.for_call {
                        // (else the call changed meanwhile)
                        let now = qso_common::now();
                        st.snap.spots = Arc::new(merge(&st.snap.spots, new, now));
                        st.last_success = Some(now);
                        st.snap.last_fetch = Some(now);
                        st.snap.error = None;
                    }
                }
                Err(HttpError::Status(429 | 503)) => {
                    st.snap.error = Some("PSK Reporter is busy".into());
                    st.last_attempt = qso_common::now() + BUSY_BACKOFF;
                }
                Err(_) => {
                    st.snap.error = Some("Couldn't reach PSK Reporter".into());
                }
            }
        }
        self.changed();
    }
}

/// The query: your call, how far back (seconds), reception reports only, no active-monitor list.
pub fn query_url(call: &str, window: i64) -> String {
    let enc: String = call
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("{QUERY_URL}?senderCallsign={enc}&flowStartSeconds=-{window}&rronly=1&noactive=1")
}

/// New reports over old (same id), only the last 24 hours, newest first.
pub fn merge(old: &[Spot], new: Vec<Spot>, now: f64) -> Vec<Spot> {
    let cutoff = now - KEEP;
    let mut by_id: HashMap<String, Spot> = HashMap::new();
    for s in old {
        by_id.entry(s.id.clone()).or_insert_with(|| s.clone());
    }
    for s in new {
        by_id.insert(s.id.clone(), s);
    }
    let mut v: Vec<Spot> = by_id.into_values().filter(|s| s.time > cutoff).collect();
    v.sort_by(|a, b| b.time.total_cmp(&a.time).then_with(|| a.id.cmp(&b.id)));
    v
}

/// PSK Reporter's answer: a `<receptionReport .../>` per report, its data in attributes.
/// `home` is your grid's center, for distances and bearings.
pub fn parse_reports(data: &[u8], home: Option<Coord>, cty: &CountryFile) -> Result<Vec<Spot>, String> {
    let mut reports: Vec<HashMap<String, String>> = Vec::new();
    parse_xml(data, |ev| {
        if let XmlEvent::Start("receptionReport", a) = ev {
            reports.push(a.clone());
        }
    })?;
    Ok(reports.iter().filter_map(|a| spot(a, home, cty)).collect())
}

fn spot(a: &HashMap<String, String>, home: Option<Coord>, cty: &CountryFile) -> Option<Spot> {
    let rx = a.get("receiverCallsign")?.to_uppercase();
    if rx.is_empty() {
        return None;
    }
    let t: f64 = a.get("flowStartSeconds")?.parse().ok()?;
    // "inf" and "NaN" parse as numbers; a report from the far future is as wrong.
    if !t.is_finite() || t <= 0.0 || t > qso_common::now() + 3600.0 {
        return None;
    }
    let hz: u64 = a.get("frequency").and_then(|f| f.parse().ok()).unwrap_or(0);
    let grid = util::prefix(a.get("receiverLocator").map(String::as_str).unwrap_or(""), 6).to_string();
    let at = if Locator::is_grid(&grid) { Geo::place(&rx, &grid) } else { None };
    let ent = cty.entity(&rx);
    let country = a.get("receiverDXCC").filter(|s| !s.is_empty()).cloned().or_else(|| ent.as_ref().map(|e| e.name.clone()));
    let (km, bearing) = match (home, at) {
        (Some(h), Some(p)) => (Some(Geo::distance_km(h, p)), Some(Geo::bearing(h, p))),
        _ => (None, None),
    };
    Some(Spot {
        id: format!("{}|{}|{}", rx, t as i64, hz),
        grid,
        band: if hz > 0 { Bands::name(hz) } else { String::new() },
        mode: a.get("mode").cloned().unwrap_or_default(),
        snr: a.get("sNR").and_then(|s| s.parse().ok()),
        time: t,
        country: country.unwrap_or_default(),
        region: a.get("receiverRegion").cloned().unwrap_or_default(),
        continent: ent.map(|e| e.continent).unwrap_or_default(),
        coordinate: at,
        km,
        bearing,
        receiver: rx,
    })
}

// MARK: - What the reports say

#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub call: String,
    pub they_hear_me: i32,
    pub i_hear_them: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PskSummary {
    pub status: Status,
    pub headline: String,
    pub detail: String,
    pub spots: usize,
    /// one per receiver: its latest report, newest first
    pub latest: Vec<Spot>,
    pub countries: usize,
    pub farthest: Option<Spot>,
    pub median_snr: Option<i32>,
    pub best_snr: Option<i32>,
    /// receivers per band (every band)
    pub by_band: Vec<Count>,
    pub by_continent: Vec<Count>,
    /// stations that hear you and that you hear
    pub pairs: Vec<Pair>,
    /// their SNR of you minus yours of them
    pub mean_diff: Option<f64>,
    pub compare_text: String,
}

impl Default for PskSummary {
    fn default() -> Self {
        PskSummary {
            status: Status::Warning,
            headline: String::new(),
            detail: String::new(),
            spots: 0,
            latest: Vec::new(),
            countries: 0,
            farthest: None,
            median_snr: None,
            best_snr: None,
            by_band: Vec::new(),
            by_continent: Vec::new(),
            pairs: Vec::new(),
            mean_diff: None,
            compare_text: String::new(),
        }
    }
}

/// One of the station's own decodes (Band Activity's rows), for the both-ways comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnDecode {
    pub call: String,
    pub band: String,
    pub snr: Option<i32>,
    /// The period it was decoded in (`FtxMode::slot`).
    pub slot: i64,
    pub mode: FtxMode,
    /// One of our own transmissions (not counted).
    pub mine: bool,
}

/// What the summary needs from the Station.
#[derive(Debug, Clone, Copy)]
pub struct PskStation<'a> {
    pub my_call: &'a str,
    /// The band it's on.
    pub band: &'a str,
    pub rows: &'a [OwnDecode],
    /// When it last keyed the radio for a transmission (not Tune).
    pub last_tx_at: Option<f64>,
}

pub const PSK_WINDOWS: [(f64, &str); 4] = [(900.0, "15 min"), (3600.0, "1 hr"), (6.0 * 3600.0, "6 hr"), (24.0 * 3600.0, "24 hr")];

/// Whether the station transmitted in the last hour.
pub fn transmitted_lately(last_tx_at: Option<f64>, now: f64) -> bool {
    last_tx_at.is_some_and(|t| now - t < 3600.0)
}

/// The farthest spot with a distance; the last of equal maxima.
fn farthest<'a>(it: impl Iterator<Item = &'a Spot>) -> Option<&'a Spot> {
    let mut best: Option<&Spot> = None;
    for s in it.filter(|s| s.km.is_some()) {
        let better = match best {
            Some(b) => s.km >= b.km,
            None => true,
        };
        if better {
            best = Some(s);
        }
    }
    best
}

pub fn psk_summary(psk: &PskSnapshot, st: &PskStation, window: f64, all_bands: bool, now: f64) -> PskSummary {
    let mut s = PskSummary::default();
    let in_window: Vec<&Spot> = psk.spots.iter().filter(|x| now - x.time <= window).collect();
    let shown: Vec<&Spot> = if all_bands { in_window.clone() } else { in_window.iter().copied().filter(|x| x.band == st.band).collect() };
    s.spots = shown.len();
    let mut seen = HashSet::new();
    s.latest = shown.iter().filter(|x| seen.insert(x.receiver.clone())).map(|x| (*x).clone()).collect(); // spots are newest first
    s.countries = s.latest.iter().map(|x| x.country.as_str()).filter(|c| !c.is_empty()).collect::<HashSet<_>>().len();
    s.farthest = farthest(s.latest.iter()).cloned();
    let mut snrs: Vec<i32> = shown.iter().filter_map(|x| x.snr).collect();
    snrs.sort();
    s.median_snr = snrs.get(snrs.len() / 2).copied();
    s.best_snr = snrs.last().copied();

    // Receivers per band, from every band (the band filter shows one of them).
    let mut per_band: HashMap<&str, HashSet<&str>> = HashMap::new();
    for x in &in_window {
        per_band.entry(x.band.as_str()).or_default().insert(x.receiver.as_str());
    }
    let mut by_band: Vec<Count> = per_band.into_iter().map(|(b, r)| Count { label: b.to_string(), count: r.len() }).collect();
    by_band.sort_by(|a, b| band_order(&a.label).cmp(&band_order(&b.label)).then_with(|| a.label.cmp(&b.label)));
    s.by_band = by_band;
    let mut per_cont: HashMap<String, usize> = HashMap::new();
    for x in s.latest.iter().filter(|x| !x.continent.is_empty()) {
        *per_cont.entry(x.continent.clone()).or_default() += 1;
    }
    let mut by_cont: Vec<Count> = per_cont.into_iter().map(|(c, n)| Count { label: continent_name(&c), count: n }).collect();
    by_cont.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    s.by_continent = by_cont;

    // Both ways: stations that report you and that you decoded, on the same band, in the window.
    let mut mine: HashMap<String, Vec<i32>> = HashMap::new();
    for r in st.rows.iter().filter(|r| !r.mine && !r.call.is_empty()) {
        let Some(snr) = r.snr else { continue };
        if now - r.slot as f64 * r.mode.period() > window || !(all_bands || r.band == st.band) {
            continue;
        }
        mine.entry(format!("{}|{}", Calls::clean(&r.call), r.band)).or_default().push(snr);
    }
    let mut theirs: HashMap<String, Vec<i32>> = HashMap::new();
    for x in &shown {
        if let Some(snr) = x.snr {
            theirs.entry(format!("{}|{}", Calls::clean(&x.receiver), x.band)).or_default().push(snr);
        }
    }
    fn median(a: &[i32]) -> i32 {
        let mut b = a.to_vec();
        b.sort();
        b[b.len() / 2]
    }
    let mut pairs: Vec<(String, Pair)> = theirs
        .iter()
        .filter_map(|(key, t)| {
            let m = mine.get(key)?;
            let call = key.split('|').next().unwrap_or("").to_string();
            Some((key.clone(), Pair { call, they_hear_me: median(t), i_hear_them: median(m) }))
        })
        .collect();
    pairs.sort_by(|a, b| a.1.call.cmp(&b.1.call).then_with(|| a.0.cmp(&b.0)));
    s.pairs = pairs.into_iter().map(|(_, p)| p).collect();
    if !s.pairs.is_empty() {
        let d: Vec<f64> = s.pairs.iter().map(|p| (p.they_hear_me - p.i_hear_them) as f64).collect();
        s.mean_diff = Some(d.iter().sum::<f64>() / d.len() as f64);
    }
    s.compare_text = compare_text(s.mean_diff, s.pairs.len());

    // The headline: are you getting out right now?
    let recent: Vec<&Spot> = shown.iter().copied().filter(|x| now - x.time <= 900.0).collect();
    let recent_rx = recent.iter().map(|x| x.receiver.as_str()).collect::<HashSet<_>>().len();
    let where_ = if all_bands { String::new() } else { format!(" on {}", st.band) };
    let lately = transmitted_lately(st.last_tx_at, now);
    if st.my_call.is_empty() {
        s.status = Status::Warning;
        s.headline = "Set your call sign".into();
        s.detail = "PSK Reporter is searched for your call.".into();
    } else if psk.last_fetch.is_none() {
        s.status = Status::Warning;
        s.headline = if psk.loading { "Asking PSK Reporter…" } else { "Not checked yet" }.into();
        s.detail = psk.error.clone().unwrap_or_else(|| "It's checked while you transmit, and while this page is open.".into());
    } else if recent_rx > 0 {
        s.status = Status::Good;
        s.headline = format!("Heard by {} station{} in the last 15 min{}", recent_rx, util::plural(recent_rx), where_);
        let far = farthest(recent.iter().copied());
        s.detail = [
            far.map(|f| format!("Farthest {}: {}, {}", distance_text(f.km.unwrap_or(0.0)), f.receiver, f.country)),
            s.median_snr.map(|m| format!("median {m} dB")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    } else if let Some(last) = s.latest.first() {
        s.status = if lately { Status::Serious } else { Status::Warning };
        s.headline = format!("No reports in the last 15 min{where_}");
        s.detail = format!("Last heard {} by {} ({}).", ago(last.time, now), last.receiver, last.country)
            + if lately { " Reports usually show within 5–10 minutes of a transmission." } else { " You haven't transmitted lately." };
    } else {
        s.status = if lately { Status::Serious } else { Status::Warning };
        let label = PSK_WINDOWS.iter().find(|w| w.0 == window).map(|w| w.1).unwrap_or("while");
        s.headline = format!("No reports{where_} in the last {label}");
        s.detail = if lately {
            "Receivers upload every few minutes: give it 10 minutes after you start. Still nothing? Check the power output, SWR and Tx audio."
        } else {
            "You haven't transmitted lately."
        }
        .into();
    }
    s
}

pub fn compare_text(diff: Option<f64>, count: usize) -> String {
    let Some(d) = diff else {
        return "None of the stations that report you were decoded here in this time, so there's nothing to compare yet.".into();
    };
    let n = d.abs().round() as i64;
    let base = if count < 3 { format!("Only {count} station{} to compare so far. ", util::plural(count)) } else { String::new() };
    if d >= 3.0 {
        return base + &format!("They hear you about {n} dB better than you hear them: you're getting out well.");
    }
    if d > -3.0 {
        return base + "About even: they hear you about as well as you hear them.";
    }
    base + &format!("They hear you about {n} dB weaker than you hear them. Normal when they run more power or bigger antennas; ")
        + "if it's large everywhere, check your power output, SWR and Tx audio."
}

/// "just now", "12 min ago", "2 hr 5 min ago".
pub fn ago(t: f64, now: f64) -> String {
    let m = ((now - t) / 60.0) as i64;
    if m < 1 {
        "just now".into()
    } else if m < 60 {
        format!("{m} min ago")
    } else {
        format!("{} hr {} min ago", m / 60, m % 60)
    }
}

// MARK: - The web page's JSON

/// `/api/psk?window=&all=`: the PSK Reporter page. `window` is the page's (seconds; pass 3600 if
/// it sent none or garbage), `home` the station's grid's center, `shown_call` its call as shown
/// (private mode hides it). Marks the reports as viewed, so they're kept fresh while the page is
/// open.
pub fn psk_json(psk: &Arc<PskReporter>, st: &PskStation, window: f64, all_bands: bool, home: Option<Coord>, shown_call: &str) -> Value {
    psk.viewed();
    psk_json_from(&psk.snapshot(), st, window, all_bands, home, shown_call, qso_common::now())
}

/// `/api/psk` from a snapshot, at `now`.
pub fn psk_json_from(psk: &PskSnapshot, st: &PskStation, window: f64, all_bands: bool, home: Option<Coord>, shown_call: &str, now: f64) -> Value {
    let w = if PSK_WINDOWS.iter().any(|x| x.0 == window) { window } else { 3600.0 };
    let s = psk_summary(psk, st, w, all_bands, now);
    let rnd = |x: f64| num((x * 1000.0).round() / 1000.0);
    let tiles = json!([
        { "title": "Receivers", "value": s.latest.len().to_string(), "detail": "stations that decoded you" },
        { "title": "Countries", "value": s.countries.to_string(),
          "detail": s.by_continent.iter().take(3).map(|c| c.label.as_str()).collect::<Vec<_>>().join(", ") },
        { "title": "Farthest", "value": s.farthest.as_ref().and_then(|f| f.km).map(distance_text).unwrap_or_else(|| "—".into()),
          "detail": s.farthest.as_ref().map(|f| format!("{} · {}", f.receiver, f.country)).unwrap_or_default() },
        { "title": "Median SNR", "value": s.median_snr.map(|m| format!("{m} dB")).unwrap_or_else(|| "—".into()),
          "detail": s.best_snr.map(|b| format!("best {b} dB")).unwrap_or_default() },
        { "title": "Last report", "value": s.latest.first().map(|x| ago(x.time, now)).unwrap_or_else(|| "—".into()),
          "detail": s.latest.first().map(|x| x.receiver.as_str()).unwrap_or("") },
    ]);
    let mut pairs = s.pairs.clone();
    pairs.sort_by_key(|p| std::cmp::Reverse((p.they_hear_me - p.i_hear_them).abs()));
    let receivers: Vec<Value> = s
        .latest
        .iter()
        .take(800)
        .map(|x| {
            json!({
                "call": x.receiver, "country": x.country, "region": x.region, "grid": x.grid, "band": x.band, "mode": x.mode,
                "snr": x.snr, "ago": ago(x.time, now), "t": num(x.time),
                "km": x.km.map(num),
                "dist": x.km.map(|k| distance_text(k) + &x.bearing.map(|b| format!(" {}", Geo::compass(b))).unwrap_or_default()).unwrap_or_default(),
                "at": x.coordinate.map(|c| json!([rnd(c.lat), rnd(c.lon)])),
            })
        })
        .collect();
    json!({
        "status": s.status.name(), "headline": s.headline, "detail": s.detail,
        "updated": psk.last_fetch.map(util::short_time).unwrap_or_default(),
        "loading": psk.loading, "error": psk.error.clone().unwrap_or_default(),
        "band": st.band, "window": num(w), "allBands": all_bands,
        "windows": PSK_WINDOWS.iter().map(|(s, l)| json!({ "s": num(*s), "label": l })).collect::<Vec<_>>(),
        "tiles": tiles,
        "byBand": s.by_band.iter().map(|c| json!({ "label": c.label, "count": c.count })).collect::<Vec<_>>(),
        "byContinent": s.by_continent.iter().map(|c| json!({ "label": c.label, "count": c.count })).collect::<Vec<_>>(),
        "compareText": s.compare_text,
        "pairs": pairs.iter().take(12).map(|p| json!({ "call": p.call, "them": p.they_hear_me, "me": p.i_hear_them })).collect::<Vec<_>>(),
        "home": home.map(|h| json!({ "at": [rnd(h.lat), rnd(h.lon)], "call": shown_call })),
        "total": s.latest.len(),
        "receivers": receivers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn cty() -> Arc<CountryFile> {
        Arc::new(CountryFile::open(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/cty.dat")]))
    }

    const NOW: f64 = 1_765_000_000.0;

    fn fixture(now: f64) -> String {
        let t = |ago: f64| ((now - ago) as i64).to_string();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
<receptionReports>
<lastSequenceNumber value="123456789" />
<maxFlowStartSeconds value="{0}" />
<receptionReport receiverCallsign="DL1ABC" receiverLocator="JO62qm" senderCallsign="K1ABC" senderLocator="FN42" frequency="14075123" flowStartSeconds="{1}" mode="FT8" isSender="1" receiverDXCC="Fed. Rep. of Germany" receiverDXCCCode="DL" receiverRegion="Berlin" sNR="-12" />
<receptionReport receiverCallsign="DL1ABC" receiverLocator="JO62qm" senderCallsign="K1ABC" senderLocator="FN42" frequency="14075110" flowStartSeconds="{2}" mode="FT8" isSender="1" receiverDXCC="Fed. Rep. of Germany" receiverDXCCCode="DL" receiverRegion="Berlin" sNR="-18" />
<receptionReport receiverCallsign="w9xyz" receiverLocator="EN52" senderCallsign="K1ABC" senderLocator="FN42" frequency="14075300" flowStartSeconds="{3}" mode="FT8" isSender="1" receiverDXCC="United States" receiverDXCCCode="K" receiverRegion="Illinois" />
<receptionReport receiverCallsign="JA1XYZ" receiverLocator="PM95vq" senderCallsign="K1ABC" senderLocator="FN42" frequency="7075500" flowStartSeconds="{4}" mode="FT8" isSender="1" receiverDXCC="" receiverDXCCCode="JA" receiverRegion="" sNR="-20" />
<receptionReport receiverCallsign="VK2XYZ" receiverLocator="" senderCallsign="K1ABC" senderLocator="FN42" frequency="" flowStartSeconds="{5}" mode="FT4" isSender="1" receiverDXCC="Australia" receiverDXCCCode="VK" receiverRegion="New South Wales" sNR="+3" />
<receptionReport receiverCallsign="" receiverLocator="FN31" frequency="14075000" flowStartSeconds="{1}" sNR="-1" />
<receptionReport receiverCallsign="G4ABC" receiverLocator="IO91" frequency="14075000" flowStartSeconds="soon" sNR="-1" />
</receptionReports>"#,
            t(0.0),
            t(300.0),
            t(3000.0),
            t(600.0),
            t(1200.0),
            t(30.0 * 3600.0)
        )
    }

    #[test]
    fn parse() {
        let home = Maidenhead::coordinate("FN42");
        let s = parse_reports(fixture(NOW).as_bytes(), home, &cty()).unwrap();
        assert_eq!(s.len(), 5); // no receiver, or no time: skipped
        let dl = &s[0];
        assert_eq!(dl.receiver, "DL1ABC");
        assert_eq!(dl.grid, "JO62qm");
        assert_eq!(dl.band, "20m");
        assert_eq!(dl.snr, Some(-12));
        assert_eq!(dl.country, "Fed. Rep. of Germany");
        assert_eq!(dl.continent, "EU");
        assert_eq!(dl.region, "Berlin");
        assert_eq!(dl.id, format!("DL1ABC|{}|14075123", (NOW - 300.0) as i64));
        assert!(dl.km.unwrap() > 6000.0 && Geo::compass(dl.bearing.unwrap()) == "NE");
        let w9 = &s[2];
        assert_eq!(w9.receiver, "W9XYZ");
        assert_eq!(w9.snr, None); // sNR missing
        let ja = &s[3];
        assert_eq!(ja.country, "Japan"); // empty receiverDXCC: from cty.dat
        assert_eq!(ja.band, "40m");
        let vk = &s[4];
        assert_eq!((vk.band.as_str(), vk.snr, vk.coordinate, vk.km), ("", Some(3), None, None));
        assert!(parse_reports(b"<receptionReports><receptionReport", None, &cty()).is_err());
    }

    #[test]
    fn nonsense_times_are_skipped() {
        for t in ["inf", "-inf", "NaN", "0", "-5", "1e300", "99999999999"] {
            let xml = format!(r#"<receptionReports><receptionReport receiverCallsign="DL1ABC" frequency="14075000" flowStartSeconds="{t}" /></receptionReports>"#);
            assert!(parse_reports(xml.as_bytes(), None, &cty()).unwrap().is_empty(), "{t}");
        }
    }

    #[test]
    fn merging() {
        let s = parse_reports(fixture(NOW).as_bytes(), None, &cty()).unwrap();
        let merged = merge(&[], s.clone(), NOW);
        assert_eq!(merged.len(), 4); // VK2XYZ is 30 hours old
        assert_eq!(merged[0].receiver, "DL1ABC");
        assert!(merged.windows(2).all(|w| w[0].time >= w[1].time));
        let mut again = s.clone();
        again[0].snr = Some(-5);
        let m2 = merge(&merged, again, NOW);
        assert_eq!(m2.len(), 4);
        assert_eq!(m2[0].snr, Some(-5)); // the new report wins
    }

    #[test]
    fn query() {
        assert_eq!(
            query_url("K1ABC/P", 21600),
            "https://retrieve.pskreporter.info/query?senderCallsign=K1ABC/P&flowStartSeconds=-21600&rronly=1&noactive=1"
        );
    }

    #[test]
    fn summary_and_json() {
        let spots = merge(&[], parse_reports(fixture(NOW).as_bytes(), Maidenhead::coordinate("FN42"), &cty()).unwrap(), NOW);
        let snap = PskSnapshot { spots: Arc::new(spots), last_fetch: Some(NOW - 60.0), loading: false, error: None };
        let slot = FtxMode::Ft8.slot(NOW - 120.0);
        let rows = vec![
            OwnDecode { call: "DL1ABC".into(), band: "20m".into(), snr: Some(-20), slot, mode: FtxMode::Ft8, mine: false },
            OwnDecode { call: "DL1ABC".into(), band: "20m".into(), snr: Some(-4), slot, mode: FtxMode::Ft8, mine: false },
            OwnDecode { call: "<W9XYZ>".into(), band: "20m".into(), snr: Some(-1), slot, mode: FtxMode::Ft8, mine: false },
            OwnDecode { call: "K1ABC".into(), band: "20m".into(), snr: Some(0), slot, mode: FtxMode::Ft8, mine: true },
        ];
        let st = PskStation { my_call: "K1ABC", band: "20m", rows: &rows, last_tx_at: Some(NOW - 600.0) };
        let s = psk_summary(&snap, &st, 3600.0, false, NOW);
        assert_eq!(s.spots, 3);
        assert_eq!(s.latest.len(), 2);
        assert_eq!(s.latest[0].snr, Some(-12)); // DL1ABC's latest
        assert_eq!(s.countries, 2);
        assert_eq!(s.farthest.as_ref().unwrap().receiver, "DL1ABC");
        assert_eq!((s.median_snr, s.best_snr), (Some(-12), Some(-12)));
        assert_eq!(s.by_band, vec![Count { label: "40m".into(), count: 1 }, Count { label: "20m".into(), count: 2 }]);
        assert_eq!(s.by_continent.len(), 2);
        // DL1ABC hears me at median(-12, -18) = -12; I hear it at median(-20, -4) = -4.
        assert_eq!(s.pairs, vec![Pair { call: "DL1ABC".into(), they_hear_me: -12, i_hear_them: -4 }]);
        assert_eq!(s.mean_diff, Some(-8.0));
        assert!(s.compare_text.starts_with("Only 1 station to compare so far. They hear you about 8 dB weaker"));
        assert_eq!(s.status, Status::Good);
        assert_eq!(s.headline, "Heard by 2 stations in the last 15 min on 20m");
        assert!(s.detail.starts_with("Farthest ") && s.detail.ends_with(": DL1ABC, Fed. Rep. of Germany · median -12 dB"), "{}", s.detail);

        // Nothing recent.
        let s2 = psk_summary(&snap, &PskStation { last_tx_at: Some(NOW + 2500.0), ..st }, 3600.0, false, NOW + 3000.0);
        assert_eq!(s2.status, Status::Serious);
        assert_eq!(s2.headline, "No reports in the last 15 min on 20m");
        assert!(s2.detail.starts_with("Last heard 55 min ago by DL1ABC (Fed. Rep. of Germany)."));
        let s3 = psk_summary(&snap, &PskStation { last_tx_at: None, ..st }, 900.0, true, NOW + 7200.0);
        assert_eq!((s3.status, s3.headline.as_str()), (Status::Warning, "No reports in the last 15 min"));
        let unchecked = psk_summary(&PskSnapshot::default(), &st, 3600.0, false, NOW);
        assert_eq!(unchecked.headline, "Not checked yet");
        assert_eq!(psk_summary(&snap, &PskStation { my_call: "", ..st }, 3600.0, false, NOW).headline, "Set your call sign");

        let j = psk_json_from(&snap, &st, 1234.0, false, Maidenhead::coordinate("FN42"), "K1ABC", NOW);
        assert_eq!(j["window"], 3600);
        assert_eq!(j["windows"][0], json!({ "s": 900, "label": "15 min" }));
        assert_eq!(j["status"], "good");
        assert_eq!(j["band"], "20m");
        assert_eq!(j["allBands"], false);
        assert_eq!(j["total"], 2);
        assert_eq!(j["pairs"][0], json!({ "call": "DL1ABC", "them": -12, "me": -4 }));
        assert_eq!(j["home"], json!({ "at": [42.5, -71], "call": "K1ABC" }));
        let r0 = &j["receivers"][0];
        assert_eq!(r0["call"], "DL1ABC");
        assert_eq!(r0["ago"], "5 min ago");
        assert_eq!(r0["t"], json!((NOW - 300.0) as i64));
        assert!(r0["dist"].as_str().unwrap().ends_with(" mi NE"));
        assert_eq!(r0["at"].as_array().unwrap().len(), 2);
        assert_eq!(j["receivers"][1]["snr"], Value::Null);
        assert_eq!(j["tiles"][3]["value"], "-12 dB");
        assert_eq!(j["error"], "");
    }

    #[test]
    fn texts() {
        assert_eq!(ago(NOW - 30.0, NOW), "just now");
        assert_eq!(ago(NOW - 125.0 * 60.0, NOW), "2 hr 5 min ago");
        assert!(compare_text(None, 0).starts_with("None of the stations"));
        assert_eq!(compare_text(Some(1.0), 5), "About even: they hear you about as well as you hear them.");
        assert_eq!(compare_text(Some(3.4), 3), "They hear you about 3 dB better than you hear them: you're getting out well.");
    }

    #[test]
    fn paused_reporter_only_refreshes_on_request() {
        let body = fixture(qso_common::now());
        let (sent, received) = std::sync::mpsc::channel();
        let fetcher: Fetcher = Arc::new(move |url: &str| {
            sent.send(url.to_string()).unwrap();
            Ok(body.clone().into_bytes())
        });
        let reporter = Arc::new(PskReporter::with_fetcher(cty(), fetcher));
        reporter.set_context(Arc::new(|| PskContext {
            call: "K1ABC".into(), grid: "FN42".into(), active: true, background_paused: true,
        }));
        reporter.tick();
        assert!(!reporter.snapshot().loading);
        assert!(received.try_recv().is_err());
        reporter.refresh();
        assert!(received.recv_timeout(Duration::from_secs(2)).unwrap().contains("senderCallsign=K1ABC"));
        reporter.refresh();
        assert!(received.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn busy_answer_backs_off_longer_than_the_normal_interval() {
        let fetcher: Fetcher = Arc::new(|_: &str| Err(HttpError::Status(429)));
        let p = Arc::new(PskReporter::with_fetcher(cty(), fetcher));
        p.set_context(Arc::new(|| PskContext { call: "K1ABC".into(), grid: "FN42".into(), active: true, background_paused: false }));
        p.tick();
        for _ in 0..100 {
            if p.snapshot().error.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(p.snapshot().error.as_deref(), Some("PSK Reporter is busy"));
        assert!(p.next_fetch() > qso_common::now() + INTERVAL + BUSY_BACKOFF - 5.0);
    }

    #[test]
    fn ticks_and_fetches_with_a_fake_server() {
        let body = fixture(qso_common::now());
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let a2 = Arc::clone(&asked);
        let fetcher: Fetcher = Arc::new(move |url: &str| {
            a2.lock().unwrap().push(url.to_string());
            Ok(body.clone().into_bytes())
        });
        let p = Arc::new(PskReporter::with_fetcher(cty(), fetcher));
        p.set_context(Arc::new(|| PskContext { call: "k1abc".into(), grid: "FN42".into(), active: false, background_paused: false }));
        // Not transmitting and nobody looking: no query.
        p.tick();
        std::thread::sleep(Duration::from_millis(50));
        assert!(asked.lock().unwrap().is_empty());
        // The page is open: one query, then none for 5 minutes.
        p.viewed();
        for _ in 0..100 {
            if p.snapshot().last_fetch.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let snap = p.snapshot();
        assert_eq!(snap.spots.len(), 4);
        assert!(!snap.loading && snap.error.is_none());
        assert!(asked.lock().unwrap()[0].contains("senderCallsign=K1ABC&flowStartSeconds=-21600&rronly=1&noactive=1"));
        let v = p.version();
        p.tick();
        assert_eq!(asked.lock().unwrap().len(), 1);
        assert_eq!(p.version(), v);
        assert!(p.next_fetch() > qso_common::now() + 200.0);
    }
}

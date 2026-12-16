//! Space weather (`SpaceWeather`, its feeds' parsing, `Status`, `assess` / `group_for`,
//! `SunMath`) and the web page's propagation JSON.

use crate::util::{self, http_get, num, parse_xml, XmlEvent};
use qso_common::Coord;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

// MARK: - Status colours (fixed; always shown with an icon and a word)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Good,
    Warning,
    Serious,
    Critical,
}

impl Status {
    /// As the web page names it: "good", "warning", "serious", "critical".
    pub fn name(self) -> &'static str {
        match self {
            Status::Good => "good",
            Status::Warning => "warning",
            Status::Serious => "serious",
            Status::Critical => "critical",
        }
    }

    /// The colour, "#RRGGBB".
    pub fn color_hex(self) -> &'static str {
        match self {
            Status::Good => "#0AAC23",
            Status::Warning => "#FBB315",
            Status::Serious => "#F18A59",
            Status::Critical => "#DC3C3D",
        }
    }

    /// N0NBH's band condition word.
    pub fn band(s: &str) -> Status {
        match s.to_lowercase().as_str() {
            "good" => Status::Good,
            "fair" => Status::Warning,
            _ => Status::Critical,
        }
    }

    pub fn kp(k: f64) -> Status {
        if k < 4.0 {
            Status::Good
        } else if k < 5.0 {
            Status::Warning
        } else if k < 7.0 {
            Status::Serious
        } else {
            Status::Critical
        }
    }

    pub fn kp_word(k: f64) -> &'static str {
        if k < 3.0 {
            "Quiet"
        } else if k < 4.0 {
            "Unsettled"
        } else if k < 5.0 {
            "Active"
        } else if k < 6.0 {
            "Minor storm"
        } else if k < 7.0 {
            "Moderate storm"
        } else {
            "Severe storm"
        }
    }
}

// MARK: - Data

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BandCondition {
    pub day: String,
    pub night: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Current {
    pub updated: String,
    pub sfi: Option<i32>,
    pub sunspots: Option<i32>,
    pub a: Option<i32>,
    pub k: Option<i32>,
    pub xray: String,
    pub solar_wind: Option<f64>,
    pub bz: Option<f64>,
    pub geomag: String,
    pub noise: String,
    pub aurora: Option<i32>,
    /// "30m-20m" -> ("Good", "Fair")
    pub bands: HashMap<String, BandCondition>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KpPoint {
    pub t: f64,
    pub kp: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluxPoint {
    /// Midnight UTC of the reading's day.
    pub t: f64,
    pub flux: f64,
    pub mean: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XrayPoint {
    pub t: f64,
    pub flux: f64,
}

/// Everything SpaceWeather knows, at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpaceWeatherSnapshot {
    pub current: Current,
    pub kp: Vec<KpPoint>,
    pub flux: Vec<FluxPoint>,
    pub xray: Vec<XrayPoint>,
    pub last_fetch: Option<f64>,
    pub loading: bool,
    pub error: Option<String>,
}

pub const BAND_GROUPS: [&str; 4] = ["80m-40m", "30m-20m", "17m-15m", "12m-10m"];

const HAMQSL_URL: &str = "https://www.hamqsl.com/solarxml.php";
const KP_URL: &str = "https://services.swpc.noaa.gov/products/noaa-planetary-k-index.json";
const FLUX_URL: &str = "https://services.swpc.noaa.gov/json/f107_cm_flux.json";
const XRAY_URL: &str = "https://services.swpc.noaa.gov/json/goes/primary/xrays-1-day.json";
const REFRESH: Duration = Duration::from_secs(15 * 60);
/// HamQSL's numbers change a few times a day and its operator asks clients not to poll it often:
/// the NOAA feeds are refreshed every cycle, HamQSL at most this often.
const HAMQSL_MIN_INTERVAL: Duration = Duration::from_secs(3600);

/// Space weather from two public feeds (no account, nothing about you is sent):
/// - N0NBH / HamQSL: current indices and band-condition estimates,
/// - NOAA SWPC: planetary K index (7 days), 10.7 cm solar flux, GOES X-ray flux (24 h).
pub struct SpaceWeather {
    state: Mutex<SpaceWeatherSnapshot>,
    version: AtomicU64,
    started: AtomicBool,
    background_paused: AtomicBool,
    /// Start time and success of the last HamQSL request.
    hamqsl_attempt: Mutex<Option<(Instant, bool)>>,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for SpaceWeather {
    fn default() -> Self {
        SpaceWeather {
            state: Mutex::new(SpaceWeatherSnapshot::default()),
            version: AtomicU64::new(0),
            started: AtomicBool::new(false),
            background_paused: AtomicBool::new(false),
            hamqsl_attempt: Mutex::new(None),
            on_change: Mutex::new(None),
        }
    }
}

impl SpaceWeather {
    pub fn new() -> SpaceWeather {
        SpaceWeather::default()
    }

    /// Called (on a background thread, no lock held) after anything changed.
    pub fn set_on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap() = Some(f);
    }

    pub fn snapshot(&self) -> SpaceWeatherSnapshot {
        self.state.lock().unwrap().clone()
    }

    /// Bumped on every change.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        let f = self.on_change.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    fn update(&self, f: impl FnOnce(&mut SpaceWeatherSnapshot)) {
        f(&mut self.state.lock().unwrap());
        self.changed();
    }

    pub fn set_background_paused(&self, paused: bool) {
        self.background_paused.store(paused, Ordering::SeqCst);
    }

    /// Starts fetching (now, then every 15 minutes). Safe to call more than once.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<SpaceWeather> = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("space-weather".into())
            .spawn(move || loop {
                match weak.upgrade() {
                    Some(s) => {
                        if !s.background_paused.load(Ordering::SeqCst) {
                            s.refresh();
                        }
                    },
                    None => return,
                }
                std::thread::sleep(REFRESH);
            })
            .ok();
    }

    /// Fetches NOAA and, if due, HamQSL in the background.
    pub fn refresh(self: &Arc<Self>) {
        {
            let mut st = self.state.lock().unwrap();
            if st.loading {
                return;
            }
            st.loading = true;
        }
        self.changed();
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new().name("space-weather-fetch".into()).spawn(move || this.fetch_all());
        if spawned.is_err() {
            self.update(|s| s.loading = false);
        }
    }

    // Called only by the active refresh. Keep the previous outcome for intervening NOAA updates.
    fn refresh_hamqsl(&self, now: Instant, fetch: impl FnOnce() -> Option<Current>) -> bool {
        let last = *self.hamqsl_attempt.lock().unwrap();
        if let Some((at, succeeded)) = last {
            if now.duration_since(at) < HAMQSL_MIN_INTERVAL {
                return succeeded;
            }
        }
        let current = fetch();
        let succeeded = current.is_some();
        *self.hamqsl_attempt.lock().unwrap() = Some((now, succeeded));
        if let Some(current) = current {
            self.update(|s| s.current = current);
        }
        succeeded
    }

    fn fetch_all(&self) {
        let mut problems: Vec<&str> = Vec::new();
        if !self.refresh_hamqsl(Instant::now(), fetch_hamqsl) {
            problems.push("hamqsl.com");
        }
        match get(KP_URL).and_then(|b| parse_kp(&b)) {
            Some(v) => self.update(|s| s.kp = v),
            None => problems.push("NOAA K index"),
        }
        match get(FLUX_URL).and_then(|b| parse_flux(&b)) {
            Some(v) => self.update(|s| s.flux = v),
            None => problems.push("NOAA solar flux"),
        }
        match get(XRAY_URL).and_then(|b| parse_xray(&b)) {
            Some(v) => self.update(|s| s.xray = v),
            None => problems.push("NOAA X-ray"),
        }
        let error = if problems.is_empty() {
            None
        } else {
            Some(format!("Couldn't reach {}. Showing what loaded.", problems.join(", ")))
        };
        self.update(|s| {
            s.error = error;
            s.last_fetch = Some(qso_common::now());
            s.loading = false;
        });
    }
}

fn get(url: &str) -> Option<Vec<u8>> {
    http_get(url, Duration::from_secs(20)).ok()
}

fn fetch_hamqsl() -> Option<Current> {
    parse_hamqsl(&get(HAMQSL_URL)?)
}

/// N0NBH's solarxml.php: `<solardata>` with one element per index, and
/// `<band name="80m-40m" time="day">Fair</band>` under `<calculatedconditions>`.
pub fn parse_hamqsl(data: &[u8]) -> Option<Current> {
    let mut values: HashMap<String, String> = HashMap::new();
    let mut bands: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut attrs: HashMap<String, String> = HashMap::new();
    let mut text = String::new();
    parse_xml(data, |ev| match ev {
        XmlEvent::Start(_, a) => {
            attrs = a.clone();
            text.clear();
        }
        XmlEvent::Text(s) => text.push_str(s),
        XmlEvent::End(name) => {
            let v = text.trim().to_string();
            if let (true, Some(b), Some(t)) = (name == "band", attrs.get("name"), attrs.get("time")) {
                bands.entry(b.clone()).or_default().insert(t.clone(), v);
            } else if !values.contains_key(name) {
                values.insert(name.to_string(), v);
            }
            text.clear();
        }
    })
    .ok()?;
    values.get("solarflux")?;
    let str_ = |k: &str| values.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let int = |k: &str| str_(k).parse::<i32>().ok();
    let dbl = |k: &str| str_(k).parse::<f64>().ok();
    let mut c = Current {
        updated: str_("updated"),
        sfi: int("solarflux"),
        sunspots: int("sunspots"),
        a: int("aindex"),
        k: int("kindex"),
        xray: str_("xray"),
        solar_wind: dbl("solarwind"),
        bz: dbl("magneticfield"),
        geomag: util::capitalized(&str_("geomagfield")),
        noise: str_("signalnoise"),
        aurora: int("aurora"),
        bands: HashMap::new(),
    };
    for (name, times) in bands {
        let get = |t: &str| times.get(t).cloned().unwrap_or_default();
        c.bands.insert(name, BandCondition { day: get("day"), night: get("night") });
    }
    Some(c)
}

/// NOAA's "2024-05-01T12:00:00" (any fraction or zone after it is ignored), UTC.
fn date(s: &str) -> Option<f64> {
    let d = chrono::NaiveDateTime::parse_from_str(util::prefix(s, 19), "%Y-%m-%dT%H:%M:%S").ok()?;
    Some(d.and_utc().timestamp() as f64)
}

pub fn parse_kp(data: &[u8]) -> Option<Vec<KpPoint>> {
    #[derive(Deserialize)]
    struct Row {
        time_tag: String,
        #[serde(rename = "Kp")]
        kp: f64,
    }
    let rows: Vec<Row> = serde_json::from_slice(data).ok()?;
    Some(rows.iter().filter_map(|r| date(&r.time_tag).map(|t| KpPoint { t, kp: r.kp })).collect())
}

pub fn parse_flux(data: &[u8]) -> Option<Vec<FluxPoint>> {
    #[derive(Deserialize)]
    struct Row {
        time_tag: String,
        flux: Option<f64>,
        ninety_day_mean: Option<f64>,
        reporting_schedule: Option<String>,
    }
    let rows: Vec<Row> = serde_json::from_slice(data).ok()?;
    // One reading a day: the noon (official) one.
    let mut by_day: HashMap<i64, FluxPoint> = HashMap::new();
    for r in rows.iter().filter(|r| r.reporting_schedule.as_deref() == Some("Noon")) {
        let (Some(d), Some(f)) = (date(&r.time_tag), r.flux) else { continue };
        let day = util::start_of_utc_day(d);
        by_day.insert(day as i64, FluxPoint { t: day, flux: f, mean: r.ninety_day_mean });
    }
    let mut v: Vec<FluxPoint> = by_day.into_values().collect();
    v.sort_by(|a, b| a.t.total_cmp(&b.t));
    Some(v)
}

pub fn parse_xray(data: &[u8]) -> Option<Vec<XrayPoint>> {
    #[derive(Deserialize)]
    struct Row {
        time_tag: String,
        flux: Option<f64>,
        energy: String,
    }
    let rows: Vec<Row> = serde_json::from_slice(data).ok()?;
    // The long channel (0.1–0.8 nm) is the one flare classes are measured on. Every 5th minute.
    let pts: Vec<XrayPoint> = rows
        .iter()
        .filter(|r| r.energy == "0.1-0.8nm")
        .filter_map(|r| {
            let t = date(&r.time_tag)?;
            let f = r.flux.filter(|f| *f > 0.0)?;
            Some(XrayPoint { t, flux: f })
        })
        .collect();
    Some(pts.into_iter().step_by(5).collect())
}

// MARK: - What the numbers mean (PropagationPage)

/// A plain-language read of the numbers: status, headline, detail.
pub fn assess(c: &Current) -> (Status, String, String) {
    let (Some(sfi), Some(k)) = (c.sfi, c.k) else {
        return (Status::Warning, "Loading conditions…".into(), "Fetching the latest space weather.".into());
    };
    let k_status = Status::kp(k as f64);
    let sfi_text = match sfi {
        ..=69 => "Very low solar flux: the higher bands (17–10 m) are mostly closed; 40–20 m are your best bet.",
        70..=89 => "Low solar flux: 20 m and below work best; 15–10 m open only briefly.",
        90..=119 => "Moderate solar flux: 20–15 m should be good in daylight; 10 m opens at times.",
        120..=149 => "Good solar flux: 20–10 m should be open in daylight.",
        _ => "High solar flux: excellent for 15–10 m, with long daylight openings.",
    };
    let k_text = match k {
        ..=2 => "The geomagnetic field is quiet, so noise is low and paths are stable.",
        3 => "The geomagnetic field is unsettled; polar paths may be weaker.",
        4 => "The geomagnetic field is active: expect fading, especially on polar paths.",
        _ => "A geomagnetic storm is under way: expect poor, noisy conditions, especially at high latitudes.",
    };
    let status = if k_status != Status::Good {
        k_status
    } else if sfi < 70 {
        Status::Warning
    } else {
        Status::Good
    };
    let headline = match status {
        Status::Good => {
            if sfi >= 120 {
                "Good conditions"
            } else {
                "Fair to good conditions"
            }
        }
        Status::Warning => "Fair conditions",
        Status::Serious => "Disturbed conditions",
        Status::Critical => "Poor conditions",
    };
    (status, headline.into(), format!("{sfi_text} {k_text}"))
}

/// The N0NBH band group a band is in.
pub fn group_for(band: &str) -> Option<&'static str> {
    match band {
        "80m" | "60m" | "40m" => Some("80m-40m"),
        "30m" | "20m" => Some("30m-20m"),
        "17m" | "15m" => Some("17m-15m"),
        "12m" | "10m" => Some("12m-10m"),
        _ => None,
    }
}

// MARK: - Sun position

pub struct SunMath;

impl SunMath {
    /// Whether the sun is above the horizon at a place at `t` (NOAA's simplified formulas).
    pub fn is_day(c: Coord, t: f64) -> bool {
        Self::elevation(c, t) > -0.833
    }

    /// The sun's elevation, degrees.
    pub fn elevation(c: Coord, t: f64) -> f64 {
        let r = std::f64::consts::PI / 180.0;
        let jd = t / 86_400.0 + 2_440_587.5;
        let n = jd - 2_451_545.0;
        let l = (280.460 + 0.985_647_4 * n) % 360.0;
        let g = ((357.528 + 0.985_600_3 * n) % 360.0) * r;
        let lambda = (l + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()) * r;
        let eps = (23.439 - 0.000_000_4 * n) * r;
        let dec = (eps.sin() * lambda.sin()).asin();
        let ra = (eps.cos() * lambda.sin()).atan2(lambda.cos());
        let gmst = ((280.460_618_37 + 360.985_647_366_29 * n) % 360.0) * r;
        let ha = gmst + c.lon * r - ra;
        let lat = c.lat * r;
        (lat.sin() * dec.sin() + lat.cos() * dec.cos() * ha.cos()).asin() / r
    }
}

// MARK: - The web page's JSON

/// `/api/propagation`. Starts the fetching if it hasn't started. `home` is the station's grid's
/// center, `band` the band it's on.
pub fn propagation_json(space: &Arc<SpaceWeather>, home: Option<Coord>, band: &str) -> Value {
    space.start();
    propagation_json_from(&space.snapshot(), home, band, qso_common::now())
}

/// `/api/propagation` from a snapshot, at `now` (for day or night at the station).
pub fn propagation_json_from(sw: &SpaceWeatherSnapshot, home: Option<Coord>, band: &str, now: f64) -> Value {
    let cur = &sw.current;
    let (status, headline, detail) = assess(cur);
    let is_day = home.map(|h| SunMath::is_day(h, now));
    let mine = group_for(band);
    let mut qth: Vec<String> = Vec::new();
    if let Some(d) = is_day {
        qth.push(if d { "Daytime at your station" } else { "Night at your station" }.into());
    }
    if let Some(cond) = mine.and_then(|g| cur.bands.get(g)) {
        let word = if is_day.unwrap_or(true) { &cond.day } else { &cond.night };
        qth.push(format!("{band} is {} right now", word.to_lowercase()));
    }
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "—".into());
    let text_or_dash = |s: &str| if s.is_empty() { "—".to_string() } else { s.to_string() };
    let tiles = json!([
        { "title": "Solar flux", "value": or_dash(cur.sfi.map(|v| v.to_string())), "detail": "SFI, 10.7 cm" },
        { "title": "Sunspots", "value": or_dash(cur.sunspots.map(|v| v.to_string())), "detail": "sunspot number" },
        { "title": "K index", "value": or_dash(cur.k.map(|v| v.to_string())), "detail": cur.k.map(|k| Status::kp_word(k as f64)).unwrap_or("") },
        { "title": "A index", "value": or_dash(cur.a.map(|v| v.to_string())), "detail": "daily, geomagnetic" },
        { "title": "X-ray", "value": text_or_dash(&cur.xray), "detail": "flare class" },
        { "title": "Solar wind", "value": or_dash(cur.solar_wind.map(|v| format!("{v:.0}"))), "detail": "km/s" },
        { "title": "Bz", "value": or_dash(cur.bz.map(|v| format!("{v:+.1}"))),
          "detail": if cur.bz.unwrap_or(0.0) < -5.0 { "nT, southward: storms likelier" } else { "nT" } },
        { "title": "Geomagnetic field", "value": text_or_dash(&cur.geomag), "detail": "" },
        { "title": "Noise", "value": text_or_dash(&cur.noise), "detail": "expected S-meter noise" },
        { "title": "Aurora", "value": or_dash(cur.aurora.map(|v| v.to_string())), "detail": "activity, 0–10" },
    ]);
    let bands: Vec<Value> = BAND_GROUPS
        .iter()
        .map(|g| {
            let c = cur.bands.get(*g);
            json!({ "group": g, "day": c.map(|c| c.day.as_str()).unwrap_or(""), "night": c.map(|c| c.night.as_str()).unwrap_or(""), "mine": Some(*g) == mine })
        })
        .collect();
    json!({
        "status": status.name(), "headline": headline, "detail": detail, "qth": qth.join(" · "),
        "updated": cur.updated, "loading": sw.loading, "error": sw.error.clone().unwrap_or_default(),
        "tiles": tiles,
        "isDay": is_day,
        "bands": bands,
        "kp": sw.kp.iter().map(|p| json!({ "t": util::iso8601(p.t), "kp": num(p.kp) })).collect::<Vec<_>>(),
        "flux": sw.flux.iter().map(|p| json!({ "t": util::iso8601(p.t), "flux": num(p.flux), "mean": p.mean.map(num) })).collect::<Vec<_>>(),
        "xray": sw.xray.iter().map(|p| json!({ "t": util::iso8601(p.t), "flux": num(p.flux) })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAMQSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<solar>
  <solardata>
    <source url="http://www.hamqsl.com/solar.html">N0NBH</source>
    <updated> 09 Dec 2026 2300 GMT</updated>
    <solarflux>142</solarflux>
    <aindex> 6</aindex>
    <kindex> 2</kindex>
    <kindexnt>No Report</kindexnt>
    <xray> B5.2</xray>
    <sunspots>118</sunspots>
    <aurora> 1</aurora>
    <solarwind>412.7</solarwind>
    <magneticfield> -6.1</magneticfield>
    <calculatedconditions>
      <band name="80m-40m" time="day">Fair</band>
      <band name="30m-20m" time="day">Good</band>
      <band name="17m-15m" time="day">Good</band>
      <band name="12m-10m" time="day">Fair</band>
      <band name="80m-40m" time="night">Good</band>
      <band name="30m-20m" time="night">Fair</band>
      <band name="17m-15m" time="night">Poor</band>
      <band name="12m-10m" time="night">Poor</band>
    </calculatedconditions>
    <calculatedvhfconditions>
      <phenomenon name="vhf-aurora" location="northern_hemi">Band Closed</phenomenon>
    </calculatedvhfconditions>
    <geomagfield>MINOR STORM</geomagfield>
    <signalnoise>S1-S2 &amp; more</signalnoise>
  </solardata>
</solar>"#;

    #[test]
    fn hamqsl_waits_an_hour_after_success_or_failure() {
        let weather = SpaceWeather::new();
        let start = Instant::now();
        assert!(!weather.refresh_hamqsl(start, || None));
        assert!(!weather.refresh_hamqsl(start + REFRESH, || panic!("retried after failure")));
        let next = start + HAMQSL_MIN_INTERVAL;
        assert!(weather.refresh_hamqsl(next, || parse_hamqsl(HAMQSL.as_bytes())));
        assert!(weather.refresh_hamqsl(next + REFRESH, || panic!("retried after success")));
    }

    #[test]
    fn hamqsl() {
        let c = parse_hamqsl(HAMQSL.as_bytes()).unwrap();
        assert_eq!(c.updated, "09 Dec 2026 2300 GMT");
        assert_eq!((c.sfi, c.sunspots, c.a, c.k, c.aurora), (Some(142), Some(118), Some(6), Some(2), Some(1)));
        assert_eq!(c.xray, "B5.2");
        assert_eq!(c.solar_wind, Some(412.7));
        assert_eq!(c.bz, Some(-6.1));
        assert_eq!(c.geomag, "Minor Storm");
        assert_eq!(c.noise, "S1-S2 & more");
        assert_eq!(c.bands["30m-20m"], BandCondition { day: "Good".into(), night: "Fair".into() });
        assert_eq!(c.bands.len(), 4);
        assert!(parse_hamqsl(b"<solar><x>1</x></solar>").is_none()); // no solarflux
        assert!(parse_hamqsl(b"<solar><solarflux>1</solar>").is_none()); // not well-formed

        let (status, headline, detail) = assess(&c);
        assert_eq!(status, Status::Good);
        assert_eq!(headline, "Good conditions");
        assert!(detail.starts_with("Good solar flux") && detail.ends_with("paths are stable."));
    }

    #[test]
    fn noaa() {
        let kp = br#"[{"time_tag":"2026-12-03T00:00:00","Kp":1.00,"a_running":4,"station_count":8},
                      {"time_tag":"2026-12-03T03:00:00","Kp":5.33,"a_running":5,"station_count":8},
                      {"time_tag":"bad","Kp":1.0}]"#;
        let k = parse_kp(kp).unwrap();
        assert_eq!(k.len(), 2);
        assert_eq!(util::iso8601(k[1].t), "2026-12-03T03:00:00Z");
        assert_eq!(k[1].kp, 5.33);
        assert!(parse_kp(br#"[{"time_tag":"2026-12-03T00:00:00","Kp":null}]"#).is_none());

        let flux = br#"[{"time_tag":"2026-12-09T22:00:00","frequency":2800,"flux":1.19e2,"reporting_schedule":"Afternoon","ninety_day_mean":null},
            {"time_tag":"2026-12-09T20:00:00","frequency":2800,"flux":1.19e2,"reporting_schedule":"Noon","avg_begin_date":"2026-09-11T20:00:00","ninety_day_mean":1.1e2,"rec_count":90},
            {"time_tag":"2026-12-08T20:00:00","frequency":2800,"flux":1.21e2,"reporting_schedule":"Noon","ninety_day_mean":null},
            {"time_tag":"2026-12-07T20:00:00","frequency":2800,"flux":null,"reporting_schedule":"Noon","ninety_day_mean":null}]"#;
        let f = parse_flux(flux).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(util::iso8601(f[0].t), "2026-12-08T00:00:00Z");
        assert_eq!((f[0].flux, f[0].mean), (121.0, None));
        assert_eq!((f[1].flux, f[1].mean), (119.0, Some(110.0)));

        let mut rows = Vec::new();
        for i in 0..12 {
            rows.push(format!(r#"{{"time_tag": "2026-12-09T05:{i:02}:00Z", "satellite": 18, "flux": 2.0e-08, "energy": "0.05-0.4nm"}}"#));
            let flux = if i == 1 { "0.0".to_string() } else { format!("{}e-07", i + 1) };
            rows.push(format!(r#"{{"time_tag": "2026-12-09T05:{i:02}:00Z", "satellite": 18, "flux": {flux}, "energy": "0.1-0.8nm"}}"#));
        }
        let x = parse_xray(format!("[{}]", rows.join(",")).as_bytes()).unwrap();
        // 11 long-channel points with flux > 0 (minute 1 dropped), every 5th: minutes 0, 6, 11.
        assert_eq!(x.len(), 3);
        assert_eq!(util::iso8601(x[1].t), "2026-12-09T05:06:00Z");
        assert_eq!(x[2].flux, 12e-7);
    }

    /// The fixtures saved from one live GET of each endpoint, if they're there (not in CI).
    #[test]
    fn noaa_saved_live_copies() {
        let dir = std::env::var_os("QSO_NOAA_FIXTURES").map(std::path::PathBuf::from);
        let Some(dir) = dir else { return };
        let k = parse_kp(&std::fs::read(dir.join("kp.json")).unwrap()).unwrap();
        let f = parse_flux(&std::fs::read(dir.join("f107.json")).unwrap()).unwrap();
        let x = parse_xray(&std::fs::read(dir.join("xray.json")).unwrap()).unwrap();
        eprintln!("kp {} flux {} xray {}", k.len(), f.len(), x.len());
        assert!(k.len() > 20 && f.len() > 10 && x.len() > 100);
    }

    #[test]
    fn sun() {
        let boston = Coord::new(42.36, -71.06);
        // 2024-06-21 17:00 UTC: noon-ish in Boston; 2024-06-21 05:00 UTC: 1 am.
        assert!(SunMath::is_day(boston, 1_718_989_200.0));
        assert!(!SunMath::is_day(boston, 1_718_946_000.0));
        let e = SunMath::elevation(boston, 1_718_989_200.0);
        assert!((65.0..75.0).contains(&e), "{e}");
    }

    #[test]
    fn json() {
        let mut sw = SpaceWeatherSnapshot { current: parse_hamqsl(HAMQSL.as_bytes()).unwrap(), ..Default::default() };
        sw.kp = vec![KpPoint { t: 1_764_720_000.0, kp: 1.0 }, KpPoint { t: 1_764_730_800.0, kp: 2.33 }];
        sw.flux = vec![FluxPoint { t: 1_764_720_000.0, flux: 119.0, mean: None }];
        let j = propagation_json_from(&sw, Some(Coord::new(42.36, -71.06)), "20m", 1_718_989_200.0);
        assert_eq!(j["status"], "good");
        assert_eq!(j["qth"], "Daytime at your station · 20m is good right now");
        assert_eq!(j["isDay"], true);
        assert_eq!(j["tiles"][5]["value"], "413");
        assert_eq!(j["tiles"][6]["value"], "-6.1");
        assert_eq!(j["tiles"][6]["detail"], "nT, southward: storms likelier");
        assert_eq!(j["tiles"][2]["detail"], "Quiet");
        assert_eq!(j["bands"][1], json!({ "group": "30m-20m", "day": "Good", "night": "Fair", "mine": true }));
        assert_eq!(j["kp"][0], json!({ "t": "2025-12-03T00:00:00Z", "kp": 1 }));
        assert_eq!(j["kp"][1]["kp"], 2.33);
        assert_eq!(j["flux"][0]["mean"], Value::Null);
        assert_eq!(j["error"], "");
        let none = propagation_json_from(&SpaceWeatherSnapshot::default(), None, "2m", 0.0);
        assert_eq!(none["isDay"], Value::Null);
        assert_eq!(none["qth"], "");
        assert_eq!(none["headline"], "Loading conditions…");
        assert_eq!(none["tiles"][0]["value"], "—");
    }
}

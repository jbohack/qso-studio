//! The state, province or region a grid square is in.
//!
//! The geocoder is a function given to the constructor; the default asks OpenStreetMap's Nominatim, at most one request every
//! 1.3 seconds (its usage policy allows one a second), sending only the point's coordinates.

use crate::util::{http_get, HttpError};
use qso_common::{paths, Coord, Locator, Maidenhead};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

/// What the geocoder said about one point: its country and its first-level area (state…).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    pub country: String,
    pub area: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeocodeError {
    /// Offline or asked too often: the point is asked again in a minute.
    Network,
    /// Anything else: the point gives no sample.
    Other,
}

/// (latitude, longitude) -> what's there; `Ok(None)` for nothing (open sea, say).
pub type Geocoder = Arc<dyn Fn(f64, f64) -> Result<Option<Sample>, GeocodeError> + Send + Sync>;

struct State {
    cache: HashMap<String, Vec<Sample>>,
    /// "grid|country" -> region: views ask on every redraw
    answers: HashMap<String, Option<String>>,
    /// grids waiting, first one next
    queue: Vec<String>,
    points: Vec<(String, Coord)>,
    collected: Vec<Sample>,
    /// A point of the grid in progress was refused: its answer is incomplete.
    failed: bool,
    /// Grids refused this run: not cached, but not asked again on every redraw.
    refused: HashSet<String>,
}

/// The state, province or region a grid square is in (a US state, a Canadian province, a German
/// Land, a Japanese prefecture…). A 4-character grid is about 70 × 100 miles and often crosses a
/// border, so five points across it are looked up: when they disagree, both regions are shown
/// ("Maryland / Pennsylvania"). Each grid is looked up once and remembered on disk.
pub struct RegionLookup {
    file: PathBuf,
    state: Mutex<State>,
    wake: Condvar,
    geocoder: Geocoder,
    worker: AtomicBool,
    version: AtomicU64,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Between two requests.
    spacing: Duration,
    /// After a network failure.
    retry: Duration,
}

impl RegionLookup {
    /// The cache is `dir/regions.json`.
    pub fn new(dir: &Path, geocoder: Geocoder) -> RegionLookup {
        Self::with_timing(dir, geocoder, Duration::from_millis(1300), Duration::from_secs(60))
    }

    /// Asking Nominatim, with the answers kept in regions.json in the app's data folder (not the
    /// cache folder), so a cleared cache doesn't mean asking for every grid again.
    pub fn open_default() -> RegionLookup {
        Self::new(&paths::data_dir(), nominatim())
    }

    pub fn with_timing(dir: &Path, geocoder: Geocoder, spacing: Duration, retry: Duration) -> RegionLookup {
        let file = dir.join("regions.json");
        let cache = std::fs::read(&file).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        RegionLookup {
            file,
            state: Mutex::new(State {
                cache,
                answers: HashMap::new(),
                queue: Vec::new(),
                points: Vec::new(),
                collected: Vec::new(),
                failed: false,
                refused: HashSet::new(),
            }),
            wake: Condvar::new(),
            geocoder,
            worker: AtomicBool::new(false),
            version: AtomicU64::new(0),
            on_change: Mutex::new(None),
            spacing,
            retry,
        }
    }

    /// Called (on the lookup's thread, no lock held) when a grid's regions become known.
    pub fn set_on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap() = Some(f);
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// "Maryland", "Ontario", "Bavaria", "Maryland / Pennsylvania"; nil until it's known (it's
    /// then looked up; `urgent` puts it first in line). Only regions in `country` (the call's
    /// cty.dat country) count, so a grid on a border doesn't give a US call a Canadian province.
    pub fn region(self: &Arc<Self>, grid: &str, country: &str, urgent: bool) -> Option<String> {
        let g = grid.to_uppercase();
        if !Locator::is_grid(&g) {
            return None;
        }
        let mut st = self.state.lock().unwrap();
        let Some(samples) = st.cache.get(&g) else {
            if !st.refused.contains(&g) {
                self.request(&mut st, g, urgent);
            }
            return None;
        };
        let key = format!("{g}|{country}");
        if let Some(known) = st.answers.get(&key) {
            return known.clone();
        }
        let in_country: Vec<&Sample> = samples.iter().filter(|s| same_country(&s.country, country)).collect();
        let pool: Vec<&Sample> = if in_country.is_empty() { samples.iter().collect() } else { in_country };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for s in pool.iter().filter(|s| !s.area.is_empty() && s.area.to_lowercase() != country.to_lowercase()) {
            *counts.entry(full_name(&s.area, &s.country)).or_default() += 1;
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let answer = if ranked.is_empty() {
            None
        } else {
            Some(ranked.iter().take(2).map(|r| r.0.as_str()).collect::<Vec<_>>().join(" / "))
        };
        st.answers.insert(key, answer.clone());
        answer
    }

    /// Grids waiting to be looked up (the one under way not counted).
    pub fn pending(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }

    fn request(self: &Arc<Self>, st: &mut State, g: String, urgent: bool) {
        if let Some(i) = st.queue.iter().position(|q| *q == g) {
            if urgent && i > 0 {
                st.queue.remove(i);
                st.queue.insert(0, g);
            }
        } else if !st.points.iter().any(|p| p.0 == g) {
            if urgent {
                st.queue.insert(0, g);
            } else {
                st.queue.push(g);
            }
            st.queue.truncate(200);
        }
        self.wake.notify_all();
        if !self.worker.swap(true, Ordering::SeqCst) {
            let weak = Arc::downgrade(self);
            if std::thread::Builder::new().name("regions".into()).spawn(move || Self::work(weak)).is_err() {
                self.worker.store(false, Ordering::SeqCst);
            }
        }
    }

    /// One geocoder request at a time, spaced out (geocoders limit how fast an app may ask).
    fn work(weak: Weak<RegionLookup>) {
        loop {
            let Some(this) = weak.upgrade() else { return };
            let point = {
                let mut st = this.state.lock().unwrap();
                while st.points.is_empty() {
                    if st.queue.is_empty() {
                        // Nothing to do: wait, but not forever (so the thread ends with the lookup).
                        let (s, _) = this.wake.wait_timeout(st, Duration::from_secs(30)).unwrap();
                        st = s;
                        if st.queue.is_empty() {
                            break;
                        }
                        continue;
                    }
                    let g = st.queue.remove(0);
                    let Some(c) = Maidenhead::coordinate(&g) else { continue };
                    st.collected.clear();
                    st.failed = false;
                    // The center, and for a 4-character grid (2° × 1°) the centers of its four quarters.
                    st.points.push((g.clone(), c));
                    if g.chars().count() == 4 {
                        for (dy, dx) in [(-0.25, -0.5), (-0.25, 0.5), (0.25, -0.5), (0.25, 0.5)] {
                            st.points.push((g.clone(), Coord::new(c.lat + dy, c.lon + dx)));
                        }
                    }
                }
                st.points.first().cloned()
            };
            let Some((grid, at)) = point else {
                drop(this);
                continue;
            };
            let result = (this.geocoder)(at.lat, at.lon);
            if result == Err(GeocodeError::Network) {
                // Offline or asked too often: try this point again in a minute.
                let retry = this.retry;
                drop(this);
                std::thread::sleep(retry);
                continue;
            }
            let saved = {
                let mut st = this.state.lock().unwrap();
                if !st.points.is_empty() {
                    st.points.remove(0);
                }
                match result {
                    Ok(Some(s)) => st.collected.push(s),
                    Ok(None) => {} // nothing (open sea, say) is just no sample
                    Err(_) => st.failed = true,
                }
                if st.points.is_empty() {
                    let samples = std::mem::take(&mut st.collected);
                    // A refused point must not become a permanent "nothing there".
                    if std::mem::take(&mut st.failed) {
                        st.refused.insert(grid);
                        None
                    } else {
                        st.cache.insert(grid, samples);
                        st.answers.clear();
                        Some(st.cache.clone())
                    }
                } else {
                    None
                }
            };
            if let Some(cache) = saved {
                // The whole cache is rewritten after every grid.
                this.save(&cache);
                this.version.fetch_add(1, Ordering::SeqCst);
                let f = this.on_change.lock().unwrap().clone();
                if let Some(f) = f {
                    f();
                }
            }
            let spacing = this.spacing;
            drop(this);
            std::thread::sleep(spacing);
        }
    }

    fn save(&self, cache: &HashMap<String, Vec<Sample>>) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(d) = serde_json::to_vec(cache) {
            let tmp = self.file.with_extension("json.tmp");
            if std::fs::write(&tmp, d).is_ok() && std::fs::rename(&tmp, &self.file).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

/// OpenStreetMap's Nominatim, in English: the point's country and state (or province, region…).
pub fn nominatim() -> Geocoder {
    Arc::new(|lat, lon| {
        let url = format!(
            "https://nominatim.openstreetmap.org/reverse?format=jsonv2&lat={lat:.4}&lon={lon:.4}&zoom=5&accept-language=en"
        );
        match http_get(&url, Duration::from_secs(20)) {
            Ok(body) => Ok(parse_nominatim(&body)),
            // Busy (429) or down (5xx), or no connection: ask again later. Any other refusal
            // (400, 404…) won't change: skip the point, so it can't hold up every other lookup.
            Err(HttpError::Status(code)) if code == 429 || code >= 500 => Err(GeocodeError::Network),
            Err(HttpError::Status(_)) => Err(GeocodeError::Other),
            Err(HttpError::Transport(_)) => Err(GeocodeError::Network),
        }
    })
}

/// Nominatim's reverse answer: `{"address": {"state": "Maryland", "country": "United States"}}`,
/// or `{"error": "Unable to geocode"}` (nothing there).
pub fn parse_nominatim(body: &[u8]) -> Option<Sample> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let a = v.get("address")?;
    let s = |k: &str| a.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(str::to_string);
    let area = s("state").or_else(|| s("province")).or_else(|| s("region")).or_else(|| s("state_district")).unwrap_or_default();
    Some(Sample { country: s("country").unwrap_or_default(), area })
}

/// cty.dat's country names against the geocoder's ("Fed. Rep. of Germany" and "Germany",
/// "European Russia" and "Russia"; England, Scotland… are in the "United Kingdom").
fn same_country(geo: &str, cty: &str) -> bool {
    let a = geo.trim().to_lowercase();
    let b = cty.trim().to_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    // Whole names only: "Niger" is not "Nigeria", nor "Samoa" "American Samoa".
    let bare = |n: &str| {
        ["fed. rep. of ", "european ", "asiatic "].iter().find_map(|p| n.strip_prefix(p)).unwrap_or(n).to_string()
    };
    if bare(&a) == bare(&b) {
        return true;
    }
    const ALIASES: [(&str, &str); 10] = [
        ("united kingdom", "england"),
        ("united kingdom", "scotland"),
        ("united kingdom", "wales"),
        ("united kingdom", "northern ireland"),
        ("south korea", "republic of korea"),
        ("north korea", "dpr of korea"),
        ("democratic republic of the congo", "dem. rep. of the congo"),
        ("congo", "republic of the congo"),
        ("south sudan", "republic of south sudan"),
        ("czechia", "czech republic"),
    ];
    ALIASES.contains(&(a.as_str(), b.as_str()))
}

/// The geocoder may give US states and Canadian provinces as abbreviations ("MD", "ON").
fn full_name(area: &str, country: &str) -> String {
    let table: &[(&str, &str)] = match country {
        "United States" => &US_STATES,
        "Canada" => &PROVINCES,
        _ => &[],
    };
    table.iter().find(|(k, _)| *k == area).map(|(_, v)| v.to_string()).unwrap_or_else(|| area.to_string())
}

/// "Oregon" for "OR".
pub(crate) fn us_state_name(code: &str) -> Option<&'static str> {
    US_STATES.iter().find(|(k, _)| *k == code).map(|(_, name)| *name)
}

/// With the District of Columbia and Puerto Rico.
pub(crate) const US_STATES: [(&str, &str); 52] = [
    ("AL", "Alabama"), ("AK", "Alaska"), ("AZ", "Arizona"), ("AR", "Arkansas"), ("CA", "California"), ("CO", "Colorado"),
    ("CT", "Connecticut"), ("DE", "Delaware"), ("DC", "District of Columbia"), ("FL", "Florida"), ("GA", "Georgia"),
    ("HI", "Hawaii"), ("ID", "Idaho"), ("IL", "Illinois"), ("IN", "Indiana"), ("IA", "Iowa"), ("KS", "Kansas"),
    ("KY", "Kentucky"), ("LA", "Louisiana"), ("ME", "Maine"), ("MD", "Maryland"), ("MA", "Massachusetts"),
    ("MI", "Michigan"), ("MN", "Minnesota"), ("MS", "Mississippi"), ("MO", "Missouri"), ("MT", "Montana"),
    ("NE", "Nebraska"), ("NV", "Nevada"), ("NH", "New Hampshire"), ("NJ", "New Jersey"), ("NM", "New Mexico"),
    ("NY", "New York"), ("NC", "North Carolina"), ("ND", "North Dakota"), ("OH", "Ohio"), ("OK", "Oklahoma"),
    ("OR", "Oregon"), ("PA", "Pennsylvania"), ("RI", "Rhode Island"), ("SC", "South Carolina"), ("SD", "South Dakota"),
    ("TN", "Tennessee"), ("TX", "Texas"), ("UT", "Utah"), ("VT", "Vermont"), ("VA", "Virginia"), ("WA", "Washington"),
    ("WV", "West Virginia"), ("WI", "Wisconsin"), ("WY", "Wyoming"), ("PR", "Puerto Rico"),
];

const PROVINCES: [(&str, &str); 13] = [
    ("AB", "Alberta"), ("BC", "British Columbia"), ("MB", "Manitoba"), ("NB", "New Brunswick"),
    ("NL", "Newfoundland and Labrador"), ("NS", "Nova Scotia"), ("NT", "Northwest Territories"), ("NU", "Nunavut"),
    ("ON", "Ontario"), ("PE", "Prince Edward Island"), ("QC", "Quebec"), ("SK", "Saskatchewan"), ("YT", "Yukon"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qso-data-region-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn looks_up_and_remembers() {
        let dir = temp("lookup");
        let asked = Arc::new(Mutex::new(0usize));
        let a2 = Arc::clone(&asked);
        // FN20 (lat 40–41, lon -76…-74): the south half is "NJ", the north half "New York"; the
        // south-east quarter's center is at sea.
        let geocoder: Geocoder = Arc::new(move |lat, lon| {
            *a2.lock().unwrap() += 1;
            if lon > -75.0 && lat < 40.5 {
                return Ok(None);
            }
            let area = if lat < 40.5 { "NJ" } else { "New York" };
            Ok(Some(Sample { country: "United States".into(), area: area.into() }))
        });
        let r = Arc::new(RegionLookup::with_timing(&dir, geocoder, Duration::from_millis(1), Duration::from_millis(1)));
        assert_eq!(r.region("fn20", "United States", false), None);
        assert_eq!(r.region("XX99", "United States", false), None);
        for _ in 0..200 {
            if r.version() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*asked.lock().unwrap(), 5);
        // Center (40.5: north) + two north quarters = 3 "New York", one south "NJ".
        assert_eq!(r.region("FN20", "United States", false).as_deref(), Some("New York / New Jersey"));
        // Remembered on disk.
        let again = Arc::new(RegionLookup::with_timing(&dir, Arc::new(|_, _| Err(GeocodeError::Other)), Duration::ZERO, Duration::ZERO));
        assert_eq!(again.region("FN20", "United States", false).as_deref(), Some("New York / New Jersey"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn countries_and_names() {
        assert!(same_country("Germany", "Fed. Rep. of Germany"));
        assert!(same_country("Russia", "European Russia"));
        assert!(same_country("United Kingdom", "Scotland"));
        assert!(!same_country("Canada", "United States"));
        assert!(!same_country("Niger", "Nigeria"));
        assert!(!same_country("Guinea", "Papua New Guinea"));
        assert!(!same_country("Sudan", "Republic of South Sudan"));
        assert!(!same_country("Dominica", "Dominican Republic"));
        assert!(!same_country("Samoa", "American Samoa"));
        assert!(same_country("South Korea", "Republic of Korea"));
        assert_eq!(full_name("MD", "United States"), "Maryland");
        assert_eq!(full_name("ON", "Canada"), "Ontario");
        assert_eq!(full_name("Bavaria", "Germany"), "Bavaria");
        let s = parse_nominatim(br#"{"place_id":1,"address":{"state":"Maryland","ISO3166-2-lvl4":"US-MD","country":"United States","country_code":"us"}}"#);
        assert_eq!(s, Some(Sample { country: "United States".into(), area: "Maryland".into() }));
        assert_eq!(parse_nominatim(br#"{"error":"Unable to geocode"}"#), None);
    }

    fn wait_idle(r: &RegionLookup, spins: usize) {
        for _ in 0..spins {
            std::thread::sleep(Duration::from_millis(10));
            if r.state.lock().unwrap().points.is_empty() && r.pending() == 0 {
                break;
            }
        }
    }

    #[test]
    fn refused_points_are_not_cached_as_empty() {
        let dir = temp("refused");
        let r = Arc::new(RegionLookup::with_timing(&dir, Arc::new(|_, _| Err(GeocodeError::Other)), Duration::from_millis(1), Duration::from_millis(1)));
        assert_eq!(r.region("FN20", "United States", false), None);
        wait_idle(&r, 100);
        std::thread::sleep(Duration::from_millis(50));
        assert!(r.state.lock().unwrap().cache.is_empty());
        assert!(!dir.join("regions.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn open_sea_is_cached_as_empty() {
        let dir = temp("sea");
        let r = Arc::new(RegionLookup::with_timing(&dir, Arc::new(|_, _| Ok(None)), Duration::from_millis(1), Duration::from_millis(1)));
        assert_eq!(r.region("FN20", "United States", false), None);
        for _ in 0..200 {
            if r.version() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(r.state.lock().unwrap().cache.get("FN20"), Some(&Vec::new()));
        let _ = std::fs::remove_dir_all(dir);
    }
}

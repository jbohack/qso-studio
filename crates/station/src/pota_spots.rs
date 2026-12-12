//! Optional, manually refreshed public POTA spots. They are advisory data and
//! have no access to the sequencer or the log.

use crate::core::Job;
use crate::files;
use crate::pota;
use crate::web::ActionResult;
use chrono::{DateTime, NaiveDateTime};
use qso_common::Calls;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Read;
use std::sync::mpsc::Sender;
use std::time::Duration;

const URL: &str = "https://api.pota.app/spot/activator";
const REFRESH_INTERVAL: f64 = 60.0;
const MAX_AGE: f64 = 30.0 * 60.0;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_SPOTS: usize = 250;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpot {
    activator: String,
    reference: String,
    spot_time: String,
    frequency: String,
    mode: String,
    name: Option<String>,
    park_name: Option<String>,
    source: Option<String>,
    comments: Option<String>,
    invalid: Option<Value>,
    expire: Option<i64>,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Spot {
    call: String,
    park: String,
    name: String,
    source: String,
    mode: String,
    khz: f64,
    at: f64,
    expires: f64,
    park_at: Option<[f64; 2]>,
}

#[derive(Clone, Default)]
pub(crate) struct Spots {
    generation: u64,
    refresh_at: Option<f64>,
    fetched_at: Option<f64>,
    loading: bool,
    error: bool,
    items: Vec<Spot>,
}

impl Spots {
    pub(crate) fn clear(&mut self) {
        self.generation += 1;
        self.fetched_at = None;
        self.loading = false;
        self.error = false;
        self.items.clear();
    }

    pub(crate) fn install(&mut self, generation: u64, result: Result<Vec<Spot>, ()>, now: f64) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        self.error = result.is_err();
        if let Ok(items) = result {
            self.items = items;
            self.fetched_at = Some(now);
        }
    }

    pub(crate) fn view(&self, now: f64) -> Value {
        let items: Vec<_> = self.items.iter().filter(|spot| spot.expires > now).collect();
        json!({
            "items": items,
            "loading": self.loading,
            "error": self.error,
            "fetchedAt": self.fetched_at,
            "refreshAt": self.refresh_at.map(|at| at + REFRESH_INTERVAL),
        })
    }
}

pub(crate) fn refresh(spots: &mut Spots, jobs: &Sender<Job>, now: f64) -> ActionResult {
    if files::simulate() {
        return ActionResult::fail("Public spot requests are disabled in a dry run");
    }
    if spots.loading {
        return ActionResult::fail("A POTA spot request is in progress");
    }
    if spots.refresh_at.is_some_and(|at| now - at < REFRESH_INTERVAL) {
        return ActionResult::fail("Wait one minute between POTA spot requests");
    }

    let jobs = jobs.clone();
    let generation = spots.generation + 1;
    let request = std::thread::Builder::new().name("pota-spots".into()).spawn(move || {
        let result = load();
        let _ = jobs.send(Box::new(move |me| pota::install_spots(me, generation, result)));
    });
    if request.is_err() {
        return ActionResult::fail("Couldn't start the POTA spot request");
    }
    spots.generation = generation;
    spots.refresh_at = Some(now);
    spots.loading = true;
    spots.error = false;
    ActionResult::ok()
}

fn load() -> Result<Vec<Spot>, ()> {
    // The fixed endpoint is contacted without a call, grid, API key, or redirect.
    let response = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(6))
        .redirects(0)
        .build()
        .get(URL)
        .set("Accept", "application/json")
        .set("User-Agent", concat!("QSO-Studio/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|_| ())?;
    let mut data = Vec::new();
    response.into_reader().take(MAX_BYTES + 1).read_to_end(&mut data).map_err(|_| ())?;
    if data.len() as u64 > MAX_BYTES {
        return Err(());
    }
    parse(&data, qso_common::now())
}

fn parse(data: &[u8], now: f64) -> Result<Vec<Spot>, ()> {
    let raw = serde_json::from_slice::<Vec<Value>>(data).map_err(|_| ())?;
    let mut items: Vec<_> =
        raw.into_iter().filter_map(|value| serde_json::from_value::<RawSpot>(value).ok()).filter_map(|raw| spot(raw, now)).collect();
    items.sort_by(|left, right| right.at.total_cmp(&left.at));
    let mut seen = HashSet::new();
    items.retain(|spot| seen.insert((spot.call.clone(), spot.park.clone())));
    items.truncate(MAX_SPOTS);
    Ok(items)
}

fn spot(raw: RawSpot, now: f64) -> Option<Spot> {
    if raw.invalid.is_some_and(|value| value != false && value != 0)
        || raw
            .comments
            .as_ref()
            .is_some_and(|value| value.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| word.eq_ignore_ascii_case("QRT")))
    {
        return None;
    }
    let call = raw.activator.trim().to_ascii_uppercase();
    if !Calls::is_callsign(&call) {
        return None;
    }
    let park = pota::reference(&raw.reference)?;
    let khz: f64 = raw.frequency.trim().parse().ok()?;
    if !khz.is_finite() || khz <= 0.0 || khz > 300_000_000.0 {
        return None;
    }
    let at = DateTime::parse_from_rfc3339(&raw.spot_time)
        .map(|stamp| stamp.timestamp())
        .or_else(|_| NaiveDateTime::parse_from_str(&raw.spot_time, "%Y-%m-%dT%H:%M:%S%.f").map(|stamp| stamp.and_utc().timestamp()))
        .ok()? as f64;
    let expires = (at + MAX_AGE).min(now + raw.expire.map_or(MAX_AGE, |value| value as f64));
    if at > now + 60.0 || expires <= now {
        return None;
    }
    let park_at = raw
        .latitude
        .zip(raw.longitude)
        .filter(|(lat, lon)| (-90.0..=90.0).contains(lat) && (-180.0..=180.0).contains(lon))
        .map(|(lat, lon)| [lat, lon]);
    Some(Spot {
        call,
        park,
        name: bounded(raw.name.or(raw.park_name).as_deref().unwrap_or(""), 100),
        source: bounded(raw.source.as_deref().unwrap_or(""), 32),
        mode: bounded(&raw.mode, 12).to_ascii_uppercase(),
        khz,
        at,
        expires,
        park_at,
    })
}

fn bounded(value: &str, count: usize) -> String {
    value.trim().chars().filter(|c| !c.is_control()).take(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_spots_are_bounded_deduplicated_and_expire() {
        let now = 1_776_000_000.0;
        let date = DateTime::from_timestamp(now as i64 - 30, 0).unwrap().to_rfc3339();
        let spot = |call: &str, remarks: &str, expire: i64| {
            json!({
                "activator": call, "reference": "US-12345", "spotTime": date,
                "frequency": "14074", "mode": "FT8", "comments": remarks,
                "expire": expire, "latitude": 40.5, "longitude": -73.0,
            })
        };
        let spots = json!([
            spot("K1ABC", "", 30), spot("K1ABC", "", 30),
            spot("K2ABC", "QRT! Thanks", 30), spot("K3ABC", "", 0),
            spot("<not-a-call>", "", 30), {"bad": "row"},
        ]);
        let items = parse(&serde_json::to_vec(&spots).unwrap(), now).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].park_at, Some([40.5, -73.0]));
        let mut state = Spots::default();
        state.install(0, Ok(items), now);
        assert_eq!(state.view(now)["items"].as_array().unwrap().len(), 1);
        assert!(state.view(now + 31.0)["items"].as_array().unwrap().is_empty());
        assert!(parse(b"{}", now).is_err());
    }
}

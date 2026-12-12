//! Optional, manually refreshed public POTA and SOTA spots. They are advisory
//! data and have no access to the sequencer or the log.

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

const POTA_URL: &str = "https://api.pota.app/spot/activator";
// The Spothole public API explicitly supports third-party clients and carries
// SOTA spots. See https://spothole.app/help/usage/clients and /apidocs.
const SOTA_URL: &str = concat!(
    "https://spothole.app/api/v3/spots?source=SOTA&activity=SOTA&limit=500&max_age=1800&allow_qrt=true",
    "&fields=dx_call,activity_refs,freq,mode,mode_source,time,received_time,source,qrt"
);
const STALE_AFTER: f64 = 5.0 * 60.0;
const MAX_AGE: f64 = 30.0 * 60.0;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_SPOTS: usize = 250;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PotaSpot {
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

#[derive(Deserialize)]
struct SummitSpot {
    dx_call: String,
    activity_refs: Vec<SummitRef>,
    freq: Option<f64>,
    mode: Option<String>,
    mode_source: Option<String>,
    time: f64,
    received_time: f64,
    source: String,
    qrt: bool,
}

#[derive(Deserialize)]
struct SummitRef {
    activity: String,
    id: String,
    name: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Program {
    Pota,
    Sota,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Self::Pota => "POTA",
            Self::Sota => "SOTA",
        }
    }

    fn interval(self) -> f64 {
        match self {
            Self::Pota => 60.0,
            Self::Sota => 120.0,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Spot {
    program: Program,
    reference: String,
    call: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    park: Option<String>,
    name: String,
    source: String,
    mode: String,
    band: String,
    khz: f64,
    at: f64,
    expires: f64,
    park_at: Option<[f64; 2]>,
    #[serde(skip)]
    qrt: bool,
}

pub(crate) struct Update {
    items: Vec<Spot>,
    received_since: Option<f64>,
}

#[derive(Clone, Default)]
pub(crate) struct Spots {
    pota: Feed,
    sota: Feed,
}

#[derive(Clone, Default)]
struct Feed {
    generation: u64,
    refresh_at: Option<f64>,
    fetched_at: Option<f64>,
    loading: bool,
    error: bool,
    items: Vec<Spot>,
    received_since: Option<f64>,
}

impl Spots {
    pub(crate) fn clear(&mut self) {
        self.pota.clear();
        self.sota.clear();
    }

    fn feed_mut(&mut self, program: Program) -> &mut Feed {
        match program {
            Program::Pota => &mut self.pota,
            Program::Sota => &mut self.sota,
        }
    }

    pub(crate) fn install(&mut self, program: Program, generation: u64, result: Result<Update, ()>, now: f64) -> bool {
        self.feed_mut(program).install(generation, result, now)
    }

    pub(crate) fn view(&self, now: f64) -> Value {
        self.pota.view(Program::Pota, now)
    }

    pub(crate) fn view_sota(&self, now: f64) -> Value {
        self.sota.view(Program::Sota, now)
    }
}

impl Feed {
    fn clear(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            refresh_at: self.refresh_at,
            ..Self::default()
        };
    }

    fn install(&mut self, generation: u64, result: Result<Update, ()>, now: f64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading = false;
        self.error = result.is_err();
        if let Ok(update) = result {
            self.items = update.items;
            self.received_since = update.received_since;
            self.fetched_at = Some(now);
        }
        true
    }

    fn view(&self, program: Program, now: f64) -> Value {
        let items: Vec<_> = self.items.iter().filter(|spot| spot.expires > now && !spot.qrt).collect();
        json!({
            "items": items,
            "loading": self.loading,
            "error": self.error,
            "fetchedAt": self.fetched_at,
            "refreshAt": self.refresh_at.map(|at| at + program.interval()),
            "stale": self.fetched_at.is_some_and(|at| self.error || now - at >= STALE_AFTER),
        })
    }
}

pub(crate) fn refresh(spots: &mut Spots, program: Program, jobs: &Sender<Job>, now: f64) -> ActionResult {
    if files::simulate() {
        return ActionResult::fail("Public spot requests are disabled in a dry run");
    }
    let spots = spots.feed_mut(program);
    let name = program.name();
    if spots.loading {
        return ActionResult::fail(format!("A {name} spot request is in progress"));
    }
    if spots.refresh_at.is_some_and(|at| now - at < program.interval()) {
        return ActionResult::fail(format!("Wait {} seconds between {name} spot requests", program.interval()));
    }

    let jobs = jobs.clone();
    let generation = spots.generation + 1;
    let received_since = spots.received_since.filter(|at| now - at < MAX_AGE && *at <= now + 60.0);
    let previous = if received_since.is_some() {
        spots.items.clone()
    } else {
        Vec::new()
    };
    let request = std::thread::Builder::new().name(format!("{name}-spots")).spawn(move || {
        let result = load(program, received_since, previous);
        let _ = jobs.send(Box::new(move |me| pota::install_spots(me, program, generation, result)));
    });
    if request.is_err() {
        return ActionResult::fail(format!("Couldn't start the {name} spot request"));
    }
    spots.generation = generation;
    spots.refresh_at = Some(now);
    spots.loading = true;
    ActionResult::ok()
}

fn load(program: Program, received_since: Option<f64>, previous: Vec<Spot>) -> Result<Update, ()> {
    // These fixed endpoints are contacted without a callsign, grid, API key,
    // or redirect. The SOTA cursor is a timestamp from the public feed.
    let url = match program {
        Program::Pota => POTA_URL,
        Program::Sota => SOTA_URL,
    };
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(6)).redirects(0).build();
    let mut request = agent
        .get(url)
        .set("Accept", "application/json")
        .set("User-Agent", concat!("QSO-Studio/", env!("CARGO_PKG_VERSION")));
    if let Some(at) = received_since {
        request = request.query("received_since", &at.to_string());
    }
    let response = request.call().map_err(|_| ())?;
    let mut data = Vec::new();
    response
        .into_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| ())?;
    if data.len() as u64 > MAX_BYTES {
        return Err(());
    }
    parse(program, &data, received_since, previous, qso_common::now())
}

fn parse(program: Program, data: &[u8], received_since: Option<f64>, previous: Vec<Spot>, now: f64) -> Result<Update, ()> {
    let raw = serde_json::from_slice::<Vec<Value>>(data).map_err(|_| ())?;
    let mut update = Update {
        items: Vec::new(),
        received_since,
    };
    match program {
        Program::Pota => {
            update.items = raw
                .into_iter()
                .filter_map(|value| serde_json::from_value::<PotaSpot>(value).ok())
                .filter_map(|raw| pota_spot(raw, now))
                .collect();
        }
        Program::Sota => {
            let has_rows = !raw.is_empty();
            let mut recognized = false;
            for raw in raw
                .into_iter()
                .filter_map(|value| serde_json::from_value::<SummitSpot>(value).ok())
            {
                recognized = true;
                if raw.source != "SOTA" || raw.received_time <= 0.0 || raw.received_time > now + 60.0 {
                    continue;
                }
                update.received_since = Some(update.received_since.unwrap_or(0.0).max(raw.received_time));
                update.items.extend(summit_spots(raw, now));
            }
            if has_rows && !recognized {
                return Err(());
            }
        }
    }
    // Sort and merge in the worker. A QRT update suppresses only the matching
    // call and reference. Keeping the tombstone prevents a delayed older
    // update from restoring an activation that has already ended.
    update.items.extend(previous.into_iter().filter(|spot| spot.expires > now));
    update.items.sort_by(|left, right| right.at.total_cmp(&left.at));
    let mut seen = HashSet::new();
    update
        .items
        .retain(|spot| seen.insert((spot.call.clone(), spot.reference.clone())));
    update.items.truncate(MAX_SPOTS);
    Ok(update)
}

fn pota_spot(raw: PotaSpot, now: f64) -> Option<Spot> {
    if raw.invalid.is_some_and(|value| value != false && value != 0)
        || raw.comments.as_ref().is_some_and(|value| {
            value
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word.eq_ignore_ascii_case("QRT"))
        })
    {
        return None;
    }
    let call = spot_call(&raw.activator)?;
    let park = pota::reference(&raw.reference)?;
    let khz: f64 = raw.frequency.trim().parse().ok()?;
    if !valid_frequency(khz) {
        return None;
    }
    let at = DateTime::parse_from_rfc3339(&raw.spot_time)
        .map(|stamp| stamp.timestamp())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(&raw.spot_time, "%Y-%m-%dT%H:%M:%S%.f").map(|stamp| stamp.and_utc().timestamp())
        })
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
        program: Program::Pota,
        reference: park.clone(),
        call,
        park: Some(park),
        name: bounded(raw.name.or(raw.park_name).as_deref().unwrap_or(""), 100),
        source: bounded(raw.source.as_deref().unwrap_or(""), 32),
        mode: bounded(&raw.mode, 12).to_ascii_uppercase(),
        band: qso_common::Bands::name((khz * 1000.0).round() as u64),
        khz,
        at,
        expires,
        park_at,
        qrt: false,
    })
}

fn summit_spots(raw: SummitSpot, now: f64) -> Vec<Spot> {
    let at = raw.time;
    let expires = at + MAX_AGE;
    let Some(call) = spot_call(&raw.dx_call) else {
        return Vec::new();
    };
    let khz = raw.freq.unwrap_or(0.0) / 1000.0;
    if (!raw.qrt && !valid_frequency(khz)) || at > now + 60.0 || expires <= now {
        return Vec::new();
    }
    // The relay may infer modes via a comment or band plan. Only expose the
    // reported mode as a mode the station could have used.
    let mode = if raw.mode_source.as_deref() == Some("SPOT") {
        bounded(raw.mode.as_deref().unwrap_or(""), 12).to_ascii_uppercase()
    } else {
        String::new()
    };
    raw.activity_refs
        .into_iter()
        .filter(|reference| reference.activity == "SOTA")
        .filter_map(|reference| {
            Some(Spot {
                program: Program::Sota,
                reference: pota::summit_reference(&reference.id)?,
                call: call.clone(),
                park: None,
                name: bounded(reference.name.as_deref().unwrap_or(""), 100),
                source: "SOTA via Spothole".into(),
                mode: mode.clone(),
                band: qso_common::Bands::name((khz * 1000.0).round() as u64),
                khz,
                at,
                expires,
                park_at: None,
                qrt: raw.qrt,
            })
        })
        .collect()
}

fn spot_call(value: &str) -> Option<String> {
    let call = value.trim().to_ascii_uppercase();
    (Calls::is_callsign(&call) && call.split('/').all(|part| !part.is_empty())).then_some(call)
}

fn valid_frequency(khz: f64) -> bool {
    khz.is_finite() && khz > 0.0 && khz <= 300_000_000.0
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
        let mut state = Spots::default();
        let result = parse(Program::Pota, &serde_json::to_vec(&spots).unwrap(), None, Vec::new(), now);
        assert!(state.install(Program::Pota, 0, result, now));
        let items = state.view(now)["items"].as_array().unwrap().clone();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["program"], "POTA");
        assert_eq!(items[0]["park"], "US-12345");
        assert_eq!(items[0]["reference"], "US-12345");
        assert_eq!(items[0]["parkAt"], json!([40.5, -73.0]));
        assert!(state.view(now + 31.0)["items"].as_array().unwrap().is_empty());
        assert!(parse(Program::Pota, b"{}", None, Vec::new(), now).is_err());
    }

    fn summit(call: &str, reference: &str, at: f64, frequency: f64) -> Value {
        json!({
            "dx_call": call,
            "activity_refs": [{"activity": "SOTA", "id": reference, "name": "Example Summit"}],
            "freq": frequency, "mode": "FT8", "mode_source": "SPOT",
            "time": at, "received_time": at + 5.0, "source": "SOTA", "qrt": false,
        })
    }

    fn read(rows: Value, now: f64) -> Result<Update, ()> {
        parse(Program::Sota, &serde_json::to_vec(&rows).unwrap(), None, Vec::new(), now)
    }

    #[test]
    fn summit_spots_preserve_separate_references_and_ignore_spoofed_or_invalid_rows() {
        let now = 1_776_000_000.0;
        let valid = summit("W6/K1ABC/P", "W6/CT-126", now - 10.0, 14_074_000.0);
        let mut spoofed = summit("K2ABC", "W6/CT-126", now - 10.0, 14_074_000.0);
        spoofed["source"] = json!("Cluster");
        let rows = json!([
            valid,
            spoofed,
            summit("W6/K1ABC/P", "W6/CT-127", now - 30.0, 7_074_000.0),
            summit("W6/K1ABC/P", "W6/CT-126", now - 60.0, 21_074_000.0),
            summit("K3ABC", "../CT-126", now - 10.0, 14_074_000.0),
            summit("K4ABC", "W6/CT-123", now - 10.0, -14_074_000.0),
            summit("K5ABC", "W6/CT-123", now + 90.0, 14_074_000.0),
            summit("K6ABC", "W6/CT-123", now - 2000.0, 14_074_000.0),
            summit("<K7ABC>", "W6/CT-123", now - 10.0, 14_074_000.0),
        ]);
        let mut state = Spots::default();
        assert!(state.install(Program::Sota, 0, read(rows, now), now));
        let view = state.view_sota(now);
        let items = view["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            json!({
                "program": "SOTA", "reference": "W6/CT-126", "call": "W6/K1ABC/P",
                "name": "Example Summit", "source": "SOTA via Spothole", "mode": "FT8",
                "band": "20m", "khz": 14_074.0, "at": now - 10.0, "expires": now - 10.0 + MAX_AGE, "parkAt": null,
            })
        );
        assert_eq!(items[1]["reference"], "W6/CT-127");
        assert_eq!(state.view(now)["items"], json!([]));
    }

    #[test]
    fn summit_refresh_merges_changes_and_removes_qrt_without_losing_the_other_summit() {
        let now = 1_776_000_000.0;
        let mut feed = Feed::default();
        let rows = json!([
            summit("K1ABC", "W6/CT-126", now - 20.0, 14_074_000.0),
            summit("K1ABC", "W6/CT-127", now - 20.0, 14_074_000.0),
        ]);
        assert!(feed.install(0, read(rows, now), now));
        assert_eq!(feed.received_since, Some(now - 15.0));
        let mut qrt = summit("K1ABC", "W6/CT-127", now, 0.0);
        qrt["qrt"] = json!(true);
        qrt["freq"] = Value::Null;
        let mut changed = summit("K1ABC", "W6/CT-126", now, 7_074_000.0);
        changed["mode_source"] = json!("BANDPLAN");
        let data = serde_json::to_vec(&json!([changed, qrt])).unwrap();
        let result = parse(Program::Sota, &data, feed.received_since, feed.items.clone(), now + 10.0);
        assert!(feed.install(0, result, now + 10.0));
        let view = feed.view(Program::Sota, now + 10.0);
        let items = view["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["khz"], 7_074.0);
        assert_eq!(items[0]["mode"], "");
        assert_eq!(feed.received_since, Some(now + 5.0));

        let mut late = summit("K1ABC", "W6/CT-127", now - 9.0, 14_074_000.0);
        late["received_time"] = json!(now + 12.0);
        let data = serde_json::to_vec(&json!([late])).unwrap();
        let result = parse(Program::Sota, &data, feed.received_since, feed.items.clone(), now + 20.0);
        assert!(feed.install(0, result, now + 20.0));
        assert_eq!(feed.view(Program::Sota, now + 20.0)["items"], json!(items));
    }

    #[test]
    fn failed_refresh_keeps_only_unexpired_cached_spots_and_privacy_cancels_results() {
        let now = 1_776_000_000.0;
        let mut state = Spots::default();
        let rows = json!([summit("K1ABC", "W6/CT-126", now - 20.0, 14_074_000.0)]);
        let update = read(rows.clone(), now);
        assert!(state.install(Program::Sota, 0, update, now));
        let cached = state.view_sota(now);
        assert_eq!(cached["stale"], false);
        assert_eq!(state.view_sota(now + STALE_AFTER)["stale"], true);

        let changed_schema = read(json!([{"unrecognized": "row"}]), now + 40.0);
        assert!(changed_schema.is_err());
        assert!(state.install(Program::Sota, 0, changed_schema, now + 40.0));
        let offline = state.view_sota(now + 40.0);
        assert_eq!(offline["stale"], true);
        assert_eq!(offline["error"], true);
        assert_eq!(offline["items"], cached["items"]);
        assert_eq!(offline["fetchedAt"], now);
        assert_eq!(state.view_sota(now + MAX_AGE)["items"], json!([]));

        state.clear();
        assert!(!state.install(Program::Sota, 0, read(rows, now), now + 50.0));
        assert_eq!(state.view_sota(now + 50.0)["items"], json!([]));
        assert_eq!(state.view_sota(now + 50.0)["fetchedAt"], Value::Null);
    }
}

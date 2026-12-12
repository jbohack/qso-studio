//! On-air activation labels are held in memory. Progress and ADIF exports come
//! from the station's committed log, including contacts recovered on restart.

use crate::core::{Inner, Job};
use crate::files;
use crate::settings::Settings;
use crate::web::ActionResult;
use chrono::{NaiveDate, NaiveTime};
use qso_common::{adif, Calls, FtxMode};
use qso_ftx::QSORecord;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::Arc;

const TARGET_QSOS: usize = 10;
const PARTNER_WINDOW: f64 = 15.0 * 60.0;

#[derive(Clone, Serialize, Eq, Ord, PartialEq, PartialOrd)]
struct ParkDay {
    date: String,
    park: String,
    location: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Station {
    call: String,
    grid: String,
}

impl Station {
    fn read(s: &Settings) -> Self {
        Self { call: s.my_call.trim().to_ascii_uppercase(), grid: s.my_grid.trim().to_ascii_uppercase() }
    }

    fn matches(&self, s: &Settings) -> bool {
        !s.privacy_mode && self.call.eq_ignore_ascii_case(s.my_call.trim()) && self.grid.eq_ignore_ascii_case(s.my_grid.trim())
    }
}

#[derive(Clone)]
struct Activation {
    station: Station,
    day: ParkDay,
    started: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartActivation {
    station: Station,
    date: String,
    park: String,
    #[serde(default)]
    location: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmPartner {
    station: Station,
    call: String,
    park: String,
    band: String,
    mode: String,
}

#[derive(Clone)]
struct Partner {
    station: Station,
    call: String,
    park: String,
    band: String,
    mode: FtxMode,
    expires: f64,
}

#[derive(Clone, Default)]
pub(crate) struct Pota {
    active: Option<Activation>,
    partner: Option<Partner>,
    index: Option<Result<Arc<Index>, ()>>,
    revision: u64,
    spots: crate::pota_spots::Spots,
}

type Fields = Vec<(&'static str, String)>;

#[derive(Default)]
pub(crate) struct Attribution {
    fields: Fields,
    consume_partner: bool,
}

impl Attribution {
    pub(crate) fn log_record(&self, ordinary: &str, fields: &Fields) -> String {
        if self.fields.is_empty() {
            return ordinary.to_string();
        }
        let mut fields = fields.clone();
        fields.extend_from_slice(&self.fields);
        adif::record(&fields)
    }
}

impl Pota {
    fn active(&self, s: &Settings, at: f64) -> Option<&Activation> {
        self.active.as_ref().filter(|a| a.station.matches(s) && at >= a.started && files::utc_day(at) == a.day.date)
    }

    fn partner(&self, s: &Settings, now: f64) -> Option<&Partner> {
        self.partner.as_ref().filter(|p| p.station.matches(s) && p.expires > now)
    }

    pub(crate) fn discard_changed_station(&mut self, s: &Settings) {
        if self.active.as_ref().is_some_and(|a| !a.station.matches(s)) || self.partner.as_ref().is_some_and(|p| !p.station.matches(s))
        {
            self.active = None;
            self.partner = None;
            self.revision += 1;
        }
        if s.privacy_mode {
            self.spots.clear();
        }
    }

    pub(crate) fn attribution(&self, s: &Settings, q: &QSORecord) -> Attribution {
        let mut result = Attribution::default();
        let call = Calls::clean(&q.call);
        // POTA requires direct operator action for each contact, which the
        // sequencer marks for explicit Call/Answer and one-shot Manual CQ.
        if !q.manual || !valid_band(&q.band) || !Calls::is_callsign(&call) || s.my_call.eq_ignore_ascii_case(&call) {
            return result;
        }
        if let Some(a) = self.active(s, q.start) {
            add_own_park(&mut result.fields, &a.day.park, &a.day.location);
        }
        if let Some(p) = self.partner(s, q.end).filter(|p| p.call == call && p.band == q.band && p.mode == q.mode) {
            add_partner_park(&mut result.fields, &p.park);
            result.consume_partner = true;
        }
        result
    }

    pub(crate) fn queued(&mut self, attribution: Attribution) {
        if attribution.consume_partner {
            self.partner = None;
            self.revision += 1;
        }
    }

    pub(crate) fn install_log(&mut self, index: Result<Index, ()>) {
        self.index = Some(index.map(Arc::new));
        self.revision += 1;
    }

    pub(crate) fn state(&self, s: &Settings, now: f64, local: bool) -> Value {
        if !local || s.privacy_mode {
            return Value::Null;
        }
        let date = files::utc_day(now);
        let active = self.active(s, now);
        let partner = self.partner(s, now);
        json!({
            "revision": self.revision,
            "date": date,
            "activePark": active.map(|a| &a.day.park),
            "partner": partner.map(|p| &p.park),
        })
    }

    pub(crate) fn view(&self, s: &Settings, now: f64) -> Value {
        let active = self.active(s, now);
        let partner = self.partner(s, now);
        let station = Station::read(s);
        let days = self.index().and_then(|i| i.stations.get(&station.call));
        let history: Vec<_> = days.into_iter().flat_map(|days| days.iter().rev()).map(|(day, progress)| progress.view(day)).collect();
        let current = active.map(|active| {
            days.and_then(|days| days.get(&active.day))
                .map(|progress| progress.view(&active.day))
                .unwrap_or_else(|| Progress::default().view(&active.day))
        });
        json!({
            "current": current,
            "history": history,
            "logStatus": match self.index { Some(Ok(_)) => "ready", Some(Err(())) => "error", None => "loading" },
            "partner": partner.map(|p| json!({"call": p.call, "park": p.park, "band": p.band, "mode": p.mode.name(), "expires": p.expires})),
            "target": TARGET_QSOS,
            "validCall": Calls::is_callsign(&station.call),
            "spots": self.spots.view(now),
            "simulate": files::simulate(),
        })
    }

    fn index(&self) -> Option<&Index> {
        self.index.as_ref()?.as_deref().ok()
    }

    pub(crate) fn export(&self, s: &Settings, q: &HashMap<String, String>) -> Option<Vec<u8>> {
        let key = ParkDay {
            date: q.get("date")?.clone(),
            park: q.get("park")?.clone(),
            location: q.get("location").cloned().unwrap_or_default(),
        };
        let station = Station::read(s);
        let progress = self.index()?.stations.get(&station.call)?.get(&key)?;
        // The callsign is a validated ADIF call but a slash is unsafe in a filename.
        let suffix = format!("{}@{}-{}", station.call.replace('/', "-"), key.park, key.date);
        let filename = if key.location.is_empty() { format!("{suffix}.adi") } else { format!("{suffix}-{}.adi", key.location) };
        let body = adif::HEADER.to_string() + &progress.records;
        serde_json::to_vec(&json!({"filename": filename, "adif": body})).ok()
    }
}

pub(crate) fn perform(me: &mut Inner, action: &str, value: Option<&str>, jobs: &Sender<Job>) -> ActionResult {
    if me.s.privacy_mode {
        return ActionResult::fail("Turn off Privacy mode to use Parks on the Air");
    }
    let now = qso_common::now();
    let station = Station::read(&me.s);
    match action {
        "potaStart" => {
            if !Calls::is_callsign(&station.call) {
                return ActionResult::fail("Set your station callsign in Settings first");
            }
            if me.running || me.transmitting || me.tuning || me.tx_queued() || me.engine.target().is_some() {
                return ActionResult::fail("Stop operating before starting an activation");
            }
            if me.pota.active(&me.s, now).is_some() {
                return ActionResult::fail("End the current activation before starting another");
            }
            let Some(form) = value.and_then(|v| serde_json::from_str::<StartActivation>(v).ok()) else {
                return ActionResult::fail("Provide your confirmed park reference");
            };
            let date = files::utc_day(now);
            if !form.station.matches(&me.s) || form.date != date {
                return ActionResult::fail("The station or UTC date changed. Confirm the activation again");
            }
            let Some(park) = reference(&form.park) else {
                return ActionResult::fail("Enter a park reference like US-0123 or US-12345");
            };
            let Some(location) = location_code(&form.location) else {
                return ActionResult::fail("Enter a POTA location code like US-CA, or leave it blank");
            };
            me.pota.active = Some(Activation { station, day: ParkDay { date, park: park.clone(), location }, started: now });
            me.pota.partner = None;
            me.pota.revision += 1;
            ActionResult::ok_with(format!("POTA logging active for {park}"))
        }
        "potaEnd" => {
            me.pota.active = None;
            me.pota.partner = None;
            me.pota.revision += 1;
            ActionResult::ok_with("POTA activation ended")
        }
        "potaConfirmPartner" => {
            if !Calls::is_callsign(&station.call) {
                return ActionResult::fail("Set your station callsign in Settings first");
            }
            let Some(form) = value.and_then(|v| serde_json::from_str::<ConfirmPartner>(v).ok()) else {
                return ActionResult::fail("Provide the other station's callsign and confirmed park");
            };
            if !form.station.matches(&me.s) {
                return ActionResult::fail("The station changed. Check the callsign and confirm again");
            }
            let mode = me.mode();
            if form.band != me.band() || form.mode != mode.name() || !valid_band(&form.band) {
                return ActionResult::fail("The station band or mode changed. Check it and confirm again");
            }
            let call = form.call.trim().to_ascii_uppercase();
            if !Calls::is_callsign(&call) || call == station.call {
                return ActionResult::fail("Enter the other station's exact callsign");
            }
            let Some(park) = reference(&form.park) else {
                return ActionResult::fail("Enter a park reference like US-0123 or US-12345");
            };
            if me.pota.active(&me.s, now).is_some_and(|a| a.day.park == park) {
                return ActionResult::fail("Enter the other station's park, distinct from yours");
            }
            me.pota.partner = Some(Partner { station, call, park, band: form.band, mode, expires: now + PARTNER_WINDOW });
            me.pota.revision += 1;
            ActionResult::ok_with("Confirmed park for the next matching QSO")
        }
        "potaClearPartner" => {
            me.pota.partner = None;
            me.pota.revision += 1;
            ActionResult::ok()
        }
        "potaRefreshSpots" => {
            let result = crate::pota_spots::refresh(&mut me.pota.spots, jobs, now);
            me.pota.revision += 1;
            result
        }
        _ => ActionResult::fail("Unknown Parks on the Air action"),
    }
}

pub(crate) fn install_spots(me: &mut Inner, generation: u64, result: Result<Vec<crate::pota_spots::Spot>, ()>) {
    me.pota.spots.install(generation, result, qso_common::now());
    me.pota.revision += 1;
}

pub(crate) fn reference(value: &str) -> Option<String> {
    let (country, number) = value.trim().split_once('-')?;
    ((1..=4).contains(&country.len())
        && country.bytes().all(|b| b.is_ascii_alphanumeric())
        && (4..=5).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{}-{number}", country.to_ascii_uppercase()))
}

fn location_code(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        return Some(value);
    }
    let (program, region) = value.split_once('-')?;
    (program.len() == 2
        && program.bytes().all(|b| b.is_ascii_uppercase())
        && (1..=3).contains(&region.len())
        && region.bytes().all(|b| b.is_ascii_alphanumeric()))
    .then_some(value)
}

fn add_own_park(fields: &mut Fields, park: &str, location: &str) {
    let reference = if location.is_empty() { park.into() } else { format!("{park}@{location}") };
    fields.extend([("my_sig", "POTA".into()), ("my_sig_info", park.into()), ("my_pota_ref", reference)]);
}

fn add_partner_park(fields: &mut Fields, park: &str) {
    fields.extend([("sig", "POTA".into()), ("sig_info", park.into()), ("pota_ref", park.into())]);
}

#[derive(Default)]
struct Progress {
    // POTA counts a contact once per UTC day, band, mode and partner park.
    qsos: HashSet<(String, String, String, String)>,
    park_to_park: usize,
    records: String,
}

impl Progress {
    fn view(&self, day: &ParkDay) -> Value {
        json!({"day": day, "qsos": self.qsos.len(), "parkToPark": self.park_to_park})
    }
}

#[derive(Default)]
pub(crate) struct Index {
    stations: HashMap<String, BTreeMap<ParkDay, Progress>>,
}

impl Index {
    pub(crate) fn load(path: &Path) -> Result<Self, ()> {
        match fs::read(path) {
            Ok(bytes) => Ok(Self::parse(&bytes, &files::utc_day(qso_common::now()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(()),
        }
    }

    fn parse(bytes: &[u8], today: &str) -> Self {
        let mut index = Self::default();
        for record in adif::parse_strict(bytes) {
            index.insert(&record, today);
        }
        index
    }

    fn insert(&mut self, record: &HashMap<String, String>, today: &str) -> Option<()> {
        let field = |key: &str| record.get(key).map_or("", |v| v.trim());
        let my_ref = field("my_pota_ref");
        let (modern_park, region) = my_ref.split_once('@').unwrap_or((my_ref, ""));
        let park = if field("my_sig").eq_ignore_ascii_case("POTA") { field("my_sig_info") } else { modern_park };
        let park = reference(park)?;
        let location = if modern_park.eq_ignore_ascii_case(&park) { location_code(region)? } else { String::new() };
        let partner = if field("sig").eq_ignore_ascii_case("POTA") {
            field("sig_info")
        } else {
            field("pota_ref").split('@').next().unwrap_or("")
        };
        let partner = reference(partner).filter(|p| p != &park).unwrap_or_default();
        let station = field("station_callsign").to_ascii_uppercase();
        let call = Calls::clean(field("call"));
        let band = field("band").to_ascii_uppercase();
        let mode = adif::mode(record).trim().to_ascii_uppercase();
        let parent = field("mode").to_ascii_uppercase();
        let submode = field("submode").to_ascii_uppercase();
        let date = field("qso_date");
        let time = field("time_on");
        let time_fmt = match time.len() {
            4 => "%H%M",
            6 => "%H%M%S",
            _ => return None,
        };
        if !Calls::is_callsign(&station)
            || !Calls::is_callsign(&call)
            || station == call
            || date.len() != 8
            || !date.bytes().all(|b| b.is_ascii_digit())
            || date > today
            || NaiveDate::parse_from_str(date, "%Y%m%d").is_err()
            || !time.bytes().all(|b| b.is_ascii_digit())
            || NaiveTime::parse_from_str(time, time_fmt).is_err()
            || !valid_band(&band)
            || mode.is_empty()
            || !mode_field(&parent)
            || !mode_field(&submode)
        {
            return None;
        }
        let day = ParkDay { date: date.into(), park, location };
        let progress = self.stations.entry(station.clone()).or_default().entry(day.clone()).or_default();
        if !progress.qsos.insert((call.clone(), band.clone(), mode.clone(), partner.clone())) {
            return None;
        }
        let mut fields =
            vec![("station_callsign", station), ("call", call), ("qso_date", date.into()), ("time_on", time.into()), ("band", band)];
        if matches!(mode.as_str(), "FT4" | "FT2") {
            fields.extend([("mode", "MFSK".into()), ("submode", mode)]);
        } else {
            fields.push(("mode", parent));
            fields.push(("submode", submode));
        }
        add_own_park(&mut fields, &day.park, &day.location);
        if !partner.is_empty() {
            add_partner_park(&mut fields, &partner);
            progress.park_to_park += 1;
        }
        progress.records.push_str(&adif::record(&fields));
        Some(())
    }
}

fn valid_band(band: &str) -> bool {
    let number_len = band.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
    let (number, unit) = band.split_at(number_len);
    ["M", "CM", "MM"].iter().any(|suffix| unit.eq_ignore_ascii_case(suffix))
        && number.len() <= 6
        && number.parse::<f64>().is_ok_and(|n| n > 0.0)
}

fn mode_field(field: &str) -> bool {
    field.len() <= 20 && field.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_log::LocalLog;

    fn station() -> Settings {
        Settings { my_call: "K1ABC".into(), my_grid: "FN42".into(), ..Settings::default() }
    }

    fn record(start: f64) -> QSORecord {
        QSORecord {
            call: "JA1ABC/P".into(),
            grid: "PM95".into(),
            sent: "-10".into(),
            rcvd: "-03".into(),
            start,
            end: start + 45.0,
            band: "20m".into(),
            mode: FtxMode::Ft4,
            dial_hz: 14_080_000,
            tx_freq: 1500,
            manual: true,
            answered_cq: false,
        }
    }

    #[test]
    fn park_attribution_is_contact_scoped_and_expires() {
        let start = 1_776_038_340.0;
        let s = station();
        let day = ParkDay { date: files::utc_day(start), park: "US-0123".into(), location: "US-MA".into() };
        let mut pota = Pota {
            active: Some(Activation { station: Station::read(&s), day, started: start }),
            partner: Some(Partner {
                station: Station::read(&s),
                call: "JA1ABC/P".into(),
                park: "JP-55555".into(),
                band: "20m".into(),
                mode: FtxMode::Ft4,
                expires: start + PARTNER_WINDOW,
            }),
            ..Pota::default()
        };

        let before = pota.attribution(&s, &record(start - 60.0));
        assert!(!before.fields.iter().any(|(k, _)| *k == "my_sig"));
        let mut wrong_qso = record(start);
        wrong_qso.call = "JA1ABC".into();
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        wrong_qso.call = "JA1ABC/P".into();
        wrong_qso.mode = FtxMode::Ft8;
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        wrong_qso.mode = FtxMode::Ft4;
        wrong_qso.band = "40m".into();
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        let result = pota.attribution(&s, &record(start + 10.0));
        let fields: HashMap<_, _> = result.fields.iter().cloned().collect();
        assert_eq!(fields["my_sig_info"], "US-0123");
        assert_eq!(fields["my_pota_ref"], "US-0123@US-MA");
        assert_eq!(fields["sig_info"], "JP-55555");
        assert_eq!(fields["pota_ref"], "JP-55555");
        assert!(result.consume_partner);
        let mut automatic = record(start + 30.0);
        automatic.manual = false;
        assert!(pota.attribution(&s, &automatic).fields.is_empty());
        assert!(!pota.attribution(&s, &record(start + PARTNER_WINDOW)).consume_partner);
        assert!(pota.attribution(&s, &record(start + 86400.0)).fields.is_empty());
        pota.queued(result);
        assert!(!pota.attribution(&s, &record(start + 30.0)).consume_partner);
        let private = Settings { privacy_mode: true, ..s.clone() };
        assert!(pota.attribution(&private, &record(start + 30.0)).fields.is_empty());
        pota.discard_changed_station(&private);
        assert!(pota.attribution(&s, &record(start + 30.0)).fields.is_empty());
    }

    #[test]
    fn durable_activation_export_counts_unique_qsos_by_utc_day_and_location() {
        let path = std::env::temp_dir().join(format!("qso-pota-test-{}", std::process::id())).join("test.adi");
        // Only this test owns these generated files. Starting with a unique filename also
        // protects a previous failed test's files from being mistaken for fresh evidence.
        let path = path.with_file_name(format!("test-{}.adi", crate::core::next_id()));
        let writer = LocalLog::start(path.clone(), |_| ()).unwrap();
        let write = |call: &str, station: &str, date: &str, time: &str, band: &str, location: &str, partner: &str| {
            let mut fields = vec![
                ("station_callsign", station.into()),
                ("call", call.into()),
                ("qso_date", date.into()),
                ("time_on", time.into()),
                ("band", band.into()),
                ("mode", "MFSK".into()),
                ("submode", "FT4".into()),
            ];
            add_own_park(&mut fields, "US-0123", location);
            if !partner.is_empty() {
                add_partner_park(&mut fields, partner);
            }
            assert!(writer.append(adif::record(&fields)));
        };
        write("JA1ABC/P", "K1ABC", "20260401", "010203", "20m", "US-MA", "JP-55555");
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "20m", "US-MA", "JP-55555"); // duplicate
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "40m", "US-MA", "JP-55555"); // another band
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "20m", "US-MA", "JP-55556"); // another counterpart park
        write("W1AAA", "K1ABC", "20260401", "2300", "20m", "US-MA", "");
        write("W1AAA", "K1ABC", "20260401", "2500", "40m", "US-MA", ""); // invalid time
        write("W1AAA", "K1ABC", "20260402", "0000", "20m", "US-MA", ""); // new UTC day
        write("W1AAA", "K1ABC", "20260401", "0203", "20m", "US-NH", ""); // another location
        write("W1AAA", "K9XYZ", "20260401", "0203", "20m", "US-MA", ""); // different station
        writer.flush();

        let mut reopened = Pota::default();
        reopened.install_log(Index::load(&path));
        let s = station();
        let now = 1_776_000_000.0;
        let history = reopened.view(&s, now);
        assert!(history["current"].is_null());
        assert_eq!(history["history"].as_array().unwrap().len(), 3);
        let day = history["history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["day"]["date"] == "20260401" && item["day"]["location"] == "US-MA")
            .unwrap();
        assert_eq!(day["qsos"], 4);
        assert_eq!(day["parkToPark"], 3);
        let query = HashMap::from([
            ("date".into(), "20260401".into()),
            ("park".into(), "US-0123".into()),
            ("location".into(), "US-MA".into()),
        ]);
        let export: Value = serde_json::from_slice(&reopened.export(&s, &query).unwrap()).unwrap();
        assert_eq!(export["filename"], "K1ABC@US-0123-20260401-US-MA.adi");
        let adi = export["adif"].as_str().unwrap();
        let records = adif::parse_strict(adi.as_bytes());
        assert_eq!(records.len(), 4);
        assert_eq!(records[0]["station_callsign"], "K1ABC");
        assert_eq!(records[0]["my_sig"], "POTA");
        assert_eq!(records[0]["my_sig_info"], "US-0123");
        assert_eq!(records[0]["my_pota_ref"], "US-0123@US-MA");
        assert_eq!(records[0]["sig_info"], "JP-55555");
        assert_eq!(records[0]["mode"], "MFSK");
        assert_eq!(records[0]["submode"], "FT4");
        assert!(!adi.contains("2500") && !adi.contains("K9XYZ") && !adi.contains("20260402"));
        drop(writer);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(path.with_extension("lock"));
        let _ = fs::remove_dir(path.parent().unwrap());
        assert_eq!(reopened.state(&s, now, false), Value::Null);
        assert_eq!(reference(" 3da-00121 "), Some("3DA-00121".into()));
        assert_eq!(reference("US-123"), None);
        assert_eq!(reference("US-1234,CA-0001"), None);
    }
}

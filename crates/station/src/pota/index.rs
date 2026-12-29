use super::{add_own_parks, add_partner_parks, reference, summit_reference, valid_band, Fields, Park, TARGET_QSOS};
#[cfg(test)]
use crate::files;
use chrono::{NaiveDate, NaiveTime};
use qso_common::{adif, Bands, Calls, Locator};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(test)]
use std::{fs, path::Path};

const SOTA_TARGET: usize = 4;
const WARNINGS_SHOWN: usize = 30;

#[derive(Clone, Serialize, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ParkDay {
    pub(super) date: String,
    pub(super) park: String,
    pub(super) location: String,
}

#[derive(Clone, Serialize, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SummitDay {
    pub(super) date: String,
    pub(super) summit: String,
}

#[derive(Clone, Default)]
struct Review {
    warnings: Vec<String>,
    last_qso: Option<Contact>,
}

impl Review {
    fn warn(&mut self, text: String) {
        self.warnings.push(text);
    }

    fn recent(&self) -> &[String] {
        &self.warnings[self.warnings.len().saturating_sub(WARNINGS_SHOWN)..]
    }

    fn seen(&mut self, contact: &Contact) {
        if self.last_qso.as_ref().is_none_or(|q| contact.time >= q.time) {
            self.last_qso = Some(contact.clone());
        }
    }
}

#[derive(Clone, Serialize)]
struct Contact {
    call: String,
    date: String,
    time: String,
    band: String,
    mode: String,
}

impl Contact {
    fn warning(&self, reason: &str) -> String {
        format!(
            "{} {} UTC · {} · {} {} · {reason}",
            self.date, self.time, self.call, self.band, self.mode
        )
    }
}

type Credit = (String, String, String, String);

#[derive(Clone, Default)]
pub(super) struct Progress {
    // POTA treats the same call, band, mode and partner park as a duplicate.
    qsos: HashSet<Credit>,
    park_to_park: usize,
    records: String,
    review: Review,
}

impl Progress {
    pub(super) fn view(&self, day: &ParkDay) -> Value {
        json!({
            "day": day, "qsos": self.qsos.len(), "parkToPark": self.park_to_park, "target": TARGET_QSOS,
            "lastQso": self.review.last_qso, "warnings": self.review.recent(), "warningCount": self.review.warnings.len(),
        })
    }

    pub(super) fn hunt_view(&self, date: &str) -> Value {
        json!({
            "date": date, "qsos": self.qsos.len(), "lastQso": self.review.last_qso, "warnings": self.review.recent(),
            "warningCount": self.review.warnings.len(),
        })
    }

    fn add(&mut self, qso: &Qso<'_>, own: Option<&Park>, partner: Option<&Park>) -> bool {
        self.review.seen(&qso.contact);
        let partner_ref = partner.map_or("", |p| p.park.as_str());
        if !self.qsos.insert(qso.credit(partner_ref, qso.park_identity())) {
            let reason = if partner_ref.is_empty() {
                "Excluded from POTA export as a duplicate".into()
            } else {
                format!("Excluded from POTA export as a duplicate for {partner_ref}")
            };
            self.review.warn(qso.contact.warning(&reason));
            return false;
        }
        let mut row = qso.fields();
        add_own_parks(&mut row, own.map_or(&[][..], std::slice::from_ref));
        if let Some(partner) = partner {
            add_partner_parks(&mut row, std::slice::from_ref(&partner.park));
            if let Some((_, reference)) = row.iter_mut().find(|(key, _)| *key == "pota_ref") {
                *reference = partner.adif();
            }
            self.park_to_park += usize::from(own.is_some());
        }
        self.records.push_str(&adif::record(&row));
        true
    }

    fn export(&self, filename: String) -> Value {
        json!({
            "filename": filename, "adif": adif::HEADER.to_string() + &self.records, "warnings": self.review.warnings,
            "warningCount": self.review.warnings.len(), "qsos": self.qsos.len(),
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct SummitProgress {
    qsos: HashSet<Credit>,
    stations: HashSet<String>,
    summit_to_summit: usize,
    records: Vec<(String, String)>,
    review: Review,
}

impl SummitProgress {
    pub(super) fn view(&self, day: &SummitDay) -> Value {
        json!({
            "day": day, "date": day.date, "qsos": self.qsos.len(), "stations": self.stations.len(),
            "summitToSummit": self.summit_to_summit, "target": SOTA_TARGET,
            "lastQso": self.review.last_qso, "warnings": self.review.recent(), "warningCount": self.review.warnings.len(),
        })
    }

    fn add(&mut self, qso: &Qso<'_>, day: &SummitDay) -> bool {
        self.review.seen(&qso.contact);
        if qso.partner_summit.as_deref() == Some(day.summit.as_str()) {
            self.review.warn(
                qso.contact
                    .warning("Excluded from SOTA export because both stations were on the same summit"),
            );
            return false;
        }
        let Some(row) = qso.sota_row(day) else {
            self.review.warn(
                qso.contact
                    .warning("Excluded from SOTA export because the band or mode is unsupported"),
            );
            return false;
        };
        let identity = qso.identity.clone().unwrap_or_else(|| Calls::station(&qso.contact.call));
        if !self.qsos.insert(qso.credit(qso.partner_summit.as_deref().unwrap_or(""), &identity)) {
            self.review.warn(qso.contact.warning("Excluded from SOTA export as a duplicate"));
            return false;
        }
        if !self.stations.insert(identity) && !day.summit.is_empty() {
            self.review.warn(
                qso.contact
                    .warning("Included in SOTA export. This station already counts toward the activation"),
            );
        }
        self.summit_to_summit += usize::from(!day.summit.is_empty() && qso.partner_summit.is_some());
        self.records.push((qso.contact.time.clone(), row));
        true
    }

    fn export(&self, filename: String) -> Value {
        let mut rows = self.records.iter().collect::<Vec<_>>();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let csv = rows.into_iter().map(|(_, row)| row.as_str()).collect::<String>();
        json!({
            "filename": filename, "csv": csv, "warnings": self.review.warnings,
            "warningCount": self.review.warnings.len(), "qsos": self.qsos.len(),
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Index {
    pub(super) stations: HashMap<String, BTreeMap<ParkDay, Progress>>,
    pub(super) summits: HashMap<String, BTreeMap<SummitDay, SummitProgress>>,
    pub(super) hunts: HashMap<String, BTreeMap<String, Progress>>,
    pub(super) worked_parks: HashMap<String, BTreeSet<String>>,
    pub(super) worked_summits: HashMap<String, BTreeSet<String>>,
}

impl Index {
    #[cfg(test)]
    pub(crate) fn load(path: &Path) -> Result<Self, ()> {
        match fs::read(path) {
            Ok(bytes) => Ok(Self::parse(&bytes, &files::utc_day(qso_common::now()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(()),
        }
    }

    #[cfg(test)]
    fn parse(bytes: &[u8], today: &str) -> Self {
        let mut index = Self::default();
        for record in adif::parse_strict(bytes) {
            index.insert(&record, today);
        }
        index
    }

    pub(crate) fn insert(&mut self, record: &HashMap<String, String>, today: &str) -> Option<()> {
        let field = |key: &str| record.get(key).map_or("", |v| v.trim());
        if ["my_pota_ref", "pota_ref", "my_sota_ref", "sota_ref"]
            .iter()
            .all(|key| field(key).is_empty())
            && !field("my_sig").eq_ignore_ascii_case("POTA")
            && !field("sig").eq_ignore_ascii_case("POTA")
        {
            return None;
        }
        let own_parks = parse_parks(field("my_pota_ref"), field("my_sig"), field("my_sig_info"));
        let partner_parks = parse_parks(field("pota_ref"), field("sig"), field("sig_info"));
        let own_summit = summit_reference(field("my_sota_ref"));
        let partner_summit = summit_reference(field("sota_ref"));
        let station = field("station_callsign").to_ascii_uppercase();
        let call = Calls::clean(field("call"));
        let date = field("qso_date");
        if !Calls::is_callsign(&station)
            || date.len() != 8
            || !date.bytes().all(|b| b.is_ascii_digit())
            || date > today
            || NaiveDate::parse_from_str(date, "%Y%m%d").is_err()
        {
            return None;
        }
        let band = field("band").to_ascii_uppercase();
        let mode = adif::mode(record).trim().to_ascii_uppercase();
        let parent = field("mode").to_ascii_uppercase();
        let submode = field("submode").to_ascii_uppercase();
        let time = field("time_on");
        let contact = Contact {
            call,
            date: date.into(),
            time: time.into(),
            band,
            mode,
        };
        let invalid = if !Calls::is_callsign(&contact.call) || Calls::same(&contact.call, &station) {
            Some("invalid station callsign")
        } else if parse_time(time).is_none() {
            Some("invalid UTC contact time")
        } else if !valid_band(&contact.band) || contact.mode.is_empty() || !mode_field(&parent) || !mode_field(&submode) {
            Some("invalid contact band or mode")
        } else {
            None
        };
        let identity = field("app_qsostudio_station_identity").to_ascii_uppercase();
        let identity = (Calls::is_callsign(&identity) && !Calls::same(&identity, &station)).then_some(identity);
        let qso = Qso {
            station: &station,
            contact,
            own_summit,
            partner_summit,
            identity,
            parent,
            submode,
            record,
        };
        let mut added = false;
        let partner_refs: BTreeSet<_> = partner_parks.iter().map(|p| p.park.clone()).collect();
        for park in &own_parks {
            let progress = self.stations.entry(station.clone()).or_default().entry(park.day(date)).or_default();
            if let Some(reason) = invalid {
                progress
                    .review
                    .warn(qso.contact.warning(&format!("Excluded from POTA export because of {reason}")));
                continue;
            }
            // The POTA importer credits one matching partner park per row.
            let mut partners = partner_parks
                .iter()
                .filter(|partner| own_parks.iter().all(|own| own.park != partner.park))
                .peekable();
            if partners.peek().is_some() {
                for partner in partners {
                    added |= progress.add(&qso, Some(park), Some(partner));
                }
            } else {
                added |= progress.add(&qso, Some(park), None);
            }
        }
        if own_parks.is_empty() && !partner_parks.is_empty() {
            let progress = self.hunts.entry(station.clone()).or_default().entry(date.into()).or_default();
            if let Some(reason) = invalid {
                progress
                    .review
                    .warn(qso.contact.warning(&format!("Excluded from POTA export because of {reason}")));
            } else {
                for partner in &partner_parks {
                    added |= progress.add(&qso, None, Some(partner));
                }
            }
        }
        if invalid.is_none() {
            self.worked_parks.entry(station.clone()).or_default().extend(
                partner_refs
                    .into_iter()
                    .filter(|reference| own_parks.iter().all(|p| &p.park != reference)),
            );
        }
        if qso.own_summit.is_some() || qso.partner_summit.is_some() {
            let day = SummitDay {
                date: date.into(),
                summit: qso.own_summit.clone().unwrap_or_default(),
            };
            let progress = self.summits.entry(station.clone()).or_default().entry(day.clone()).or_default();
            if let Some(reason) = invalid {
                progress
                    .review
                    .warn(qso.contact.warning(&format!("Excluded from SOTA export because of {reason}")));
            } else if progress.add(&qso, &day) {
                if let Some(summit) = qso.partner_summit {
                    self.worked_summits.entry(station).or_default().insert(summit);
                }
                added = true;
            }
        }
        added.then_some(())
    }

    pub(super) fn export(&self, call: &str, q: &HashMap<String, String>) -> Option<Value> {
        let day = q.get("date")?;
        let safe_call = call.replace('/', "-");
        match q.get("program").map(String::as_str) {
            Some("sota") => {
                let summit = q.get("summit").cloned().unwrap_or_default();
                let day = SummitDay { date: day.clone(), summit };
                let progress = self.summits.get(call)?.get(&day)?;
                let reference = if day.summit.is_empty() {
                    "SOTA-chase".into()
                } else {
                    day.summit.replace('/', "-")
                };
                Some(progress.export(format!("{safe_call}@{reference}-{}.csv", day.date)))
            }
            Some("pota-hunt") => {
                let progress = self.hunts.get(call)?.get(day)?;
                Some(progress.export(format!("{safe_call}@POTA-hunt-{day}.adi")))
            }
            None | Some("pota") => {
                let key = ParkDay {
                    date: day.clone(),
                    park: q.get("park")?.clone(),
                    location: q.get("location").cloned().unwrap_or_default(),
                };
                let progress = self.stations.get(call)?.get(&key)?;
                let suffix = format!("{safe_call}@{}-{}", key.park, key.date);
                let filename = if key.location.is_empty() {
                    format!("{suffix}.adi")
                } else {
                    format!("{suffix}-{}.adi", key.location)
                };
                Some(progress.export(filename))
            }
            _ => None,
        }
    }
}

fn parse_parks(modern: &str, sig: &str, info: &str) -> Vec<Park> {
    let mut seen = HashSet::new();
    let mut parks: Vec<Park> = modern
        .split(',')
        .filter_map(|value| {
            let (park, location) = value.split_once('@').unwrap_or((value, ""));
            let park = reference(park)?;
            let location = super::location_code(location)?;
            seen.insert(park.clone()).then_some(Park { park, location })
        })
        .take(super::MAX_PARKS)
        .collect();
    // Older ADIF exports only provide SIG and SIG_INFO.
    if sig.eq_ignore_ascii_case("POTA") {
        if let Some(park) = reference(info).filter(|p| !seen.contains(p)) {
            parks.push(Park {
                park,
                location: String::new(),
            });
        }
    }
    parks
}

fn parse_time(value: &str) -> Option<NaiveTime> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let format = match value.len() {
        4 => "%H%M",
        6 => "%H%M%S",
        _ => return None,
    };
    NaiveTime::parse_from_str(value, format).ok()
}

fn mode_field(field: &str) -> bool {
    field.len() <= 20 && field.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

struct Qso<'a> {
    station: &'a str,
    contact: Contact,
    own_summit: Option<String>,
    partner_summit: Option<String>,
    identity: Option<String>,
    parent: String,
    submode: String,
    record: &'a HashMap<String, String>,
}

impl Qso<'_> {
    fn park_identity(&self) -> &str {
        self.identity.as_deref().unwrap_or(&self.contact.call)
    }

    fn credit(&self, reference: &str, identity: &str) -> Credit {
        (
            identity.into(),
            self.contact.band.clone(),
            self.contact.mode.clone(),
            reference.into(),
        )
    }

    fn fields(&self) -> Fields {
        let q = &self.contact;
        let mut fields = vec![
            ("station_callsign", self.station.into()),
            ("call", q.call.clone()),
            ("qso_date", q.date.clone()),
            ("time_on", q.time.clone()),
            ("band", q.band.clone()),
        ];
        if matches!(q.mode.as_str(), "FT4" | "FT2") {
            fields.extend([("mode", "MFSK".into()), ("submode", q.mode.clone())]);
        } else {
            fields.extend([("mode", self.parent.clone()), ("submode", self.submode.clone())]);
        }
        for key in [
            "freq",
            "freq_rx",
            "rst_sent",
            "rst_rcvd",
            "gridsquare",
            "my_gridsquare",
            "qso_date_off",
            "time_off",
            "tx_pwr",
            "operator",
            "app_qsostudio_operator_action",
            "app_qsostudio_station_identity",
        ] {
            if let Some(value) = self.record.get(key) {
                fields.push((key, value.clone()));
            }
        }
        if let Some(reference) = &self.own_summit {
            fields.push(("my_sota_ref", reference.clone()));
        }
        if let Some(reference) = &self.partner_summit {
            fields.push(("sota_ref", reference.clone()));
        }
        fields
    }

    // The SOTA CSV V2 frequency is expressed in MHz or GHz. The optional
    // summit columns distinguish activations, chases and summit-to-summit rows.
    fn sota_row(&self, day: &SummitDay) -> Option<String> {
        let q = &self.contact;
        let mode = match q.mode.as_str() {
            "FT8" | "FT4" | "FT2" | "JS8" | "MFSK" | "JT65" | "JT9" | "PSK31" | "RTTY" | "DATA" => "DATA",
            "CW" => "CW",
            "SSB" | "USB" | "LSB" => "SSB",
            "FM" => "FM",
            "AM" => "AM",
            "DV" | "DSTAR" | "DMR" => "DV",
            _ => return None,
        };
        let band = sota_band(&q.band)?;
        let frequency = self
            .record
            .get("freq")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|f| f.is_finite() && Bands::name((f * 1_000_000.0).round() as u64).eq_ignore_ascii_case(&q.band))
            .map_or_else(|| band.to_string(), |f| format!("{f:.6}MHz"));
        let date = NaiveDate::parse_from_str(&q.date, "%Y%m%d").ok()?.format("%d/%m/%Y").to_string();
        let time = parse_time(&q.time)?.format("%H%M").to_string();
        let mut notes = vec![q.mode.clone()];
        for (key, prefix) in [
            ("rst_sent", "Tx"),
            ("rst_rcvd", "Rx"),
            ("gridsquare", "LOC"),
            ("my_gridsquare", "MYLOC"),
        ] {
            if let Some(value) = self
                .record
                .get(key)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty() && v.len() <= 12 && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-')))
            {
                notes.push(format!("{prefix}:{value}"));
            }
        }
        if let Some(grid) = self.record.get("gridsquare").map(|v| v.trim()).filter(|v| Locator::is_grid(v)) {
            notes.push(format!("%QRA%{grid}%"));
        }
        let partner = self.partner_summit.as_deref().unwrap_or("");
        let notes = notes.join(" ");
        Some(format!(
            "V2,{},{},{date},{time},{frequency},{mode},{},{partner},{notes}\r\n",
            self.station, day.summit, q.call
        ))
    }
}

fn sota_band(band: &str) -> Option<&'static str> {
    Some(match band {
        "160M" => "1.8MHz",
        "80M" => "3.5MHz",
        "60M" => "5MHz",
        "40M" => "7MHz",
        "30M" => "10MHz",
        "20M" => "14MHz",
        "17M" => "18MHz",
        "15M" => "21MHz",
        "12M" => "24MHz",
        "10M" => "28MHz",
        "6M" => "50MHz",
        "4M" => "70MHz",
        "2M" => "144MHz",
        "1.25M" => "220MHz",
        "70CM" => "433MHz",
        "33CM" => "900MHz",
        "23CM" => "1296MHz",
        "13CM" => "2.3GHz",
        "9CM" => "3.4GHz",
        "6CM" => "5.7GHz",
        "3CM" => "10GHz",
        "1.25CM" => "24GHz",
        "6MM" => "47GHz",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qso(call: &str, band: &str, time: &str) -> HashMap<String, String> {
        [
            ("station_callsign", "K1ABC/P"),
            ("call", call),
            ("qso_date", "20261114"),
            ("time_on", time),
            ("band", band),
            ("mode", "MFSK"),
            ("submode", "FT4"),
            ("my_pota_ref", "US-0123@US-MA,US-0124"),
            ("my_sota_ref", "W1/HA-001"),
            ("rst_sent", "-19"),
            ("rst_rcvd", "+02"),
            ("freq", if band == "20m" { "14.081500" } else { "7.049000" }),
            ("my_gridsquare", "FN41"),
            ("gridsquare", "FN42"),
            ("app_qsostudio_operator_action", "ANSWER"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }

    fn export(index: &Index, args: &[(&str, &str)]) -> Value {
        let mut query = HashMap::from([("date".into(), "20261114".into())]);
        query.extend(args.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        index.export("K1ABC/P", &query).unwrap()
    }

    #[test]
    fn combined_pota_sota_progress_and_exports_preserve_reports() {
        let mut contacts = [
            qso("K4ABC", "20m", "155530"),
            qso("K5ABC", "20m", "150100"),
            qso("K6ABC", "20m", "150200"),
            qso("K7ABC", "20m", "150300"),
            qso("K9ABC/P", "40m", "155600"),
            qso("K9ABC/P", "40m", "155700"),
        ];
        contacts[0].insert("sota_ref".into(), "W4C/CM-001".into());
        contacts[0].insert("pota_ref".into(), "US-0999,US-0998".into());
        for contact in &mut contacts[4..] {
            contact.insert("app_qsostudio_station_identity".into(), "K4ABC".into());
        }
        let mut single_partner = contacts[0].clone();
        single_partner.insert("pota_ref".into(), "US-0999".into());
        let mut baseline = Index::default();
        for contact in std::iter::once(&single_partner).chain(&contacts[1..]) {
            baseline.insert(contact, "20261115");
        }
        assert_eq!(export(&baseline, &[("park", "US-0123"), ("location", "US-MA")])["qsos"], 5);
        let mut index = Index::default();
        for contact in &contacts {
            index.insert(contact, "20261115");
        }
        let park1 = export(&index, &[("park", "US-0123"), ("location", "US-MA")]);
        let park2 = export(&index, &[("park", "US-0124")]);
        assert_eq!(park1["qsos"], 6);
        assert_eq!(park1["warningCount"], 1);
        assert_eq!(park2["qsos"], 6);
        let adi = park2["adif"].as_str().unwrap();
        let rows = adif::parse_strict(adi.as_bytes());
        assert_eq!(rows[0]["my_pota_ref"], "US-0124");
        assert_eq!(rows[0]["pota_ref"], "US-0999");
        assert_eq!(rows[1]["pota_ref"], "US-0998");
        assert_eq!(rows[0]["my_sota_ref"], "W1/HA-001");
        assert_eq!(rows[0]["sota_ref"], "W4C/CM-001");
        assert_eq!(rows[0]["rst_sent"], "-19");
        assert_eq!(rows[0]["rst_rcvd"], "+02");
        assert_eq!(rows[0]["freq"], "14.081500");
        assert_eq!(rows[0]["my_gridsquare"], "FN41");
        assert_eq!(rows[0]["app_qsostudio_operator_action"], "ANSWER");
        let day = SummitDay {
            date: "20261114".into(),
            summit: "W1/HA-001".into(),
        };
        let summit = index.summits["K1ABC/P"][&day].view(&day);
        assert_eq!(summit["qsos"], 5);
        assert_eq!(summit["stations"], 4);
        assert_eq!(summit["summitToSummit"], 1);
        assert_eq!(summit["warningCount"], 2);
        let csv = export(&index, &[("program", "sota"), ("summit", "W1/HA-001")]);
        let rows: Vec<_> = csv["csv"]
            .as_str()
            .unwrap()
            .lines()
            .map(|s| s.split(',').collect::<Vec<_>>())
            .collect();
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows[0][..9],
            [
                "V2",
                "K1ABC/P",
                "W1/HA-001",
                "14/11/2026",
                "1501",
                "14.081500MHz",
                "DATA",
                "K5ABC",
                ""
            ]
        );
        assert_eq!(rows[3][8], "W4C/CM-001");
        assert!(rows[3][9].contains("FT4 Tx:-19 Rx:+02"));
        assert_eq!(rows[4][5], "7.049000MHz");
        assert_eq!(rows[4][7], "K9ABC/P");
    }

    #[test]
    fn pota_hunter_and_sota_chaser_exports_split_days() {
        let mut contact = qso("K8ABC", "20m", "235955");
        contact.remove("my_pota_ref");
        contact.remove("my_sota_ref");
        contact.insert("pota_ref".into(), "US-1234@US-CA".into());
        contact.insert("sota_ref".into(), "W6/SC-001".into());
        let mut index = Index::default();
        assert!(index.insert(&contact, "20261115").is_some());
        contact.insert("qso_date".into(), "20261115".into());
        contact.insert("time_on".into(), "000002".into());
        assert!(index.insert(&contact, "20261115").is_some());
        assert_eq!(index.hunts["K1ABC/P"].len(), 2);
        assert_eq!(index.summits["K1ABC/P"].len(), 2);
        let hunt = export(&index, &[("program", "pota-hunt")]);
        let rows = adif::parse_strict(hunt["adif"].as_str().unwrap().as_bytes());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["pota_ref"], "US-1234@US-CA");
        assert!(!rows[0].contains_key("my_pota_ref"));
        let chase = export(&index, &[("program", "sota")]);
        assert!(chase["csv"]
            .as_str()
            .unwrap()
            .starts_with("V2,K1ABC/P,,14/11/2026,2359,14.081500MHz,DATA,K8ABC,W6/SC-001,"));
    }

    #[test]
    fn a_call_signed_from_two_states_is_two_stations_for_sota() {
        let mut index = Index::default();
        for (call, time) in [
            ("W1AW/7OR", "150000"),
            ("W1AW/4SC", "150100"),
            ("W1AW/7OR", "150200"),
            ("K4ABC", "150300"),
            ("K4ABC/P", "150400"),
        ] {
            index.insert(&qso(call, "20m", time), "20261115");
        }
        let day = SummitDay {
            date: "20261114".into(),
            summit: "W1/HA-001".into(),
        };
        let summit = index.summits["K1ABC/P"][&day].view(&day);
        assert_eq!(summit["qsos"], 3);
        assert_eq!(summit["stations"], 3);
        assert_eq!(summit["warningCount"], 2); // the two duplicates
    }

    #[test]
    fn js8_counts_for_sota() {
        let mut contact = qso("K4ABC", "20m", "155530");
        contact.insert("submode".into(), "JS8".into());
        let mut index = Index::default();
        index.insert(&contact, "20261115");
        let query = HashMap::from([("date", "20261114"), ("program", "sota"), ("summit", "W1/HA-001")].map(|(k, v)| (k.to_string(), v.to_string())));
        let export = index.export("K1ABC/P", &query);
        assert!(format!("{export:?}").contains("DATA"), "{export:?}");
    }
}

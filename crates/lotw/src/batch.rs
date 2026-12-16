//! Signing a batch of logged contacts into one upload file, deciding for each whether it is
//! signed, already uploaded, refused (and why), or has to wait (and for what).

use crate::config::Config;
use crate::location::StationLocation;
use crate::signed::{self, Seen, Signed};
use crate::store::Store;
use crate::stations::Stations;
use chrono::NaiveDateTime;
use std::collections::HashMap;

pub const NO_LOCATION: &str = "Choose your station location in Settings › LoTW";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    Signed,
    /// Uploaded before; nothing to do.
    Duplicate,
    /// Shares a signed record in this file. Only settled once LoTW accepts it.
    InBatchDuplicate,
    /// Can never be signed as logged (the reason says why). Not retried.
    Refused(String),
    /// Needs something first (a certificate, its password, a location). Retried.
    Waiting(String),
}

pub struct Item {
    pub record: HashMap<String, String>,
    /// The station location chosen when it was logged (a field grid), if any.
    pub location: Option<String>,
}

pub struct Batch {
    /// The .tq8 file, when anything was signed.
    pub file: Option<Vec<u8>>,
    pub results: Vec<Disposition>,
    /// To record once LoTW accepts the file.
    pub entries: Vec<signed::Entry>,
}

impl Batch {
    pub fn count(&self, f: impl Fn(&Disposition) -> bool) -> usize {
        self.results.iter().filter(|d| f(d)).count()
    }

    /// The first reason contacts are waiting or refused, for messages.
    pub fn first_waiting(&self) -> Option<&str> {
        self.results.iter().find_map(|d| if let Disposition::Waiting(w) = d { Some(w.as_str()) } else { None })
    }

    pub fn first_refused(&self) -> Option<&str> {
        self.results.iter().find_map(|d| if let Disposition::Refused(w) = d { Some(w.as_str()) } else { None })
    }
}

/// Which location signs a contact: the one it was logged with, else the chosen one, else (when
/// none is chosen) the only location for the contact's own call sign.
pub fn choose_location<'a>(stations: &'a Stations, item: &Item, chosen: &str) -> Result<&'a StationLocation, String> {
    if let Some(name) = item.location.as_deref().filter(|n| !n.is_empty()) {
        return stations.get(name).ok_or_else(|| format!("The station location {name} is gone. Add it again in Settings › LoTW"));
    }
    if !chosen.is_empty() {
        // Never another location instead: it could be at another grid, county or park.
        return stations
            .get(chosen)
            .ok_or_else(|| format!("Station location {chosen} isn't in QSO Studio. Import it from TQSL or choose another in Settings › LoTW"));
    }
    let call = item.record.get("station_callsign").map(|c| c.trim().to_uppercase()).unwrap_or_default();
    let mine: Vec<&StationLocation> = stations.list().iter().filter(|l| !call.is_empty() && l.call() == call).collect();
    match mine.as_slice() {
        [only] => Ok(only),
        _ => Err(NO_LOCATION.into()),
    }
}

/// Everything a batch is signed against.
pub struct Signing<'a> {
    pub cfg: &'a Config,
    pub store: &'a Store,
    pub stations: &'a Stations,
    pub done: &'a Signed,
    /// The station location chosen in Settings (may be empty).
    pub chosen: &'a str,
    pub now: NaiveDateTime,
    /// QSO Studio's version, for the file's TQSL_IDENT.
    pub version: &'a str,
}

pub fn sign(ctx: &Signing, items: &[Item]) -> Batch {
    let Signing { cfg, store, stations, done, chosen, now, version } = *ctx;
    let mut writer = crate::gabbi::Writer::new(cfg, version);
    let mut results = Vec::with_capacity(items.len());
    let mut entries: Vec<signed::Entry> = Vec::new();
    let mut in_batch = HashMap::<String, usize>::new();
    for item in items {
        let d = (|| -> Disposition {
            let contact = match crate::contact::from_adif(cfg, &item.record) {
                Ok(c) => c,
                Err(e) => return Disposition::Refused(e),
            };
            let loc = match choose_location(stations, item, chosen) {
                Ok(l) => l,
                Err(e) => return Disposition::Waiting(e),
            };
            let checked = match loc.check_contact(cfg, &loc.call(), &contact) {
                Ok(l) => l,
                Err(e) => return Disposition::Waiting(format!("{} doesn't match station location {}: {e}", contact.call, loc.name)),
            };
            let (cert, key) = match store.pick(&loc.call(), loc.dxcc(), contact.date, now) {
                Ok(x) => x,
                Err(u) => return Disposition::Waiting(u.to_string()),
            };
            let details = match contact.sign_data(cfg) {
                Ok(d) => d,
                Err(e) => return Disposition::Refused(e),
            };
            let dupe_key = Signed::key(&cert.call, &details);
            let station = checked.details(cfg);
            match done.check(&dupe_key, &station) {
                Seen::Duplicate => return Disposition::Duplicate,
                Seen::Changed(old) => {
                    return Disposition::Refused(format!("{} was already uploaded from another location ({old})", contact.describe()))
                }
                Seen::New => {}
            }
            if let Some(&i) = in_batch.get(&dupe_key) {
                if entries[i].station.eq_ignore_ascii_case(&station) {
                    return Disposition::InBatchDuplicate;
                }
                return Disposition::Waiting(format!("{} appears more than once with different station details", contact.describe()));
            }
            match writer.add(cfg, &cert, &key, &checked, &contact) {
                Ok(_) => {
                    in_batch.insert(dupe_key.clone(), entries.len());
                    entries.push(signed::Entry { key: dupe_key, station });
                    Disposition::Signed
                }
                Err(e) => Disposition::Waiting(e),
            }
        })();
        results.push(d);
    }
    let file = (writer.contacts > 0).then(|| writer.finish());
    Batch { file, results, entries }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qso-lotw-batch-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn record(call: &str, grid: &str) -> HashMap<String, String> {
        [
            ("call", call),
            ("mode", "FT8"),
            ("qso_date", "20261214"),
            ("time_on", "224944"),
            ("band", "20m"),
            ("freq", "14.076740"),
            ("station_callsign", "K1ABC"),
            ("my_gridsquare", grid),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    pub(crate) fn setup(name: &str) -> (Config, Store, Stations, Signed) {
        let d = dir(name);
        let cfg = Config::bundled();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let tqsl = crate::tqsl_store::TqslStore::read(&fixtures.join("tqsl-store")).unwrap();
        let mut store = Store::open(&d.join("certs.json")).unwrap();
        store.import_tqsl(&tqsl).unwrap();
        let mut stations = Stations::open(&d.join("locations.json")).unwrap();
        stations.import(&cfg, &tqsl.locations).unwrap();
        (cfg, store, stations, Signed::open(&d.join("signed.jsonl")))
    }

    fn now() -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap().and_hms_opt(0, 0, 0).unwrap()
    }

    #[test]
    fn signs_waits_refuses_and_skips_duplicates() {
        let (cfg, mut store, stations, mut done) = setup("all");
        let items = vec![
            Item { record: record("W9XYZ", "FN31"), location: None },
            Item { record: record("N0CALL", "FN42"), location: None },
            Item { record: record("N0CALL", "FN42"), location: Some("Portable".into()) },
            Item { record: record("W9XYZ", "FN31"), location: None },
            Item { record: record("Q1XYZ", "FN31"), location: None },
        ];
        // Locked key: everything that could be signed waits for the password.
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "Home", now: now(), version: "0.2.0" }, &items);
        assert!(b.file.is_none());
        assert_eq!(b.results[0], Disposition::Waiting("Enter the password for K1ABC's LoTW certificate in Settings › LoTW".into()));
        assert!(matches!(&b.results[1], Disposition::Waiting(r) if r.contains("doesn't match station location Home")));
        assert_eq!(b.results[4], Disposition::Refused("Invalid amateur CALL (Q1XYZ)".into()));

        store.unlock("4242", "test-pass").unwrap();
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "Home", now: now(), version: "0.2.0" }, &items);
        assert_eq!(b.results[0], Disposition::Signed);
        assert_eq!(b.results[2], Disposition::Signed);
        assert_eq!(b.results[3], Disposition::InBatchDuplicate);
        assert_eq!(b.entries.len(), 2);
        assert!(b.file.is_some());
        // Once accepted, the same contacts are duplicates.
        done.commit(&b.entries).unwrap();
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "Home", now: now(), version: "0.2.0" }, &items[..1]);
        assert_eq!(b.results, [Disposition::Duplicate]);
        assert!(b.file.is_none());
        // A certificate covering an older QSO can be imported later.
        let mut older = record("KD0TST", "FN42");
        older.insert("qso_date".into(), "20000101".into());
        let items = [Item { record: older, location: Some("Portable".into()) }];
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "Home", now: now(), version: "0.2.0" }, &items);
        assert!(matches!(&b.results[0], Disposition::Waiting(r) if r.contains("QSO date 2000-01-01 is outside")));
        assert!(b.file.is_none());
        // No location chosen and two for the call: wait for a choice.
        let items = [Item { record: record("DL1ABC", "FN31"), location: None }];
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "", now: now(), version: "0.2.0" }, &items);
        assert_eq!(b.results, [Disposition::Waiting(NO_LOCATION.into())]);
        // A chosen location QSO Studio doesn't have (only in TQSL): wait, never use another.
        let items = [Item { record: record("DL1ABC", "FN42"), location: None }];
        let b = sign(&Signing { cfg: &cfg, store: &store, stations: &stations, done: &done, chosen: "Club", now: now(), version: "0.2.0" }, &items);
        assert_eq!(
            b.results,
            [Disposition::Waiting("Station location Club isn't in QSO Studio. Import it from TQSL or choose another in Settings › LoTW".into())]
        );
    }
}

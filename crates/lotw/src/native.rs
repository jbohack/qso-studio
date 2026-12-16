//! Everything the built-in signer keeps, in memory, so Settings can show it without reading
//! files: certificates, station locations, the upload record, and the network to send with.

use crate::batch::{self, Batch, Item};
use crate::config::Config;
use crate::location::StationLocation;
use crate::signed::{self, Signed};
use crate::stations::Stations;
use crate::store::Store;
use crate::tqsl_store::TqslStore;
use crate::upload::{self, Outcome, Transport};
use chrono::NaiveDateTime;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const CERTIFICATES_FILE: &str = "lotw-certificates.json";
pub const LOCATIONS_FILE: &str = "lotw-locations.json";
pub const SIGNED_FILE: &str = "lotw-signed.jsonl";

#[derive(Clone)]
pub struct Native {
    pub cfg: Arc<Config>,
    store: Result<Store, String>,
    stations: Result<Stations, String>,
    signed: Signed,
    transport: Arc<dyn Transport>,
}

/// A consistent copy to sign from without holding the lock.
#[derive(Clone)]
pub struct Snapshot {
    pub cfg: Arc<Config>,
    pub store: Option<Store>,
    pub stations: Option<Stations>,
    pub signed: Signed,
    pub transport: Arc<dyn Transport>,
    pub problem: Option<String>,
}

/// What routing needs to know, cheap to copy, so the station loop never waits for imports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    /// Calls with a current callsign certificate and its key here (locked or not).
    pub cert_calls: HashSet<String>,
    /// Station location name -> its call.
    pub locations: HashMap<String, String>,
}

impl Index {
    pub fn has_certificate(&self) -> bool {
        !self.cert_calls.is_empty()
    }
}

fn now() -> NaiveDateTime {
    chrono::Utc::now().naive_utc()
}

impl Native {
    /// Reads the files in `dir`. An unreadable file is reported and never overwritten.
    pub fn open(dir: &Path, cfg: Arc<Config>) -> Native {
        Native {
            cfg,
            store: Store::open(&dir.join(CERTIFICATES_FILE)),
            stations: Stations::open(&dir.join(LOCATIONS_FILE)),
            signed: Signed::open(&dir.join(SIGNED_FILE)),
            transport: Arc::new(upload::Https),
        }
    }

    pub fn set_transport(&mut self, t: Arc<dyn Transport>) {
        self.transport = t;
    }

    fn store(&mut self) -> Result<&mut Store, String> {
        self.store.as_mut().map_err(|e| e.clone())
    }

    fn stations(&mut self) -> Result<&mut Stations, String> {
        self.stations.as_mut().map_err(|e| e.clone())
    }

    pub fn snapshot(&self) -> Snapshot {
        let problem = self.store.as_ref().err().or(self.stations.as_ref().err()).cloned();
        Snapshot {
            cfg: Arc::clone(&self.cfg),
            store: self.store.as_ref().ok().cloned(),
            stations: self.stations.as_ref().ok().cloned(),
            signed: self.signed.clone(),
            transport: Arc::clone(&self.transport),
            problem,
        }
    }

    /// Whether a current certificate with its key is here (the built-in signer can work).
    pub fn has_certificate(&self) -> bool {
        self.index().has_certificate()
    }

    pub fn index(&self) -> Index {
        let now = now();
        let cert_calls = match &self.store {
            Ok(store) => store
                .certs()
                .iter()
                .filter(|c| c.is_callsign_cert() && store.has_key(&c.serial) && !store.expired(c, now) && !store.superseded(c))
                .map(|c| c.call.clone())
                .collect(),
            Err(_) => HashSet::new(),
        };
        let locations = self.locations().into_iter().map(|l| (l.name.clone(), l.call())).collect();
        Index { cert_calls, locations }
    }

    /// Takes the certificates and locations from a copy that was changed off the lock. The
    /// upload record stays: it may have grown meanwhile.
    pub fn adopt(&mut self, changed: Native) {
        self.store = changed.store;
        self.stations = changed.stations;
    }

    pub fn locations(&self) -> Vec<StationLocation> {
        self.stations.as_ref().map(|s| s.list().to_vec()).unwrap_or_default()
    }

    /// The location for a contact made at a field grid: the one location for this call with
    /// exactly that grid (one of its grids, compared at full precision, at least 4
    /// characters). None when no location or more than one matches: a nearby square, or the
    /// home location by default, could put the contact in the wrong county or park.
    pub fn field_location(&self, call: &str, grid: &str) -> Option<String> {
        let grid = crate::location::verify_grid(grid, true).filter(|g| g.len() >= 4)?;
        let call = call.trim().to_uppercase();
        let stations = self.stations.as_ref().ok()?;
        let hits: Vec<&StationLocation> = stations
            .list()
            .iter()
            .filter(|l| l.call() == call && l.grid().split(',').any(|g| g.trim().eq_ignore_ascii_case(&grid)))
            .collect();
        match hits.as_slice() {
            [only] => Some(only.name.clone()),
            _ => None,
        }
    }

    /// Warnings for Settings and the activity log: certificates about to expire, none for the
    /// operator's call, a location whose entity differs from its certificate's.
    pub fn health(&self, my_call: &str, chosen: &str) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(store) = &self.store else {
            if let Err(e) = &self.store {
                out.push(format!("LoTW certificates: {e}"));
            }
            return out;
        };
        let now = now();
        let current: Vec<_> = store.certs().iter().filter(|c| c.is_callsign_cert() && !store.expired(c, now) && !store.superseded(c)).collect();
        for c in &current {
            let days = (c.not_after - now).num_days();
            if days <= crate::store::WARNING_DAYS {
                out.push(format!("The LoTW certificate for {} expires in {days} day{}. Renew it in TQSL", c.call, if days == 1 { "" } else { "s" }));
            }
        }
        let my_call = my_call.trim().to_uppercase();
        if !my_call.is_empty() && !store.certs().is_empty() && !current.iter().any(|c| c.call == my_call) {
            out.push(format!("No current LoTW certificate for {my_call}"));
        }
        if let Ok(stations) = &self.stations {
            if let Some(loc) = stations.get(chosen) {
                let certs: Vec<_> = current.iter().filter(|c| c.call == loc.call()).collect();
                if !certs.is_empty() && !certs.iter().any(|c| c.dxcc == loc.dxcc()) {
                    out.push(format!(
                        "Station location {} is in DXCC entity {} but the certificate for {} is for entity {}",
                        loc.name,
                        loc.dxcc(),
                        loc.call(),
                        certs[0].dxcc
                    ));
                }
            }
        }
        out
    }

    /// Settings' view: certificates, requests waiting for ARRL, locations and warnings.
    pub fn summary(&self, my_call: &str, chosen: &str) -> Value {
        let now = now();
        let (certificates, pending) = match &self.store {
            Ok(s) => (s.summary(&self.cfg, now), s.pending_summary()),
            Err(_) => (Vec::new(), Vec::new()),
        };
        let locations: Vec<Value> = self
            .locations()
            .iter()
            .map(|l| {
                json!({"name": l.name, "call": l.call(), "dxcc": l.dxcc(), "grid": l.grid(),
                       "entity": self.cfg.entity(l.dxcc()).map(|e| e.name.clone()).unwrap_or_default(),
                       "fields": l.fields})
            })
            .collect();
        json!({
            "certificates": certificates,
            "pending": pending,
            "stationLocations": locations,
            "warnings": self.health(my_call, chosen),
            "storageError": self.store.as_ref().err().or(self.stations.as_ref().err()),
            "configVersion": self.cfg.version(),
            "uploaded": self.signed.len(),
        })
    }

    /// The editor's fields for a location being edited (dependent lists filled in).
    pub fn location_form(&self, loc: &StationLocation) -> Value {
        loc.form(&self.cfg)
    }

    pub fn entities(&self) -> Value {
        let mut v: Vec<(String, i32)> = self.cfg.entities().filter(|e| e.number != 0 && !e.deleted).map(|e| (e.name.clone(), e.number)).collect();
        v.sort();
        Value::Array(v.into_iter().map(|(n, d)| json!({"value": d, "label": n})).collect())
    }

    pub fn import_tqsl(&mut self, tqsl: &TqslStore) -> Result<String, String> {
        let cfg = Arc::clone(&self.cfg);
        let certs = self.store()?.import_tqsl(tqsl)?;
        let mut msg = format!("Certificates: {}", certs.describe());
        // The certificates are already saved. Keep them in memory even if the location
        // file cannot be saved, and leave the current locations intact in that case.
        let (added, skipped) = match self.stations().and_then(|stations| {
            let mut imported = stations.clone();
            let changes = imported.import(&cfg, &tqsl.locations)?;
            *stations = imported;
            Ok(changes)
        }) {
            Ok(changes) => changes,
            Err(e) => return Ok(format!("{msg}. Station locations couldn't be imported ({e})")),
        };
        if !added.is_empty() {
            msg += &format!(". Station locations added: {}", added.join(", "));
        }
        if !skipped.is_empty() {
            msg += &format!(". Not added: {}", skipped.join(", "));
        }
        Ok(msg)
    }

    pub fn import_p12(&mut self, data: &[u8], password: &str, key_password: &str) -> Result<String, String> {
        Ok(format!("Certificates: {}", self.store()?.import_p12(data, password, key_password)?.describe()))
    }

    pub fn import_tq6(&mut self, data: &[u8]) -> Result<String, String> {
        Ok(format!("Certificates: {}", self.store()?.import_tq6(data)?.describe()))
    }

    pub fn remove_certificate(&mut self, serial: &str) -> Result<String, String> {
        Ok(format!("Removed the certificate {}", self.store()?.remove(serial)?))
    }

    pub fn export_p12(&mut self, serial: &str, password: &str) -> Result<Vec<u8>, String> {
        self.store()?.export_p12(serial, password)
    }

    /// Unlocks a certificate (by serial) or every locked certificate for a call.
    pub fn unlock(&mut self, who: &str, password: &str) -> Result<String, String> {
        let store = self.store()?;
        let targets: Vec<String> = store
            .certs()
            .iter()
            .filter(|c| c.serial == who || c.call.eq_ignore_ascii_case(who))
            .filter(|c| store.key_state(&c.serial) == "locked")
            .map(|c| c.serial.clone())
            .collect();
        if targets.is_empty() {
            return Err("No locked certificate to open".into());
        }
        let mut opened = Vec::new();
        let mut last_error = None;
        for serial in targets {
            match store.unlock(&serial, password) {
                Ok(()) => opened.push(serial),
                Err(e) => last_error = Some(e),
            }
        }
        match (opened.is_empty(), last_error) {
            (true, Some(e)) => Err(capitalise(&e.to_string())),
            _ => Ok("Certificate unlocked until QSO Studio quits".into()),
        }
    }

    pub fn lock(&mut self) {
        if let Ok(s) = self.store.as_mut() {
            s.lock();
        }
    }

    pub fn save_location(&mut self, replacing: Option<&str>, loc: &StationLocation) -> Result<StationLocation, String> {
        let cfg = Arc::clone(&self.cfg);
        self.stations()?.save_location(&cfg, replacing, loc)
    }

    pub fn remove_location(&mut self, name: &str) -> Result<(), String> {
        self.stations()?.remove(name)
    }

    pub fn commit(&mut self, entries: &[signed::Entry]) -> std::io::Result<()> {
        self.signed.commit(entries)
    }
}

/// How many rejected upload files to keep.
pub const KEEP_REJECTED: usize = 3;

/// Removes all but the newest `keep` of QSO Studio's upload files.
fn prune_rejected(work_dir: &Path, keep: usize) {
    let Ok(items) = std::fs::read_dir(work_dir) else { return };
    let mut files: Vec<PathBuf> = items
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("qso-studio-") && n.ends_with(".tq8")))
        .collect();
    // The names carry the time, so they sort oldest first.
    files.sort();
    let extra = files.len().saturating_sub(keep);
    for f in &files[..extra] {
        let _ = std::fs::remove_file(f);
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

impl Snapshot {
    /// Signs the contacts. Nothing is sent.
    pub fn sign(&self, items: &[Item], chosen: &str, version: &str) -> Batch {
        let (Some(store), Some(stations)) = (&self.store, &self.stations) else {
            let why = self.problem.clone().unwrap_or_default();
            return Batch { file: None, results: items.iter().map(|_| batch::Disposition::Waiting(why.clone())).collect(), entries: Vec::new() };
        };
        let ctx = batch::Signing { cfg: &self.cfg, store, stations, done: &self.signed, chosen, now: now(), version };
        batch::sign(&ctx, items)
    }

    /// Sends a signed file. A copy is written to `work_dir` while it is sent. Only a file
    /// LoTW rejected is kept, to look at (the newest few): any other attempt is signed again.
    pub fn send(&self, file: &[u8], work_dir: &Path) -> Outcome {
        // Down to the nanosecond, so a quick Retry now never overwrites the last rejected file.
        let name = format!("qso-studio-{}.tq8", chrono::Utc::now().format("%Y%m%d-%H%M%S%.9f"));
        let path: PathBuf = work_dir.join(&name);
        let _ = std::fs::create_dir_all(work_dir);
        prune_rejected(work_dir, KEEP_REJECTED - 1);
        let _ = crate::write_private(&path, file);
        let outcome = upload::send(self.transport.as_ref(), &name, file);
        if !matches!(outcome, Outcome::Rejected(_)) {
            let _ = std::fs::remove_file(&path);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_certificates_when_imported_locations_cannot_be_saved() {
        let dir = std::env::temp_dir().join(format!("qso-lotw-native-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = Arc::new(Config::bundled());
        let mut n = Native::open(&dir, Arc::clone(&cfg));
        std::fs::create_dir_all(dir.join(LOCATIONS_FILE)).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tqsl-store");
        let msg = n.import_tqsl(&TqslStore::read(&fixtures).unwrap()).unwrap();
        assert!(msg.contains("added K1ABC") && msg.contains("Station locations couldn't be imported"));
        assert!(n.has_certificate());
        assert!(Native::open(&dir, cfg).has_certificate());
        assert!(n.locations().is_empty());
    }

    #[test]
    fn field_locations_and_health() {
        let dir = std::env::temp_dir().join(format!("qso-lotw-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut n = Native::open(&dir, Arc::new(Config::bundled()));
        assert!(!n.has_certificate());
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tqsl-store");
        let msg = n.import_tqsl(&TqslStore::read(&fixtures).unwrap()).unwrap();
        assert!(msg.contains("added K1ABC (1717), K1ABC (4242)") && msg.contains("Station locations added: Home, Portable"), "{msg}");
        assert!(n.has_certificate());
        assert!(n.index().cert_calls.contains("K1ABC"));
        assert_eq!(n.index().locations.get("Portable").map(String::as_str), Some("K1ABC"));
        // Exactly the field grid, for this call, and only one such location.
        assert_eq!(n.field_location("k1abc", "FN42"), Some("Portable".into()));
        assert_eq!(n.field_location("k1abc", "FN42ab"), None);
        assert_eq!(n.field_location("K1ABC", "FN31pr").as_deref(), Some("Home"));
        assert_eq!(n.field_location("K1ABC", "FN31"), None);
        assert_eq!(n.field_location("K1ABC", "FN31pq"), None);
        assert_eq!(n.field_location("K1ABC", "EM10"), None);
        assert_eq!(n.field_location("W9XYZ", "FN31pr"), None);
        assert_eq!(n.field_location("K1ABC", "FN3é"), None);
        let mut twin = n.locations()[0].clone();
        twin.name = "Park".into();
        n.save_location(None, &twin).unwrap();
        assert_eq!(n.field_location("K1ABC", "FN31pr"), None, "two locations at FN31pr: ambiguous");
        n.remove_location("Park").unwrap();
        assert_eq!(n.health("W9XYZ", "Home"), ["No current LoTW certificate for W9XYZ"]);
        let mut canada = n.locations()[0].clone();
        canada.name = "Canada".into();
        canada.fields = [("CALL", "K1ABC"), ("DXCC", "1"), ("CA_PROVINCE", "ON")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        n.save_location(None, &canada).unwrap();
        assert!(n.health("K1ABC", "Canada")[0].contains("is in DXCC entity 1 but the certificate for K1ABC is for entity 291"));
        assert_eq!(n.unlock("K1ABC", "nope").unwrap_err(), "Wrong password for the private key");
        n.unlock("K1ABC", "test-pass").unwrap();
        let s = n.summary("K1ABC", "Home");
        assert_eq!(s["certificates"][0]["key"], "ready");
        assert_eq!(s["stationLocations"].as_array().unwrap().len(), 3);
        n.lock();
        assert_eq!(n.summary("K1ABC", "Home")["certificates"][0]["key"], "locked");
    }
}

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
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const CERTIFICATES_FILE: &str = "lotw-certificates.json";
pub const LOCATIONS_FILE: &str = "lotw-locations.json";
pub const SIGNED_FILE: &str = "lotw-signed.jsonl";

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
        let Ok(store) = &self.store else { return false };
        let now = now();
        store.certs().iter().any(|c| c.is_callsign_cert() && store.has_key(&c.serial) && !store.expired(c, now) && !store.superseded(c))
    }

    pub fn locations(&self) -> Vec<StationLocation> {
        self.stations.as_ref().map(|s| s.list().to_vec()).unwrap_or_default()
    }

    /// The location for a contact made at a field grid: one for this call whose grid is that
    /// grid (or the 4-character square of it).
    pub fn field_location(&self, call: &str, grid: &str) -> Option<String> {
        let grid = grid.trim().to_uppercase();
        let call = call.trim().to_uppercase();
        let stations = self.stations.as_ref().ok()?;
        let hit = |l: &&StationLocation| {
            let g = l.grid().to_uppercase();
            l.call() == call && !g.is_empty() && (g == grid || (grid.len() >= 4 && g.len() >= 4 && g[..4] == grid[..4] && (g.len() == 4 || grid.len() == 4)))
        };
        stations.list().iter().find(|l| hit(l) && l.grid().eq_ignore_ascii_case(&grid)).or_else(|| stations.list().iter().find(hit)).map(|l| l.name.clone())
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
        let (added, skipped) = self.stations()?.import(&cfg, &tqsl.locations)?;
        let mut msg = format!("Certificates: {}", certs.describe());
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

    /// Sends a signed file. Keeps a copy in `work_dir` until LoTW accepts it.
    pub fn send(&self, file: &[u8], work_dir: &Path) -> Outcome {
        let name = format!("qso-studio-{}.tq8", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
        let path: PathBuf = work_dir.join(&name);
        let _ = std::fs::create_dir_all(work_dir);
        let _ = crate::write_private(&path, file);
        let outcome = upload::send(self.transport.as_ref(), &name, file);
        if matches!(outcome, Outcome::Accepted(_)) {
            let _ = std::fs::remove_file(&path);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(n.field_location("k1abc", "FN42ab").as_deref(), Some("Portable"));
        assert_eq!(n.field_location("K1ABC", "FN31pr").as_deref(), Some("Home"));
        assert_eq!(n.field_location("K1ABC", "FN31").as_deref(), Some("Home"));
        assert_eq!(n.field_location("K1ABC", "EM10"), None);
        assert_eq!(n.field_location("W9XYZ", "FN31pr"), None);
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

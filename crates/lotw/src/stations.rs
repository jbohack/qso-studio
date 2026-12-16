//! QSO Studio's list of station locations (lotw-locations.json in the data folder).

use crate::config::Config;
use crate::location::StationLocation;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    locations: Vec<StationLocation>,
}

#[derive(Clone)]
pub struct Stations {
    path: PathBuf,
    file: File,
}

impl Stations {
    pub fn open(path: &Path) -> Result<Stations, String> {
        let file = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("couldn't read {} ({e})", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => File { version: 1, locations: Vec::new() },
            Err(e) => return Err(format!("couldn't read {} ({e})", path.display())),
        };
        Ok(Stations { path: path.to_path_buf(), file })
    }

    fn save(&mut self) -> Result<(), String> {
        self.file.version = 1;
        let data = serde_json::to_vec_pretty(&self.file).map_err(|e| e.to_string())?;
        crate::write_private(&self.path, &data).map_err(|e| format!("couldn't save {} ({e})", self.path.display()))
    }

    pub fn list(&self) -> &[StationLocation] {
        &self.file.locations
    }

    pub fn get(&self, name: &str) -> Option<&StationLocation> {
        self.file.locations.iter().find(|l| l.name == name)
    }

    /// Adds a location, or replaces the one named `replacing`. Checked as TQSL's editor would.
    pub fn save_location(&mut self, cfg: &Config, replacing: Option<&str>, loc: &StationLocation) -> Result<StationLocation, String> {
        let loc = loc.normalized(cfg)?;
        let clash = self.file.locations.iter().position(|l| l.name.eq_ignore_ascii_case(&loc.name));
        let target = replacing.and_then(|r| self.file.locations.iter().position(|l| l.name == r));
        if clash.is_some() && clash != target {
            return Err(format!("There is already a station location named {}", loc.name));
        }
        match target {
            Some(i) => self.file.locations[i] = loc.clone(),
            None if replacing.is_some() => return Err("No such station location".into()),
            None => self.file.locations.push(loc.clone()),
        }
        self.save()?;
        Ok(loc)
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let before = self.file.locations.len();
        self.file.locations.retain(|l| l.name != name);
        if self.file.locations.len() == before {
            return Err("No such station location".into());
        }
        self.save()
    }

    /// Imports TQSL's locations. Names already here are kept as they are. Returns the names
    /// added and the ones skipped (with why).
    pub fn import(&mut self, cfg: &Config, from: &[StationLocation]) -> Result<(Vec<String>, Vec<String>), String> {
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        for loc in from {
            if self.file.locations.iter().any(|l| l.name.eq_ignore_ascii_case(loc.name.trim())) {
                skipped.push(format!("{} (already here)", loc.name));
                continue;
            }
            match loc.normalized(cfg) {
                Ok(n) => {
                    added.push(n.name.clone());
                    self.file.locations.push(n);
                }
                Err(e) => skipped.push(format!("{} ({e})", loc.name)),
            }
        }
        if !added.is_empty() {
            self.save()?;
        }
        Ok((added, skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_checked_list() {
        let dir = std::env::temp_dir().join(format!("qso-lotw-stations-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("lotw-locations.json");
        let cfg = Config::bundled();
        let mut s = Stations::open(&path).unwrap();
        let tqsl = crate::location::parse_station_data(include_bytes!("../tests/fixtures/tqsl-store/station_data")).unwrap();
        let (added, skipped) = s.import(&cfg, &tqsl).unwrap();
        assert_eq!(added, ["Home", "Portable"]);
        assert!(skipped.is_empty());
        let (added, skipped) = s.import(&cfg, &tqsl).unwrap();
        assert!(added.is_empty() && skipped.len() == 2);
        let mut home = s.get("Home").unwrap().clone();
        home.fields.insert("GRIDSQUARE".into(), "FN31pq".into());
        s.save_location(&cfg, Some("Home"), &home).unwrap();
        home.name = "portable".into();
        assert!(s.save_location(&cfg, Some("Home"), &home).unwrap_err().contains("already"));
        let s2 = Stations::open(&path).unwrap();
        assert_eq!(s2.get("Home").unwrap().grid(), "FN31PQ");
        let mut s2 = s2;
        s2.remove("Portable").unwrap();
        assert!(s2.remove("Portable").is_err());
        assert_eq!(Stations::open(&path).unwrap().list().len(), 1);
    }
}

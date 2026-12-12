//! Local reference data for trip planning. Catalogue changes never affect station controls.

mod csv;

use chrono::{NaiveDate, Utc};
use qso_common::{Coord, Geo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const IMPORT_BYTES: usize = 64 * 1024 * 1024;
const CACHE_BYTES: usize = 160 * 1024 * 1024;
const MAX_SAVED: usize = 2048;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Program {
    Pota,
    Sota,
}

impl Program {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "pota" => Ok(Self::Pota),
            "sota" => Ok(Self::Sota),
            _ => Err("Choose POTA or SOTA.".into()),
        }
    }

    fn file(self) -> &'static str {
        match self {
            Self::Pota => "pota.csv",
            Self::Sota => "sota.csv",
        }
    }

    fn reference(self, raw: &str) -> Result<String, String> {
        if self == Self::Pota {
            return crate::pota::reference(raw)
                .ok_or_else(|| "Enter a park reference such as US-0123.".into());
        }
        crate::pota::summit_reference(raw)
            .ok_or_else(|| "Enter a summit reference such as W1/HA-001.".into())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Site {
    program: Program,
    reference: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    region: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    valid_from: Option<NaiveDate>,
    valid_to: Option<NaiveDate>,
    #[serde(default = "active")]
    active: bool,
}

fn active() -> bool {
    true
}

fn coordinate(lat: Option<f64>, lon: Option<f64>) -> Result<Option<Coord>, String> {
    match (lat, lon) {
        (None, None) => Ok(None),
        (Some(lat), Some(lon))
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) =>
        {
            Ok(Some(Coord::new(lat, lon)))
        }
        _ => Err("Enter both latitude and longitude in decimal degrees.".into()),
    }
}

impl Site {
    fn validated(mut self) -> Result<Self, String> {
        self.reference = self.program.reference(&self.reference)?;
        self.name = self.name.trim().to_owned();
        self.region = self.region.trim().to_owned();
        if self.name.len() > 512
            || self.region.len() > 512
            || [&self.name, &self.region]
                .iter()
                .any(|s| s.chars().any(char::is_control))
        {
            return Err("Name or region is too long or contains control characters.".into());
        }
        coordinate(self.latitude, self.longitude)?;
        if self
            .valid_from
            .zip(self.valid_to)
            .is_some_and(|(from, to)| from > to)
        {
            return Err("The first valid date must be on or before the last valid date.".into());
        }
        Ok(self)
    }

    fn at(&self, date: NaiveDate) -> bool {
        self.active
            && self.valid_from.is_none_or(|d| date >= d)
            && self.valid_to.is_none_or(|d| date <= d)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Csv,
    Manual,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    site: Arc<Site>,
    source: Source,
    source_date: NaiveDate,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Dataset {
    program: Program,
    source_date: NaiveDate,
    sites: Vec<Arc<Site>>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Disk {
    imports: Vec<Dataset>,
    saved: BTreeMap<String, Saved>,
}

#[derive(Clone)]
struct Record {
    site: Arc<Site>,
    source: Source,
    source_date: NaiveDate,
    saved: bool,
    name: String,
    region: String,
}

impl Record {
    fn new(site: Arc<Site>, source: Source, source_date: NaiveDate, saved: bool) -> Self {
        let name = site.name.to_lowercase();
        let region = site.region.to_lowercase();
        Self {
            site,
            source,
            source_date,
            saved,
            name,
            region,
        }
    }

    fn json(&self, distance: Option<f64>, today: NaiveDate, on: NaiveDate) -> Value {
        let mut item = json!(self.site);
        item["source"] = json!(self.source);
        item["sourceDate"] = json!(self.source_date);
        item["ageDays"] = json!(age(today, self.source_date));
        item["distanceKm"] = json!(distance);
        item["saved"] = json!(self.saved);
        item["valid"] = json!(self.site.at(on));
        item
    }
}

#[derive(Default)]
struct Index {
    disk: Disk,
    refs: BTreeMap<String, Record>,
    // Two-degree latitude/longitude cells, used for radius searches.
    cells: BTreeMap<(i16, i16), Vec<String>>,
}

fn cell(d: f64) -> i16 {
    (d / 2.0).floor() as i16
}

fn age(today: NaiveDate, source_date: NaiveDate) -> i64 {
    (today - source_date).num_days().max(0)
}

impl Index {
    fn new(disk: Disk) -> Self {
        let mut refs = BTreeMap::new();
        for data in &disk.imports {
            for site in &data.sites {
                let reference = &site.reference;
                let saved = disk.saved.contains_key(reference);
                refs.insert(
                    reference.clone(),
                    Record::new(site.clone(), Source::Csv, data.source_date, saved),
                );
            }
        }
        for (reference, saved) in &disk.saved {
            let record = || Record::new(saved.site.clone(), saved.source, saved.source_date, true);
            if saved.source == Source::Manual {
                refs.insert(reference.clone(), record());
            } else {
                refs.entry(reference.clone()).or_insert_with(record);
            }
        }
        let mut cells = BTreeMap::<_, Vec<String>>::new();
        for (reference, record) in &refs {
            let site = &record.site;
            if let Ok(Some(c)) = coordinate(site.latitude, site.longitude) {
                cells
                    .entry((cell(c.lat), cell(c.lon)))
                    .or_default()
                    .push(reference.clone());
            }
        }
        Self { disk, refs, cells }
    }

    fn search(&self, q: Query, today: NaiveDate) -> Value {
        let mut results = Vec::new();
        let filter = |entry: &Record| {
            let site = &entry.site;
            if q.program.is_some_and(|p| site.program != p)
                || (q.saved && !entry.saved)
                || (q.date.is_some() && !site.at(q.date.unwrap_or(today)))
                || !entry.region.contains(&q.region)
                || !(site.reference.contains(&q.reference)
                    || entry.name.contains(&q.text)
                    || entry.region.contains(&q.text))
            {
                return None;
            }
            let distance = q
                .origin
                .zip(coordinate(site.latitude, site.longitude).ok().flatten())
                .map(|(a, b)| Geo::distance_km(a, b));
            (q.origin.is_none()
                || distance.is_some_and(|d| q.radius.is_none_or(|radius| d <= radius)))
            .then_some(distance)
        };
        if let Some((origin, radius)) = q.origin.zip(q.radius) {
            // At 6371 km Earth radius a degree of latitude is ~111.19 km. Use a
            // conservative latitude bound and the exact spherical distance afterward.
            let span = radius / 111.0;
            let min = cell((origin.lat - span).max(-90.0));
            let max = cell((origin.lat + span).min(90.0));
            let lon_span = if origin.lat.abs() + span >= 90.0 {
                180.0
            } else {
                (span.to_radians().sin() / origin.lat.to_radians().cos())
                    .min(1.0)
                    .asin()
                    .to_degrees()
            };
            for ((_, lon_cell), refs) in self.cells.range((min, -90)..=(max, 90)) {
                let center = f64::from(*lon_cell) * 2.0 + 1.0;
                let offset = (center - origin.lon + 180.0).rem_euclid(360.0) - 180.0;
                if offset.abs() > lon_span + 1.0 {
                    continue;
                }
                for reference in refs {
                    let entry = &self.refs[reference];
                    if let Some(distance) = filter(entry) {
                        results.push((entry, distance));
                    }
                }
            }
        } else if let Some(entry) = self.refs.get(&q.reference) {
            // A complete, indexed reference wins over fuzzy matches.
            if let Some(distance) = filter(entry) {
                results.push((entry, distance));
            }
        } else {
            for entry in self.refs.values() {
                if let Some(distance) = filter(entry) {
                    results.push((entry, distance));
                }
                if q.origin.is_none() && results.len() == q.limit {
                    break;
                }
            }
        }
        results.sort_unstable_by(|(a, da), (b, db)| {
            da.unwrap_or_default()
                .total_cmp(&db.unwrap_or_default())
                .then_with(|| a.site.reference.cmp(&b.site.reference))
        });
        let on = q.date.unwrap_or(today);
        let items: Vec<_> = results
            .into_iter()
            .take(q.limit)
            .map(|(entry, dist)| entry.json(dist, today, on))
            .collect();
        let sources: Vec<_> = self.disk.imports.iter().map(|dataset| json!({
            "program": dataset.program, "source": Source::Csv, "sourceDate": dataset.source_date,
            "ageDays": age(today, dataset.source_date), "count": dataset.sites.len(),
        })).collect();
        json!({"available": true, "items": items, "sources": sources, "asOfDate": on, "message": ""})
    }
}

struct Query {
    program: Option<Program>,
    text: String,
    reference: String,
    region: String,
    origin: Option<Coord>,
    radius: Option<f64>,
    date: Option<NaiveDate>,
    limit: usize,
    saved: bool,
}

impl Query {
    fn parse(q: &HashMap<String, String>) -> Result<Self, String> {
        let field = |key| q.get(key).map(|s| s.trim()).filter(|s| !s.is_empty());
        let number = |key| {
            field(key)
                .map(str::parse::<f64>)
                .transpose()
                .map_err(|_| format!("Invalid {key}."))
        };
        let text = field("q").unwrap_or("");
        let radius = number("radiusKm")?;
        let origin = coordinate(number("lat")?, number("lon")?)?;
        if radius.is_some_and(|r| !(0.0..=20_016.0).contains(&r) || origin.is_none()) {
            return Err("Enter a valid radius and origin coordinates.".into());
        }
        let date = field("date")
            .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
            .transpose()
            .map_err(|_| "Enter a date in YYYY-MM-DD format.")?;
        let limit = field("limit")
            .map(str::parse::<usize>)
            .transpose()
            .map_err(|_| "Invalid result limit.")?;
        Ok(Self {
            program: field("program").map(Program::parse).transpose()?,
            text: text.to_lowercase(),
            reference: text.to_ascii_uppercase(),
            region: field("region").unwrap_or("").to_lowercase(),
            origin,
            radius,
            date,
            limit: limit.unwrap_or(50).clamp(1, 100),
            saved: field("saved") == Some("1"),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    program: Program,
    reference: String,
    saved: bool,
}

pub(crate) struct Store {
    directory: PathBuf,
    snapshot: Mutex<Arc<Index>>,
    writer: Mutex<()>,
    load_error: Option<String>,
}

fn read_limit(path: &Path, limit: usize) -> io::Result<(Vec<u8>, std::fs::Metadata)> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if metadata.len() > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok((data, metadata))
}

impl Store {
    pub(crate) fn open(directory: PathBuf) -> Self {
        let mut store = Self {
            directory,
            snapshot: Mutex::default(),
            writer: Mutex::default(),
            load_error: None,
        };
        let cache = read_limit(&store.path(), CACHE_BYTES);
        match cache {
            Ok((bytes, _)) => match serde_json::from_slice(&bytes) {
                Ok(disk) => store.snapshot = Mutex::new(Arc::new(Index::new(disk))),
                Err(error) => {
                    store.load_error = Some(format!("Cannot read the catalogue cache: {error}"))
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => {
                store.load_error = Some(format!("Cannot read the catalogue cache: {error}"))
            }
        }
        store
    }

    fn path(&self) -> PathBuf {
        self.directory.join("portable-catalog.json")
    }

    pub(crate) fn search(&self, query: &HashMap<String, String>) -> Value {
        match (&self.load_error, Query::parse(query)) {
            (Some(error), _) => {
                json!({"available": false, "items": [], "sources": [], "message": error})
            }
            (None, Err(error)) => {
                json!({"available": true, "items": [], "sources": [], "message": error})
            }
            (None, Ok(query)) => {
                let index = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                index.search(query, Utc::now().date_naive())
            }
        }
    }

    pub(crate) fn action(&self, action: &str, value: &str) -> Result<String, String> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let _writer = self
            .writer
            .try_lock()
            .map_err(|_| "Another catalogue change is in progress.")?;
        let index = self
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut disk = index.disk.clone();
        let today = Utc::now().date_naive();
        let message = match action {
            "catalogImport" => {
                let program = Program::parse(value)?;
                let directory = self.directory.join("catalog-imports");
                std::fs::create_dir_all(&directory)
                    .map_err(|error| format!("Cannot create catalog-imports: {error}"))?;
                let path = directory.join(program.file());
                let (file, metadata) = read_limit(&path, IMPORT_BYTES).map_err(|error| {
                    format!("Cannot read catalog-imports/{}: {error}", program.file())
                })?;
                let source_date = metadata
                    .modified()
                    .ok()
                    .map_or(today, |t| chrono::DateTime::<Utc>::from(t).date_naive())
                    .min(today);
                let (sites, rejected) = csv::parse(&file, program)?;
                let count = sites.len();
                disk.imports.retain(|data| data.program != program);
                for site in &sites {
                    if let Some(saved) = disk
                        .saved
                        .get_mut(&site.reference)
                        .filter(|s| s.source == Source::Csv)
                    {
                        *saved = Saved {
                            site: site.clone(),
                            source: Source::Csv,
                            source_date,
                        };
                    }
                }
                disk.imports.push(Dataset {
                    program,
                    source_date,
                    sites,
                });
                if rejected == 0 {
                    format!("Imported {count} references.")
                } else {
                    format!("Imported {count} references. Skipped {rejected} invalid rows.")
                }
            }
            "catalogSave" => {
                let site: Site =
                    serde_json::from_str(value).map_err(|e| format!("Invalid site: {e}"))?;
                let site = site.validated()?;
                let reference = site.reference.clone();
                disk.saved.insert(
                    reference.clone(),
                    Saved {
                        site: Arc::new(site),
                        source: Source::Manual,
                        source_date: today,
                    },
                );
                format!("Saved {reference}.")
            }
            "catalogPin" => {
                let pin: Pin = serde_json::from_str(value)
                    .map_err(|e| format!("Invalid saved reference: {e}"))?;
                let reference = pin.program.reference(&pin.reference)?;
                if pin.saved {
                    let entry = index
                        .refs
                        .get(&reference)
                        .ok_or("Reference is missing from the local catalogue.")?;
                    disk.saved.insert(
                        reference.clone(),
                        Saved {
                            site: entry.site.clone(),
                            source: entry.source,
                            source_date: entry.source_date,
                        },
                    );
                    format!("Saved {reference}.")
                } else {
                    disk.saved.remove(&reference);
                    format!("Removed {reference} from saved sites.")
                }
            }
            _ => return Err("Unknown catalogue action.".into()),
        };
        if disk.saved.len() > MAX_SAVED {
            return Err(format!("Save up to {MAX_SAVED} sites."));
        }
        let bytes =
            serde_json::to_vec(&disk).map_err(|e| format!("Cannot encode the catalogue: {e}"))?;
        if bytes.len() > CACHE_BYTES {
            return Err("The resulting catalogue exceeds the cache size limit.".into());
        }
        crate::files::replace_file(&self.path(), &bytes)
            .map_err(|e| format!("Cannot save the catalogue: {e}"))?;
        let next = Arc::new(Index::new(disk));
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const POTA: &str =
        "\u{feff}reference,name,active,entityId,locationDesc,latitude,longitude,grid\r\n\
          US-0001,\"Quoted, \"\"Forest\"\"\",1,291,US-ME,45.5,179.95,FN54\r\n\
          US-0002,Retired park,0,291,US-ME,45.7,179.91,FN54\r\n\
          US-0003,Lost coords,1,291,US-WY,,,DN74\r\n";
    const SOTA: &str = "SOTA summit list\n\
          SummitCode,AssociationName, RegionName,SummitName,AltM,AltFt,GridRef1,GridRef2,Longitude,Latitude,Points,BonusPoints,ValidFrom,ValidTo,ActivationCount,ActivationDate,ActivationCall\n\
          W1/HA-001,W1,Example Region,Example summit,1310,4298,,,-179.99,45.5,10,3,01/03/2018,31/12/2099,0,,\n\
          W1/HA-002,W1,Other Region,Historic summit,1310,4298,,,-70.00,40,10,3,01/03/2018,31/12/2019,0,,\n";

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "qsostudio-catalog-{}-{stamp}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(path.join("catalog-imports")).unwrap();
            Self(path)
        }

        fn write(&self, file: &str, contents: &str) {
            fs::write(self.0.join("catalog-imports").join(file), contents).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn search(store: &Store, pairs: &[(&str, &str)]) -> Value {
        store.search(
            &pairs
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        )
    }

    #[test]
    fn catalog_searches_and_restarts_offline() {
        let dir = Temp::new();
        dir.write("pota.csv", POTA);
        dir.write("sota.csv", SOTA);
        let store = Store::open(dir.0.clone());
        assert_eq!(search(&store, &[])["available"], true);
        assert_eq!(
            store.action("catalogImport", "pota").unwrap(),
            "Imported 3 references."
        );
        assert_eq!(
            store.action("catalogImport", "sota").unwrap(),
            "Imported 2 references."
        );
        let view = search(
            &store,
            &[
                ("lat", "45.5"),
                ("lon", "-179.98"),
                ("radiusKm", "7"),
                ("date", "2026-01-01"),
            ],
        );
        let items = view["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["reference"], "W1/HA-001");
        assert_eq!(items[0]["validFrom"], "2018-03-01");
        assert_eq!(items[0]["validTo"], "2099-12-31");
        assert!(items[0]["distanceKm"].as_f64().unwrap() < 1.0);
        assert_eq!(items[1]["name"], "Quoted, \"Forest\"");
        assert_eq!(view["asOfDate"], "2026-01-01");
        assert_eq!(
            search(&store, &[("q", "historic")])["items"][0]["valid"],
            false
        );
        assert_eq!(
            search(
                &store,
                &[
                    ("program", "sota"),
                    ("region", "other region"),
                    ("date", "2018-04-01")
                ]
            )["items"][0]["reference"],
            "W1/HA-002"
        );
        assert_eq!(
            search(&store, &[("q", "US-0003")])["items"][0]["latitude"],
            Value::Null
        );
        assert_eq!(
            search(&store, &[("lat", "NaN"), ("lon", "0")])["items"],
            json!([])
        );

        store
            .action(
                "catalogPin",
                r#"{"program":"pota","reference":"US-0001","saved":true}"#,
            )
            .unwrap();
        store.action("catalogSave", r#"{"program":"sota","reference":"w1/ha-123","name":"Manual summit","latitude":40.0,"longitude":-71.0}"#).unwrap();
        fs::remove_file(dir.0.join("catalog-imports").join("pota.csv")).unwrap();
        fs::remove_file(dir.0.join("catalog-imports").join("sota.csv")).unwrap();
        let restarted = Store::open(dir.0.clone());
        let saved = search(&restarted, &[("saved", "1")]);
        assert_eq!(saved["items"].as_array().unwrap().len(), 2);
        assert_eq!(saved["items"][0]["source"], "csv");
        assert_eq!(saved["items"][1]["source"], "manual");
        assert_eq!(saved["sources"].as_array().unwrap().len(), 2);
        restarted
            .action(
                "catalogPin",
                r#"{"program":"pota","reference":"US-0001","saved":false}"#,
            )
            .unwrap();
        assert_eq!(
            search(&restarted, &[("q", "US-0001")])["items"][0]["saved"],
            false
        );
    }

    #[test]
    fn catalog_preserves_pins_and_cache_after_bad_import() {
        let dir = Temp::new();
        let store = Store::open(dir.0.clone());
        dir.write("pota.csv", POTA);
        store.action("catalogImport", "pota").unwrap();
        store
            .action(
                "catalogPin",
                r#"{"program":"pota","reference":"US-0001","saved":true}"#,
            )
            .unwrap();
        let initial = fs::read(store.path()).unwrap();
        dir.write("pota.csv", "reference,name\nUS-1234,\"unterminated");
        assert!(store.action("catalogImport", "pota").is_err());
        assert!(store.action("catalogImport", "../sota").is_err());
        assert!(store
            .action(
                "catalogSave",
                r#"{"program":"pota","reference":"US-1234","latitude":42.0}"#
            )
            .is_err());
        assert_eq!(initial, fs::read(store.path()).unwrap());
        assert_eq!(
            search(&store, &[("saved", "1")])["items"][0]["reference"],
            "US-0001"
        );

        dir.write("pota.csv", "reference,name\nUS-1234,Regional park");
        store.action("catalogImport", "pota").unwrap();
        let restarted = Store::open(dir.0.clone());
        assert_eq!(
            search(&restarted, &[("saved", "1")])["items"][0]["reference"],
            "US-0001"
        );
        assert_eq!(
            search(&restarted, &[("q", "Regional")])["items"][0]["reference"],
            "US-1234"
        );
        assert_eq!(search(&restarted, &[("q", "Retired")])["items"], json!([]));

        fs::write(store.path(), b"corrupt catalogue").unwrap();
        let broken = Store::open(dir.0.clone());
        assert_eq!(search(&broken, &[])["available"], false);
        assert!(broken.action("catalogImport", "pota").is_err());
        assert_eq!(fs::read(store.path()).unwrap(), b"corrupt catalogue");
    }
}

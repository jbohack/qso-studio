//! Station locations, as TQSL defines them: the fields of config.xml's location pages (CALL,
//! DXCC, GRIDSQUARE, zones, and the entity's own fields such as US_STATE and US_COUNTY), the
//! tSTATION record, the station half of the signed data, and TQSL's checks of a contact's MY_
//! fields against the location ("compliant" signing).

use crate::config::{Config, FieldDef, InputType};
use crate::contact::{self, Contact};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// A named station location. `fields` uses TQSL's names (CALL, DXCC, GRIDSQUARE, ITUZ, CQZ, IOTA,
/// US_STATE, US_COUNTY, …) and values, exactly as TQSL's station_data keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationLocation {
    pub name: String,
    pub fields: BTreeMap<String, String>,
}

impl StationLocation {
    pub fn get(&self, field: &str) -> &str {
        self.fields.get(field).map(|s| s.trim()).unwrap_or("")
    }

    pub fn call(&self) -> String {
        self.get("CALL").to_uppercase()
    }

    pub fn dxcc(&self) -> i32 {
        self.get("DXCC").parse().unwrap_or(0)
    }

    pub fn grid(&self) -> &str {
        self.get("GRIDSQUARE")
    }

    /// The pages that apply to this location: page 1, then the page for its DXCC entity, and so
    /// on (TQSL's find_next_page).
    pub fn pages<'a>(&self, cfg: &'a Config) -> Vec<&'a crate::config::Page> {
        let mut out = Vec::new();
        let mut current = 1;
        while let Some(page) = cfg.page(current) {
            out.push(page);
            let next = cfg.pages().find(|p| {
                p.follows == current
                    && match &p.depends_on {
                        None => true,
                        Some(field) => p.dependency.as_deref() == Some(self.get(field)),
                    }
            });
            match next {
                Some(p) if !out.iter().any(|q| q.id == p.id) => current = p.id,
                _ => break,
            }
        }
        out
    }

    /// Field definitions in page order, without TQSL's zone-error placeholder.
    pub fn field_defs<'a>(&self, cfg: &'a Config) -> Vec<&'a FieldDef> {
        self.pages(cfg)
            .into_iter()
            .flat_map(|p| p.fields.iter())
            .filter_map(|f| cfg.field(f))
            .filter(|f| f.input != InputType::BadZone)
            .collect()
    }

    /// The tSTATION record (TQSL's tqsl_getGABBItSTATION): every non-empty field in page order.
    pub fn station_record(&self, cfg: &Config, station_uid: u32, cert_uid: u32) -> String {
        let mut s = String::from("<Rec_Type:8>tSTATION\n");
        s += &crate::gabbi::field("STATION_UID", &station_uid.to_string());
        s += &crate::gabbi::field("CERT_UID", &cert_uid.to_string());
        for f in self.field_defs(cfg) {
            let v = self.get(&f.id);
            if !v.is_empty() {
                s += &crate::gabbi::field(&f.id, v);
            }
        }
        s + "<eor>\n"
    }

    /// The station half of the signed data (TQSL's make_sign_data): the specification's station
    /// fields in its order, values trimmed and concatenated. Upper-cased only when signing.
    pub fn sign_data(&self, cfg: &Config) -> Result<String, String> {
        let present = self.present_fields(cfg);
        let mut out = String::new();
        for spec in &cfg.sigspec.station {
            let v = present.get(spec.name.as_str()).copied().unwrap_or("");
            if v.is_empty() {
                if spec.required {
                    return Err(format!("the station location has no {}, which LoTW requires", spec.name));
                }
            } else {
                out.push_str(v);
            }
        }
        Ok(out)
    }

    /// "CQZ: 5, GRIDSQUARE: FN31pr, ITUZ: 8, US_COUNTY: Hartford, US_STATE: CT": what TQSL stores
    /// with each uploaded contact to notice a later change of location.
    pub fn details(&self, cfg: &Config) -> String {
        let present = self.present_fields(cfg);
        cfg.sigspec
            .station
            .iter()
            .filter_map(|spec| present.get(spec.name.as_str()).filter(|v| !v.is_empty()).map(|v| format!("{}: {v}", spec.name)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Only the fields on this location's pages count (a US_STATE left over from another entity
    /// isn't sent or signed).
    fn present_fields<'a>(&'a self, cfg: &Config) -> BTreeMap<&'a str, &'a str> {
        let defs = self.field_defs(cfg);
        self.fields
            .iter()
            .filter(|(k, _)| defs.iter().any(|d| &d.id == *k))
            .map(|(k, v)| (k.as_str(), v.trim()))
            .collect()
    }

    /// Normalises and checks a location as TQSL's location editor would: values from the lists
    /// for this entity, zones that exist in the entity (or its state or province), a valid call
    /// and grid. Drops fields that don't belong to this entity's pages.
    pub fn normalized(&self, cfg: &Config) -> Result<StationLocation, String> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err("Name the station location".into());
        }
        let mut loc = StationLocation { name, fields: BTreeMap::new() };
        for (k, v) in &self.fields {
            let v = v.trim();
            if !v.is_empty() {
                loc.fields.insert(k.to_uppercase(), v.to_string());
            }
        }
        let call = loc.call();
        if !contact::valid_call(&call) {
            return Err(if call.is_empty() { "Enter the call sign".into() } else { format!("{call} isn't a valid call sign") });
        }
        loc.fields.insert("CALL".into(), call);
        let dxcc = loc.dxcc();
        if cfg.entity(dxcc).is_none() || dxcc == 0 {
            return Err("Choose the DXCC entity".into());
        }
        loc.fields.insert("DXCC".into(), dxcc.to_string());
        if !loc.grid().is_empty() {
            let mut grids = Vec::new();
            for g in loc.grid().split(',') {
                match verify_grid(g, true) {
                    Some(g) => grids.push(g),
                    None => return Err(format!("{} isn't a valid grid square", g.trim())),
                }
            }
            loc.fields.insert("GRIDSQUARE".into(), grids.join(","));
        }
        // Only fields on this entity's pages, with list values from the right lists.
        let defs: Vec<FieldDef> = loc.field_defs(cfg).into_iter().cloned().collect();
        loc.fields.retain(|k, _| defs.iter().any(|d| &d.id == k));
        for def in &defs {
            if matches!(def.id.as_str(), "CALL" | "DXCC" | "CQZ" | "ITUZ") {
                continue;
            }
            let Some(value) = loc.fields.get(&def.id).cloned() else { continue };
            if def.input == InputType::List {
                let options = loc.options(cfg, def);
                match options.iter().find(|o| o.0.eq_ignore_ascii_case(&value) || o.1.eq_ignore_ascii_case(&value)) {
                    Some((v, _)) => {
                        loc.fields.insert(def.id.clone(), v.clone());
                    }
                    None => return Err(format!("{value} isn't a {} in {}", def.label.to_lowercase(), entity_name(cfg, dxcc))),
                }
            } else {
                let mut v = if def.upper_case() { value.to_uppercase() } else { value };
                // By characters: a byte limit could fall inside a character.
                v = v.chars().take(def.len.max(1)).collect();
                if def.id == "IOTA" {
                    v = v.to_uppercase();
                    if !valid_iota(&v) {
                        return Err(format!("{v} isn't an IOTA reference such as NA-001"));
                    }
                }
                loc.fields.insert(def.id.clone(), v);
            }
        }
        for zone in ["CQZ", "ITUZ"] {
            let Some(v) = loc.fields.get(zone).cloned() else { continue };
            let Ok(n) = v.parse::<i64>() else { return Err(format!("{v} isn't a zone number")) };
            loc.fields.insert(zone.into(), n.to_string());
        }
        if let Some(problem) = loc.zone_problem(cfg) {
            return Err(problem);
        }
        Ok(loc)
    }

    /// The choices for a list field given the other fields (TQSL's update_page), as (value,
    /// label). Zones are filtered by the entity's (or state's) zone map and the other zone.
    pub fn options(&self, cfg: &Config, def: &FieldDef) -> Vec<(String, String)> {
        match def.id.as_str() {
            "DXCC" => {
                let mut v: Vec<(String, String)> =
                    cfg.entities().filter(|e| e.number != 0 && !e.deleted).map(|e| (e.number.to_string(), e.name.clone())).collect();
                v.sort_by(|a, b| a.1.cmp(&b.1));
                v
            }
            "CQZ" | "ITUZ" => {
                let map = self.zone_map(cfg);
                let cq = self.get("CQZ").parse::<i64>().unwrap_or(0);
                let itu = self.get("ITUZ").parse::<i64>().unwrap_or(0);
                let mut v = Vec::new();
                for j in def.lower..=def.upper {
                    let ok = if def.id == "CQZ" {
                        let itu = if in_map(0, itu, false, true, &map) { itu } else { 0 };
                        in_map(j, itu, true, true, &map)
                    } else {
                        let cq = if in_map(cq, 0, true, false, &map) { cq } else { 0 };
                        in_map(cq, j, true, true, &map)
                    };
                    if ok {
                        v.push((j.to_string(), j.to_string()));
                    }
                }
                v
            }
            _ => {
                let dependency = def.depends_on.as_ref().map(|d| self.get(d).to_string());
                def.enums
                    .iter()
                    .filter(|l| match (&l.dependency, &dependency) {
                        (Some(want), Some(have)) => want == have,
                        (None, None) => true,
                        _ => false,
                    })
                    .flat_map(|l| l.items.iter().map(|i| (i.value.clone(), i.label.clone())))
                    .collect()
            }
        }
    }

    /// The zone map that applies: the selected state or province's, else the entity's.
    fn zone_map(&self, cfg: &Config) -> String {
        for sub in ["US_STATE", "CA_PROVINCE", "RU_OBLAST", "CN_PROVINCE", "AU_STATE", "JA_PREFECTURE", "FI_KUNTA"] {
            let v = self.get(sub);
            if v.is_empty() || !self.field_defs(cfg).iter().any(|d| d.id == sub) {
                continue;
            }
            if let Some(def) = cfg.field(sub) {
                let dependency = def.depends_on.as_ref().map(|d| self.get(d).to_string());
                let item = def
                    .enums
                    .iter()
                    .filter(|l| l.dependency.is_none() || l.dependency == dependency)
                    .flat_map(|l| l.items.iter())
                    .find(|i| i.value == v);
                if let Some(item) = item.filter(|i| !i.zonemap.is_empty()) {
                    return item.zonemap.clone();
                }
            }
        }
        cfg.entity(self.dxcc()).map(|e| e.zonemap.clone()).unwrap_or_default()
    }

    /// TQSL's "invalid zone selections" check, in its words.
    pub fn zone_problem(&self, cfg: &Config) -> Option<String> {
        let cq = self.get("CQZ").parse::<i64>().unwrap_or(0);
        let itu = self.get("ITUZ").parse::<i64>().unwrap_or(0);
        if cq == 0 && itu == 0 {
            return None;
        }
        let bounds = |id: &str, n: i64| cfg.field(id).is_some_and(|d| n == 0 || (d.lower..=d.upper).contains(&n));
        if !bounds("CQZ", cq) {
            return Some(format!("CQ zone {cq} doesn't exist"));
        }
        if !bounds("ITUZ", itu) {
            return Some(format!("ITU zone {itu} doesn't exist"));
        }
        let map = self.zone_map(cfg);
        if in_map(cq, itu, true, true, &map) {
            return None;
        }
        let place = entity_name(cfg, self.dxcc());
        Some(match (cq, itu) {
            (0, i) => format!("ITU zone {i} isn't in {place}"),
            (c, 0) => format!("CQ zone {c} isn't in {place}"),
            (c, i) => format!("CQ zone {c} and ITU zone {i} don't go together in {place}"),
        })
    }

    /// The editor's fields for the page: one entry per field in page order with its choices, so
    /// the page can build dependent lists (US_COUNTY follows US_STATE, which follows DXCC).
    pub fn form(&self, cfg: &Config) -> Value {
        let fields: Vec<Value> = self
            .field_defs(cfg)
            .into_iter()
            .map(|def| {
                let list = def.input == InputType::List;
                let options = if list {
                    self.options(cfg, def).into_iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                json!({
                    "id": def.id,
                    "label": def.label,
                    "kind": if def.id == "CALL" { "text" } else if list { "select" } else { "text" },
                    "required": matches!(def.id.as_str(), "CALL" | "DXCC"),
                    "maxLength": def.len,
                    "value": self.get(&def.id),
                    "dependsOn": def.depends_on.clone().or_else(|| matches!(def.id.as_str(), "CQZ" | "ITUZ").then(|| "DXCC".to_string())),
                    "options": options,
                })
            })
            .collect();
        json!({"fields": fields, "problem": self.zone_problem(cfg)})
    }

    /// Checks a contact's MY_ fields against this location as TQSL does when it signs with
    /// "compliant" handling (location mismatches are reported, not signed). On success returns
    /// the location to sign with: this one, or a copy with a blank field filled from the contact
    /// (TQSL fills a location's empty grid, state, county or zone from the log).
    pub fn check_contact(&self, cfg: &Config, cert_call: &str, c: &Contact) -> Result<StationLocation, String> {
        let mut loc = self.clone();
        if !c.my_call.is_empty() && !c.my_call.eq_ignore_ascii_case(cert_call) {
            return Err(format!("logged as {} but the certificate is for {}", c.my_call, cert_call.to_uppercase()));
        }
        if c.my_dxcc != 0 && c.my_dxcc != self.dxcc() {
            return Err(format!(
                "logged in {} but the station location is in {}",
                entity_name(cfg, c.my_dxcc),
                entity_name(cfg, self.dxcc())
            ));
        }
        if !c.my_grid.is_empty() {
            let station = self.grid().to_string();
            if station.is_empty() {
                // As TQSL does, only a valid grid is copied into the location.
                let mut grids = Vec::new();
                for g in c.my_grid.split(',') {
                    grids.push(verify_grid(g, true).ok_or_else(|| format!("MY_GRIDSQUARE {} isn't a valid grid square", c.my_grid.trim()))?);
                }
                loc.fields.insert("GRIDSQUARE".into(), grids.join(","));
            } else if !grids_match(&station, &c.my_grid)? {
                return Err(format!("logged at grid {} but the station location is at {station}", c.my_grid.to_uppercase()));
            }
        }
        let checks: &[(&str, &str, &str)] = match self.dxcc() {
            6 | 110 | 291 => &[("US_STATE", "state", "s"), ("US_COUNTY", "county", "c")],
            1 => &[("CA_PROVINCE", "province", "s")],
            15 | 54 | 61 | 125 | 151 => &[("RU_OBLAST", "oblast", "s")],
            318 => &[("CN_PROVINCE", "province", "s")],
            150 => &[("AU_STATE", "state", "s")],
            339 => &[("JA_PREFECTURE", "prefecture", "s"), ("JA_CITY_GUN_KU", "city, gun or ku", "c")],
            5 | 224 => &[("FI_KUNTA", "kunta", "s")],
            _ => &[],
        };
        for (field, what, which) in checks {
            let mine = if *which == "s" { &c.my_state } else { &c.my_county };
            loc.check_field(cfg, field, mine, what)?;
        }
        loc.check_field(cfg, "ITUZ", &c.my_itu_zone, "ITU zone")?;
        loc.check_field(cfg, "CQZ", &c.my_cq_zone, "CQ zone")?;
        if !c.my_iota.is_empty() {
            if !valid_iota(&c.my_iota) {
                return Err(format!("MY_IOTA {} isn't a valid IOTA reference", c.my_iota));
            }
            loc.check_field(cfg, "IOTA", &c.my_iota, "IOTA reference")?;
        }
        if !c.my_county_state.is_empty() && !c.my_county_state.eq_ignore_ascii_case(loc.get("US_STATE")) {
            return Err(format!("the logged county is in {} but the station location is in {}", c.my_county_state, loc.get("US_STATE")));
        }
        Ok(loc)
    }

    /// TQSL's check_station for one field.
    fn check_field(&mut self, cfg: &Config, field: &str, mine: &str, what: &str) -> Result<(), String> {
        if mine.is_empty() {
            return Ok(());
        }
        let Some(def) = self.field_defs(cfg).into_iter().find(|d| d.id == field).cloned() else {
            return Ok(()); // Not a field of this location: TQSL can't compare it.
        };
        let mut mine = mine.to_string();
        // ADIF and TQSL name a few subdivisions differently.
        match (field, mine.to_uppercase().as_str()) {
            ("CA_PROVINCE", "QC") => mine = "PQ".into(),
            ("CA_PROVINCE", "NL") => mine = "NF".into(),
            ("RU_OBLAST", "YR") => mine = "JA".into(),
            ("RU_OBLAST", "YN") => mine = "JN".into(),
            _ => {}
        }
        let value = self.get(field).to_string();
        let options = if def.input == InputType::List { self.options(cfg, &def) } else { Vec::new() };
        // A logged label ("Connecticut") stands for its value ("CT").
        if let Some((v, _)) = options.iter().find(|(v, l)| v == &value && l.eq_ignore_ascii_case(&mine)) {
            mine = v.clone();
        }
        if mine.eq_ignore_ascii_case(&value) {
            return Ok(());
        }
        if !value.is_empty() {
            return Err(format!("logged with {what} {mine} but the station location has {value}"));
        }
        // An empty location field takes the logged value when it's a valid choice.
        if def.input != InputType::List {
            self.fields.insert(field.into(), mine);
        } else if let Some((v, _)) = options.iter().find(|(v, l)| v.eq_ignore_ascii_case(&mine) || l.eq_ignore_ascii_case(&mine)) {
            self.fields.insert(field.into(), v.clone());
        }
        Ok(())
    }
}

fn entity_name(cfg: &Config, dxcc: i32) -> String {
    match cfg.entity(dxcc) {
        Some(e) => title_case(&e.name),
        None => format!("DXCC entity {dxcc}"),
    }
}

/// "UNITED STATES OF AMERICA" -> "United States Of America" reads better in a sentence.
fn title_case(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// TQSL's inMap: zone maps are "ITU:CQ" pairs, comma-separated. A zero matches any zone; an
/// empty map allows everything.
pub(crate) fn in_map(cq: i64, itu: i64, check_cq: bool, check_itu: bool, map: &str) -> bool {
    if map.trim().is_empty() {
        return true;
    }
    for part in map.split(',') {
        let mut nums = part.split(':').map(|n| n.trim().parse::<i64>().unwrap_or(-1));
        let (map_itu, map_cq) = (nums.next().unwrap_or(-1), nums.next().unwrap_or(-1));
        let cq_ok = map_cq == cq || cq == 0;
        let itu_ok = map_itu == itu || itu == 0;
        let hit = match (check_cq, check_itu) {
            (true, true) => cq_ok && itu_ok,
            (true, false) => cq_ok,
            (false, true) => itu_ok,
            (false, false) => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// TQSL's tqsl_verifyGridFormat: upper-cased, 2/4/6 characters (or up to 12 when allowed).
pub fn verify_grid(grid: &str, twelve: bool) -> Option<String> {
    let g = grid.trim();
    // Grids are ASCII; anything else (a garbled log field) is invalid, and truncating it by
    // bytes could split a character.
    if !g.is_ascii() {
        return None;
    }
    let mut g = g.to_uppercase();
    g.truncate(if twelve { 12 } else { 6 });
    let b = g.as_bytes();
    let ok_len = matches!(b.len(), 2 | 4 | 6) || (twelve && matches!(b.len(), 8 | 10 | 12));
    if !ok_len {
        return None;
    }
    let letters = |c: u8, max: u8| (b'A'..=max).contains(&c);
    let ok = b.iter().enumerate().all(|(i, &c)| match i {
        0 | 1 => letters(c, b'R'),
        2 | 3 | 6 | 7 | 10 | 11 => c.is_ascii_digit(),
        _ => letters(c, b'X'),
    });
    ok.then_some(g)
}

/// Whether a logged grid matches the location's. Like TQSL, a 4-character log grid matches a
/// more precise location (FT8 and FT4 exchange 4 characters). QSO Studio also accepts a more
/// precise log grid inside the location's square: the contact is still at that location.
fn grids_match(station: &str, logged: &str) -> Result<bool, String> {
    let station: Vec<String> = station.split(',').map(|g| g.trim().to_uppercase()).collect();
    let mut logged_list = Vec::new();
    for g in logged.split(',') {
        logged_list.push(verify_grid(g, true).ok_or_else(|| format!("MY_GRIDSQUARE {} isn't a valid grid square", logged.trim()))?);
    }
    if station.len() > 1 || logged_list.len() > 1 {
        // Grid lines and corners: the same squares, in any order.
        let mut a = station.clone();
        let mut b = logged_list.clone();
        a.sort();
        b.sort();
        return Ok(a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x.starts_with(y.as_str()) || y.starts_with(x.as_str())));
    }
    let (s, l) = (&station[0], &logged_list[0]);
    Ok(s.starts_with(l.as_str()) && l.len() >= 4 || l.starts_with(s.as_str()) && s.len() >= 4 || s == l)
}

/// IOTA references: two continent letters, a dash and three digits (AF-123).
fn valid_iota(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 6
        && ["AF-", "AN-", "AS-", "EU-", "NA-", "OC-", "SA-"].iter().any(|p| s.starts_with(p))
        && b[3..].iter().all(u8::is_ascii_digit)
        && &s[3..] != "000"
}

/// TQSL's station_data file: `<StationData name="Home"><CALL>K1ABC</CALL>…</StationData>`.
pub fn parse_station_data(bytes: &[u8]) -> Result<Vec<StationLocation>, String> {
    let doc = crate::xml::parse(bytes)?;
    let Some(top) = doc.child("StationDataFile") else { return Ok(Vec::new()) };
    Ok(top
        .all("StationData")
        .map(|sd| StationLocation {
            name: sd.attr("name").unwrap_or("").to_string(),
            fields: sd.children.iter().map(|f| (f.name.to_uppercase(), f.text.trim().to_string())).filter(|(_, v)| !v.is_empty()).collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn home() -> StationLocation {
        let mut f = BTreeMap::new();
        for (k, v) in [("CALL", "K1ABC"), ("DXCC", "291"), ("GRIDSQUARE", "FN31pr"), ("ITUZ", "8"), ("CQZ", "5"), ("US_STATE", "CT"), ("US_COUNTY", "Hartford")] {
            f.insert(k.to_string(), v.to_string());
        }
        StationLocation { name: "Home".into(), fields: f }
    }

    #[test]
    fn station_record_and_sign_data_follow_tqsl() {
        let cfg = Config::bundled();
        let loc = home();
        assert_eq!(
            loc.station_record(&cfg, 1, 1),
            "<Rec_Type:8>tSTATION\n<STATION_UID:1>1\n<CERT_UID:1>1\n<CALL:5>K1ABC\n<DXCC:3>291\n<GRIDSQUARE:6>FN31pr\n<ITUZ:1>8\n<CQZ:1>5\n<US_STATE:2>CT\n<US_COUNTY:8>Hartford\n<eor>\n"
        );
        assert_eq!(loc.sign_data(&cfg).unwrap(), "5FN31pr8HartfordCT");
        assert_eq!(loc.details(&cfg), "CQZ: 5, GRIDSQUARE: FN31pr, ITUZ: 8, US_COUNTY: Hartford, US_STATE: CT");
        // A field from another entity's page isn't sent or signed.
        let mut odd = loc.clone();
        odd.fields.insert("CA_PROVINCE".into(), "ON".into());
        assert_eq!(odd.sign_data(&cfg).unwrap(), "5FN31pr8HartfordCT");
        assert!(!odd.station_record(&cfg, 1, 1).contains("CA_PROVINCE"));
    }

    #[test]
    fn locations_are_checked_like_tqsl_editor() {
        let cfg = Config::bundled();
        let mut loc = home();
        loc.fields.insert("US_STATE".into(), "connecticut".into());
        loc.fields.insert("GRIDSQUARE".into(), "fn31pr".into());
        let n = loc.normalized(&cfg).unwrap();
        assert_eq!(n.get("US_STATE"), "CT");
        assert_eq!(n.grid(), "FN31PR");
        loc.fields.insert("US_COUNTY".into(), "Nowhere".into());
        assert!(loc.normalized(&cfg).unwrap_err().contains("isn't a county"));
        let mut zones = home();
        zones.fields.insert("CQZ".into(), "14".into());
        assert!(zones.normalized(&cfg).unwrap_err().contains("CQ zone 14"));
        let mut call = home();
        call.fields.insert("CALL".into(), "QQ1".into());
        assert!(call.normalized(&cfg).is_err());
        let mut grid = home();
        grid.fields.insert("GRIDSQUARE".into(), "ZZ99".into());
        assert!(grid.normalized(&cfg).unwrap_err().contains("grid"));
    }

    #[test]
    fn dependent_lists() {
        let cfg = Config::bundled();
        let loc = home();
        let form = loc.form(&cfg);
        let ids: Vec<&str> = form["fields"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["CALL", "DXCC", "GRIDSQUARE", "ITUZ", "CQZ", "IOTA", "US_STATE", "US_COUNTY", "US_PARK"]);
        let county = &form["fields"][7];
        assert!(county["options"].as_array().unwrap().iter().any(|o| o["value"] == "Hartford"));
        assert_eq!(county["dependsOn"], "US_STATE");
        // Connecticut is CQ 5 / ITU 8 only.
        let cq: Vec<&str> = form["fields"][4]["options"].as_array().unwrap().iter().map(|o| o["value"].as_str().unwrap()).collect();
        assert_eq!(cq, ["5"]);
        let mut canada = home();
        canada.fields.insert("DXCC".into(), "1".into());
        let ids: Vec<String> = canada.form(&cfg)["fields"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap().to_string()).collect();
        assert!(ids.contains(&"CA_PROVINCE".to_string()) && !ids.contains(&"US_STATE".to_string()));
    }

    #[test]
    fn non_ascii_text_never_panics() {
        let cfg = Config::bundled();
        assert_eq!(verify_grid(&format!("FN31a{}", "é".repeat(5)), true), None);
        assert_eq!(verify_grid("FN31é", false), None);
        let mut loc = home();
        loc.fields.insert("GRIDSQUARE".into(), format!("FN31a{}", "é".repeat(5)));
        assert!(loc.normalized(&cfg).unwrap_err().contains("isn't a valid grid square"));
        let mut loc = home();
        loc.fields.insert("IOTA".into(), format!("a{}", "é".repeat(6)));
        assert!(loc.normalized(&cfg).unwrap_err().contains("isn't an IOTA reference"));
        // A garbled log grid isn't copied into a location without one.
        let mut no_grid = home();
        no_grid.fields.remove("GRIDSQUARE");
        let mut rec = std::collections::HashMap::new();
        for (k, v) in [("call", "W9XYZ"), ("mode", "FT8"), ("band", "20m"), ("qso_date", "20261214"), ("time_on", "2249")] {
            rec.insert(k.to_string(), v.to_string());
        }
        rec.insert("my_gridsquare".into(), "FN3é".into());
        let c = crate::contact::from_adif(&cfg, &rec).unwrap();
        assert!(no_grid.check_contact(&cfg, "K1ABC", &c).unwrap_err().contains("isn't a valid grid square"));
        rec.insert("my_gridsquare".into(), "fn31pr".into());
        let c = crate::contact::from_adif(&cfg, &rec).unwrap();
        assert_eq!(no_grid.check_contact(&cfg, "K1ABC", &c).unwrap().grid(), "FN31PR");
    }

    #[test]
    fn zone_maps() {
        assert!(in_map(5, 8, true, true, "08:05,07:04"));
        assert!(!in_map(4, 8, true, true, "08:05,07:04"));
        assert!(in_map(0, 7, true, true, "08:05,07:04"));
        assert!(in_map(9, 9, true, true, ""));
        assert_eq!(verify_grid("fn31pr", false).as_deref(), Some("FN31PR"));
        assert_eq!(verify_grid("FN31", false).as_deref(), Some("FN31"));
        assert_eq!(verify_grid("FN3", false), None);
        assert_eq!(verify_grid("FN31pr44", false), Some("FN31PR".into()));
        assert_eq!(verify_grid("FN31pr44", true).as_deref(), Some("FN31PR44"));
    }

    #[test]
    fn parses_tqsl_station_data() {
        let locs = parse_station_data(include_bytes!("../tests/fixtures/tqsl-store/station_data")).unwrap();
        assert_eq!(locs.len(), 2);
        assert_eq!(locs[0], home());
        assert_eq!(locs[1].name, "Portable");
        assert_eq!(locs[1].grid(), "FN42");
    }
}

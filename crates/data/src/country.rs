//! Callsign -> DXCC entity and continent: `Entity`, `CountryFile` (cty.dat), and `cq_is_for`
//! (whether a directed CQ is meant for us) with its word lists.

use qso_common::{paths, Calls, Coord, CqInfo};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Callsign -> DXCC entity and continent, from the cty.dat file WSJT-X ships
/// (Big CTY format: an entity line, then its prefixes, `=CALL` for exact calls).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Entity {
    pub name: String,
    /// NA, SA, EU, AF, AS, OC, AN
    pub continent: String,
}

/// Loaded once, then read-only, except the lookup cache (locked): shared between threads.
#[derive(Default)]
pub struct CountryFile {
    /// ADIF code to this file's entity spelling. Never resolve a deleted code by a live prefix.
    pub(crate) dxcc_names: HashMap<u16, String>,
    exact: HashMap<String, Entity>,
    /// Each entity's location in cty.dat (latitude, longitude east), by name.
    centers: HashMap<String, Coord>,
    /// Each entity's own prefix in cty.dat (EA, UA9, S5), by name.
    own_prefixes: HashMap<String, String>,
    /// Where the calls listed whole say a place is, if it's no listed prefix (`learn_places`).
    places: HashMap<String, Entity>,
    prefixes: HashMap<String, Entity>,
    max_prefix: usize,
    loaded_from: Option<PathBuf>,
    /// call -> entity: the roster asks every tick
    cache: Mutex<HashMap<String, Option<Entity>>>,
}

/// Where a station probably is when only its country is known: not for countries too big for
/// their location to mean something.
const TOO_BIG: [&str; 60] = [
    "United States", "Canada", "Alaska", "European Russia", "Asiatic Russia", "Brazil", "Australia",
    "China", "Argentina", "Kazakhstan", "India", "Mexico", "Indonesia", "Chile", "Greenland",
    "Antarctica", "South Africa", "Peru", "Colombia", "Bolivia", "Venezuela", "Algeria",
    "Saudi Arabia", "Iran", "Mongolia", "Libya", "Egypt", "Sudan", "Dem. Rep. of the Congo",
    "Japan", "Norway", "Sweden", "Ukraine", "Asiatic Turkey", "Philippines", "Niger", "Mali", "Chad",
    "Angola", "Ethiopia", "Mauritania", "Namibia", "Tanzania", "Nigeria", "Pakistan", "Afghanistan",
    "Myanmar", "Thailand", "Zambia", "Somalia", "Madagascar", "Kenya", "Botswana", "Mozambique",
    "Turkmenistan", "Uzbekistan", "Papua New Guinea", "New Zealand", "Finland", "Vietnam",
];

/// The US state a call names behind its own: "Oregon" for W1AW/7OR (call area, then state) or
/// W1AW/OR. Area 6 is California alone, so W1AW/6 and W6/DL1ABC name it too.
pub fn us_state(call: &str) -> Option<&'static str> {
    if !call.contains('/') {
        return None;
    }
    let call = Calls::clean(call);
    if call.split('/').any(|p| matches!(p, "K6" | "N6" | "W6")) {
        return qso_common::geo::us_state_name("CA");
    }
    let own = Calls::base(&call);
    call.split('/').skip_while(|p| *p != own).skip(1)
        .find_map(|p| Calls::state_suffix(&own, p)).map(|(_, name)| name)
}

fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() && !is_newline(c))
}

fn upper_to_override(s: &str) -> String {
    let end = s.find(|c| "([{<~".contains(c)).unwrap_or(s.len());
    s[..end].to_uppercase()
}

impl CountryFile {
    /// Where cty.dat may be, most wanted first: a newer copy dropped into QSO Studio's data
    /// folder, the one shipped with the app (`resources`, next to the executable, or the repo's
    /// Resources/ in development), then WSJT-X's.
    pub fn candidates(resources: Option<&Path>) -> Vec<PathBuf> {
        let mut v = vec![paths::data_dir().join("cty.dat")]; // a newer copy, if you drop one in
        if let Some(r) = resources {
            v.push(r.join("cty.dat")); // shipped with the app
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                v.push(dir.join("cty.dat"));
                v.push(dir.join("resources").join("cty.dat"));
                v.push(dir.join("Resources").join("cty.dat"));
                v.push(dir.join("../Resources/cty.dat")); // a macOS app bundle
                v.push(dir.join("../share/qso-studio/cty.dat")); // a Linux install
            }
        }
        // Development: the repository's copy.
        v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/cty.dat"));
        v.push(paths::wsjtx_data().join("cty.dat"));
        if cfg!(target_os = "macos") {
            v.push(PathBuf::from("/Applications/wsjtx.app/Contents/Resources/wsjtx/cty.dat"));
            v.push(util_home().join("Applications/wsjtx.app/Contents/Resources/wsjtx/cty.dat"));
        } else if cfg!(windows) {
            for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
                if let Some(pf) = std::env::var_os(var) {
                    let pf = PathBuf::from(pf);
                    v.push(pf.join(r"wsjtx\share\wsjtx\cty.dat"));
                    v.push(pf.join(r"Programs\wsjtx\share\wsjtx\cty.dat"));
                }
            }
            v.push(PathBuf::from(r"C:\WSJT\wsjtx\share\wsjtx\cty.dat"));
        } else {
            v.push(PathBuf::from("/usr/share/wsjtx/cty.dat"));
            v.push(PathBuf::from("/usr/local/share/wsjtx/cty.dat"));
        }
        v
    }

    /// The first of `candidates` that exists and parses. Empty (every lookup nil) if none does.
    pub fn open(candidates: &[PathBuf]) -> CountryFile {
        let mut f = CountryFile::default();
        for path in candidates {
            if let Ok(bytes) = std::fs::read(path) {
                // cty.dat is ISO Latin-1.
                let text: String = bytes.iter().map(|&b| b as char).collect();
                if f.load(&text) {
                    f.loaded_from = Some(path.clone());
                    break;
                }
            }
        }
        f
    }

    /// From cty.dat's bytes (ISO Latin-1), e.g. a copy built into the program.
    pub fn from_bytes(bytes: &[u8]) -> CountryFile {
        Self::from_text(&bytes.iter().map(|&b| b as char).collect::<String>())
    }

    /// `open(&candidates(resources))`.
    pub fn open_default(resources: Option<&Path>) -> CountryFile {
        Self::open(&Self::candidates(resources))
    }

    pub fn from_text(text: &str) -> CountryFile {
        let mut f = CountryFile::default();
        f.load(text);
        f
    }

    /// The file it was read from.
    pub fn loaded_from(&self) -> Option<&Path> {
        self.loaded_from.as_deref()
    }

    /// Whether anything was loaded.
    pub fn is_loaded(&self) -> bool {
        !self.prefixes.is_empty()
    }

    /// Where a station probably is when only its country is known: the country's location, for
    /// countries small enough that it means something (not the US, Russia, Brazil and the like).
    pub fn approximate_location(&self, call: &str) -> Option<Coord> {
        let e = self.entity(call)?;
        if TOO_BIG.contains(&e.name.as_str()) {
            return None;
        }
        self.centers.get(&e.name).copied()
    }

    pub fn load(&mut self, text: &str) -> bool {
        self.cache.lock().unwrap().clear();
        self.dxcc_names.clear();
        let by_prefix: HashMap<_, _> = crate::dxcc::CURRENT.iter().map(|&(code, prefix)| (prefix, code)).collect();
        let mut current: Option<(String, String)> = None;
        let mut wae_only = false;
        let mut wae_prefix = String::new();
        let mut wae_exact: Vec<(String, String)> = Vec::new(); // exact calls listed under a WAE-only entity
        let mut pending = String::new();
        for line in text.split(is_newline).filter(|l| !l.is_empty()) {
            if !line.starts_with(' ') && !line.starts_with('\t') {
                let f: Vec<&str> = line.split(':').map(trim_ws).collect();
                if f.len() < 8 {
                    continue;
                }
                current = Some((f[0].to_string(), f[3].to_string()));
                if let (Ok(lat), Ok(lon_w)) = (f[4].parse::<f64>(), f[5].parse::<f64>()) {
                    self.centers.insert(f[0].to_string(), Coord::new(lat, -lon_w)); // cty.dat: + is west
                }
                // A "*" on the primary prefix marks a WAE-only entity (Sicily, Shetland, European
                // Turkey…), not a DXCC one. Like WSJT-X (by default), skip them: their calls then
                // fall through to the DXCC entity (Italy, Scotland, Asiatic Turkey).
                wae_only = f[7].starts_with('*');
                wae_prefix = if wae_only { f[7][1..].split('/').next().unwrap_or("").to_uppercase() } else { String::new() };
                if !wae_only && !f[7].is_empty() {
                    if let Some(code) = by_prefix.get(f[7]) {
                        self.dxcc_names.insert(*code, f[0].to_owned());
                    }
                    self.own_prefixes.insert(f[0].to_owned(), f[7].to_owned());
                    self.add(f[7], Entity { name: f[0].to_string(), continent: f[3].to_string() });
                }
                pending.clear();
                continue;
            }
            let Some(cur) = current.clone() else { continue };
            pending.push_str(trim_ws(line));
            let done = pending.ends_with(';');
            for item in pending.trim_matches(';').split(',').filter(|s| !s.is_empty()) {
                if !wae_only {
                    self.parse_item(item, &cur);
                }
                // Its exact calls are listed because their prefix misleads (IT9ABC/N, MM/OK1ABC):
                // keep them, as the DXCC entity of the WAE prefix (IT9: Italy), found below.
                else if let Some(rest) = item.strip_prefix('=') {
                    if let Some(k) = Self::key(rest) {
                        wae_exact.push((k, wae_prefix.clone()));
                    }
                }
            }
            pending.clear();
            if done {
                current = None;
            }
        }
        // Not over a DXCC entity's own listing of the call (4U1VIC: Austria lists it too).
        for (call, p) in wae_exact {
            if self.exact.contains_key(&call) {
                continue;
            }
            let len = p.chars().count();
            let hit = (1..=self.max_prefix.min(len))
                .rev()
                .find_map(|n| self.prefixes.get(crate::util::prefix(&p, n)).cloned());
            if let Some(e) = hit {
                self.exact.insert(call, e);
            }
        }
        self.learn_places();
        !self.prefixes.is_empty()
    }

    /// The call or prefix in a cty.dat item, without its overrides ("(14)", "[28]", "{EU}", …).
    fn key(item: &str) -> Option<String> {
        let k = upper_to_override(trim_ws(item));
        if k.is_empty() {
            None
        } else {
            Some(k)
        }
    }

    fn parse_item(&mut self, item: &str, cur: &(String, String)) {
        let mut s = trim_ws(item);
        let is_exact = s.starts_with('=');
        if is_exact {
            s = &s[1..];
        }
        let mut cont = cur.1.clone();
        if let Some(o) = s.find('{') {
            if let Some(c) = s[o..].find('}') {
                cont = s[o + 1..o + c].to_string();
            }
        }
        let key = upper_to_override(s);
        if key.is_empty() {
            return;
        }
        let e = Entity { name: cur.0.clone(), continent: cont };
        if is_exact {
            self.exact.insert(key, e);
        } else {
            self.add(&key, e);
        }
    }

    fn add(&mut self, prefix: &str, e: Entity) {
        self.prefixes.insert(prefix.to_string(), e);
        self.max_prefix = self.max_prefix.max(prefix.chars().count());
    }

    /// True if `word` is itself a listed prefix (e.g. "JA", "VK", "W"), and that prefix's entity.
    pub fn entity_for_prefix(&self, word: &str) -> Option<Entity> {
        self.prefixes.get(&word.to_uppercase()).cloned()
    }

    /// The entity of a callsign, handling portable forms (K1ABC/P, VP2E/K1ABC, K1ABC/KH6, W1AW/7OR).
    pub fn entity(&self, raw: &str) -> Option<Entity> {
        if let Some(hit) = self.cache.lock().unwrap().get(raw) {
            return hit.clone();
        }
        let e = self.look_up(&Calls::clean(raw));
        let mut cache = self.cache.lock().unwrap();
        if cache.len() > 20_000 {
            cache.clear(); // a long session's worth; then start over
        }
        cache.insert(raw.to_string(), e.clone());
        e
    }

    fn look_up(&self, call: &str) -> Option<Entity> {
        self.exact.get(call).cloned().or_else(|| self.work_out(call))
    }

    /// KC4ABC is a US call, but KC4/K1ABC is in Antarctica. cty.dat has no prefix for that, but the
    /// calls it lists whole tell: such a place is where nine in ten of them are, given three or more.
    fn learn_places(&mut self) {
        let mut seen = HashMap::<&str, Vec<&Entity>>::new();
        for (call, entity) in &self.exact {
            if let Some((place, _)) = call.split_once('/') {
                if !self.prefixes.contains_key(place) && !Calls::is_whole(place) && self.is_place(place) {
                    seen.entry(place).or_default().push(entity);
                }
            }
        }
        let mut places = HashMap::new();
        for (place, mut found) in seen {
            found.sort_by(|a, b| a.name.cmp(&b.name));
            let entity = found[found.len() / 2]; // the majority's, if there is one
            let same = found.iter().filter(|e| e.name == entity.name).count();
            if found.len() >= 3 && same * 10 >= found.len() * 9 {
                places.insert(place.to_owned(), entity.clone());
            }
        }
        self.places = places;
    }

    /// The entity of a call that cty.dat doesn't list whole.
    fn work_out(&self, call: &str) -> Option<Entity> {
        let mut parts: Vec<&str> = call.split('/').filter(|p| !p.is_empty()).collect();
        // The station's own call: the longest part shaped like one (the first of equal lengths), not
        // counting a prefix that is (VP2V).
        let at = (0..parts.len()).rev().max_by_key(|&i| {
            (Calls::is_whole(parts[i]) && !self.prefixes.contains_key(parts[i]), parts[i].len())
        })?;
        let own = parts.remove(at);
        let (before, after) = parts.split_at(at);
        if after.contains(&"MM") || after.contains(&"AM") {
            return None; // maritime / aeronautical
        }
        // Only in front of the call are letters alone a place: F/K1ABC, MM/K1ABC.
        let letters = |p: &str| p.bytes().all(|b| b.is_ascii_uppercase());
        before.iter().filter(|p| letters(p) || self.is_place(p))
            .chain(after.iter().filter(|p| self.is_place(p)))
            .find_map(|p| self.places.get(*p).cloned().or_else(|| self.by_prefix(p)))
            .or_else(|| self.call_area(own, after))
            .or_else(|| self.by_prefix(own))
    }

    /// Whether a part beside a call is a country's prefix: one with its call area (VE3, WA7, C6A) or
    /// one listed with a digit of its own (7O, 3DA). 7OR, 4SC, 13 and URN6 aren't, whatever prefix
    /// they start with, nor are letters alone: K1ABC/OH is in Ohio, not Finland.
    fn is_place(&self, part: &str) -> bool {
        let listed = |p: &str| self.prefixes.contains_key(p);
        let number = part.trim_end_matches(|c: char| c.is_ascii_uppercase());
        let letters = number.trim_end_matches(|c: char| c.is_ascii_digit());
        !number.is_empty() && listed(part) || !letters.is_empty() && (letters.len() < 3 || listed(letters))
    }

    /// The entity of the call area or US state signed behind a call: EA1ABC/8 is in EA8, the Canary
    /// Islands. A US call's areas are the mainland's, so KP2ABC/4 isn't in KP4.
    fn call_area(&self, own: &str, after: &[&str]) -> Option<Entity> {
        if Calls::is_american(own) {
            let prefix = match after.iter().find_map(|p| Calls::state_suffix(own, p)) {
                // Entities of their own.
                Some(("AK", _)) => "KL",
                Some(("HI", _)) => "KH6",
                Some(("PR", _)) => "KP4",
                Some(_) => "K",
                // A US area can also carry an event suffix.
                None if after.iter().any(|p| matches!(
                    p.trim_end_matches(|c: char| c.is_ascii_uppercase()).as_bytes(), [b'0'..=b'9']
                )) => "K",
                None => return None,
            };
            return self.by_prefix(prefix);
        }
        let area = after.iter().find(|p| matches!(p.as_bytes(), [b'0'..=b'9']))?;
        let prefix = self.own_prefixes.get(&self.by_prefix(own)?.name)?;
        // Replace an area and its island designator together (VK9L to VK1).
        // Keep two-character national prefixes such as S5 intact.
        let country = match prefix.as_bytes() {
            [b'A'..=b'Z', b'A'..=b'Z', b'0'..=b'9', ..] if self.prefixes.contains_key(&prefix[..2]) => &prefix[..2],
            _ if prefix.len() > 2 => prefix.trim_end_matches(|c: char| c.is_ascii_digit()),
            _ => prefix,
        };
        self.by_prefix(&format!("{country}{area}"))
    }

    /// The entity of a call or prefix without a "/".
    fn by_prefix(&self, call: &str) -> Option<Entity> {
        if let Some(e) = self.exact.get(call) {
            return Some(e.clone());
        }
        let len = call.chars().count();
        let mut n = len.min(self.max_prefix);
        while n > 0 {
            let p = crate::util::prefix(call, n);
            n -= 1;
            // KG4 + two letters is Guantanamo Bay; any other KG4 call is a US one (cty.dat can't say so).
            if p == "KG4" && len > 3 && len != 5 {
                continue;
            }
            if let Some(e) = self.prefixes.get(p) {
                return Some(e.clone());
            }
        }
        None
    }
}

fn util_home() -> PathBuf {
    crate::util::home_dir()
}

// MARK: CQInfo extension

/// Activators anyone may call.
pub const CQ_ACTIVITY_WORDS: [&str; 9] = ["POTA", "SOTA", "WWFF", "IOTA", "BOTA", "LOTA", "GMA", "WCA", "COTA"];
pub const CQ_CONTINENTS: [&str; 7] = ["NA", "SA", "EU", "AF", "AS", "OC", "AN"];
/// US state / Canadian province codes: "CQ VA" could mean Virginia or Canada (VA prefix),
/// and we don't know the operator's state, so these are never answered.
pub const CQ_REGION_WORDS: [&str; 64] = [
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "DC", "FL", "GA", "HI", "ID", "IL", "IN", "IA", "KS",
    "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM", "NY", "NC",
    "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA", "WV", "WI", "WY",
    "BC", "AB", "SK", "MB", "ON", "QC", "NB", "NS", "PE", "NL", "YT", "NT", "NU",
];

/// Whether a directed CQ ("CQ <word> CALL") is meant for us.
pub fn cq_is_for(cty: &CountryFile, me: &str, word: &str, caller: &str) -> bool {
    let w = word.to_uppercase();
    let w = w.as_str();
    if CqInfo::is_contest_word(w) {
        return false;
    }
    if CQ_ACTIVITY_WORDS.contains(&w) {
        return true;
    }
    if CQ_REGION_WORDS.contains(&w) {
        return false;
    }
    let Some(mine) = cty.entity(me) else { return false };
    if CQ_CONTINENTS.contains(&w) {
        return mine.continent == w;
    }
    if w == "DX" {
        // DX: another country (DXCC entity), as DX only counts it.
        let Some(theirs) = cty.entity(caller) else { return false };
        return theirs.name != mine.name;
    }
    if w == "USA" || w == "US" {
        return mine.name == "United States";
    }
    if let Some(target) = cty.entity_for_prefix(w) {
        return target == mine; // CQ JA, CQ VK, CQ W...
    }
    false
}

/// For tests and tools: the distinct entity names loaded.
pub fn entity_names(cty: &CountryFile) -> HashSet<String> {
    cty.prefixes.values().map(|e| e.name.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_cty() -> CountryFile {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/cty.dat");
        let f = CountryFile::open(&[p]);
        assert!(f.is_loaded(), "Resources/cty.dat");
        f
    }

    fn name(f: &CountryFile, call: &str) -> Option<String> {
        f.entity(call).map(|e| e.name)
    }

    #[test]
    fn lookups() {
        let f = repo_cty();
        assert_eq!(name(&f, "K1ABC").as_deref(), Some("United States"));
        assert_eq!(f.entity("K1ABC").unwrap().continent, "NA");
        assert_eq!(name(&f, "VE3XYZ").as_deref(), Some("Canada"));
        assert_eq!(name(&f, "JA1XYZ").as_deref(), Some("Japan"));
        assert_eq!(f.entity("JA1XYZ").unwrap().continent, "AS");
        // Portable forms.
        assert_eq!(name(&f, "K1ABC/P").as_deref(), Some("United States"));
        assert_eq!(name(&f, "<k1abc/p>").as_deref(), Some("United States"));
        assert_eq!(name(&f, "VP2E/K1ABC").as_deref(), Some("Anguilla"));
        assert_eq!(name(&f, "K1ABC/KH6").as_deref(), Some("Hawaii"));
        assert_eq!(name(&f, "DL1ABC/MM"), None);
        // KG4: two letters is Guantanamo Bay, anything else the US.
        assert_eq!(name(&f, "KG4AB").as_deref(), Some("Guantanamo Bay"));
        assert_eq!(name(&f, "KG4ABC").as_deref(), Some("United States"));
        // Exact-call exceptions.
        assert_eq!(name(&f, "3D2CR").as_deref(), Some("Conway Reef"));
        assert_eq!(name(&f, "3D2ABC").as_deref(), Some("Fiji"));
        // WAE-only entities fall through to the DXCC one.
        assert_eq!(name(&f, "IT9ABC").as_deref(), Some("Italy"));
        assert_eq!(name(&f, "GM4ABC").as_deref(), Some("Scotland"));
        // Cached, both hits and misses.
        assert_eq!(name(&f, "K1ABC").as_deref(), Some("United States"));
        assert_eq!(f.entity_for_prefix("vk").unwrap().name, "Australia");
        assert!(f.approximate_location("K1ABC").is_none()); // too big
        let m = f.approximate_location("3A2ABC").unwrap(); // Monaco
        assert!((m.lat - 43.73).abs() < 1e-9 && (m.lon - 7.40).abs() < 1e-9);
    }

    #[test]
    fn us_state_suffixes() {
        let f = repo_cty();
        // By their first letters these are Yemen, Haiti, West Malaysia, Sri Lanka… or nowhere at all.
        for (call, state) in [
            ("W1AW/7OR", "Oregon"), ("W1AW/4VA", "Virginia"), ("W1AW/9WI", "Wisconsin"), ("W1AW/4SC", "South Carolina"),
            ("W1AW/1VT", "Vermont"), ("N0CALL/3DC", "District of Columbia"), ("AA1ABC/8MI", "Michigan"), ("W9A/7OR", "Oregon"),
            ("<W1AW/7OR>", "Oregon"), ("w1aw/7or", "Oregon"), ("W1AW/7OR/P", "Oregon"), ("KH6ABC/6CA", "California"),
            ("W1AW/6", "California"), ("KH6ABC/6", "California"), ("W6/DL1ABC", "California"), ("DL1ABC/W6", "California"),
        ] {
            assert_eq!(name(&f, call).as_deref(), Some("United States"), "{call}");
            assert_eq!(f.entity(call).unwrap().continent, "NA", "{call}");
            assert_eq!(us_state(call), Some(state), "{call}");
        }
        // Every state, with any digit or none. Alaska, Hawaii and Puerto Rico are DXCC entities of their own.
        for (code, state) in qso_common::geo::US_STATES {
            let country = if matches!(code, "AK" | "HI" | "PR") { state } else { "United States" };
            for area in ["", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9"] {
                let call = format!("K1ABC/{area}{code}");
                assert_eq!((name(&f, &call).as_deref(), us_state(&call)), (Some(country), Some(state)), "{call}");
            }
        }
        // Only a US call names a US state, and only with a state's letters.
        for call in ["DL1ABC/7OR", "DL1ABC/OR", "W1AW/7XX", "W1AW/7", "W1AW/KH6", "W1AW", "JA1ABC/6", "7OR/W1AW", "LA/K1ABC", "W6"] {
            assert_eq!(us_state(call), None, "{call}");
        }
        // Calling CQ DX, it isn't DX for a US station.
        assert!(!cq_is_for(&f, "K1ABC", "DX", "W1AW/7OR"));
        assert!(cq_is_for(&f, "DL1ABC", "DX", "W1AW/7OR"));
    }

    #[test]
    fn numeric_area_replaces_the_home_area_only_for_a_single_digit() {
        let f = repo_cty();
        let area = |home, suffix| f.call_area(home, &[suffix]).map(|e| e.name);
        assert_eq!(area("EA", "8").as_deref(), Some("Canary Islands"));
        assert_eq!(area("EA", "8XX"), None);
        assert_eq!(area("VK9L", "1").as_deref(), Some("Australia"));
        assert_eq!(area("CE0Y", "3").as_deref(), Some("Chile"));
    }

    #[test]
    fn portable_calls() {
        let f = repo_cty();
        for (call, country) in [
            // In front of the call any prefix is the place, even one that means something else behind it.
            ("F/K1ABC", "France"), ("VP2V/W1AW", "British Virgin Islands"), ("7O1/K1ABC", "Yemen"), ("W4/DL1ABC", "United States"),
            ("M/K1ABC", "England"), ("MM/K1ABC/P", "Scotland"), ("LA/K1ABC", "Norway"), ("KH6/W9A", "Hawaii"),
            // Behind it, one with a digit.
            ("K1ABC/7O", "Yemen"), ("K1ABC/6Y", "Jamaica"), ("K1ABC/3DA", "Kingdom of Eswatini"), ("K1ABC/9M2", "West Malaysia"),
            ("K1ABC/VE3", "Canada"), ("K1ABC/C6A", "Bahamas"), ("DL1ABC/WA7", "United States"), ("K1ABC/BY1XX", "China"),
            ("W1AW/VP2V", "British Virgin Islands"), ("W9A/KH6", "Hawaii"), ("W1AW/KL7", "Alaska"), ("W1AW/KP4", "Puerto Rico"),
            ("W1AW/KP2", "US Virgin Islands"), ("W1AW/KH0", "Mariana Islands"), ("W1AW/KH2", "Guam"), ("W1AW/KH8", "American Samoa"),
            // What only starts like a prefix isn't one.
            ("DL1ABC/7OR", "Fed. Rep. of Germany"), ("7OR/W1AW", "United States"), ("K1ABC/URN6", "United States"),
            ("K1ABC/4VAX", "United States"), ("JA1ABC/13", "Japan"), ("LU1ABC/D", "Argentina"), ("K1ABC/E", "United States"),
            ("K1ABC/QRP", "United States"), ("K1ABC/MI", "United States"), ("K1ABC/VA", "United States"),
            ("K1ABC/DL", "United States"), ("DL1ABC/M", "Fed. Rep. of Germany"), ("OH2ABC/LA", "Finland"),
            // A digit is a call area of the station's own country: EA8, UA9, OH0… of a US call, the mainland's.
            ("EA1ABC/8", "Canary Islands"), ("EA8ABC/5", "Spain"), ("UA3ABC/9", "Asiatic Russia"), ("R9ABC/3", "European Russia"),
            ("OH2ABC/0", "Aland Islands"), ("JA1ABC/8", "Japan"), ("S51ABC/3", "Slovenia"), ("G3ABC/4", "England"),
            ("K1ABC/0", "United States"), ("KP2ABC/4", "United States"), ("KL7ABC/9/P", "United States"),
            ("KH6ABC/0N", "United States"),
        ] {
            assert_eq!(name(&f, call).as_deref(), Some(country), "{call}");
        }
        for call in ["W1AW/7OR/MM", "K1ABC/AM", "VE3/K1ABC/MM"] {
            assert_eq!(name(&f, call), None, "{call}");
        }
    }

    #[test]
    fn places_only_the_listed_calls_tell() {
        let f = repo_cty();
        for (call, country) in [
            ("KC4/K1ABC", "Antarctica"), ("K1ABC/KC4", "Antarctica"), ("IA0/DL1ABC", "Antarctica"), ("R2/DL1ABC", "Kaliningrad"),
            // Not of the calls that start that way.
            ("KC4ABC", "United States"), ("KC4ABC/P", "United States"), ("R2ABC", "European Russia"), ("W4/K1ABC", "United States"),
        ] {
            assert_eq!(name(&f, call).as_deref(), Some(country), "{call}");
        }
        // Two calls aren't enough, nor are two of three.
        let found = |antarctica: &str, canada: &str| {
            let text = format!(
                "United States: 05: 08: NA: 0.0: 0.0: 5.0: K:\n K;\n\
                 Antarctica: 13: 74: SA: 0.0: 0.0: 0.0: CE9:\n CE9,{antarctica};\n\
                 Canada: 05: 09: NA: 0.0: 0.0: 5.0: VE:\n VE,{canada};\n"
            );
            name(&CountryFile::from_text(&text), "KC4/K1ABC")
        };
        assert_eq!(found("=KC4/K1A,=KC4/K1B,=KC4/K1C", "VA").as_deref(), Some("Antarctica"));
        assert_eq!(found("=KC4/K1A,=KC4/K1B", "VA").as_deref(), Some("United States"));
        assert_eq!(found("=KC4/K1A,=KC4/K1B", "=KC4/K1C").as_deref(), Some("United States"));
    }

    /// cty.dat lists thousands of portable calls whole, most because a prefix match gets them wrong.
    /// The rule finds 9 in 10 by itself; their longest prefix alone finds 3.
    #[test]
    fn portable_calls_agree_with_the_listed_ones() {
        let f = repo_cty();
        let listed: Vec<_> = f.exact.iter().filter(|(call, _)| call.contains('/')).collect();
        let right = listed.iter().filter(|(call, e)| f.work_out(call).is_some_and(|x| x.name == e.name)).count();
        assert!(listed.len() > 5_000 && right * 100 > listed.len() * 90, "{right} of {}", listed.len());
    }

    #[test]
    fn small_file() {
        let text = "United States:            05:  08:  NA:   37.53:    91.67:     5.0:  K:\n    \
                    AA,K,N,W,=VE3NEW{EU};\n\
                    Canada:                   05:  09:  NA:   44.35:    78.75:     5.0:  VE:\n    \
                    VE,VA,\n    VY;\n\
                    Sicily:                   15:  28:  EU:   37.50:   -14.00:    -1.0:  *IT9:\n    \
                    IT9,=IT9XYZ/N;\n\
                    Italy:                    15:  28:  EU:   42.82:   -12.58:    -1.0:  I:\n    \
                    I,IT9;\n";
        let f = CountryFile::from_text(text);
        assert_eq!(name(&f, "VE3ABC").as_deref(), Some("Canada"));
        assert_eq!(name(&f, "VY1ABC").as_deref(), Some("Canada"));
        let e = f.entity("VE3NEW").unwrap();
        assert_eq!((e.name.as_str(), e.continent.as_str()), ("United States", "EU"));
        assert_eq!(name(&f, "IT9ABC").as_deref(), Some("Italy"));
        assert_eq!(name(&f, "IT9XYZ/N").as_deref(), Some("Italy"));
        assert!(!entity_names(&f).contains("Sicily"));
    }

    #[test]
    fn directed_cq() {
        let f = repo_cty();
        assert!(cq_is_for(&f, "K1ABC", "POTA", "W9XYZ"));
        assert!(!cq_is_for(&f, "K1ABC", "TEST", "W9XYZ"));
        assert!(!cq_is_for(&f, "K1ABC", "VA", "W9XYZ"));
        assert!(cq_is_for(&f, "K1ABC", "NA", "W9XYZ"));
        assert!(!cq_is_for(&f, "K1ABC", "EU", "W9XYZ"));
        assert!(cq_is_for(&f, "K1ABC", "DX", "DL1ABC"));
        assert!(!cq_is_for(&f, "K1ABC", "DX", "W9XYZ"));
        // Another country on the same continent counts as DX.
        assert!(cq_is_for(&f, "K1ABC", "DX", "VE3XYZ"));
        assert!(cq_is_for(&f, "VE3XYZ", "DX", "K1ABC"));
        assert!(cq_is_for(&f, "K1ABC", "USA", "DL1ABC"));
        assert!(cq_is_for(&f, "JA1XYZ", "JA", "JA2XYZ"));
        assert!(!cq_is_for(&f, "K1ABC", "JA", "JA2XYZ"));
    }
}

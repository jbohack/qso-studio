//! Read-only ADIF evidence for the station identity and location selected in Goals.

use crate::confirmations::{us_state, Qsl};
use crate::CountryFile;
use chrono::{NaiveDate, NaiveTime, Timelike};
use qso_common::{adif, Bands, Calls, FtxMode, Locator};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::{fs, io, path::PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fact {
    pub call: String,
    /// A valid four-character square, or empty when absent or disputed.
    pub grid: String,
    pub boundary_grids: BTreeSet<String>,
    /// CountryFile entity name, or empty when unresolved.
    pub entity: String,
    pub state: String,
    pub dxcc: Option<u16>,
    pub band: String,
    pub mode: FtxMode,
    /// UTC start in seconds. For a minute-precision source, the earliest possible start.
    pub utc: i64,
    pub minute_precision: bool,
    pub confirmed: bool,
    /// Evidence from distinct copies of this exact contact.
    pub sources: Vec<String>,
    pub confirmation_sources: BTreeSet<&'static str>,
    pub(crate) location: String,
    pub(crate) location_issue: Option<LocationIssue>,
    pub(crate) grid_conflict: bool,
    pub(crate) boundary_conflict: bool,
    pub(crate) entity_conflict: bool,
    pub(crate) state_conflict: bool,
    pub(crate) qsl_yes: bool,
    pub(crate) qsl_no: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocationIssue {
    MissingStation,
    MissingGrid,
    InvalidGrid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalLog {
    pub entries: Vec<Fact>,
    /// At least one in-scope contact has a recognized LoTW receipt status.
    pub has_confirmations: bool,
    pub excluded: usize,
    /// A bounded sample for inspection. The total can be larger than this list.
    pub exclusions: Vec<Exclusion>,
    pub review: usize,
    pub earliest: Option<i64>,
    pub latest: Option<i64>,
    pub station_call: String,
    pub station_grid: String,
    // Same station, outside the chosen location. Used to reject scope ambiguity.
    pub(crate) other_locations: Vec<Fact>,
    pub(crate) dxcc_names: HashMap<u16, String>,
}

const MAX_EXCLUSION_DETAILS: usize = 250;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exclusion {
    pub call: String,
    pub band: String,
    pub mode: String,
    pub utc: Option<i64>,
    pub station_call: String,
    pub station_grid: String,
    pub reason: &'static str,
    pub source: &'static str,
}

fn source_name(source: usize) -> &'static str {
    if source == 0 { "QSO Studio log" } else { "WSJT-X log" }
}

/// Keep malformed fields useful for diagnosis without retaining arbitrary log text.
fn exclusion_field(value: &str) -> String {
    value.chars().take(32).map(|ch| {
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '+' | '.') { ch } else { '?' }
    }).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Matched(usize),
    Ambiguous,
    Unmatched,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchCounts {
    pub matched: usize,
    pub unchanged: usize,
    pub updated: usize,
    pub unmatched: usize,
    pub ambiguous: usize,
    pub invalid: usize,
}

fn merge_text(target: &mut String, added: &str, conflict: &mut bool) {
    if *conflict || added.is_empty() {
        return;
    }
    if target.is_empty() {
        *target = added.into();
    } else if target != added {
        target.clear();
        *conflict = true;
    }
}

type FactKey = (String, String, FtxMode, i64, bool, String);

/// Scope-specific evidence before ledger confirmations are applied. Sources are
/// ordered so that local and external copies merge as they do in a clean read.
pub struct GoalLogIndex {
    station_call: String,
    station_grid: String,
    excluded: usize,
    rejected: Vec<(usize, Exclusion)>,
    sources: Vec<Vec<(Fact, usize)>>,
    facts: HashMap<FactKey, (usize, usize)>,
}

impl GoalLogIndex {
    pub fn new(call: &str, grid: &str, sources: usize) -> Self {
        Self {
            station_call: call.trim().to_ascii_uppercase(),
            station_grid: grid.trim().to_ascii_uppercase(),
            excluded: 0,
            rejected: Vec::new(),
            sources: (0..sources).map(|_| Vec::new()).collect(),
            facts: HashMap::new(),
        }
    }

    pub fn scope_matches(&self, call: &str, grid: &str) -> bool {
        self.station_call.eq_ignore_ascii_case(call.trim()) && self.station_grid.eq_ignore_ascii_case(grid.trim())
    }

    /// False means an earlier source touched a contact already merged with a
    /// later source. Rebuild in source order to preserve conflict precedence.
    pub fn append(&mut self, source: usize, record: &HashMap<String, String>, cty: &CountryFile) -> bool {
        if !GoalLog::valid_scope(&self.station_call, &self.station_grid) {
            return true;
        }
        let get = |key| record.get(key).map_or("", |value| value.trim());
        let location = get("my_gridsquare").to_ascii_uppercase();
        let call = get("call").to_ascii_uppercase();
        let band = get("band").to_ascii_lowercase();
        let identity = get("station_callsign");
        let mode = contact_mode(get("mode"), get("submode"));
        let utc = utc_start(get("qso_date"), get("time_on"));
        let reason = if mode.is_none() {
            Some("Missing or unsupported mode")
        } else if mode.is_some_and(|mode| !Bands::supports(&band, mode)) {
            Some("Missing or unsupported band for this mode")
        } else if utc.is_none() {
            Some("Missing or invalid UTC start time")
        } else if !identity.eq_ignore_ascii_case(&self.station_call) && !identity.is_empty() {
            Some("Different station callsign")
        } else if !valid_call(&call) {
            Some("Missing or invalid contact callsign")
        } else if call == self.station_call {
            Some("Contact callsign matches the station callsign")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.excluded += 1;
            // Keep source order even if a local file grows after the WSJT-X log was read.
            let position = self.rejected.partition_point(|(index, _)| *index <= source);
            if position < MAX_EXCLUSION_DETAILS {
                let raw_mode = get("mode");
                let submode = get("submode");
                let mode = match mode {
                    Some(mode) => mode.name().into(),
                    None if submode.is_empty() => exclusion_field(raw_mode),
                    None => format!("{}/{}", exclusion_field(raw_mode), exclusion_field(submode)),
                };
                self.rejected.insert(position, (source, Exclusion {
                    call: exclusion_field(&call),
                    band: exclusion_field(&band),
                    mode,
                    utc: utc.map(|(seconds, _)| seconds),
                    station_call: exclusion_field(&identity.to_ascii_uppercase()),
                    station_grid: exclusion_field(&location),
                    reason,
                    source: source_name(source),
                }));
                self.rejected.truncate(MAX_EXCLUSION_DETAILS);
            }
            return true;
        }
        let mode = mode.expect("checked supported mode");
        let (utc, minute_precision) = utc.expect("checked UTC start time");
        let location_issue = if identity.is_empty() {
            Some(LocationIssue::MissingStation)
        } else if location.is_empty() {
            Some(LocationIssue::MissingGrid)
        } else if !Locator::is_grid(&location) {
            Some(LocationIssue::InvalidGrid)
        } else {
            None
        };
        // Preserve an unassigned station or invalid locator as a possible ambiguity.
        let location = if location_issue.is_some() { String::new() } else { location };
        let key = (call.clone(), band.clone(), mode, utc, minute_precision, location.clone());
        let grid = grid_square(get("gridsquare"));
        let boundary = boundary_grids(get("vucc_grids"), &grid);
        let dxcc = (!get("dxcc").is_empty()).then(|| get("dxcc").parse::<u16>().unwrap_or(0));
        let entity = cty.entity(&call).map_or_else(String::new, |entity| entity.name);
        let state = state_evidence(get("state"), dxcc, &entity);
        let yes = get("lotw_qsl_rcvd").eq_ignore_ascii_case("Y");
        let no = get("lotw_qsl_rcvd").eq_ignore_ascii_case("N");
        let fact = match self.facts.entry(key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                let entries = &mut self.sources[source];
                slot.insert((source, entries.len()));
                entries.push((Fact { call, band, mode, utc, minute_precision, location, location_issue, entity, ..Fact::default() }, source));
                &mut entries.last_mut().expect("just inserted a fact").0
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                let &(first_source, position) = entry.get();
                let (fact, last_source) = &mut self.sources[first_source][position];
                if source < *last_source {
                    return false;
                }
                *last_source = source;
                fact
            }
        };
        if let Some(dxcc) = dxcc {
            if fact.dxcc.is_some_and(|old| old != dxcc) {
                fact.entity_conflict = true;
            }
            fact.dxcc = Some(dxcc);
        }
        fact.qsl_yes |= yes;
        fact.qsl_no |= no;
        fact.merge_grids(&grid, boundary.as_ref());
        merge_text(&mut fact.state, &state, &mut fact.state_conflict);
        let source = source_name(source);
        if !fact.sources.iter().any(|name| name == source) {
            fact.sources.push(source.into());
        }
        true
    }

    pub fn snapshot(&self, cty: &CountryFile) -> GoalLog {
        let mut log = GoalLog {
            station_call: self.station_call.clone(),
            station_grid: self.station_grid.clone(),
            excluded: self.excluded,
            exclusions: self.rejected.iter().map(|(_, row)| row.clone()).collect(),
            dxcc_names: cty.dxcc_names.clone(),
            ..GoalLog::default()
        };
        let sourced_facts = self.sources.iter().enumerate()
            .flat_map(|(source, facts)| facts.iter().map(move |(fact, _)| (source, fact)));
        for (source, fact) in sourced_facts {
            let mut fact = fact.clone();
            if fact.location != log.station_grid {
                log.excluded += 1;
                if log.exclusions.len() < MAX_EXCLUSION_DETAILS {
                    let reason = match fact.location_issue {
                        Some(LocationIssue::MissingStation) => "Missing station callsign",
                        Some(LocationIssue::MissingGrid) => "Missing station grid",
                        Some(LocationIssue::InvalidGrid) => "Invalid station grid",
                        None if fact.location.starts_with(&log.station_grid) || log.station_grid.starts_with(&fact.location)
                            => "Station grid precision differs",
                        None => "Different station grid",
                    };
                    log.exclusions.push(Exclusion {
                        call: exclusion_field(&fact.call),
                        band: exclusion_field(&fact.band),
                        mode: fact.mode.name().into(),
                        utc: Some(fact.utc),
                        station_call: if fact.location_issue == Some(LocationIssue::MissingStation) {
                            String::new()
                        } else {
                            exclusion_field(&self.station_call)
                        },
                        station_grid: exclusion_field(&fact.location),
                        reason,
                        source: source_name(source),
                    });
                }
                log.other_locations.push(fact);
                continue;
            }
            fact.resolve_entity(&log.dxcc_names);
            fact.confirmed = fact.qsl_yes && !fact.qsl_no;
            if fact.confirmed {
                fact.confirmation_sources.insert("Local LoTW receipt field");
            }
            if fact.review() {
                log.review += 1;
            }
            log.has_confirmations |= fact.qsl_yes || fact.qsl_no;
            log.earliest = Some(log.earliest.map_or(fact.utc, |prev| prev.min(fact.utc)));
            log.latest = Some(log.latest.map_or(fact.utc, |prev| prev.max(fact.utc)));
            log.entries.push(fact);
        }
        log
    }
}

impl GoalLog {
    pub fn valid_scope(call: &str, grid: &str) -> bool {
        valid_call(call) && Locator::is_grid(grid)
    }

    pub fn load(paths: &[PathBuf], cty: &CountryFile, my_call: &str, my_grid: &str) -> io::Result<Self> {
        let mut index = GoalLogIndex::new(my_call, my_grid, paths.len());
        if Self::valid_scope(&index.station_call, &index.station_grid) {
            for (source, path) in paths.iter().enumerate() {
                let bytes = match fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                for record in adif::parse_strict(&bytes) {
                    index.append(source, &record, cty);
                }
            }
        }
        Ok(index.snapshot(cty))
    }

    pub fn with_confirmations(mut self, qsls: &BTreeSet<Qsl>, loaded: bool) -> Self {
        let matcher = Matcher::new(&self);
        let updates: Vec<_> = qsls
            .iter()
            .filter_map(|qsl| match matcher.find(qsl) {
                Match::Matched(index) => Some((index, qsl)),
                Match::Ambiguous | Match::Unmatched => None,
            })
            .collect();
        for (index, qsl) in updates {
            let fact = &mut self.entries[index];
            // A conflicting pair of local copies remains in review. A single older
            // negative status can be updated by a later affirmative receipt.
            if fact.confirmation_conflict() {
                continue;
            }
            fact.confirmed = true;
            fact.confirmation_sources.insert(match qsl.source {
                crate::confirmations::Source::LotwReport => "LoTW report",
                crate::confirmations::Source::LotwReceipt => "Imported LoTW receipt field",
            });
            if let Some(dxcc) = qsl.dxcc {
                if fact.dxcc.is_some_and(|old| old != dxcc) {
                    fact.entity_conflict = true;
                    fact.entity.clear();
                }
                fact.dxcc = Some(dxcc);
            }
            fact.merge_grids(&qsl.grid, Some(&qsl.boundary_grids));
            merge_text(&mut fact.state, &qsl.state, &mut fact.state_conflict);
            fact.resolve_entity(&self.dxcc_names);
        }
        self.has_confirmations |= loaded;
        self.review = self.entries.iter().filter(|fact| fact.review()).count();
        self
    }
}

impl Fact {
    fn resolve_entity(&mut self, names: &HashMap<u16, String>) {
        let Some(code) = self.dxcc else { return };
        if let Some(name) = names.get(&code).filter(|_| !self.entity_conflict) {
            self.entity.clone_from(name);
        } else {
            self.entity_conflict = true;
            self.entity.clear();
        }
        if !self.state.is_empty() && (self.entity_conflict || !matches!(code, 6 | 110 | 291)) {
            self.state_conflict = true;
            self.state.clear();
        }
    }

    pub fn review(&self) -> bool {
        self.entity_conflict || self.grid_conflict || self.boundary_conflict || self.state_conflict || self.confirmation_conflict()
    }

    pub fn confirmation_conflict(&self) -> bool {
        self.qsl_yes && self.qsl_no
    }

    fn merge_grids(&mut self, grid: &str, boundary: Option<&BTreeSet<String>>) {
        if let Some(boundary) = boundary {
            if !boundary.is_empty() && !self.boundary_conflict {
                if self.boundary_grids.is_empty() {
                    self.boundary_grids.clone_from(boundary);
                } else if self.boundary_grids != *boundary {
                    self.boundary_conflict = true;
                    self.boundary_grids.clear();
                }
            }
        } else {
            self.boundary_conflict = true;
            self.boundary_grids.clear();
        }
        if self.boundary_grids.contains(grid) && self.boundary_grids.contains(&self.grid) {
            return;
        }
        merge_text(&mut self.grid, grid, &mut self.grid_conflict);
        if !self.grid.is_empty() && !self.boundary_grids.is_empty() && !self.boundary_grids.contains(&self.grid) {
            self.boundary_conflict = true;
            self.boundary_grids.clear();
        }
    }

    pub fn grids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.grid.as_str())
            .filter(|grid| !grid.is_empty() && !self.boundary_grids.contains(*grid))
            .chain(self.boundary_grids.iter().map(String::as_str))
    }
}

type MinuteKey<'a> = (&'a str, &'a str, &'a str, i64);

pub struct Matcher<'a> {
    log: &'a GoalLog,
    minutes: HashMap<MinuteKey<'a>, Vec<(Option<usize>, &'a Fact)>>,
}

impl<'a> Matcher<'a> {
    pub fn new(log: &'a GoalLog) -> Self {
        let mut minutes = HashMap::<_, Vec<_>>::new();
        let scoped = log.entries.iter().enumerate().map(|(index, fact)| (Some(index), fact));
        let other = log.other_locations.iter().map(|fact| (None, fact));
        for (index, fact) in scoped.chain(other) {
            minutes
                .entry((fact.call.as_str(), fact.band.as_str(), fact.mode.name(), fact.utc.div_euclid(60)))
                .or_default()
                .push((index, fact));
        }
        Self { log, minutes }
    }

    pub fn find(&self, qsl: &Qsl) -> Match {
        if qsl.station_call != self.log.station_call {
            return Match::Unmatched;
        }
        let Some(group) = self.minutes.get(&(qsl.call.as_str(), qsl.band.as_str(), qsl.mode.as_str(), qsl.utc.div_euclid(60))) else {
            return Match::Unmatched;
        };
        let fits_grid = |fact: &Fact| {
            qsl.station_grid.is_empty()
                || fact.location.is_empty()
                || qsl.station_grid.starts_with(&fact.location)
                || fact.location.starts_with(&qsl.station_grid)
        };
        let exact: Vec<_> = group
            .iter()
            .filter(|(_, fact)| fits_grid(fact) && !qsl.minute_precision && !fact.minute_precision && fact.utc == qsl.utc)
            .collect();
        let fallback;
        let candidates = if exact.is_empty() {
            fallback =
                group.iter().filter(|(_, fact)| fits_grid(fact) && (qsl.minute_precision || fact.minute_precision)).collect::<Vec<_>>();
            &fallback
        } else {
            &exact
        };
        match candidates.as_slice() {
            [(Some(index), _)] => Match::Matched(*index),
            [] | [(None, _)] => Match::Unmatched,
            _ if candidates.iter().any(|(index, _)| index.is_some()) => Match::Ambiguous,
            _ => Match::Unmatched,
        }
    }
}

pub(crate) fn contact_mode(parent: &str, submode: &str) -> Option<FtxMode> {
    let mode = if submode.is_empty() { parent } else { submode }.parse::<FtxMode>().ok()?;
    let (adif_mode, adif_submode) = mode.adif_parts();
    (parent.eq_ignore_ascii_case(mode.name())
        || (parent.eq_ignore_ascii_case(adif_mode)
            && adif_submode.is_some_and(|name| submode.eq_ignore_ascii_case(name))))
    .then_some(mode)
}

pub(crate) fn valid_call(call: &str) -> bool {
    Calls::is_callsign(call) && call.split('/').all(|part| !part.is_empty())
}

pub(crate) fn grid_square(grid: &str) -> String {
    if Locator::is_grid(grid) && Locator::is_grid(&grid[..4]) {
        grid[..4].to_ascii_uppercase()
    } else {
        String::new()
    }
}

pub(crate) fn boundary_grids(raw: &str, primary: &str) -> Option<BTreeSet<String>> {
    if raw.is_empty() {
        return Some(BTreeSet::new());
    }
    let raw_grids: Vec<_> = raw.split(',').take(5).collect();
    if !matches!(raw_grids.len(), 2 | 4) || raw_grids.iter().any(|grid| grid.trim().len() != 4) {
        return None;
    }
    let grids: BTreeSet<_> = raw_grids.into_iter().map(|raw| grid_square(raw.trim())).collect();
    (matches!(grids.len(), 2 | 4) && !grids.contains("") && (primary.is_empty() || grids.contains(primary))).then_some(grids)
}

fn state_evidence(state: &str, dxcc: Option<u16>, entity: &str) -> String {
    let state = state.to_ascii_uppercase();
    let domestic = match dxcc {
        Some(code) => matches!(code, 6 | 110 | 291),
        None => matches!(entity, "United States" | "Alaska" | "Hawaii"),
    };
    if domestic && us_state(&state) {
        state
    } else {
        String::new()
    }
}
pub(crate) fn utc_start(date: &str, time: &str) -> Option<(i64, bool)> {
    if date.len() != 8 || !matches!(time.len(), 4 | 6) || !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let minute_precision = time.len() == 4;
    let date = NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
    let time = NaiveTime::parse_from_str(time, if minute_precision { "%H%M" } else { "%H%M%S" }).ok()?;
    if time.nanosecond() >= 1_000_000_000 {
        return None;
    }
    Some((date.and_time(time).and_utc().timestamp(), minute_precision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!("qso-goal-log-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn log(&self, name: &str, rows: &[String]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, [adif::HEADER, &rows.concat()].concat()).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn row(fields: &[(&str, &str)]) -> String {
        let mut defaults = [
            ("station_callsign", "K1ABC/P"),
            ("my_gridsquare", "FN31AA"),
            ("call", "ja1abc/p"),
            ("gridsquare", "pm95AB"),
            ("band", "15M"),
            ("mode", "MFSK"),
            ("submode", "FT4"),
            ("qso_date", "20260109"),
            ("time_on", "234507"),
        ];
        for (key, value) in &mut defaults {
            if let Some((_, replacement)) = fields.iter().find(|(k, _)| k == key) {
                *value = replacement;
            }
        }
        adif::record(
            &defaults
                .iter()
                .chain(fields.iter().filter(|(key, _)| !defaults.iter().any(|(k, _)| k == key)))
                .map(|(key, value)| (*key, (*value).to_string()))
                .collect::<Vec<_>>(),
        )
    }

    fn load(paths: &[PathBuf]) -> io::Result<GoalLog> {
        let cty = CountryFile::from_text("Japan: 25: 45: AS: 36.40: -138.40: -9.0: JA:\n JA;");
        GoalLog::load(paths, &cty, "k1abc/p", "fn31aa")
    }

    #[test]
    fn explicit_dxcc_takes_priority_and_invalid_or_conflicting_codes_stay_in_review() {
        let tmp = Fixture::new();
        let log = tmp.log("q.adi", &[
            row(&[("dxcc", "281")]), row(&[("time_on", "234520"), ("dxcc", "2")]),
            row(&[("time_on", "234530"), ("dxcc", "291")]), row(&[("time_on", "234530"), ("dxcc", "339")]),
        ]);
        let cty = CountryFile::from_bytes(include_bytes!("../../../Resources/cty.dat"));
        let facts = GoalLog::load(&[log], &cty, "K1ABC/P", "FN31AA").unwrap();
        assert_eq!(facts.entries.len(), 3);
        assert_eq!(facts.entries[0].entity, "Spain");
        assert!(facts.entries[1..].iter().all(|f| f.entity.is_empty() && f.review()));
    }

    #[test]
    fn exact_scope_and_source_specific_confirmations() {
        let files = Fixture::new();
        let log = files.log(
            "studio.adi",
            &[
                row(&[("qsl_rcvd", "Y")]),
                row(&[("station_callsign", "K1ABC"), ("lotw_qsl_rcvd", "Y")]),
                row(&[("station_callsign", ""), ("operator", "K1ABC/P"), ("lotw_qsl_rcvd", "Y")]),
                row(&[("my_gridsquare", "FN31"), ("lotw_qsl_rcvd", "Y")]),
                row(&[("my_gridsquare", "FN31AB"), ("lotw_qsl_rcvd", "Y")]),
                row(&[("my_gridsquare", ""), ("lotw_qsl_rcvd", "Y")]),
            ],
        );
        let worked = load(&[log.clone(), files.0.join("missing.adi")]).unwrap();
        assert_eq!(worked.entries.len(), 1);
        assert_eq!(worked.entries[0].call, "JA1ABC/P");
        assert_eq!(worked.entries[0].grid, "PM95");
        assert_eq!(worked.entries[0].entity, "Japan");
        assert_eq!(worked.entries[0].mode, FtxMode::Ft4);
        assert!(!worked.entries[0].confirmed);
        assert!(!worked.has_confirmations);

        let duplicate = files.log("wsjtx.adi", &[row(&[("mode", "ft4"), ("submode", ""), ("lotw_qsl_rcvd", "y")])]);
        let confirmed = load(&[log, duplicate]).unwrap();
        assert_eq!(confirmed.entries.len(), 1);
        assert!(confirmed.entries[0].confirmed);
        assert!(confirmed.has_confirmations);
    }

    #[test]
    fn exclusions_explain_rejected_fields_and_deduplicated_locations() {
        let files = Fixture::new();
        let local = files.log("studio.adi", &[
            row(&[]),
            row(&[("station_callsign", "K1ABC")]),
            row(&[("my_gridsquare", "FN31")]),
            row(&[("my_gridsquare", "FN31AB")]),
            row(&[("my_gridsquare", "")]),
            row(&[("my_gridsquare", "X99ZZ"), ("time_on", "234508")]),
            row(&[("station_callsign", ""), ("time_on", "234509")]),
            row(&[("time_on", "24:00")]),
            row(&[("band", "unknown")]),
            row(&[("mode", "SSB"), ("submode", "")]),
            row(&[("call", "/JA1ABC")]),
        ]);
        let mirror = files.log("wsjtx.adi", &[
            row(&[("my_gridsquare", "FN31")]),
            row(&[("station_callsign", "N0CALL")]),
        ]);
        let log = load(&[local, mirror]).unwrap();
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.excluded, 11);
        assert_eq!(log.exclusions.iter().map(|row| row.reason).collect::<Vec<_>>(), [
            "Different station callsign",
            "Missing or invalid UTC start time",
            "Missing or unsupported band for this mode",
            "Missing or unsupported mode",
            "Missing or invalid contact callsign",
            "Different station callsign",
            "Station grid precision differs",
            "Different station grid",
            "Missing station grid",
            "Invalid station grid",
            "Missing station callsign",
        ]);
        assert!(log.exclusions[1].utc.is_none());
        let precision = serde_json::to_value(&log.exclusions[6]).unwrap();
        assert_eq!(precision["stationCall"], "K1ABC/P");
        assert_eq!(precision["stationGrid"], "FN31");
        assert_eq!(precision["source"], "QSO Studio log");
        assert_eq!(log.exclusions[5].source, "WSJT-X log");
    }

    #[test]
    fn exclusion_details_keep_rebuild_order_under_the_display_limit() {
        let cty = CountryFile::from_bytes(include_bytes!("../../../Resources/cty.dat"));
        let mut clean = GoalLogIndex::new("K1ABC/P", "FN31AA", 2);
        let mut incremental = GoalLogIndex::new("K1ABC/P", "FN31AA", 2);
        let make_record = |call: &str| {
            adif::parse_strict(row(&[("station_callsign", "N0CALL"), ("call", call)]).as_bytes()).pop().unwrap()
        };
        let local = make_record("W1ABC");
        let mirror = make_record(&"N9ABC".repeat(20));
        for _ in 0..MAX_EXCLUSION_DETAILS + 5 {
            assert!(incremental.append(1, &mirror, &cty));
        }
        assert!(incremental.append(0, &local, &cty));
        assert!(clean.append(0, &local, &cty));
        for _ in 0..MAX_EXCLUSION_DETAILS + 5 {
            assert!(clean.append(1, &mirror, &cty));
        }
        let snapshot = incremental.snapshot(&cty);
        assert_eq!(snapshot.excluded, MAX_EXCLUSION_DETAILS + 6);
        assert_eq!(snapshot.exclusions.len(), MAX_EXCLUSION_DETAILS);
        assert_eq!(snapshot.exclusions[0].call, "W1ABC");
        assert_eq!(snapshot.exclusions[1].call.len(), 32);
        assert_eq!(snapshot, clean.snapshot(&cty));
    }

    #[test]
    fn malformed_rows_do_not_count_and_adjacent_ft4_contacts_stay_distinct() {
        let files = Fixture::new();
        let log = files.log(
            "studio.adi",
            &[
                row(&[("time_on", "234500"), ("lotw_qsl_rcvd", "N")]),
                row(&[("time_on", "234507")]),
                row(&[("time_on", "2345")]),
                row(&[("time_on", "235960")]),
                row(&[("time_on", "23:45:08")]),
                row(&[("qso_date", "20260229")]),
                row(&[("mode", "FT8")]),
                row(&[("call", "/JA1ABC")]),
                row(&[]).replace("<call:8>", "<call:not-a-length>"),
                row(&[]).replace("<call:8>", "<call:6>"),
                row(&[]).replace("<eor>", "<call:6>JA1ABC <eor>"),
                row(&[]).replace("<eor>", ""),
            ],
        );
        let log = load(&[log]).unwrap();
        assert_eq!(log.entries.len(), 3);
        assert!(log.has_confirmations);
        assert!(!log.entries[0].confirmed);
        assert_eq!(log.entries[1].utc - log.entries[0].utc, 7);
        assert_eq!(log.entries[2].utc, log.entries[0].utc);
        assert!(log.entries[2].minute_precision);
    }

    #[test]
    fn conflicting_grids_remain_unknown_and_unreadable_logs_surface() {
        let files = Fixture::new();
        let log = files.log("studio.adi", &[row(&[]), row(&[("gridsquare", "PM96")]), row(&[])]);
        assert!(load(&[log]).unwrap().entries[0].grid.is_empty());
        assert!(load(std::slice::from_ref(&files.0)).is_err());
    }

    #[test]
    fn confirmations_match_exact_seconds_then_a_unique_minute() {
        use crate::confirmations::Report;
        let files = Fixture::new();
        let log = files.log(
            "studio.adi",
            &[
                row(&[("time_on", "000000"), ("lotw_qsl_rcvd", "N")]),
                row(&[("time_on", "000007")]),
                row(&[("time_on", "0001")]),
                row(&[("time_on", "000200")]),
                row(&[("time_on", "000200"), ("my_gridsquare", "FN31AB")]),
            ],
        );
        let log = load(&[log]).unwrap();
        let receipt = |mut fields: Vec<_>| {
            fields.push(("qsl_rcvd", "Y"));
            let data = format!("<programid:4>LoTW <eoh> {}", row(&fields));
            Report::parse(data.as_bytes(), true).unwrap().facts.pop_first().unwrap()
        };
        let exact = receipt(vec![("time_on", "000000")]);
        let minute = receipt(vec![("time_on", "0000")]);
        let reverse_precision = receipt(vec![("time_on", "000159")]);
        let wrong_suffix = receipt(vec![("time_on", "000000"), ("call", "JA1ABC")]);
        let unknown_location = receipt(vec![("time_on", "000200"), ("my_gridsquare", "")]);
        let explicit_location = receipt(vec![("time_on", "000200")]);
        let matcher = Matcher::new(&log);
        assert_eq!(matcher.find(&exact), Match::Matched(0));
        assert_eq!(matcher.find(&minute), Match::Ambiguous);
        assert_eq!(matcher.find(&reverse_precision), Match::Matched(2));
        assert_eq!(matcher.find(&wrong_suffix), Match::Unmatched);
        assert_eq!(matcher.find(&unknown_location), Match::Ambiguous);
        assert_eq!(matcher.find(&explicit_location), Match::Matched(3));
        let log = log.with_confirmations(&[exact, minute, reverse_precision, wrong_suffix, unknown_location].into(), true);
        assert_eq!(log.entries.iter().map(|fact| fact.confirmed).collect::<Vec<_>>(), [true, false, true, false]);
    }
    #[test]
    fn conflicting_confirmation_flags_do_not_confirm_an_exact_duplicate() {
        let files = Fixture::new();
        let yes = files.log("yes.adi", &[row(&[("lotw_qsl_rcvd", "Y")])]);
        let no = files.log("no.adi", &[row(&[("lotw_qsl_rcvd", "N")])]);
        for paths in [[yes.clone(), no.clone()], [no, yes]] {
            let log = load(&paths).unwrap();
            assert_eq!(log.entries.len(), 1);
            assert!(!log.entries[0].confirmed);
            assert!(log.has_confirmations);
        }
    }
}

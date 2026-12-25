//! Normalized, affirmative LoTW evidence from a complete ADIF report.

use crate::goal_log::{boundary_grids, contact_mode, grid_square, utc_start, valid_call};
use chrono::NaiveDateTime;
use qso_common::{adif, Bands, FtxMode, Locator};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_REPORT_RECORDS: usize = 150_000;
pub const MAX_SAVED_RECORDS: usize = 250_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    LotwReport,
    LotwReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Qsl {
    pub station_call: String,
    pub station_grid: String,
    pub call: String,
    pub band: String,
    pub mode: String,
    pub utc: i64,
    pub minute_precision: bool,
    pub grid: String,
    pub boundary_grids: BTreeSet<String>,
    pub state: String,
    pub dxcc: Option<u16>,
    pub source: Source,
}

impl Qsl {
    pub fn valid(&self) -> bool {
        valid_call(&self.station_call)
            && valid_call(&self.call)
            && self.call != self.station_call
            && self.mode.parse::<FtxMode>().is_ok_and(|mode| mode.name() == self.mode && Bands::supports(&self.band, mode))
            && (0..=253402300799).contains(&self.utc)
            && (!self.minute_precision || self.utc % 60 == 0)
            && (self.station_grid.is_empty()
                || (Locator::is_grid(&self.station_grid) && self.station_grid == self.station_grid.to_ascii_uppercase()))
            && (self.grid.is_empty() || grid_square(&self.grid) == self.grid)
            && matches!(self.boundary_grids.len(), 0 | 2 | 4)
            && self.boundary_grids.iter().all(|grid| !grid.is_empty() && grid_square(grid) == *grid)
            && (self.grid.is_empty() || self.boundary_grids.is_empty() || self.boundary_grids.contains(&self.grid))
            && (self.state.is_empty() || us_state(&self.state))
            && self.dxcc.is_none_or(|code| (1..=999).contains(&code))
    }
}

#[derive(Debug)]
pub struct Report {
    pub facts: BTreeSet<Qsl>,
    pub last_qsl: Option<String>,
    pub explicit_lotw: bool,
    pub invalid: usize,
    /// Sound records of modes that awards here don't count (JS8 is DATA at LoTW, CW, SSB).
    pub other_modes: usize,
}

fn is_lotw(header: &std::collections::HashMap<String, String>) -> bool {
    header.get("programid").is_some_and(|p| p.trim().eq_ignore_ascii_case("LoTW"))
}

impl Report {
    pub fn parse(bytes: &[u8], require_lotw: bool) -> Result<Self, &'static str> {
        if bytes.len() > MAX_IMPORT_BYTES {
            return Err("LoTW report exceeds 32 MiB. Split it into smaller reports.");
        }
        let mut facts = BTreeSet::new();
        let (mut invalid, mut other_modes) = (0, 0);
        let header = adif::strict_report(bytes, MAX_REPORT_RECORDS, |header, record| {
            let get = |key| record.get(key).map_or("", |value| value.trim());
            let source = if is_lotw(header) {
                if !get("qsl_rcvd").eq_ignore_ascii_case("Y") {
                    invalid += 1;
                    return;
                }
                Source::LotwReport
            } else {
                if !get("lotw_qsl_rcvd").eq_ignore_ascii_case("Y") {
                    invalid += 1;
                    return;
                }
                Source::LotwReceipt
            };
            let mode = contact_mode(get("mode"), get("submode"));
            let own_mode = get("app_lotw_mode").parse::<FtxMode>().ok();
            let mode = match (mode, own_mode, source) {
                (Some(mode), Some(own), Source::LotwReport) if mode != own => None,
                (None, Some(own), Source::LotwReport) if get("mode").is_empty() || get("mode").eq_ignore_ascii_case("DATA") => Some(own),
                (mode, _, _) => mode,
            };
            let lotw_mode_invalid = !get("app_lotw_mode").is_empty() && own_mode.is_none() && source == Source::LotwReport;
            let two_way_mismatch = get("app_lotw_2xqsl").eq_ignore_ascii_case("N")
                || !get("band_rx").is_empty() && !get("band_rx").eq_ignore_ascii_case(get("band"));
            let named = [get("mode"), get("submode"), get("app_lotw_mode")];
            let other_mode = mode.is_none() && own_mode.is_none() && named.iter().any(|m| !m.is_empty())
                && named.iter().all(|m| m.parse::<FtxMode>().is_err());
            if other_mode && !two_way_mismatch && !get("call").is_empty() && utc_start(get("qso_date"), get("time_on")).is_some() {
                other_modes += 1;
                return;
            }
            if lotw_mode_invalid || two_way_mismatch {
                invalid += 1;
                return;
            }
            let (Some(mode), Some((utc, minute_precision))) = (mode, utc_start(get("qso_date"), get("time_on"))) else {
                invalid += 1;
                return;
            };
            let station_grid = get("my_gridsquare").to_ascii_uppercase();
            let dxcc = get("dxcc").parse().ok();
            let state = get("state").to_ascii_uppercase();
            let grid = grid_square(get("gridsquare"));
            let Some(boundary_grids) = boundary_grids(get("vucc_grids"), &grid) else {
                invalid += 1;
                return;
            };
            let fact = Qsl {
                station_call: get("station_callsign").to_ascii_uppercase(),
                station_grid,
                call: get("call").to_ascii_uppercase(),
                band: get("band").to_ascii_lowercase(),
                mode: mode.name().into(),
                utc,
                minute_precision,
                grid,
                boundary_grids,
                state: if us_state(&state) && matches!(dxcc, Some(6 | 110 | 291)) { state } else { String::new() },
                dxcc,
                source,
            };
            if fact.valid() {
                facts.insert(fact);
            } else {
                invalid += 1;
            }
        })?;
        let explicit_lotw = is_lotw(&header);
        if require_lotw && !explicit_lotw {
            return Err("The response is missing the LoTW report identity.");
        }
        let last_qsl = header.get("app_lotw_lastqsl").map(|value| value.trim()).filter(|value| !value.is_empty());
        let last_qsl = match last_qsl {
            Some(value) if valid_last_qsl(value) => Some(value.to_owned()),
            Some(_) => return Err("The LoTW report has an invalid last-confirmation date."),
            None => None,
        };
        Ok(Self { facts, last_qsl, explicit_lotw, invalid, other_modes })
    }
}

pub fn valid_last_qsl(value: &str) -> bool {
    value.is_ascii() && value.len() == 19 && NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").is_ok()
}

pub const US_STATES: [(&str, &str); 50] = [
    ("AL", "Alabama"),
    ("AK", "Alaska"),
    ("AZ", "Arizona"),
    ("AR", "Arkansas"),
    ("CA", "California"),
    ("CO", "Colorado"),
    ("CT", "Connecticut"),
    ("DE", "Delaware"),
    ("FL", "Florida"),
    ("GA", "Georgia"),
    ("HI", "Hawaii"),
    ("ID", "Idaho"),
    ("IL", "Illinois"),
    ("IN", "Indiana"),
    ("IA", "Iowa"),
    ("KS", "Kansas"),
    ("KY", "Kentucky"),
    ("LA", "Louisiana"),
    ("ME", "Maine"),
    ("MD", "Maryland"),
    ("MA", "Massachusetts"),
    ("MI", "Michigan"),
    ("MN", "Minnesota"),
    ("MS", "Mississippi"),
    ("MO", "Missouri"),
    ("MT", "Montana"),
    ("NE", "Nebraska"),
    ("NV", "Nevada"),
    ("NH", "New Hampshire"),
    ("NJ", "New Jersey"),
    ("NM", "New Mexico"),
    ("NY", "New York"),
    ("NC", "North Carolina"),
    ("ND", "North Dakota"),
    ("OH", "Ohio"),
    ("OK", "Oklahoma"),
    ("OR", "Oregon"),
    ("PA", "Pennsylvania"),
    ("RI", "Rhode Island"),
    ("SC", "South Carolina"),
    ("SD", "South Dakota"),
    ("TN", "Tennessee"),
    ("TX", "Texas"),
    ("UT", "Utah"),
    ("VT", "Vermont"),
    ("VA", "Virginia"),
    ("WA", "Washington"),
    ("WV", "West Virginia"),
    ("WI", "Wisconsin"),
    ("WY", "Wyoming"),
];

pub fn us_state(state: &str) -> bool {
    US_STATES.iter().any(|&(code, _)| code == state)
}

#[cfg(test)]
mod tests {
    use super::*;

    const QSO: &str =
        "<station_callsign:5>K1ABC <call:5>JA1ZZ <band:3>15m <mode:4>MFSK <submode:3>FT4 <qso_date:8>20260101 <time_on:4>0000";

    #[test]
    fn distinguishes_lotw_and_generic_qsl_evidence() {
        let field = "<qsl_rcvd:1>Y <eor>";
        let lotw = format!("<programid:4>LoTW <app_lotw_numrec:1>1 <eoh> {QSO} {field}");
        let generic = format!("<programid:4>Test <eoh> {QSO} {field}");
        let receipt = format!("<programid:4>Test <eoh> {QSO} <lotw_qsl_rcvd:1>Y <eor>");
        assert_eq!(Report::parse(lotw.as_bytes(), true).unwrap().facts.first().unwrap().mode, "FT4");
        assert!(Report::parse(generic.as_bytes(), false).unwrap().facts.is_empty());
        assert!(Report::parse(generic.as_bytes(), true).is_err());
        assert_eq!(Report::parse(receipt.as_bytes(), false).unwrap().facts.len(), 1);
        assert!(Report::parse(&lotw.as_bytes()[..lotw.len() - 6], false).is_err());
        assert!(Report::parse(lotw.replace("numrec:1>1", "numrec:1>2").as_bytes(), true).is_err());
        assert!(Report::parse(b"<!doctype html><html>", true).is_err());
        let empty = b"<programid:4>LoTW <app_lotw_numrec:1>0 <eoh>";
        assert!(Report::parse(empty, true).unwrap().facts.is_empty());
    }
}

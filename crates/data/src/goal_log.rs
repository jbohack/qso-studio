//! Read-only ADIF evidence for the station identity and location selected in Goals.

use crate::CountryFile;
use chrono::{NaiveDate, NaiveTime, Timelike};
use qso_common::{adif, Bands, Calls, FtxMode, Locator};
use std::collections::{HashMap, HashSet};
use std::{fs, io, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub call: String,
    /// A valid four-character square, or empty when absent or disputed.
    pub grid: String,
    /// CountryFile entity name, or empty when unresolved.
    pub entity: String,
    pub band: String,
    pub mode: FtxMode,
    /// UTC start in seconds. For a minute-precision source, the earliest possible start.
    pub utc: i64,
    pub minute_precision: bool,
    /// An affirmative local LOTW_QSL_RCVD field.
    pub confirmed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalLog {
    pub entries: Vec<Fact>,
    /// At least one in-scope contact has a recognized LoTW receipt status.
    pub has_confirmations: bool,
}

impl GoalLog {
    pub fn load(paths: &[PathBuf], cty: &CountryFile, my_call: &str, my_grid: &str) -> io::Result<Self> {
        let mut log = Self::default();
        let my_call = my_call.trim().to_ascii_uppercase();
        let my_grid = my_grid.trim().to_ascii_uppercase();
        if !valid_call(&my_call) || !Locator::is_grid(&my_grid) {
            return Ok(log);
        }

        let mut seen = HashMap::<_, usize>::new();
        let mut conflicting_grids = HashSet::new();
        let mut explicitly_unconfirmed = HashSet::new();
        for path in paths {
            let bytes = match fs::read(path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for record in adif::parse_strict(&bytes) {
                let get = |key| record.get(key).map_or("", |value| value.trim());
                if !get("station_callsign").eq_ignore_ascii_case(&my_call) || !get("my_gridsquare").eq_ignore_ascii_case(&my_grid) {
                    continue;
                }
                let call = get("call").to_ascii_uppercase();
                if !valid_call(&call) || call == my_call {
                    continue;
                }
                let Ok(mode) = adif::mode(&record).trim().parse::<FtxMode>() else { continue };
                let parent = get("mode");
                let submode = get("submode");
                if !(parent.eq_ignore_ascii_case(mode.name())
                    || (mode == FtxMode::Ft4 && parent.eq_ignore_ascii_case("MFSK") && submode.eq_ignore_ascii_case("FT4")))
                {
                    continue;
                }
                let band = get("band").to_ascii_lowercase();
                if Bands::dial(&band, mode).is_none() {
                    continue;
                }
                let Some((utc, minute_precision)) = utc_start(get("qso_date"), get("time_on")) else { continue };

                let grid = get("gridsquare");
                let grid = if Locator::is_grid(grid) && Locator::is_grid(&grid[..4]) {
                    grid[..4].to_ascii_uppercase()
                } else {
                    String::new()
                };
                let status = get("lotw_qsl_rcvd");
                let confirmed = status.eq_ignore_ascii_case("Y");
                let unconfirmed = status.eq_ignore_ascii_case("N");
                log.has_confirmations |= confirmed || unconfirmed;

                let key = (call.clone(), band.clone(), mode, utc, minute_precision);
                if let Some(&index) = seen.get(&key) {
                    let fact = &mut log.entries[index];
                    if unconfirmed {
                        explicitly_unconfirmed.insert(index);
                    }
                    fact.confirmed = (fact.confirmed || confirmed) && !explicitly_unconfirmed.contains(&index);
                    if !grid.is_empty() && !conflicting_grids.contains(&index) {
                        if fact.grid.is_empty() {
                            fact.grid = grid;
                        } else if fact.grid != grid {
                            fact.grid.clear();
                            conflicting_grids.insert(index);
                        }
                    }
                } else {
                    let index = log.entries.len();
                    seen.insert(key, index);
                    if unconfirmed {
                        explicitly_unconfirmed.insert(index);
                    }
                    let entity = cty.entity(&call).map_or_else(String::new, |entity| entity.name);
                    log.entries.push(Fact { call, grid, entity, band, mode, utc, minute_precision, confirmed });
                }
            }
        }
        Ok(log)
    }
}

fn valid_call(call: &str) -> bool {
    Calls::is_callsign(call) && call.split('/').all(|part| !part.is_empty())
}

fn utc_start(date: &str, time: &str) -> Option<(i64, bool)> {
    if date.len() != 8
        || !matches!(time.len(), 4 | 6)
        || !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit())
    {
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

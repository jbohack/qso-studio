//! Advisory band and UTC-hour rankings from saved receive periods.

use super::{store, History, Scope, Snapshot, Status};
use crate::core::Inner;
use qso_common::{Bands, FtxMode, Locator};
use serde::Serialize;
use serde_json::{json, Value};
use std::{cmp::Reverse, collections::BTreeMap};

const LOOKBACK_DAYS: i64 = 30;
const MIN_VALID_DAYS: u32 = 3;
const MIN_SECONDS_PER_HOUR: f64 = 300.0;
const MAX_SUGGESTIONS: usize = 8;

pub(crate) struct Request {
    today: i64,
    home: Scope,
    site: String,
    snapshot: Snapshot,
    retention_days: u16,
    recording: bool,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Location {
    Site,
    Home,
}

#[derive(Default)]
struct DaySample {
    seconds: f64,
    heard: bool,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    band: &'static str,
    mode: &'static str,
    hour: u16,
    valid_days: u32,
    heard_days: u32,
    monitored_seconds: u32,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Evidence {
    sampled: bool,
    most_valid_days: u32,
    quiet_windows: usize,
    suggestions: Vec<Window>,
}

impl Inner {
    pub(crate) fn activation_outlook_stamp(&self) -> (String, String, u64) {
        (
            self.s.my_call.clone(),
            self.s.my_grid.clone(),
            self.history.config.lock().unwrap().revision,
        )
    }

    pub(crate) fn activation_outlook(&self, site: &str) -> Result<Request, &'static str> {
        let site = site.trim();
        if !Locator::is_grid(site) {
            return Err("invalidGrid");
        }
        let home = Scope {
            grid: self.s.my_grid.trim().to_ascii_uppercase(),
            ..Scope::from_settings(&self.s)
        };
        if !home.ready() {
            return Err("stationNotReady");
        }
        let config = *self.history.config.lock().unwrap();
        let snapshot = self.history.shared.lock().unwrap().clone();
        if History::clear_pending(config, &snapshot) {
            return Err("clearing");
        }
        match snapshot.status {
            Status::Loading | Status::Clearing | Status::Unavailable => {
                return Err(snapshot.status.name())
            }
            Status::Ready => {}
        }
        Ok(Request {
            today: store::day_at(qso_common::now()),
            home,
            site: site.to_ascii_uppercase(),
            snapshot,
            retention_days: config.retention_days,
            recording: config.enabled,
        })
    }
}

fn matches_site(site: &str, grid: &str) -> bool {
    if site.len() == 4 {
        grid.starts_with(site)
    } else {
        grid == site
    }
}

impl Request {
    pub(crate) fn json(self) -> Value {
        let first =
            (self.today - LOOKBACK_DAYS).max(self.today - i64::from(self.retention_days) + 1);
        // Retention includes today, but comparisons use completed UTC days only.
        let (site, home) = if first < self.today {
            self.rank(first)
        } else {
            (Evidence::default(), Evidence::default())
        };
        json!({
            "status": "ready",
            "siteGrid": self.site,
            "homeGrid": self.home.grid,
            "homeCoveredBySite": matches_site(&self.site, &self.home.grid),
            "recording": self.recording,
            "firstDay": (first < self.today).then(|| store::label(first)).flatten(),
            "lastDay": (first < self.today).then(|| store::label(self.today - 1)).flatten(),
            "minValidDays": MIN_VALID_DAYS,
            "minMinutesPerHour": MIN_SECONDS_PER_HOUR / 60.0,
            "site": site,
            "home": home,
        })
    }

    fn rank(&self, first: i64) -> (Evidence, Evidence) {
        let mut windows = BTreeMap::new();
        for (_, day) in self.snapshot.days.range(first..self.today) {
            let mut slots = BTreeMap::new();
            for (key, bin) in &day.bins {
                if key.scope.call != self.home.call || bin.valid_mask() == 0 {
                    continue;
                }
                let location = if matches_site(&self.site, &key.scope.grid) {
                    Location::Site
                } else if key.scope == self.home {
                    Location::Home
                } else {
                    continue;
                };
                let Some(band) = Bands::band(key.dial) else {
                    continue;
                };
                let Some(mode) = FtxMode::ALL.into_iter().find(|m| m.proto() == key.mode) else {
                    continue;
                };
                let slot = slots
                    .entry((location, band.name, mode.name(), key.minute))
                    .or_insert((0_u128, false, mode));
                // At most one sample per time slot, including overlapping dials and grids.
                slot.0 |= bin.valid_mask();
                slot.1 |= !bin.destinations.is_empty();
            }
            let mut samples = BTreeMap::<_, DaySample>::new();
            for ((location, band, mode, minute), (mask, heard, timing)) in slots {
                let sample = samples
                    .entry((location, band, mode, minute / 60))
                    .or_default();
                sample.seconds += f64::from(mask.count_ones()) * timing.period();
                sample.heard |= heard;
            }
            for ((location, band, mode, hour), sample) in samples {
                let window = windows
                    .entry((location, band, mode, hour))
                    .or_insert(Window {
                        band,
                        mode,
                        hour,
                        ..Window::default()
                    });
                if sample.seconds >= MIN_SECONDS_PER_HOUR {
                    window.valid_days += 1;
                    window.heard_days += u32::from(sample.heard);
                    window.monitored_seconds += sample.seconds as u32;
                }
            }
        }
        let mut site = Evidence::default();
        let mut home = Evidence::default();
        for ((location, _, _, _), window) in windows {
            let evidence = match location {
                Location::Site => &mut site,
                Location::Home => &mut home,
            };
            evidence.sampled = true;
            evidence.most_valid_days = evidence.most_valid_days.max(window.valid_days);
            if window.valid_days >= MIN_VALID_DAYS {
                if window.heard_days == 0 {
                    evidence.quiet_windows += 1;
                } else {
                    evidence.suggestions.push(window);
                }
            }
        }
        for evidence in [&mut site, &mut home] {
            evidence.suggestions.sort_unstable_by(|a, b| {
                let rate = (b.heard_days * a.valid_days).cmp(&(a.heard_days * b.valid_days));
                rate.then_with(|| {
                    (
                        Reverse(a.heard_days),
                        Reverse(a.monitored_seconds),
                        a.hour,
                        a.band,
                        a.mode,
                    )
                        .cmp(&(
                            Reverse(b.heard_days),
                            Reverse(b.monitored_seconds),
                            b.hour,
                            b.band,
                            b.mode,
                        ))
                })
            });
            evidence.suggestions.truncate(MAX_SUGGESTIONS);
        }
        (site, home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Period, ReceiveSource, StationFact};
    use std::sync::Arc;

    const TODAY: i64 = 20_000;
    const BAND_20: u64 = 14_074_000;
    const BAND_40: u64 = 7_074_000;

    fn request(site: &str) -> Request {
        Request {
            today: TODAY,
            home: Scope {
                call: "K1ABC".into(),
                grid: "FN31".into(),
            },
            site: site.into(),
            snapshot: Snapshot::default(),
            retention_days: 90,
            recording: false,
        }
    }

    fn listen(
        req: &mut Request,
        day: i64,
        grid: &str,
        dial: u64,
        mode: FtxMode,
        periods: u32,
        heard: Option<bool>,
    ) {
        let days = Arc::make_mut(&mut req.snapshot.days);
        let record = Arc::make_mut(days.entry(day).or_default());
        let start = (day * 86_400 + 18 * 3600) as f64;
        for offset in 0..periods {
            record
                .add(&Period {
                    scope: Scope {
                        call: req.home.call.clone(),
                        grid: grid.into(),
                    },
                    mode,
                    dial,
                    slot: mode.slot(start) + i64::from(offset),
                    source: ReceiveSource::Operator,
                    epoch: 0,
                    result: match heard {
                        Some(true) => Ok(vec![StationFact {
                            call: "G1ABC".into(),
                            country: "England".into(),
                            grid: None,
                            snr: -12,
                            cq: true,
                            eligible_cq: true,
                        }]),
                        Some(false) => Ok(vec![]),
                        None => Err("missingAudio"),
                    },
                    fallback: false,
                    truncated: false,
                })
                .unwrap();
        }
    }

    #[test]
    fn ranks_site_windows_and_keeps_home_evidence_separate() {
        let mut req = request("FN42");
        for age in 1..=4 {
            let day = TODAY - age;
            listen(
                &mut req,
                day,
                "FN42AB",
                BAND_20,
                FtxMode::Ft8,
                20,
                Some(age <= 3),
            );
            listen(
                &mut req,
                day,
                "FN42CD",
                BAND_40,
                FtxMode::Ft4,
                40,
                Some(true),
            );
            listen(
                &mut req,
                day,
                "FN31",
                BAND_40,
                FtxMode::Ft8,
                20,
                Some(age == 1),
            );
        }
        let value = req.json();
        let site = value["site"]["suggestions"].as_array().unwrap();
        assert_eq!(site.len(), 2);
        assert_eq!(
            site[0],
            json!({
                "band": "40m", "mode": "FT4", "hour": 18,
                "validDays": 4, "heardDays": 4, "monitoredSeconds": 1200
            })
        );
        assert_eq!(site[1]["heardDays"], 3);
        assert_eq!(value["home"]["suggestions"][0]["heardDays"], 1);
        assert_eq!(value["home"]["suggestions"][0]["mode"], "FT8");
    }

    #[test]
    fn excludes_gaps_overlapping_samples_and_days_outside_completed_range() {
        let mut req = request("FN42AB");
        req.retention_days = 6;
        for age in 1..=5 {
            let day = TODAY - age;
            // Two overlapping dials still amount to only four minutes of listening.
            listen(
                &mut req,
                day,
                "FN42AB",
                BAND_20,
                FtxMode::Ft8,
                16,
                Some(true),
            );
            listen(
                &mut req,
                day,
                "FN42AB",
                BAND_20 + 1000,
                FtxMode::Ft8,
                16,
                Some(true),
            );
            listen(&mut req, day, "FN42AB", BAND_40, FtxMode::Ft8, 20, None);
            // An imprecise or different location cannot stand in for the subsquare.
            listen(&mut req, day, "FN42", BAND_20, FtxMode::Ft8, 20, Some(true));
            listen(
                &mut req,
                day,
                "FN42CD",
                BAND_20,
                FtxMode::Ft8,
                20,
                Some(true),
            );
        }
        for day in [TODAY, TODAY - 1, TODAY - 2, TODAY - 6, TODAY - 31] {
            listen(
                &mut req,
                day,
                "FN42AB",
                BAND_20,
                FtxMode::Ft8,
                20,
                Some(true),
            );
        }
        let value = req.json();
        assert_eq!(value["site"]["sampled"], true);
        assert_eq!(value["site"]["mostValidDays"], 2);
        assert_eq!(value["site"]["suggestions"], json!([]));
        assert_eq!(value["home"]["sampled"], false);
    }

    #[test]
    fn records_quiet_listening_without_suggesting_a_band() {
        let mut req = request("FN31");
        for age in 1..=3 {
            listen(
                &mut req,
                TODAY - age,
                "FN31",
                BAND_20,
                FtxMode::Ft2,
                80,
                Some(false),
            );
        }
        let value = req.json();
        assert_eq!(value["homeCoveredBySite"], true);
        assert_eq!(value["site"]["quietWindows"], 1);
        assert_eq!(value["site"]["mostValidDays"], 3);
        assert_eq!(value["site"]["suggestions"], json!([]));
        assert_eq!(value["home"]["sampled"], false);
    }
}

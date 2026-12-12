use super::{optional_summit, Activation, Park, Station, MAX_PARKS};
use crate::{
    core::{Inner, Job},
    files,
    web::ActionResult,
};
use chrono::NaiveDate;
use qso_common::{paths, Calls, Locator};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    thread,
};

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    pub(super) station: Station,
    pub(super) date: String,
    pub(super) parks: Vec<Park>,
    pub(super) summit: Option<String>,
    pub(super) grid: String,
}

impl Draft {
    pub(super) fn load(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        let draft: Self = serde_json::from_slice(&bytes).ok()?;
        let summit = draft.summit.as_deref().unwrap_or_default();
        let valid = draft.date.len() == 8
            && NaiveDate::parse_from_str(&draft.date, "%Y%m%d").is_ok()
            && Calls::is_callsign(&draft.station.call)
            && (draft.grid.is_empty() || Locator::is_grid(&draft.grid))
            && (!draft.parks.is_empty() || !summit.is_empty())
            && super::optional_summit(summit).as_ref() == Some(&draft.summit)
            && validated_parks(&draft.parks).as_ref() == Ok(&draft.parks);
        valid.then_some(draft)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        files::replace_file(path, &serde_json::to_vec(self)?)
    }

    fn same_site(&self, other: &Self) -> bool {
        self.station == other.station && self.parks == other.parks && self.summit == other.summit && self.grid == other.grid
    }
}

pub(super) fn path() -> PathBuf {
    paths::data_dir().join("portable-draft.json")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartActivation {
    station: Station,
    date: String,
    #[serde(default)]
    park: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    parks: Vec<Park>,
    #[serde(default)]
    summit: String,
    #[serde(default)]
    grid: String,
}

impl StartActivation {
    fn site(mut self, station: Station) -> Result<Draft, &'static str> {
        if !self.park.trim().is_empty() {
            self.parks.insert(
                0,
                Park {
                    park: self.park,
                    location: self.location,
                },
            );
        } else if !self.location.trim().is_empty() {
            return Err("Enter a park reference with the POTA location code");
        }
        let parks = validated_parks(&self.parks)?;
        let summit = optional_summit(&self.summit).ok_or("Enter a summit reference like W1/HA-001")?;
        if parks.is_empty() && summit.is_none() {
            return Err("Provide your confirmed park or summit");
        }
        let grid = self.grid.trim().to_ascii_uppercase();
        if !grid.is_empty() && !Locator::is_grid(&grid) {
            return Err("Enter a valid Maidenhead field locator");
        }
        Ok(Draft {
            station,
            date: self.date,
            parks,
            summit,
            grid,
        })
    }
}

fn validated_parks(parks: &[Park]) -> Result<Vec<Park>, &'static str> {
    if parks.len() > MAX_PARKS {
        return Err("Enter up to 16 different park references");
    }
    let parks = parks
        .iter()
        .map(Park::validated)
        .collect::<Option<Vec<_>>>()
        .ok_or("Enter a park reference like US-0123 and a location like US-CA or leave the location blank")?;
    if parks.iter().map(|p| &p.park).collect::<HashSet<_>>().len() != parks.len() {
        return Err("Enter each activation park only once");
    }
    Ok(parks)
}

fn operating(me: &Inner) -> bool {
    me.receiver_busy() || me.wspr.is_some() || me.scout.active()
}

pub(super) fn start(me: &mut Inner, action: &str, value: Option<&str>, jobs: &Sender<Job>, now: f64) -> ActionResult {
    let station = Station::read(&me.s);
    if !Calls::is_callsign(&station.call) {
        return ActionResult::fail("Set your station callsign in Settings first");
    }
    if operating(me) {
        return ActionResult::fail("Stop operating before starting an activation");
    }
    if me.pota.draft_pending {
        return ActionResult::fail("Wait for the activation draft to finish saving");
    }
    if me.pota.active(&me.s, now).is_some() {
        return ActionResult::fail("End the current activation before starting another");
    }
    let Some(form) = value.and_then(|v| serde_json::from_str::<StartActivation>(v).ok()) else {
        return ActionResult::fail("Provide your confirmed park or summit");
    };
    if !form.station.matches(&me.s) || form.date != files::utc_day(now) {
        return ActionResult::fail("The station or UTC date changed. Confirm the activation again");
    }
    let site = match form.site(station) {
        Ok(site) => site,
        Err(error) => return ActionResult::fail(error),
    };
    if action == "potaResume" && !me.pota.draft.as_ref().is_some_and(|old| old.same_site(&site)) {
        return ActionResult::fail("Confirm the saved station, field grid and references to resume this draft");
    }
    let jobs = jobs.clone();
    let worker = thread::Builder::new().name("portable-draft".into()).spawn(move || {
        let saved = site.save(&path());
        let _ = jobs.send(Box::new(move |me| {
            me.pota.draft_pending = false;
            me.pota.revision += 1;
            if saved.is_err() {
                me.notice = Some("Could not save the portable activation draft. Check the station folder".into());
                return;
            }
            let now = qso_common::now();
            let start = site.station.matches(&me.s) && site.date == files::utc_day(now) && !operating(me);
            me.pota.draft = Some(site.clone());
            if start {
                me.pota.active = Some(Activation { site, started: now, share_progress: false });
                me.sync_portable_grid();
                me.pota.partner = None;
                me.pota.last_issue = None;
                me.pota.last_issue = None;
                me.log("Portable logging active");
            } else {
                me.notice = Some("Portable draft saved. Stop operating and confirm your station and UTC date".into());
            }
        }));
    });
    if worker.is_err() {
        return ActionResult::fail("Could not start the activation draft writer");
    }
    me.pota.draft_pending = true;
    me.pota.revision += 1;
    ActionResult::ok_with("Saving portable activation")
}

pub(super) fn end(me: &mut Inner, jobs: &Sender<Job>) -> ActionResult {
    if operating(me) {
        return ActionResult::fail("Stop operating before ending an activation");
    }
    if me.pota.draft_pending {
        return ActionResult::fail("Wait for the activation draft to finish saving");
    }
    let jobs = jobs.clone();
    let worker = thread::Builder::new().name("portable-draft".into()).spawn(move || {
        let removed = fs::remove_file(path());
        let _ = jobs.send(Box::new(move |me| {
            me.pota.draft_pending = false;
            me.pota.revision += 1;
            if removed.is_err_and(|error| error.kind() != io::ErrorKind::NotFound) {
                me.notice = Some("Could not remove the portable activation draft. Check the station folder".into());
            } else {
                me.pota.draft = None;
            }
        }));
    });
    if worker.is_err() {
        return ActionResult::fail("Could not start the activation draft writer");
    }
    me.pota.active = None;
    me.pota.last_issue = None;
    me.sync_portable_grid();
    me.pota.partner = None;
    me.pota.last_issue = None;
    me.pota.draft_pending = true;
    me.pota.revision += 1;
    ActionResult::ok_with("Portable activation ended")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovering_a_draft_does_not_restore_attribution_or_grid() {
        let session = format!("qso-portable-draft-{}-{}.json", std::process::id(), crate::core::next_id());
        let path = std::env::temp_dir().join(session);
        let settings = crate::settings::Settings {
            my_call: "K1ABC".into(),
            my_grid: "FN42".into(),
            ..Default::default()
        };
        let draft = Draft {
            station: Station::read(&settings),
            date: "20261212".into(),
            parks: vec![Park {
                park: "US-0123".into(),
                location: "US-MA".into(),
            }],
            summit: Some("W1/HA-001".into()),
            grid: "FN41".into(),
        };
        draft.save(&path).unwrap();
        let pota = super::super::Pota {
            draft: Draft::load(&path),
            ..Default::default()
        };
        let now = 1_797_071_400.0;
        assert!(pota.active(&settings, now).is_none());
        assert_eq!(pota.effective_grid(&settings, now), "FN42");
        assert_eq!(pota.draft, Some(draft));
        fs::remove_file(&path).unwrap();
    }
}

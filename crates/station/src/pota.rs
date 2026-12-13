//! Portable attribution is confirmed locally. Progress and exports use the committed station log.

mod draft;
mod index;

use crate::core::{Inner, Job};
use crate::{files, settings::Settings, web::ActionResult};
use draft::Draft;
pub(crate) use index::Index;
use index::{ParkDay, Progress, SummitDay, SummitProgress};
use qso_common::{adif, Calls, FtxMode};
use qso_ftx::QSORecord;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc::Sender, Arc};

const TARGET_QSOS: usize = 10;
const PARTNER_WINDOW: f64 = 15.0 * 60.0;
const MAX_PARKS: usize = 16;
const EXPIRED: &str = "The activation ended at 00:00 UTC. Confirm your site again to tag contacts";

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Station {
    call: String,
    grid: String,
}

impl Station {
    fn read(s: &Settings) -> Self {
        Self {
            call: s.my_call.trim().to_ascii_uppercase(),
            grid: s.my_grid.trim().to_ascii_uppercase(),
        }
    }

    fn matches(&self, s: &Settings) -> bool {
        !s.privacy_mode && self.call.eq_ignore_ascii_case(s.my_call.trim()) && self.grid.eq_ignore_ascii_case(s.my_grid.trim())
    }
}

#[derive(Clone)]
struct Activation {
    site: Draft,
    started: f64,
    share_progress: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Park {
    park: String,
    #[serde(default)]
    location: String,
}

impl Park {
    fn validated(&self) -> Option<Self> {
        Some(Self {
            park: reference(&self.park)?,
            location: location_code(&self.location)?,
        })
    }

    fn day(&self, date: &str) -> ParkDay {
        ParkDay {
            date: date.into(),
            park: self.park.clone(),
            location: self.location.clone(),
        }
    }

    fn adif(&self) -> String {
        if self.location.is_empty() {
            self.park.clone()
        } else {
            format!("{}@{}", self.park, self.location)
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfirmPartner {
    station: Station,
    call: String,
    #[serde(default)]
    park: String,
    #[serde(default)]
    parks: Vec<String>,
    #[serde(default)]
    summit: String,
    #[serde(default)]
    station_identity: String,
    band: String,
    mode: String,
}

#[derive(Clone)]
struct Partner {
    station: Station,
    call: String,
    parks: Vec<String>,
    summit: Option<String>,
    station_identity: String,
    band: String,
    mode: FtxMode,
    confirmed: f64,
    expires: f64,
}

impl Partner {
    fn view(&self) -> Value {
        json!({
            "call": self.call, "park": self.parks.first(), "parks": self.parks, "summit": self.summit,
            "stationIdentity": self.station_identity, "band": self.band, "mode": self.mode.name(),
            "expires": self.expires, "confirmed": self.confirmed,
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Pota {
    active: Option<Activation>,
    /// The activation that ended at 00:00 UTC: it still tags a contact started before then, and
    /// a contact the day after is flagged rather than silently left untagged.
    ended: Option<Activation>,
    draft: Option<Draft>,
    draft_pending: bool,
    last_issue: Option<&'static str>,
    partner: Option<Partner>,
    index: Option<Result<Arc<Index>, ()>>,
    revision: u64,
    spots: crate::pota_spots::Spots,
}

type Fields = Vec<(&'static str, String)>;

#[derive(Default)]
pub(crate) struct Attribution {
    fields: Fields,
    consume_partner: bool,
    observed: bool,
    issue: Option<&'static str>,
}

impl Attribution {
    pub(crate) fn log_record(&self, ordinary: &str, fields: &Fields) -> String {
        if self.fields.is_empty() {
            return ordinary.to_string();
        }
        let mut fields = fields.clone();
        fields.extend_from_slice(&self.fields);
        adif::record(&fields)
    }
}

impl Pota {
    pub(crate) fn recover_draft() -> Self {
        Self {
            draft: Draft::load(&draft::path()),
            ..Self::default()
        }
    }

    fn active(&self, s: &Settings, at: f64) -> Option<&Activation> {
        self.active
            .as_ref()
            .filter(|a| a.site.station.matches(s) && at >= a.started && files::utc_day(at) == a.site.date)
    }

    pub(crate) fn effective_grid<'a>(&'a self, s: &'a Settings, at: f64) -> &'a str {
        self.active(s, at)
            .map(|a| a.site.grid.as_str())
            .filter(|grid| !grid.is_empty())
            .unwrap_or(&s.my_grid)
    }

    fn partner(&self, s: &Settings, now: f64) -> Option<&Partner> {
        self.partner
            .as_ref()
            .filter(|p| p.station.matches(s) && (p.confirmed..p.expires).contains(&now))
    }

    pub(crate) fn expire_site(&mut self) {
        self.ended = self.active.take();
        self.partner = None;
        self.revision += 1;
    }

    /// The confirmed site's UTC day has ended (or a newer site replaced one that had).
    pub(crate) fn day_over(&mut self, now: f64) -> bool {
        let Some(active) = &self.active else { return false };
        if files::utc_day(now) != active.site.date {
            return true;
        }
        self.ended = None;
        false
    }

    /// The same activation, for a contact that started on its day but is logged after 00:00 UTC.
    fn ended(&self, s: &Settings, at: f64) -> Option<&Activation> {
        self.ended
            .as_ref()
            .filter(|a| a.site.station.matches(s) && at >= a.started && files::utc_day(at) == a.site.date)
    }

    /// A contact on the UTC day after an activation's, which it no longer covers.
    fn expired(&self, s: &Settings, at: f64) -> bool {
        let day = |t: f64| (t / 86_400.0).floor() as i64;
        [&self.active, &self.ended].into_iter().flatten().any(|a| {
            a.site.station.matches(s) && files::utc_day(at) != a.site.date && day(at) == day(a.started) + 1
        })
    }

    pub(crate) fn discard_changed_station(&mut self, s: &Settings) {
        if self.active.as_ref().is_some_and(|a| !a.site.station.matches(s)) || self.partner.as_ref().is_some_and(|p| !p.station.matches(s))
        {
            self.active = None;
            self.partner = None;
            self.last_issue = None;
            self.revision += 1;
        }
        if self.ended.as_ref().is_some_and(|a| !a.site.station.matches(s)) {
            self.ended = None;
        }
        if !s.web_enabled {
            if let Some(active) = self.active.as_mut() {
                active.share_progress = false;
            }
        }
        if s.privacy_mode {
            self.spots.clear();
        }
    }

    pub(crate) fn attribution(&self, s: &Settings, q: &QSORecord) -> Attribution {
        let mut result = Attribution::default();
        let call = Calls::clean(&q.call);
        let active = self.active(s, q.start).or_else(|| self.ended(s, q.start));
        let partner = self
            .partner(s, q.end)
            .filter(|p| p.call == call && p.band == q.band && p.mode == q.mode);
        let expired = active.is_none() && self.expired(s, q.start);
        result.observed = active.is_some() || partner.is_some() || expired;
        // Only explicit operator actions can tag a native portable contact.
        if !q.manual {
            result.issue = Some(if expired { EXPIRED } else { "Automatic contact has no park or summit attribution" });
            return result;
        }
        if !valid_band(&q.band) || !Calls::is_callsign(&call) || Calls::same(s.my_call.trim(), &call) {
            result.issue = Some("Contact has no portable attribution because the callsign or band could not be verified");
            return result;
        }
        if let Some(a) = active {
            add_own_parks(&mut result.fields, &a.site.parks);
            if let Some(summit) = &a.site.summit {
                result.fields.push(("my_sota_ref", summit.clone()));
            }
        }
        if let Some(p) = self
            .partner(s, q.end)
            .filter(|p| p.call == call && p.band == q.band && p.mode == q.mode)
        {
            add_partner_parks(&mut result.fields, &p.parks);
            if let Some(summit) = &p.summit {
                result.fields.push(("sota_ref", summit.clone()));
            }
            if !p.station_identity.is_empty() {
                result.fields.push(("app_qsostudio_station_identity", p.station_identity.clone()));
            }
            result.consume_partner = true;
        }
        if !result.fields.is_empty() {
            let action = if q.answered_cq { "ANSWER" } else { "MANUAL" };
            result.fields.push(("app_qsostudio_operator_action", action.into()));
        }
        if expired {
            result.issue = Some(EXPIRED);
        }
        result
    }

    pub(crate) fn queued(&mut self, attribution: Attribution) {
        if attribution.observed && self.last_issue != attribution.issue {
            self.last_issue = attribution.issue;
            self.revision += 1;
        }
        if attribution.consume_partner {
            self.partner = None;
            self.revision += 1;
        }
    }

    pub(crate) fn install_log(&mut self, index: Result<Arc<Index>, ()>) -> Option<Result<Arc<Index>, ()>> {
        self.revision += 1;
        self.index.replace(index)
    }

    fn park_progress(&self, active: Option<&Activation>) -> Vec<Value> {
        let Some(active) = active else {
            return Vec::new();
        };
        let days = self.index().and_then(|i| i.stations.get(&active.site.station.call));
        active
            .site
            .parks
            .iter()
            .map(|park| {
                let day = park.day(&active.site.date);
                days.and_then(|days| days.get(&day))
                    .map_or_else(|| Progress::default().view(&day), |progress| progress.view(&day))
            })
            .collect()
    }

    fn summit_progress(&self, active: Option<&Activation>) -> Option<Value> {
        let active = active?;
        let day = SummitDay {
            date: active.site.date.clone(),
            summit: active.site.summit.clone()?,
        };
        let progress = self.index().and_then(|i| i.summits.get(&active.site.station.call)?.get(&day));
        Some(progress.map_or_else(|| SummitProgress::default().view(&day), |progress| progress.view(&day)))
    }

    pub(crate) fn state(&self, s: &Settings, now: f64, local: bool) -> Value {
        if s.privacy_mode {
            return Value::Null;
        }
        let active = self.active(s, now);
        if !local {
            if !s.web_enabled || !active.is_some_and(|a| a.share_progress) {
                return Value::Null;
            }
            // Allow-list just the counters. Never forward a site, draft, spot, warning or QSO.
            let parks: Vec<_> = self.park_progress(active).into_iter().map(|p| {
                json!({"count": p["qsos"], "target": p["target"]})
            }).collect();
            let summit = self.summit_progress(active).map(|p| {
                json!({"count": p["stations"], "target": p["target"]})
            });
            return json!({"countsOnly": true, "parks": parks, "summit": summit, "logStatus": self.log_status()});
        }
        let partner = self.partner(s, now);
        let parks = active.map_or(&[][..], |a| a.site.parks.as_slice());
        json!({
            "revision": self.revision,
            "date": files::utc_day(now),
            "canShare": s.web_enabled && active.is_some(),
            "sharing": active.is_some_and(|a| a.share_progress),
            "activePark": parks.first().map(|p| &p.park),
            "activeParks": parks,
            "activeSummit": active.and_then(|a| a.site.summit.as_ref()),
            "grid": self.effective_grid(s, now),
            "logStatus": self.log_status(),
            "partner": partner.and_then(|p| p.parks.first()),
            "partnerSummit": partner.and_then(|p| p.summit.as_ref()),
            "parkProgress": self.park_progress(active),
            "summitProgress": self.summit_progress(active),
            "draft": active.is_none().then_some(self.draft.as_ref()).flatten(),
            "draftPending": self.draft_pending,
            "lastIssue": self.last_issue,
        })
    }

    pub(crate) fn view(&self, s: &Settings, now: f64) -> Value {
        let active = self.active(s, now);
        let station = Station::read(s);
        let idx = self.index();
        let days = idx.and_then(|i| i.stations.get(&station.call));
        let history: Vec<_> = days
            .into_iter()
            .flat_map(|days| days.iter().rev())
            .map(|(day, progress)| progress.view(day))
            .collect();
        let summit_days = idx.and_then(|i| i.summits.get(&station.call));
        let (summit_history, chases): (Vec<_>, Vec<_>) = summit_days
            .into_iter()
            .flat_map(|days| days.iter().rev())
            .partition(|(day, _)| !day.summit.is_empty());
        let summit_history: Vec<_> = summit_history.into_iter().map(|(day, progress)| progress.view(day)).collect();
        let chases: Vec<_> = chases.into_iter().map(|(day, progress)| progress.view(day)).collect();
        let hunts: Vec<_> = idx
            .and_then(|i| i.hunts.get(&station.call))
            .into_iter()
            .flat_map(|days| days.iter().rev())
            .map(|(date, progress)| progress.hunt_view(date))
            .collect();
        let parks = self.park_progress(active);
        let worked_parks = idx.and_then(|i| i.worked_parks.get(&station.call));
        let worked_summits = idx.and_then(|i| i.worked_summits.get(&station.call));
        json!({
            "current": parks.first(), "currentParks": parks, "history": history,
            "summitCurrent": self.summit_progress(active), "summitHistory": summit_history,
            "chases": chases, "hunts": hunts,
            "workedParks": worked_parks, "workedSummits": worked_summits,
            "draft": active.is_none().then_some(self.draft.as_ref()).flatten(),
            "draftPending": self.draft_pending,
            "lastIssue": self.last_issue,
            "logStatus": self.log_status(),
            "grid": self.effective_grid(s, now),
            "partner": self.partner(s, now).map(Partner::view),
            "target": TARGET_QSOS,
            "validCall": Calls::is_callsign(&station.call),
            "spots": self.spots.view(now),
            "sotaSpots": self.spots.view_sota(now),
            "simulate": files::simulate(),
        })
    }

    fn log_status(&self) -> &str {
        match self.index {
            Some(Ok(_)) => "ready",
            Some(Err(())) => "error",
            None => "loading",
        }
    }

    fn index(&self) -> Option<&Index> {
        self.index.as_ref()?.as_deref().ok()
    }

    pub(crate) fn export(&self, s: &Settings, q: &HashMap<String, String>) -> Option<Vec<u8>> {
        serde_json::to_vec(&self.index()?.export(&Station::read(s).call, q)?).ok()
    }
}

pub(crate) fn perform(me: &mut Inner, action: &str, value: Option<&str>, jobs: &Sender<Job>) -> ActionResult {
    if me.s.privacy_mode {
        return ActionResult::fail("Turn off Privacy mode to use portable logging");
    }
    let now = qso_common::now();
    match action {
        "potaStart" | "potaResume" => draft::start(me, action, value, jobs, now),
        "potaEnd" | "potaClearDraft" => draft::end(me, jobs),
        "potaShareProgress" => {
            if !me.s.web_enabled || me.pota.active(&me.s, now).is_none() {
                return ActionResult::fail("Enable web access and confirm a site before sharing progress");
            }
            let share = match value {
                Some("1") => true,
                Some("0") => false,
                _ => return ActionResult::fail("Choose whether to share progress"),
            };
            if let Some(active) = me.pota.active.as_mut() {
                active.share_progress = share;
            }
            me.pota.revision += 1;
            ActionResult::ok()
        }
        "potaConfirmPartner" => confirm_partner(me, value, now),
        "potaClearPartner" => {
            me.pota.partner = None;
            me.pota.revision += 1;
            ActionResult::ok()
        }
        "potaRefreshSpots" => refresh_spots(me, crate::pota_spots::Program::Pota, jobs, now),
        "potaRefreshSummitSpots" => refresh_spots(me, crate::pota_spots::Program::Sota, jobs, now),
        _ => ActionResult::fail("Unknown portable logging action"),
    }
}

fn confirm_partner(me: &mut Inner, value: Option<&str>, now: f64) -> ActionResult {
    let station = Station::read(&me.s);
    if !Calls::is_callsign(&station.call) {
        return ActionResult::fail("Set your station callsign in Settings first");
    }
    let Some(form) = value.and_then(|v| serde_json::from_str::<ConfirmPartner>(v).ok()) else {
        return ActionResult::fail("Provide the other station's callsign and confirmed references");
    };
    if !form.station.call.eq_ignore_ascii_case(&station.call) || !form.station.grid.eq_ignore_ascii_case(me.pota.effective_grid(&me.s, now))
    {
        return ActionResult::fail("The station changed. Check the callsign and confirm again");
    }
    let mode = me.mode();
    if form.band != me.band() || form.mode != mode.name() || !valid_band(&form.band) {
        return ActionResult::fail("The station band or mode changed. Check it and confirm again");
    }
    let call = form.call.trim().to_ascii_uppercase();
    if !Calls::is_callsign(&call) || Calls::same(&call, &station.call) {
        return ActionResult::fail("Enter the other station's exact callsign");
    }
    let mut parks = form.parks;
    if !form.park.trim().is_empty() {
        parks.insert(0, form.park);
    }
    let Some(parks) = parks.iter().map(|p| reference(p)).collect::<Option<Vec<_>>>() else {
        return ActionResult::fail("Enter park references like US-0123 or US-12345");
    };
    if parks.len() > MAX_PARKS || parks.iter().collect::<HashSet<_>>().len() != parks.len() {
        return ActionResult::fail("Enter up to 16 different partner park references");
    }
    let Some(summit) = optional_summit(&form.summit) else {
        return ActionResult::fail("Enter a summit reference like W1/HA-001");
    };
    let identity = form.station_identity.trim().to_ascii_uppercase();
    if !identity.is_empty() && (!Calls::is_callsign(&identity) || Calls::same(&identity, &station.call)) {
        return ActionResult::fail("Enter a valid identity for the other station");
    }
    if parks.is_empty() && summit.is_none() && identity.is_empty() {
        return ActionResult::fail("Provide a confirmed partner reference or station identity");
    }
    if me.pota.active(&me.s, now).is_some_and(|a| {
        a.site.parks.iter().any(|own| parks.contains(&own.park)) || summit.as_ref().is_some_and(|s| a.site.summit.as_ref() == Some(s))
    }) {
        return ActionResult::fail("Enter partner references distinct from your own");
    }
    me.pota.partner = Some(Partner {
        station,
        call,
        parks,
        summit,
        station_identity: identity,
        band: form.band,
        mode,
        confirmed: now,
        expires: now + PARTNER_WINDOW,
    });
    me.pota.revision += 1;
    ActionResult::ok_with("Confirmed partner details for the next matching QSO")
}

fn refresh_spots(me: &mut Inner, program: crate::pota_spots::Program, jobs: &Sender<Job>, now: f64) -> ActionResult {
    if me.shutting_down {
        return ActionResult::fail("The station is shutting down");
    }
    let result = crate::pota_spots::refresh(&mut me.pota.spots, program, jobs, now);
    me.pota.revision += 1;
    result
}

pub(crate) fn install_spots(
    me: &mut Inner, program: crate::pota_spots::Program, generation: u64, result: Result<crate::pota_spots::Update, ()>,
) {
    if !me.s.privacy_mode && !me.shutting_down && me.pota.spots.install(program, generation, result, qso_common::now()) {
        me.pota.revision += 1;
    }
}

pub(crate) fn reference(value: &str) -> Option<String> {
    let (country, number) = value.trim().split_once('-')?;
    ((1..=4).contains(&country.len())
        && country.bytes().all(|b| b.is_ascii_alphanumeric())
        && (4..=5).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{}-{number}", country.to_ascii_uppercase()))
}

pub(crate) fn summit_reference(value: &str) -> Option<String> {
    let (association, region) = value.trim().split_once('/')?;
    let (region, number) = region.split_once('-')?;
    ((1..=5).contains(&association.len())
        && association.bytes().all(|b| b.is_ascii_alphanumeric())
        && (2..=3).contains(&region.len())
        && region.bytes().all(|b| b.is_ascii_alphanumeric())
        && number.len() == 3
        && number.bytes().all(|b| b.is_ascii_digit())
        && number != "000")
        .then(|| format!("{association}/{region}-{number}").to_ascii_uppercase())
}

fn optional_summit(value: &str) -> Option<Option<String>> {
    if value.trim().is_empty() {
        Some(None)
    } else {
        summit_reference(value).map(Some)
    }
}

fn location_code(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        return Some(value);
    }
    let (program, region) = value.split_once('-')?;
    (program.len() == 2
        && program.bytes().all(|b| b.is_ascii_uppercase())
        && (1..=3).contains(&region.len())
        && region.bytes().all(|b| b.is_ascii_alphanumeric()))
    .then_some(value)
}

fn add_own_parks(fields: &mut Fields, parks: &[Park]) {
    if let Some(first) = parks.first() {
        fields.extend([
            ("my_sig", "POTA".into()),
            ("my_sig_info", first.park.clone()),
            ("my_pota_ref", parks.iter().map(Park::adif).collect::<Vec<_>>().join(",")),
        ]);
    }
}

fn add_partner_parks(fields: &mut Fields, parks: &[String]) {
    if let Some(first) = parks.first() {
        fields.extend([("sig", "POTA".into()), ("sig_info", first.clone()), ("pota_ref", parks.join(","))]);
    }
}

fn valid_band(band: &str) -> bool {
    let number_len = band.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
    let (number, unit) = band.split_at(number_len);
    ["M", "CM", "MM"].iter().any(|suffix| unit.eq_ignore_ascii_case(suffix))
        && number.len() <= 6
        && number.parse::<f64>().is_ok_and(|n| n > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_log::{LocalLog, Update};
    use std::fs;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    fn station() -> Settings {
        Settings {
            my_call: "K1ABC".into(),
            my_grid: "FN42".into(),
            ..Settings::default()
        }
    }

    fn record(start: f64) -> QSORecord {
        QSORecord {
            call: "JA1ABC/P".into(),
            grid: "PM95".into(),
            sent: "-10".into(),
            rcvd: "-03".into(),
            start,
            end: start + 45.0,
            band: "20m".into(),
            mode: FtxMode::Ft4,
            dial_hz: 14_080_000,
            tx_freq: 1500,
            manual: true,
            answered_cq: false,
        }
    }

    #[test]
    fn park_attribution_is_contact_scoped_and_expires() {
        let start = 1_776_038_340.0;
        let s = station();
        let day = ParkDay {
            date: files::utc_day(start),
            park: "US-0123".into(),
            location: "US-MA".into(),
        };
        let mut pota = Pota {
            active: Some(Activation {
                site: Draft {
                    station: Station::read(&s),
                    date: day.date,
                    parks: vec![Park {
                        park: day.park,
                        location: day.location,
                    }],
                    summit: None,
                    grid: s.my_grid.clone(),
                },
                started: start,
                share_progress: false,
            }),
            partner: Some(Partner {
                station: Station::read(&s),
                call: "JA1ABC/P".into(),
                parks: vec!["JP-55555".into()],
                summit: None,
                station_identity: String::new(),
                confirmed: start,
                band: "20m".into(),
                mode: FtxMode::Ft4,
                expires: start + PARTNER_WINDOW,
            }),
            ..Pota::default()
        };

        let before = pota.attribution(&s, &record(start - 60.0));
        assert!(!before.fields.iter().any(|(k, _)| *k == "my_sig"));
        let mut wrong_qso = record(start);
        wrong_qso.call = "JA1ABC".into();
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        wrong_qso.call = "JA1ABC/P".into();
        wrong_qso.mode = FtxMode::Ft8;
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        wrong_qso.mode = FtxMode::Ft4;
        wrong_qso.band = "40m".into();
        assert!(!pota.attribution(&s, &wrong_qso).consume_partner);
        let result = pota.attribution(&s, &record(start + 10.0));
        let fields: HashMap<_, _> = result.fields.iter().cloned().collect();
        assert_eq!(fields["my_sig_info"], "US-0123");
        assert_eq!(fields["my_pota_ref"], "US-0123@US-MA");
        assert_eq!(fields["sig_info"], "JP-55555");
        assert_eq!(fields["pota_ref"], "JP-55555");
        assert!(result.consume_partner);
        let mut automatic = record(start + 30.0);
        automatic.manual = false;
        assert!(pota.attribution(&s, &automatic).fields.is_empty());
        assert!(!pota.attribution(&s, &record(start + PARTNER_WINDOW)).consume_partner);
        assert!(pota.attribution(&s, &record(start + 86400.0)).fields.is_empty());
        pota.queued(result);
        assert!(!pota.attribution(&s, &record(start + 30.0)).consume_partner);
        let private = Settings {
            privacy_mode: true,
            ..s.clone()
        };
        assert!(pota.attribution(&private, &record(start + 30.0)).fields.is_empty());
        pota.discard_changed_station(&private);
        assert!(pota.attribution(&s, &record(start + 30.0)).fields.is_empty());
    }

    #[test]
    fn activation_on_the_home_grid_ends_at_midnight_and_says_so() {
        // A minute before 00:00 UTC, on the home grid (no field grid to expire it).
        let start = 1_776_038_340.0;
        let s = station();
        let mut pota = Pota {
            active: Some(Activation {
                site: Draft {
                    station: Station::read(&s),
                    date: files::utc_day(start),
                    parks: vec![Park { park: "US-0123".into(), location: String::new() }],
                    summit: None,
                    grid: String::new(),
                },
                started: start,
                share_progress: false,
            }),
            ..Pota::default()
        };
        assert!(!pota.day_over(start + 30.0));
        assert!(pota.day_over(start + 90.0));
        pota.expire_site();
        assert!(!pota.day_over(start + 90.0));
        assert_eq!(pota.effective_grid(&s, start + 90.0), "FN42");

        // Started before midnight, logged after: still the activation's.
        let straddling = pota.attribution(&s, &record(start + 30.0));
        assert!(straddling.fields.iter().any(|(k, v)| *k == "my_sig_info" && v == "US-0123"));
        assert_eq!(straddling.issue, None);
        // The next UTC day: untagged, and flagged.
        let after = pota.attribution(&s, &record(start + 90.0));
        assert!(after.fields.is_empty() && after.observed);
        assert_eq!(after.issue, Some(EXPIRED));
        let mut automatic = record(start + 120.0);
        automatic.manual = false;
        assert_eq!(pota.attribution(&s, &automatic).issue, Some(EXPIRED));
        pota.queued(after);
        assert_eq!(pota.last_issue, Some(EXPIRED));
        // Days later it's an ordinary contact again.
        assert_eq!(pota.attribution(&s, &record(start + 3.0 * 86_400.0)).issue, None);
        // A newer activation replaces the ended one.
        let mut today = pota.ended.clone().unwrap();
        today.site.date = files::utc_day(start + 90.0);
        today.started = start + 90.0;
        pota.active = Some(today);
        assert!(!pota.day_over(start + 100.0));
        assert!(pota.ended.is_none());
    }

    #[test]
    fn combined_attribution_keeps_one_durable_contact() {
        let start = 1_776_038_340.0;
        let settings = station();
        let site = Draft {
            station: Station::read(&settings),
            date: files::utc_day(start),
            parks: vec![
                Park {
                    park: "US-0123".into(),
                    location: "US-MA".into(),
                },
                Park {
                    park: "US-0124".into(),
                    location: String::new(),
                },
            ],
            summit: Some("W1/HA-001".into()),
            grid: "FN41".into(),
        };
        let pota = Pota {
            active: Some(Activation {
                site: site.clone(),
                started: start,
                share_progress: false,
            }),
            draft: Some(site),
            partner: Some(Partner {
                station: Station::read(&settings),
                call: "JA1ABC/P".into(),
                parks: vec!["JP-55555".into(), "JP-55556".into()],
                summit: Some("JA/KN-001".into()),
                station_identity: "JA1ABC".into(),
                band: "20m".into(),
                mode: FtxMode::Ft4,
                confirmed: start,
                expires: start + PARTNER_WINDOW,
            }),
            ..Default::default()
        };
        let contact = record(start + 50.0);
        let fields = vec![
            ("call", contact.call.clone()),
            ("rst_sent", contact.sent.clone()),
            ("rst_rcvd", contact.rcvd.clone()),
        ];
        let tagged = pota.attribution(&settings, &contact).log_record(&adif::record(&fields), &fields);
        let records = adif::parse_strict(tagged.as_bytes());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["my_pota_ref"], "US-0123@US-MA,US-0124");
        assert_eq!(records[0]["pota_ref"], "JP-55555,JP-55556");
        assert_eq!(records[0]["my_sota_ref"], "W1/HA-001");
        assert_eq!(records[0]["sota_ref"], "JA/KN-001");
        assert_eq!(records[0]["rst_sent"], "-10");
        assert_eq!(records[0]["rst_rcvd"], "-03");
        assert_eq!(pota.effective_grid(&settings, contact.start), "FN41");
        assert_eq!(settings.my_grid, "FN42");
        assert!(pota.state(&settings, start + 86_400.0, true)["activeSummit"].is_null());
        assert_eq!(pota.state(&settings, start + 86_400.0, true)["draft"]["summit"], "W1/HA-001");
        assert_eq!(pota.effective_grid(&settings, start + 86_400.0), "FN42");
    }

    #[test]
    fn durable_activation_export_counts_unique_qsos_by_utc_day_and_location() {
        check_activation_export(false);
    }

    #[test]
    fn durable_activation_export_after_a_blocked_write() {
        check_activation_export(true);
    }

    fn check_activation_export(block_write: bool) {
        let dir = std::env::temp_dir().join(format!("qso-pota-test-{}-{}", std::process::id(), crate::core::next_id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("test.adi");
        // Hold the real journal lock until the worker reports the blocked write.
        let mut guard = block_write.then(|| {
            let lock = fs::File::create(path.with_extension("lock")).unwrap();
            lock.try_lock().unwrap();
            lock
        });
        let (tx, updates) = mpsc::channel();
        let writer = LocalLog::start(path.clone(), move |update| {
            let _ = tx.send(update);
        })
        .unwrap();
        let mut submitted = 0;
        let mut write = |call: &str, station: &str, date: &str, time: &str, band: &str, location: &str, partner: &str| {
            let mut fields = vec![
                ("station_callsign", station.into()),
                ("call", call.into()),
                ("qso_date", date.into()),
                ("time_on", time.into()),
                ("band", band.into()),
                ("mode", "MFSK".into()),
                ("submode", "FT4".into()),
            ];
            add_own_parks(
                &mut fields,
                &[Park {
                    park: "US-0123".into(),
                    location: location.into(),
                }],
            );
            if !partner.is_empty() {
                add_partner_parks(&mut fields, &[partner.into()]);
            }
            assert!(writer.append(adif::record(&fields)));
            submitted += 1;
        };
        write("JA1ABC/P", "K1ABC", "20260401", "010203", "20m", "US-MA", "JP-55555");
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "20m", "US-MA", "JP-55555"); // duplicate
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "40m", "US-MA", "JP-55555"); // another band
        write("JA1ABC/P", "K1ABC", "20260401", "020304", "20m", "US-MA", "JP-55556"); // another counterpart park
        write("W1AAA", "K1ABC", "20260401", "2300", "20m", "US-MA", "");
        write("W1AAA", "K1ABC", "20260401", "2500", "40m", "US-MA", ""); // invalid time
        write("W1AAA", "K1ABC", "20260402", "0000", "20m", "US-MA", ""); // new UTC day
        write("W1AAA", "K1ABC", "20260401", "0203", "20m", "US-NH", ""); // another location
        write("W1AAA", "K9XYZ", "20260401", "0203", "20m", "US-MA", ""); // different station

        // Shutdown flush is best effort. Only Saved confirms the journal reached
        // the log, and one recovery notification may cover several queued QSOs.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saved = 0;
        let mut warning = None;
        while saved < submitted {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "Saved {saved}/{submitted} records. Last warning: {warning:?}");
            match updates.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(Update::Saved { count, .. }) => saved += count,
                Ok(Update::Warning(message)) => {
                    warning = Some(message);
                    drop(guard.take());
                }
                // Prompt a retry of pending writes without submitting a contact twice.
                Err(RecvTimeoutError::Timeout) => writer.flush(),
                Err(RecvTimeoutError::Disconnected) => panic!("Writer stopped after {saved}/{submitted} records"),
            }
        }
        assert!(guard.is_none(), "Expected a blocked write");
        assert_eq!(saved, submitted);
        drop(writer);
        assert_eq!(adif::records(&path).len(), submitted);
        assert!(!path.with_extension("pending.json").exists());

        let mut reopened = Pota::default();
        let _ = reopened.install_log(Index::load(&path).map(Arc::new));
        let s = station();
        let now = 1_776_000_000.0;
        let history = reopened.view(&s, now);
        assert!(history["current"].is_null());
        assert_eq!(history["history"].as_array().unwrap().len(), 3);
        let day = history["history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["day"]["date"] == "20260401" && item["day"]["location"] == "US-MA")
            .unwrap();
        assert_eq!(day["qsos"], 4);
        assert_eq!(day["parkToPark"], 3);
        let query = HashMap::from([
            ("date".into(), "20260401".into()),
            ("park".into(), "US-0123".into()),
            ("location".into(), "US-MA".into()),
        ]);
        let export: Value = serde_json::from_slice(&reopened.export(&s, &query).unwrap()).unwrap();
        assert_eq!(export["filename"], "K1ABC@US-0123-20260401-US-MA.adi");
        let adi = export["adif"].as_str().unwrap();
        let records = adif::parse_strict(adi.as_bytes());
        assert_eq!(records.len(), 4);
        assert_eq!(records[0]["station_callsign"], "K1ABC");
        assert_eq!(records[0]["my_sig"], "POTA");
        assert_eq!(records[0]["my_sig_info"], "US-0123");
        assert_eq!(records[0]["my_pota_ref"], "US-0123@US-MA");
        assert_eq!(records[0]["sig_info"], "JP-55555");
        assert_eq!(records[0]["mode"], "MFSK");
        assert_eq!(records[0]["submode"], "FT4");
        assert!(!adi.contains("2500") && !adi.contains("K9XYZ") && !adi.contains("20260402"));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(path.with_extension("lock"));
        let _ = fs::remove_dir(dir);
        assert_eq!(reopened.state(&s, now, false), Value::Null);
        assert_eq!(reference(" 3da-00121 "), Some("3DA-00121".into()));
        assert_eq!(reference("US-123"), None);
        assert_eq!(reference("US-1234,CA-0001"), None);
    }
}

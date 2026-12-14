//! QRZ Logbook reminder. Adding QSOs to QRZ from another program needs a QRZ subscription
//! (its Logbook API), but QRZ's own LoTW import is free. So this counts what LoTW received
//! or confirmed for the station call sign since the operator last ran that import, and the
//! Settings page opens the QRZ logbook to run it. Never log the LoTW login; LoTW is queried
//! without holding the station lock.
use crate::{core::Inner, files, lotw_download::{self, Since}, lotw_vault, web::ActionResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const SETTINGS: &str = "qrz-import-v1.json";
/// Automatic checks: hourly; 10 minutes after a failure that may clear by itself, and six
/// hours after one that needs the operator (a rejected login, say), so a wrong password
/// isn't sent to LoTW every few minutes.
const INTERVAL: i64 = 3600;
const RETRY: i64 = 600;
const GIVE_UP: i64 = 6 * 3600;
/// LoTW allows one download a minute; a check makes two.
const WAIT_FOR_LOTW: Duration = Duration::from_secs(6 * 60);
const BROKEN: &str = "Cannot read qrz-import-v1.json. Restore or delete the file and restart.";
const SAVE_ERROR: &str = "Could not save QRZ preferences. Check the station folder.";
const PRIVATE: &str = "LoTW checks are off in privacy mode.";
const FAILED: &str = "The LoTW check stopped unexpectedly. Try again later.";
const NO_LOTW: &str = "Save your LoTW login under LoTW confirmations (Remember in the system credential manager) first.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    automatic: bool,
    /// When the operator last opened QRZ to import from LoTW (UTC seconds).
    imported_utc: i64,
    last_check_utc: Option<i64>,
    /// What LoTW had that's newer than `imported_utc`, at the last check.
    new_qsos: Option<u64>,
    new_qsls: Option<u64>,
}

impl Profile {
    fn new() -> Self {
        Profile { automatic: false, imported_utc: Utc::now().timestamp(), last_check_utc: None, new_qsos: None, new_qsls: None }
    }

    fn valid(&self) -> bool {
        (1..=253402300799).contains(&self.imported_utc)
    }

    fn pending(&self) -> u64 {
        self.new_qsos.unwrap_or(0) + self.new_qsls.unwrap_or(0)
    }
}

/// LoTW's time format for "since" queries.
fn lotw_time(utc: i64) -> String {
    DateTime::from_timestamp(utc, 0).unwrap_or_default().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub(crate) struct QrzSync {
    path: PathBuf,
    profile: Result<Profile, &'static str>,
    busy: bool,
    /// The last check's error, shown until a check succeeds.
    failure: Option<String>,
    /// The next automatic check, sooner than the hourly one after a failure.
    retry_at: Option<i64>,
}

impl QrzSync {
    pub(crate) fn open(data: &Path) -> Self {
        let path = data.join(SETTINGS);
        let profile = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(BROKEN),
            Ok(bytes) => serde_json::from_slice::<Profile>(&bytes).ok().filter(Profile::valid).map(Some).ok_or(BROKEN),
        };
        let mut sync = QrzSync { path, profile: Err(BROKEN), busy: false, failure: None, retry_at: None };
        sync.profile = match profile {
            Ok(Some(profile)) => Ok(profile),
            // First run: count from now, and keep that starting point across restarts.
            Ok(None) => {
                let profile = Profile::new();
                if sync.save(profile.clone()).is_err() {
                    sync.failure = Some(SAVE_ERROR.into());
                }
                Ok(profile)
            }
            Err(e) => Err(e),
        };
        sync
    }

    fn save(&mut self, profile: Profile) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec_pretty(&profile).map_err(|_| SAVE_ERROR)?;
        files::replace_file(&self.path, &bytes).map_err(|_| SAVE_ERROR)?;
        self.profile = Ok(profile);
        Ok(())
    }

    fn next(&self) -> Option<i64> {
        let p = self.profile.as_ref().ok().filter(|p| p.automatic)?;
        let due = p.last_check_utc.map_or(0, |t| t + INTERVAL);
        Some(self.retry_at.unwrap_or(due))
    }

    pub(crate) fn snapshot(&self) -> Value {
        let p = self.profile.as_ref().ok();
        json!({
            "automatic": p.is_some_and(|p| p.automatic),
            "importedUtc": p.map(|p| p.imported_utc),
            "lastCheckUtc": p.and_then(|p| p.last_check_utc),
            "nextUtc": self.next(),
            "newQsos": p.and_then(|p| p.new_qsos),
            "newQsls": p.and_then(|p| p.new_qsls),
            "busy": self.busy,
            "error": self.profile.as_ref().err().map(|e| e.to_string()).or_else(|| self.failure.clone()),
        })
    }
}

fn valid_action(action: &str, value: Option<&str>) -> bool {
    matches!((action, value),
        ("qrzAuto", Some("0" | "1")) | ("qrzImportedOn", Some(_)) | ("qrzImported" | "qrzCheck", None))
}

pub(crate) fn perform(inner: &Arc<Mutex<Inner>>, mut me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> ActionResult {
    if !valid_action(action, value) {
        return ActionResult::fail("Invalid QRZ action or value.");
    }
    let reaches_lotw = action == "qrzCheck" || (action == "qrzAuto" && value == Some("1"));
    if reaches_lotw && files::simulate() {
        return ActionResult::fail("LoTW checks are disabled in a dry run.");
    }
    if reaches_lotw && me.s.privacy_mode {
        return ActionResult::fail(PRIVATE);
    }
    let Ok(profile) = me.qrz.profile.clone() else { return ActionResult::fail(BROKEN) };
    let result = match action {
        "qrzAuto" => {
            let on = value == Some("1");
            if on && crate::awards::sync::saved_login(&me).is_none() {
                return ActionResult::fail(NO_LOTW);
            }
            // Turned on: the next check is due now.
            let last_check_utc = if on { None } else { profile.last_check_utc };
            me.qrz.retry_at = None;
            me.qrz.save(Profile { automatic: on, last_check_utc, ..profile })
        }
        // Opened QRZ to import: count from now, so nothing is new yet and the next automatic
        // check is an hour away. A check running now can't bring back older counts.
        "qrzImported" => {
            let now = Utc::now().timestamp();
            me.qrz.failure = None;
            me.qrz.retry_at = None;
            me.qrz.save(Profile { imported_utc: now, last_check_utc: Some(now), new_qsos: Some(0), new_qsls: Some(0), ..profile })
        }
        // The day of the last import, when it wasn't done from here.
        "qrzImportedOn" => {
            let day = value.and_then(|v| chrono::NaiveDate::parse_from_str(v.trim(), "%Y-%m-%d").ok());
            let Some(at) = day.and_then(|d| d.and_hms_opt(0, 0, 0)).map(|t| t.and_utc().timestamp())
                .filter(|&t| t > 0 && t <= Utc::now().timestamp()) else {
                return ActionResult::fail("Choose a valid date no later than today (UTC).");
            };
            me.qrz.failure = None;
            me.qrz.retry_at = None;
            me.qrz.save(Profile { imported_utc: at, new_qsos: None, new_qsls: None, last_check_utc: None, ..profile })
        }
        "qrzCheck" => {
            if me.qrz.busy {
                return ActionResult::fail("LoTW is already being checked.");
            }
            if crate::awards::sync::saved_login(&me).is_none() {
                return ActionResult::fail(NO_LOTW);
            }
            drop(me);
            // Two LoTW downloads a minute apart: in the background, shown in Settings.
            let inner = inner.clone();
            return match std::thread::Builder::new().name("qrz-check-now".into()).spawn(move || {
                let me = inner.lock().unwrap_or_else(|e| e.into_inner());
                let _ = check(&inner, me, false);
            }) {
                Ok(_) => ActionResult::ok_with("Checking LoTW…"),
                Err(_) => ActionResult::fail("Could not start the LoTW check."),
            };
        }
        _ => return ActionResult::fail("Unknown QRZ action."),
    };
    me.settings_version += 1;
    match result {
        Ok(()) => ActionResult::ok(),
        Err(e) => ActionResult::fail(e),
    }
}

/// Checks once a minute whether an automatic LoTW check is due. Holds no station reference
/// between checks.
pub(crate) fn start(station: &Arc<Mutex<Inner>>) {
    if !lotw_vault::available() || files::simulate() {
        return;
    }
    let weak = Arc::downgrade(station);
    let worker = std::thread::Builder::new().name("qrz-check".into()).spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        let Some(inner) = weak.upgrade() else { break };
        let me = inner.lock().unwrap_or_else(|e| e.into_inner());
        if me.shutting_down {
            break;
        }
        // The awards sync shares LoTW's one download a minute: let it go first.
        if !me.qrz.busy && !me.awards.busy() && !me.s.field_battery_saver && !me.s.privacy_mode && me.qrz.next().is_some_and(|t| t <= Utc::now().timestamp()) {
            let _ = check(&inner, me, true);
        }
    });
    if worker.is_err() {
        station.lock().unwrap_or_else(|e| e.into_inner()).log("Could not start the automatic LoTW check for QRZ");
    }
}

/// A LoTW download, waiting out another one or the minute between them.
fn paced_fetch(current: impl Fn() -> bool, mut fetch: impl FnMut() -> Result<u64, &'static str>, wait: impl Fn()) -> Result<u64, &'static str> {
    let started = Instant::now();
    while current() {
        match fetch() {
            Err(e) if [lotw_download::BUSY, lotw_download::COOLING].contains(&e) && started.elapsed() < WAIT_FOR_LOTW => {
                wait();
            }
            result => return result,
        }
    }
    Err("LoTW check cancelled.")
}

/// Counts LoTW's QSOs and confirmations since the last QRZ import.
fn check(inner: &Mutex<Inner>, mut me: MutexGuard<'_, Inner>, automatic: bool) -> Result<(), String> {
    if me.shutting_down || me.qrz.busy {
        return Err("Not now.".into());
    }
    if me.s.privacy_mode {
        return Err(PRIVATE.into());
    }
    let profile = me.qrz.profile.clone().map_err(str::to_owned)?;
    let call = me.s.my_call.trim().to_ascii_uppercase();
    let Some(lotw_key) = crate::awards::sync::saved_login(&me) else {
        me.qrz.failure = Some(NO_LOTW.into());
        me.qrz.retry_at = Some(Utc::now().timestamp() + INTERVAL);
        me.settings_version += 1;
        return Err(NO_LOTW.into());
    };
    me.qrz.busy = true;
    me.settings_version += 1;
    drop(me);

    let started = Utc::now().timestamp();
    let since = lotw_time(profile.imported_utc);
    // The login, station or permission to query can change while the vault, a
    // download or the shared cooldown is blocking. Discard stale errors too.
    let current = |me: &Inner| {
        !me.shutting_down && !me.s.privacy_mode
            && me.s.my_call.trim().eq_ignore_ascii_case(&call)
            && me.qrz.profile.as_ref().is_ok_and(|p| p.imported_utc == profile.imported_utc
                && (!automatic || (p.automatic && !me.s.field_battery_saver)))
            && crate::awards::sync::saved_login(me).as_ref() == Some(&lotw_key)
    };
    // A panic here must not leave the check busy for good: that stops automatic checks and
    // keeps the Settings buttons disabled until a restart.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(u64, u64), &'static str> {
        let (login, password) = lotw_vault::load(&lotw_key)?;
        let password = Zeroizing::new(password);
        let fetch = |query| paced_fetch(
            || current(&inner.lock().unwrap_or_else(|e| e.into_inner())),
            || lotw_download::fetch_qsos(&login, &password, &call, query).map(|r| r.count as u64),
            || std::thread::sleep(Duration::from_secs(5)),
        );
        let qsos = fetch(Since::Received(&since))?;
        let qsls = fetch(Since::Confirmed(&since))?;
        Ok((qsos, qsls))
    })).unwrap_or(Err(FAILED));

    let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
    me.qrz.busy = false;
    me.settings_version += 1;
    if !current(&me) {
        return Ok(());
    }
    match result {
        Ok((qsos, qsls)) => {
            me.qrz.failure = None;
            me.qrz.retry_at = None;
            let current = me.qrz.profile.clone().map_err(str::to_owned)?;
            let before = current.pending();
            let next = Profile { last_check_utc: Some(started), new_qsos: Some(qsos), new_qsls: Some(qsls), ..current };
            if before == 0 && next.pending() > 0 {
                me.log(format!("LoTW has {} for QRZ. Import them from Settings › QRZ Logbook.", describe(qsos, qsls)));
            }
            // Keep the result even if it can't be saved, or the next tick would check again.
            if let Err(e) = me.qrz.save(next.clone()) {
                me.qrz.profile = Ok(next);
                me.qrz.failure = Some(e.into());
                return Err(e.into());
            }
            Ok(())
        }
        Err(reason) => {
            let wait = match reason {
                lotw_download::BUSY | lotw_download::COOLING => 120,
                _ if lotw_download::transient(reason) => RETRY,
                _ => GIVE_UP,
            };
            me.qrz.failure = Some(reason.to_owned());
            me.qrz.retry_at = Some(Utc::now().timestamp() + wait);
            Err(reason.to_owned())
        }
    }
}

fn describe(qsos: u64, qsls: u64) -> String {
    let n = |count: u64, one: &str, many: &str| format!("{count} {}", if count == 1 { one } else { many });
    match (qsos, qsls) {
        (0, c) => n(c, "new confirmation", "new confirmations"),
        (q, 0) => n(q, "new QSO", "new QSOs"),
        (q, c) => format!("{} and {}", n(q, "new QSO", "new QSOs"), n(c, "new confirmation", "new confirmations")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_actions_cannot_disable_checks_or_reset_counts() {
        for value in [None, Some(""), Some("true"), Some("2")] {
            assert!(!valid_action("qrzAuto", value));
        }
        assert!(valid_action("qrzAuto", Some("0")));
        assert!(valid_action("qrzAuto", Some("1")));
        assert!(valid_action("qrzImported", None));
        assert!(!valid_action("qrzImported", Some("0")));
        assert!(valid_action("qrzCheck", None));
        assert!(!valid_action("qrzCheck", Some("1")));
        assert!(valid_action("qrzImportedOn", Some("2026-01-01")));
        assert!(!valid_action("qrzImportedOn", None));
    }

    #[test]
    fn privacy_during_cooldown_stops_the_retry_and_next_download() {
        let private = std::cell::Cell::new(false);
        let mut attempts = 0;
        for _ in 0..2 {
            let result = paced_fetch(
                || !private.get(),
                || {
                    attempts += 1;
                    if attempts == 1 { Err(lotw_download::COOLING) } else { Ok(1) }
                },
                || private.set(true),
            );
            assert!(result.is_err());
        }
        assert_eq!(attempts, 1);
    }

    #[test]
    fn lotw_times_and_messages() {
        assert_eq!(lotw_time(1_796_000_000), "2026-11-30 00:53:20");
        assert_eq!(describe(1, 0), "1 new QSO");
        assert_eq!(describe(0, 3), "3 new confirmations");
        assert_eq!(describe(12, 1), "12 new QSOs and 1 new confirmation");
    }

    #[test]
    fn profiles_validate_and_count() {
        let p = Profile::new();
        assert!(p.valid() && p.pending() == 0 && !p.automatic);
        let bad: Profile = serde_json::from_str(r#"{"automatic":true,"importedUtc":0,"lastCheckUtc":null,"newQsos":null,"newQsls":null}"#).unwrap();
        assert!(!bad.valid());
        assert_eq!(Profile { new_qsos: Some(4), new_qsls: Some(2), ..Profile::new() }.pending(), 6);
        assert!(serde_json::from_str::<Profile>(r#"{"automatic":true,"importedUtc":5,"keySaved":true}"#).is_err());
    }

    #[test]
    fn first_run_keeps_its_starting_point_and_bad_files_stay_broken() {
        let dir = std::env::temp_dir().join(format!("qso-qrz-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = QrzSync::open(&dir);
        let started = first.profile.clone().unwrap().imported_utc;
        assert!(first.failure.is_none() && dir.join(SETTINGS).exists());
        assert_eq!(QrzSync::open(&dir).profile.unwrap().imported_utc, started);
        std::fs::write(dir.join(SETTINGS), b"{").unwrap();
        assert_eq!(QrzSync::open(&dir).profile, Err(BROKEN));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn automatic_checks_are_hourly_or_sooner_after_a_failure() {
        let profile = Profile { automatic: true, last_check_utc: Some(1_000), ..Profile::new() };
        let mut sync = QrzSync { path: PathBuf::new(), profile: Ok(profile.clone()), busy: false, failure: None, retry_at: None };
        assert_eq!(sync.next(), Some(1_000 + INTERVAL));
        sync.retry_at = Some(1_200);
        assert_eq!(sync.next(), Some(1_200));
        sync.profile = Ok(Profile { last_check_utc: None, ..profile.clone() });
        sync.retry_at = None;
        assert_eq!(sync.next(), Some(0));
        sync.profile = Ok(Profile { automatic: false, ..profile });
        assert_eq!(sync.next(), None);
    }

    #[test]
    fn only_passing_lotw_errors_are_retried_soon() {
        assert!(lotw_download::transient(lotw_download::COOLING));
        assert!(lotw_download::transient("Could not connect to LoTW. Check your connection and try again later."));
        assert!(!lotw_download::transient("LoTW rejected this login. Check your account details."));
        assert!(!lotw_download::transient("LoTW download exceeds 32 MiB. Choose a more recent starting date."));
        assert!(!lotw_download::transient(NO_LOTW));
    }
}

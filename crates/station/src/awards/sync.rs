//! Station-only LoTW sync. The confirmation ledger is the source of truth.
//! A checkpoint may lag a committed ledger (safe replay), never precede it.
use super::*;
use crate::{lotw_download, lotw_vault};
use chrono::{NaiveDate, Utc};
use zeroize::Zeroizing;

const FIRST_DATE: &str = "2000-01-01";
const INTERVAL: i64 = 6 * 3600;
const SETTINGS: &str = "lotw-sync-v1.json";
const BROKEN: &str = "Cannot read lotw-sync-v1.json. Restore the file and restart. Automatic sync is paused.";
const SAVE_ERROR: &str = "Could not save LoTW sync preferences. Check the station folder.";
const NO_LOGIN: &str = "Save a LoTW login for this callsign and grid first.";
const CHANGED: &str = "LoTW preferences changed in another window or process. Restart before syncing.";
type Outcome<T> = Result<T, &'static str>;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    // Opaque identifier only. Neither account field belongs in the station folder.
    key: Option<String>,
    automatic: bool,
    since: String,
    last_utc: i64,
}

#[derive(Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
struct Profiles(BTreeMap<String, Profile>);

impl Profiles {
    fn read(path: &Path) -> Outcome<Self> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Ok(meta) if plain(&meta) && meta.is_file() => {}
            _ => return Err(BROKEN),
        }
        let bytes = read_bounded(path, 128 * 1024).map_err(|_| BROKEN)?;
        let data: Self = serde_json::from_slice(&bytes).map_err(|_| BROKEN)?;
        if data.0.len() > 256 || data.0.iter().any(|(id, p)| {
            !id.split_once(':').is_some_and(|(call, grid)| GoalLog::valid_scope(call, grid))
                || p.key.as_ref().is_some_and(|key| key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit()))
                || (p.automatic && p.key.is_none())
                || !(1..=253402300799).contains(&p.last_utc)
                || p.since.len() != 10 || NaiveDate::parse_from_str(&p.since, "%Y-%m-%d").is_err()
        }) {
            return Err(BROKEN);
        }
        Ok(data)
    }

    fn update(&self, path: &Path, scope: &str, profile: Option<Profile>) -> Outcome<Self> {
        let mut next = self.clone();
        match profile {
            Some(p) => { next.0.insert(scope.to_owned(), p); }
            None => { next.0.remove(scope); }
        }
        if next.0.len() > 256 { return Err("LoTW sync supports up to 256 station locations."); }
        let bytes = serde_json::to_vec(&next).map_err(|_| SAVE_ERROR)?;
        files::replace_file(path, &bytes).map_err(|_| SAVE_ERROR)?;
        Ok(next)
    }

    // Serialize preference changes, including vault replacement and deletion, across instances.
    fn lock(&self, path: &Path) -> Outcome<File> {
        let lock = OpenOptions::new().write(true).create(true).truncate(false)
            .open(path.with_extension("lock")).map_err(|_| SAVE_ERROR)?;
        lock.try_lock().map_err(|_| "Another station is updating LoTW preferences. Try again.")?;
        if Self::read(path)? != *self { return Err(CHANGED); }
        Ok(lock)
    }
}

struct Change {
    scope: String,
    at: Instant,
    gains: Value,
    id: String,
}

pub(super) struct SyncState {
    profiles: Outcome<Arc<Profiles>>,
    change: Option<Change>,
    failure: Option<(String, &'static str, i64)>,
}

impl SyncState {
    pub(super) fn open(data: &Path) -> Self {
        Self { profiles: Profiles::read(&data.join(SETTINGS)).map(Arc::new), change: None, failure: None }
    }

    fn profile(&self, scope: &str) -> Option<&Profile> {
        self.profiles.as_ref().ok()?.0.get(scope)
    }

    fn next(&self, scope: &str) -> Option<i64> {
        let p = self.profile(scope).filter(|p| p.automatic)?;
        let retry = self.failure.as_ref().filter(|(s, _, _)| s == scope).map_or(0, |(_, _, retry)| *retry);
        Some((p.last_utc + INTERVAL).max(retry))
    }

    pub(super) fn snapshot(&self, scope: &str) -> Value {
        let profile = self.profile(scope);
        let error = self.profiles.as_ref().err().copied().or_else(||
            self.failure.as_ref().filter(|(s, _, _)| s == scope).map(|(_, e, _)| *e));
        json!({
            "saved": profile.is_some_and(|p| p.key.is_some()),
            "available": self.profiles.is_ok() && lotw_vault::available(),
            "automatic": profile.is_some_and(|p| p.automatic),
            "since": profile.map_or(FIRST_DATE, |p| p.since.as_str()),
            "lastUtc": profile.map(|p| p.last_utc), "nextUtc": self.next(scope), "error": error,
            "gains": self.change.as_ref().filter(|c| c.scope == scope).map(|c| &c.gains),
        })
    }

    pub(super) fn record(&mut self, scope: String, gains: Value) {
        self.change = Some(Change {
            scope, gains, at: Instant::now(), id: crate::core::next_id().to_string(),
        });
    }

    pub(super) fn clear_notice(&mut self) {
        self.change = None;
    }
}

pub(crate) fn notice(me: &Inner, local: bool) -> Option<Value> {
    if !local || me.s.privacy_mode { return None; }
    let change = me.awards.sync.change.as_ref()?;
    if change.at.elapsed() > Duration::from_secs(90) || change.scope != scope_key(me)
        || !change.gains.as_object()?.values().any(|v| v.as_u64().unwrap_or(0) > 0) {
        return None;
    }
    let mut message = change.gains.clone();
    message["id"] = json!(change.id);
    Some(message)
}

/// The saved LoTW login for the station call sign: this grid's, else another grid's.
pub(crate) fn saved_login(me: &Inner) -> Option<String> {
    let profiles = me.awards.sync.profiles.as_ref().ok()?;
    let call = me.s.my_call.trim().to_ascii_uppercase();
    profiles.0.get(&scope_key(me)).and_then(|p| p.key.clone()).or_else(|| {
        profiles.0.iter().filter(|(id, _)| id.split_once(':').is_some_and(|(c, _)| c == call)).find_map(|(_, p)| p.key.clone())
    })
}

pub(super) fn scope_key(me: &Inner) -> String {
    Ledger::key(&me.s.my_call.trim().to_ascii_uppercase(), &me.s.operating_grid().trim().to_ascii_uppercase())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Credentials {
    expected_revision: String,
    login: String,
    password: String,
    since: String,
    remember: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Saved {
    expected_revision: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Schedule {
    expected_revision: String,
    enabled: bool,
}

enum Request {
    Typed(Credentials),
    Saved,
    Automatic,
    Schedule(bool),
    Forget,
}

impl Request {
    fn parse(action: &str, value: Option<&str>, revision: &str) -> Outcome<Self> {
        let raw = value.ok_or(INVALID)?;
        let (expected, request) = match action {
            "awardSync" => {
                if let Ok(saved) = serde_json::from_str::<Saved>(raw) {
                    (saved.expected_revision, Self::Saved)
                } else {
                    let credentials: Credentials = serde_json::from_str(raw).map_err(|_| INVALID)?;
                    (credentials.expected_revision.clone(), Self::Typed(credentials))
                }
            }
            "awardAuto" => {
                let options: Schedule = serde_json::from_str(raw).map_err(|_| INVALID)?;
                (options.expected_revision, Self::Schedule(options.enabled))
            }
            "awardForget" => {
                let saved: Saved = serde_json::from_str(raw).map_err(|_| INVALID)?;
                (saved.expected_revision, Self::Forget)
            }
            _ => return Err(INVALID),
        };
        if expected != revision { return Err(STALE); }
        Ok(request)
    }
}

trait Provider {
    fn load(&self, key: &str) -> Outcome<(String, String)>;
    fn save(&self, key: &str, login: &str, password: &str) -> Outcome<()>;
    fn forget(&self, key: &str) -> Outcome<()>;
    fn fetch(&self, login: &str, password: &str, since: &str) -> Outcome<Report>;
}

struct Native;
impl Provider for Native {
    fn load(&self, key: &str) -> Outcome<(String, String)> { lotw_vault::load(key) }
    fn save(&self, key: &str, login: &str, password: &str) -> Outcome<()> { lotw_vault::save(key, login, password) }
    fn forget(&self, key: &str) -> Outcome<()> { lotw_vault::forget(key) }
    fn fetch(&self, login: &str, password: &str, since: &str) -> Outcome<Report> { lotw_download::fetch(login, password, since) }
}

// LoTW reports the latest matched or updated QSL. Query that UTC day again to
// cover same-day updates. An empty successful response can start at request day.
fn checkpoint(report: &Report, since: &str, today: &str) -> String {
    let returned = report.last_qsl.as_deref().and_then(|stamp| stamp.get(..10));
    let fallback = if report.facts.is_empty() && report.invalid == 0 { today } else { since };
    returned.unwrap_or(fallback).min(today).max(since).to_owned()
}

pub(super) fn action(inner: &Mutex<Inner>, me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> Outcome<&'static str> {
    if files::simulate() { return Err("LoTW synchronization is unavailable in a dry run."); }
    let request = Request::parse(action, value, &me.awards.revision())?;
    if matches!(request, Request::Typed(Credentials { remember: true, .. }) | Request::Saved | Request::Schedule(true))
        && !lotw_vault::available() {
        return Err("System credential storage is unavailable. Use your login for a single request.");
    }
    run(inner, me, request, &Native)
}

fn idle(me: &Inner) -> bool {
    !me.s.field_battery_saver && !me.receiver_busy() && me.wspr.is_none() && me.sstv.is_none() && !me.scout.active()
}

fn due(me: &Inner, now: i64) -> bool {
    !me.shutting_down && !me.s.privacy_mode && !me.awards.busy && !me.awards.read_only
        && me.awards.stamp.is_some()
        && me.awards.preview.as_ref().is_none_or(|p| Instant::now() >= p.deadline)
        && me.awards.sync.next(&scope_key(me)).is_some_and(|next| next <= now)
        && idle(me)
}

/// The scheduler neither retains the station between checks nor performs
/// vault, file or network operations on the station tick or audio threads.
pub(crate) fn start(station: &Arc<Mutex<Inner>>) {
    if !lotw_vault::available() { return; }
    let weak = Arc::downgrade(station);
    let worker = std::thread::Builder::new().name("lotw-sync".into()).spawn(move || loop {
        std::thread::sleep(Duration::from_secs(30));
        let Some(inner) = weak.upgrade() else { break };
        let me = inner.lock().unwrap_or_else(|e| e.into_inner());
        if me.shutting_down { break; }
        if due(&me, Utc::now().timestamp()) {
            let _ = run(&inner, me, Request::Automatic, &Native);
        }
    });
    if worker.is_err() {
        station.lock().unwrap_or_else(|e| e.into_inner()).log("Could not start automatic LoTW checks");
    }
}

fn run(inner: &Mutex<Inner>, mut me: MutexGuard<'_, Inner>, request: Request, provider: &impl Provider) -> Outcome<&'static str> {
    if me.shutting_down || me.s.privacy_mode { return Err("LoTW sync is unavailable in privacy mode or during shutdown."); }
    if me.awards.busy { return Err("Another LoTW operation is already in progress."); }
    if me.awards.read_only && !matches!(request, Request::Forget | Request::Schedule(false)) { return Err(DAMAGED); }
    let profiles = me.awards.sync.profiles.clone()?;
    let scope = scope_key(&me);
    let profile = profiles.0.get(&scope);
    let data = me.awards.data.clone();
    let path = data.join(SETTINGS);
    let ledger = me.awards.ledger.clone();
    let generation = me.log_generation;
    let automatic = matches!(request, Request::Automatic);
    let configure = matches!(request, Request::Forget | Request::Schedule(_));
    if !configure && me.awards.preview.as_ref().is_some_and(|p| Instant::now() < p.deadline) {
        return Err("Apply or discard the current LoTW preview before syncing.");
    }
    let (log, loading) = me.goals.evidence();
    let stamp = me.awards.stamp.clone();
    me.awards.busy = true;
    me.awards.revision += 1;
    let revision = me.awards.revision;
    drop(me);
    let current = || {
        let me = inner.lock().unwrap_or_else(|e| e.into_inner());
        if me.shutting_down || me.s.privacy_mode || me.log_generation != generation
            || me.awards.revision != revision || scope != scope_key(&me) || (automatic && !idle(&me)) {
            return Err(STALE);
        }
        Ok(())
    };

    let mut committed = None;
    let mut updated = None;
    let result = (|| {
        let saved_key = || profile.and_then(|p| p.key.as_deref()).ok_or(NO_LOGIN);
        if configure {
            let _guard = profiles.lock(&path)?;
            current()?;
            if let Request::Schedule(enabled) = request {
                let mut next = profile.cloned().ok_or(NO_LOGIN)?;
                saved_key()?;
                next.automatic = enabled;
                updated = Some(profiles.update(&path, &scope, Some(next))?);
                return Ok(if enabled { "Automatic LoTW sync enabled." } else { "Automatic LoTW sync disabled." });
            }
            provider.forget(saved_key()?)?;
            updated = Some(profiles.update(&path, &scope, None)?);
            return Ok("Forgot the saved LoTW login and disabled automatic sync.");
        }

        let log = log.filter(|log| !loading && GoalLog::valid_scope(&log.station_call, &log.station_grid)
            && Ledger::key(&log.station_call, &log.station_grid) == scope)
            .ok_or("Set the station callsign and grid, then wait for the local log to load.")?;
        let stamp = stamp.ok_or("Reload the station log before syncing.")?;
        let saved = matches!(request, Request::Saved | Request::Automatic);
        let (login, password, since, remember) = match request {
            Request::Typed(fields) => (fields.login, fields.password, fields.since, fields.remember),
            _ => {
                let key = saved_key()?;
                // Never use cached consent after another instance disables automatic sync.
                if Profiles::read(&path)? != *profiles { return Err(CHANGED); }
                let (name, password) = provider.load(key)?;
                (name, password, profile.ok_or(NO_LOGIN)?.since.clone(), false)
            }
        };
        let password = Zeroizing::new(password);
        current()?;
        if !LogStamp::read().is_ok_and(|s| s == *stamp) { return Err(STALE); }
        let started = Utc::now();
        let report = provider.fetch(&login, &password, &since)?;
        let since = checkpoint(&report, &since, &started.date_naive().to_string());
        let (next, _, accepted) = ledger.stage(&log, report)?;
        if !accepted {
            return Err("No eligible confirmations for this station and grid. Download a preview to review the exclusions.");
        }
        let gains = progress::gains(&log, &next.apply((*log).clone()));
        let _guard = profiles.lock(&path)?;
        if !LogStamp::read().is_ok_and(|s| s == *stamp) { return Err(STALE); }
        current()?;
        // Reserve the validated station snapshot, just as with Apply confirmations.
        // A later station change will reload using its own scope in this ledger.
        next.write(&data.join("confirmations-v1.json"))?;
        committed = Some((Arc::new(next), gains));
        // A one-off login must never advance another account's saved checkpoint.
        if !saved && !remember && saved_key().is_ok() {
            return Ok("Applied LoTW confirmations. Saved account unchanged.");
        }
        let mut next = Profile {
            key: profile.and_then(|p| p.key.clone()),
            automatic: saved && profile.is_some_and(|p| p.automatic),
            since, last_utc: started.timestamp(),
        };
        if remember {
            let id = format!("{:032x}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos());
            current()?;
            provider.save(&id, &login, &password)?;
            next.key = Some(id.clone());
            match current().and_then(|_| profiles.update(&path, &scope, Some(next))) {
                Ok(store) => updated = Some(store),
                Err(error) => {
                    let _ = provider.forget(&id);
                    return Err(error);
                }
            }
            if let Ok(old) = saved_key() {
                // The sync and profile update are done; a leftover old credential is only clutter.
                if provider.forget(old).is_err() {
                    eprintln!("awards: could not remove the previous saved LoTW login");
                }
            }
        } else {
            updated = Some(profiles.update(&path, &scope, Some(next))?);
        }
        Ok("LoTW confirmations synchronized.")
    })();

    let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
    me.awards.busy = false;
    me.awards.revision += 1;
    if let Some(store) = updated {
        me.awards.sync.profiles = Ok(Arc::new(store));
    }
    let applied = committed.is_some();
    if let Some((ledger, gains)) = committed {
        me.awards.ledger = ledger;
        if !me.s.privacy_mode && !me.shutting_down && scope == scope_key(&me) {
            me.awards.sync.record(scope.clone(), gains);
        }
        if !me.shutting_down { me.reload_log(); }
    }
    if let Err(reason) = result {
        // Respect LoTW rate limits and avoid hammering a locked store on every scheduler tick.
        let retry = Utc::now().timestamp() + match reason {
            STALE => 60,
            // A QRZ check was using LoTW's one download a minute.
            crate::lotw_download::BUSY | crate::lotw_download::COOLING => 120,
            _ => INTERVAL,
        };
        me.awards.sync.failure = Some((scope, reason, retry));
        if applied {
            return Err("Confirmations applied. The saved login or sync preferences could not be updated.");
        }
    } else {
        me.awards.sync.failure = None;
    }
    result
}

#[cfg(test)]
pub(crate) mod tests;

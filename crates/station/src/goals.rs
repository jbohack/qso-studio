//! Goals are station-owned. Web requests do their file work outside the station mutex.
//! A single immutable snapshot feeds the browser, notifications and the next Hunt choice.
use crate::core::{Inner, Kind as RowKind};
use crate::files;
use crate::settings::Settings;
use crate::web::ActionResult;
use qso_common::{Bands, Calls, CqInfo, FtxMode, Locator};
use qso_data::goal_log::GoalLog;
use qso_data::goals::{Candidate, Completion, Evaluation, Goal, Kind, Progress, Spec};
use qso_data::CountryFile;
use qso_ftx::{Decode, OpMode, QSOEngine, QSORecord};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const MAX_GOALS: usize = 32;
const MAX_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Station {
    call: String,
    grid: String,
}

impl Station {
    fn from_settings(s: &Settings) -> Self {
        Self { call: s.my_call.trim().to_ascii_uppercase(), grid: s.operating_grid().trim().to_ascii_uppercase() }
    }

    fn ready(&self) -> bool {
        Calls::is_callsign(&self.call) && !self.call.split('/').any(str::is_empty) && Locator::is_grid(&self.grid)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    station: Station,
    goal: Goal,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
}

fn is_list(spec: &Spec) -> bool {
    spec.kind == Kind::Call && spec.completion == Completion::Watch
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Book {
    schema: u8,
    revision: u64,
    selected_id: Option<String>,
    items: Vec<Saved>,
}

impl Book {
    fn empty() -> Self {
        Self { schema: 1, revision: 0, selected_id: None, items: Vec::new() }
    }

    fn find(&self, id: &str) -> Option<&Saved> {
        self.items.iter().find(|g| g.goal.id == id)
    }

    fn load(path: &Path, entities: &BTreeSet<String>) -> io::Result<Self> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::empty()),
            Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES as u64 => {}
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        let mut book: Self = serde_json::from_slice(&fs::read(path)?)?;
        if book.schema != 1
            || book.items.len() > MAX_GOALS
            || book.revision == 0
            || book.selected_id.as_ref().is_some_and(|id| book.find(id).is_none())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut ids = BTreeSet::new();
        // One goal the current cty.dat can't express must not lock the user out of all of them.
        // Nothing is rewritten here; the next normal save writes the cleaned book.
        let mut skipped = Vec::new();
        for saved in &mut book.items {
            let g = &mut saved.goal;
            if g.spec.kind == Kind::NewEntity {
                let before = g.baseline.len();
                g.baseline.retain(|e| entities.contains(e));
                if g.baseline.len() != before {
                    eprintln!("goals: dropped {} unknown entities from the baseline of {}", before - g.baseline.len(), g.id);
                }
            }
            let id = g.id.strip_prefix('g').and_then(|s| s.parse::<u64>().ok());
            if !saved.station.ready()
                || id.is_none_or(|n| n == 0 || n > book.revision)
                || !ids.insert(g.id.clone())
                || (saved.pinned && (!is_list(&g.spec) || book.selected_id.as_ref() == Some(&g.id)))
                || g.created_utc < 0
                || g.spec.expires_utc.is_some_and(|end| !(1..=253402300799).contains(&end))
                || (g.spec.kind == Kind::NewGrid && g.baseline.iter().any(|s| s.len() != 4 || !Locator::is_grid(s)))
                || (!g.spec.incremental() && !g.baseline.is_empty())
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if g.spec.normalize(entities).is_err() {
                eprintln!("goals: skipped {}, whose spec no longer validates", g.id);
                skipped.push(g.id.clone());
            }
        }
        if !skipped.is_empty() {
            book.items.retain(|s| !skipped.contains(&s.goal.id));
            if book.selected_id.as_ref().is_some_and(|id| skipped.contains(id)) {
                book.selected_id = None;
            }
        }
        Ok(book)
    }

    fn write(&self, path: &Path, entities: &BTreeSet<String>) -> Result<(), &'static str> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .map_err(|_| "Cannot open the goals lock. Check folder permissions.")?;
        lock.try_lock().map_err(|_| "Another station is saving goals. Try again.")?;
        let old = Self::load(path, entities).map_err(|_| "Cannot read goals-v1.json. The original was preserved.")?;
        if old.revision.checked_add(1) != Some(self.revision) {
            return Err("Goals changed in another instance. Restart to load them.");
        }
        let bytes = serde_json::to_vec(self).map_err(|_| "Unable to encode goals")?;
        if bytes.len() > MAX_BYTES {
            return Err("Goal history exceeds the storage limit");
        }
        files::replace_file(path, &bytes).map_err(|_| "Could not save goals. Check folder permissions and available space.")
    }
}

pub(crate) struct Snapshot {
    book: Arc<Book>,
    station: Station,
    log: Option<Arc<GoalLog>>,
    progress: HashMap<String, Progress>,
}

impl Snapshot {
    fn build(book: Arc<Book>, station: Station, log: Option<Arc<GoalLog>>) -> Self {
        let mut progress = HashMap::new();
        for item in book.items.iter().filter(|item| item.station == station) {
            if let Some(log) = &log {
                progress.insert(item.goal.id.clone(), item.goal.progress(log));
            } else if item.goal.spec.completion == Completion::Watch {
                progress.insert(item.goal.id.clone(), Progress::default());
            }
        }
        Self { book, station, log, progress }
    }

    fn active(&self) -> Option<(&Goal, &Progress)> {
        let id = self.book.selected_id.as_ref()?;
        Some((&self.book.find(id)?.goal, self.progress.get(id)?))
    }

    pub(crate) fn watchlists(&self, call: &str, band: &str, mode: FtxMode, now: i64) -> Vec<&str> {
        self.book.items.iter().filter_map(|item| {
            if !item.pinned {
                return None;
            }
            let p = self.progress.get(&item.goal.id)?;
            let c = Candidate { call, grid: None, entity: None, band, mode, reliable: true };
            matches!(item.goal.evaluate(c, p, now), Evaluation::Match(_)).then_some(item.goal.spec.label.as_str())
        }).collect()
    }

    pub(crate) fn matches(&self, c: Candidate<'_>, now: i64) -> bool {
        self.active().is_some_and(|(g, p)| matches!(g.evaluate(c, p, now), Evaluation::Match(_)))
    }
}

pub(crate) struct Goals {
    path: PathBuf,
    entities: Arc<BTreeSet<String>>,
    current: Arc<Snapshot>,
    busy: bool,
    read_only: bool,
    loading: bool,
    prefer: bool,
    revision: u128,
    log_version: u64,
    alerts: HashMap<(String, String), i64>,
    notice: Option<(i64, String)>,
    saving_contact: bool,
}

impl Goals {
    pub(crate) fn scout_goal(&self, now: i64) -> Option<(String, u128)> {
        let (goal, progress) = self.current.active()?;
        if !available(goal, progress, now) || goal.complete(progress) {
            return None;
        }
        let revision = (u128::from(self.current.book.revision) << 64) | u128::from(self.log_version);
        Some((goal.id.clone(), revision))
    }

    pub(crate) fn scout_match(&self, d: &Decode, call: &str, grid: Option<&str>, entity: Option<&str>, now: i64) -> bool {
        let band = d.band();
        self.current.matches(Candidate { call, grid, entity, band: &band, mode: d.mode, reliable: d.ap == 0 }, now)
    }

    pub fn open(data: &Path, s: &Settings, cty: &CountryFile) -> Self {
        let path = data.join("goals-v1.json");
        let entities = Arc::new(qso_data::country::entity_names(cty).into_iter().collect());
        let result = Book::load(&path, &entities);
        let read_only = result.is_err();
        let current = Snapshot::build(Arc::new(result.unwrap_or_else(|_| Book::empty())), Station::from_settings(s), None);
        Self {
            path,
            entities,
            current: Arc::new(current),
            read_only,
            busy: false,
            loading: true,
            prefer: false,
            // Do not accept a page's stale edits after a station restart.
            revision: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),
            log_version: 0,
            alerts: HashMap::new(),
            notice: None,
            saving_contact: false,
        }
    }

    pub(crate) fn privacy_changed(&mut self) {
        self.reset_preference();
        self.log_version += 1;
    }

    pub fn reset_preference(&mut self) {
        if self.prefer {
            self.prefer = false;
            self.revision += 1;
        }
    }

    pub fn change_station(&mut self, s: &Settings) -> bool {
        let station = Station::from_settings(s);
        if station == self.current.station {
            return false;
        }
        self.current = Arc::new(Snapshot::build(self.current.book.clone(), station, None));
        self.loading = true;
        self.changed();
        true
    }

    fn changed(&mut self) {
        self.prefer = false;
        self.revision += 1;
        self.alerts.clear();
        self.notice = None;
        self.saving_contact = false;
    }

    pub(crate) fn evidence(&self) -> (Option<Arc<GoalLog>>, bool) {
        (self.current.log.clone(), self.loading)
    }

    pub(crate) fn evidence_version(&self) -> u64 {
        self.log_version
    }

    pub(crate) fn award_entities(&self) -> Arc<BTreeSet<String>> {
        self.entities.clone()
    }

    /// Capture the immutable inputs for the log view worker.
    pub(crate) fn log_station(&self) -> (String, String) {
        (self.current.station.call.clone(), self.current.station.grid.clone())
    }

    pub(crate) fn log_loader(
        &self,
        ledger: Arc<crate::awards::Ledger>,
    ) -> impl FnOnce(Option<GoalLog>) -> Snapshot + Send + 'static {
        let station = self.current.station.clone();
        let book = self.current.book.clone();
        move |log| Snapshot::build(book, station, log.map(|log| Arc::new(ledger.apply(log))))
    }

    /// An error means edits overtook the log read. Retry with the latest saved scopes.
    pub(crate) fn install_log(&mut self, next: Arc<Snapshot>) -> Result<Arc<Snapshot>, Arc<Snapshot>> {
        if !Arc::ptr_eq(&next.book, &self.current.book) || next.station != self.current.station {
            return Err(next);
        }
        let complete = next.active().is_some_and(|(g, p)| g.complete(p));
        let newly_complete = self.current.active().is_some_and(|(g, p)| !g.complete(p));
        if complete && (self.saving_contact || newly_complete) {
            self.notice = Some((qso_common::now() as i64, "Goal complete".into()));
        }
        let old = std::mem::replace(&mut self.current, next);
        self.log_version += 1;
        self.loading = false;
        self.saving_contact = false;
        if complete || self.current.active().is_none_or(|(g, p)| !available(g, p, qso_common::now() as i64)) {
            self.reset_preference();
        }
        Ok(old)
    }

    pub fn pending(&mut self, q: &QSORecord, cty: &CountryFile) {
        let Some((g, _)) = self.current.active() else { return };
        let entity = cty.entity(&q.call);
        let c = Candidate {
            call: &q.call,
            grid: Some(&q.grid),
            entity: entity.as_ref().map(|e| e.name.as_str()),
            band: &q.band,
            mode: q.mode,
            reliable: true,
        };
        if g.spec.completion != Completion::Watch && self.current.matches(c, q.end as i64) {
            self.saving_contact = true;
        }
    }

    pub fn expire(&mut self, now: i64) {
        if self.prefer && self.current.active().is_none_or(|(g, _)| g.spec.expired(now)) {
            self.reset_preference();
        }
    }

    pub fn hunt(&self, cty: Arc<CountryFile>, band: String, mode: FtxMode, now: f64) -> Option<qso_ftx::engine::GoalMatchFn> {
        if !self.prefer || self.saving_contact {
            return None;
        }
        let current = self.current.clone();
        Some(Arc::new(move |d, call, grid| {
            if d.mode != mode || d.ap != 0 || d.band() != band || !(0..=1).contains(&(mode.slot(now) - d.slot)) {
                return false;
            }
            let entity = cty.entity(call);
            current.matches(
                Candidate { call, grid, entity: entity.as_ref().map(|e| e.name.as_str()), band: &band, mode, reliable: true },
                now as i64,
            )
        }))
    }

    pub fn observe(&mut self, d: &Decode, call: &str, entity: &str, now: f64) {
        let Some((goal, p)) = self.current.active() else { return };
        if !goal.spec.notify || d.ap != 0 || !(0..=1).contains(&(d.mode.slot(now) - d.slot)) {
            return;
        }
        let Some(cq) = CqInfo::parse(&d.message) else { return };
        let band = d.band();
        let c = Candidate { call, entity: Some(entity), grid: cq.grid.as_deref(), band: &band, mode: d.mode, reliable: true };
        let now = now as i64;
        if let Evaluation::Match(target) = goal.evaluate(c, p, now) {
            self.alerts.retain(|_, time| now - *time < 600);
            if let std::collections::hash_map::Entry::Vacant(e) = self.alerts.entry((target.into(), band.clone())) {
                e.insert(now);
                self.notice = Some((now, format!("Goal match · {call} calling CQ on {band}")));
            }
        }
    }
}

fn direct_grid(d: &Decode) -> Option<String> {
    if d.ap != 0 {
        return None;
    }
    let grid =
        if let Some(cq) = CqInfo::parse(&d.message) { cq.grid } else { QSOEngine::directed(&d.message).first().and_then(|m| m.grid()) }?;
    (Locator::is_grid(&grid) && Locator::is_grid(&grid[..4])).then(|| grid[..4].to_ascii_uppercase())
}

fn available(goal: &Goal, p: &Progress, now: i64) -> bool {
    !goal.spec.expired(now) && (goal.spec.completion != Completion::Confirmed || p.has_confirmations)
}

fn reason(goal: &Goal, target: &str) -> String {
    let what = match goal.spec.completion {
        Completion::Watch => "Watching",
        Completion::Confirmed => "Need confirmation",
        Completion::Worked => "Need contact",
    };
    format!("{what} · {target}")
}

impl Inner {
    fn can_prefer(&self) -> bool {
        let now = qso_common::now() as i64;
        self.goals
            .current
            .active()
            .is_some_and(|(g, p)| available(g, p, now) && !g.complete(p) && g.spec.in_scope(&self.band(), self.mode()))
            && !self.scout.locked()
            && self.sstv.is_none()
            && self.js8.is_none()
            && !self.goals.saving_contact
            && !self.goals.busy
            && !self.s.privacy_mode
            && !self.s.manual_control
            && self.op_mode() == OpMode::Hunt
            && !self.running
            && self.engine.target().is_none()
            && !self.wsjtx_running
            && self.can_start()
            && !self.tuning
            && !self.tuner_busy()
            && self.tuner_requested_at.is_none()
            && self.swr_alert.is_none()
            && !self.radio.transmitting()
            && !self.tx_queued()
    }

    pub(crate) fn path_goal_snapshot(&self) -> Arc<Snapshot> {
        self.goals.current.clone()
    }

    pub(crate) fn goal_version(&self) -> String {
        let g = &self.goals;
        let now = qso_common::now() as i64;
        let expired = g.current.book.items.iter().filter(|item| item.goal.spec.expired(now)).count();
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            g.revision,
            g.log_version,
            g.busy,
            expired,
            self.can_prefer(),
            self.band(),
            self.mode(),
            self.s.privacy_mode,
            now / 15
        )
    }

    fn fresh(&self, d: &Decode, now: f64) -> bool {
        d.ap == 0
            && d.mode == self.mode()
            && d.band() == self.band()
            && (0.0..self.s.roster_minutes.max(1) as f64 * 60.0).contains(&(now - d.time()))
    }

    pub(crate) fn goal_row(&self, d: Option<&Decode>, call: &str, entity: &str) -> (String, String, Vec<&str>) {
        let now = qso_common::now();
        let Some(d) = d.filter(|d| !self.s.privacy_mode && self.fresh(d, now)) else { return Default::default() };
        let grid = direct_grid(d);
        let mut text = String::new();
        if let Some((g, p)) = self.goals.current.active() {
            let c = Candidate { call, grid: grid.as_deref(), entity: Some(entity), band: &d.band(), mode: d.mode, reliable: true };
            if let Evaluation::Match(key) = g.evaluate(c, p, now as i64) {
                text = reason(g, key);
            }
        }
        (text, grid.unwrap_or_default(), self.goals.current.watchlists(call, &d.band(), d.mode, now as i64))
    }

    fn goal_matches(&self, g: &Goal, p: &Progress) -> usize {
        let now = qso_common::now();
        let band = self.band();
        if !g.spec.in_scope(&band, self.mode()) || g.complete(p) || !available(g, p, now as i64) {
            return 0;
        }
        self.roster
            .iter()
            .filter(|e| {
                let d = &e.decode;
                if e.kind != RowKind::Cq || !self.fresh(d, now) {
                    return false;
                }
                let grid = direct_grid(d);
                let c =
                    Candidate { call: &e.call, grid: grid.as_deref(), entity: Some(&e.country), band: &band, mode: d.mode, reliable: true };
                matches!(g.evaluate(c, p, now as i64), Evaluation::Match(_))
            })
            .count()
    }

    fn goal_summary(&self, saved: &Saved, selected: bool) -> Value {
        let store = &self.goals;
        let g = &saved.goal;
        let now = qso_common::now() as i64;
        let progress = store.current.progress.get(&g.id);
        let complete = progress.is_some_and(|p| g.complete(p));
        let ready = progress.is_some_and(|p| available(g, p, now));
        let status = if saved.station != store.current.station {
            "Paused · Different station call or grid".to_owned()
        } else if g.spec.expired(now) {
            "Expired".into()
        } else if progress.is_none() {
            if store.loading { "Waiting for log" } else { "Log unavailable" }.into()
        } else if !ready {
            "Confirmations unavailable".into()
        } else if complete {
            "Complete".into()
        } else if saved.pinned {
            "Pinned watchlist".into()
        } else if !selected {
            "Paused".into()
        } else if store.saving_contact {
            "Logged · Saving".into()
        } else if progress.is_some_and(|p| g.waiting_for_qsl(p)) {
            "Waiting for confirmation".into()
        } else if !g.spec.in_scope(&self.band(), self.mode()) {
            format!("Watching {} {} · Listening on {} {}", g.spec.bands.join(", "), g.spec.modes.join("/"), self.band(), self.mode())
        } else if store.prefer {
            "Answer first".into()
        } else {
            "Watching".into()
        };
        let mut detail = String::new();
        if let Some(p) = progress.filter(|_| ready && g.spec.completion != Completion::Watch) {
            let keys = g.achieved(p);
            let unit = match g.spec.kind {
                Kind::NewGrid => "new grids",
                Kind::NewEntity => "new entities",
                _ if g.spec.completion == Completion::Confirmed => "confirmed",
                _ => "worked",
            };
            detail = format!("{} of {} {unit}", keys.len().min(g.total()), g.total());
            if !keys.is_empty() {
                detail += " · ";
                detail += &keys.iter().take(g.total()).cloned().collect::<Vec<_>>().join(", ");
            }
        }
        let matches = progress.filter(|_| selected).map_or(0, |p| self.goal_matches(g, p));
        json!({"id": g.id, "pinned": saved.pinned, "label": g.spec.label, "status": status, "progress": detail, "complete": complete, "available": ready, "matches": matches})
    }

    pub(crate) fn web_goal(&self) -> Value {
        let store = &self.goals;
        let book = &store.current.book;
        let Some(saved) = book.selected_id.as_deref().and_then(|id| book.find(id)).filter(|_| !self.s.privacy_mode) else {
            return Value::Null;
        };
        let mut value = self.goal_summary(saved, true);
        value["prefer"] = store.prefer.into();
        value["notice"] =
            store.notice.as_ref().filter(|(at, _)| qso_common::now() as i64 - at < 20).map_or("", |(_, msg)| msg.as_str()).into();
        value
    }

    pub(crate) fn web_goals(&self, local: bool) -> Value {
        let store = &self.goals;
        if self.s.privacy_mode {
            return json!({"local": local, "privacy": true, "items": [], "readOnly": true, "selectedId": null});
        }
        let book = &store.current.book;
        let items: Vec<_> = book
            .items
            .iter()
            .map(|saved| {
                let mut value = self.goal_summary(saved, book.selected_id.as_ref() == Some(&saved.goal.id));
                let fields = serde_json::to_value(&saved.goal.spec).expect("serializable goal");
                value.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
                value
            })
            .collect();
        let bands = |m| Bands::all().iter().filter(|b| Bands::supports(b.name, m)).map(|b| b.name).collect::<Vec<_>>();
        let error = if store.read_only {
            "Could not read goals-v1.json. The original is preserved. Recover the file and restart to edit goals."
        } else {
            ""
        };
        json!({
            "local": local, "privacy": false, "busy": store.busy, "error": error, "readOnly": store.read_only,
            "revision": store.revision.to_string(), "selectedId": book.selected_id, "items": items,
            "stationReady": store.current.station.ready(), "prefer": store.prefer, "canPrefer": local && self.can_prefer(),
            "entities": &*store.entities, "bands": {"FT8": bands(FtxMode::Ft8), "FT4": bands(FtxMode::Ft4), "FT2": bands(FtxMode::Ft2)}
        })
    }
}

const STALE: &str = "Goals changed. Reload the current revision before trying again.";
const INVALID: &str = "Invalid goal request";

enum Change {
    Save(Spec),
    Pin(bool),
    Restart,
    Pause,
    Activate,
    Delete,
    Preference(bool),
}

struct Request {
    revision: String,
    id: Option<String>,
    change: Change,
    as_list: bool,
}

impl Request {
    fn parse(action: &str, value: &str) -> Result<Self, &'static str> {
        let mut fields: serde_json::Map<String, Value> = serde_json::from_str(value).map_err(|_| INVALID)?;
        let revision = fields.remove("expectedRevision").and_then(|v| v.as_str().map(str::to_owned)).ok_or(INVALID)?;
        let id: Option<String> = serde_json::from_value(fields.remove("id").ok_or(INVALID)?).map_err(|_| INVALID)?;
        let change = match action {
            "goalSave" | "goalSaveList" | "goalPreview" => {
                Change::Save(serde_json::from_value(Value::Object(std::mem::take(&mut fields))).map_err(|_| INVALID)?)
            }
            "goalPin" => Change::Pin(fields.remove("enabled").and_then(|v| v.as_bool()).ok_or(INVALID)?),
            "goalRestart" => Change::Restart,
            "goalPause" => Change::Pause,
            "goalActivate" => Change::Activate,
            "goalDelete" => Change::Delete,
            "goalPreference" => Change::Preference(fields.remove("enabled").and_then(|v| v.as_bool()).ok_or(INVALID)?),
            _ => return Err(INVALID),
        };
        if !fields.is_empty() || (id.is_none() && !matches!(change, Change::Save(_))) {
            return Err(INVALID);
        }
        Ok(Self { revision, id, change, as_list: action == "goalSaveList" })
    }

    // Called without the station lock, including the potentially large baseline and progress scans.
    fn apply(self, old: &Snapshot, entities: &BTreeSet<String>, now: i64) -> Result<Snapshot, &'static str> {
        let mut book = (*old.book).clone();
        book.revision = book.revision.checked_add(1).ok_or(INVALID)?;
        let previous = match &self.id {
            Some(id) => Some(old.book.find(id).ok_or(STALE)?),
            None => None,
        };
        let id = self.id.unwrap_or_else(|| format!("g{}", book.revision));
        match self.change {
            Change::Delete => {
                book.items.retain(|s| s.goal.id != id);
                if book.selected_id.as_ref() == Some(&id) {
                    book.selected_id = None;
                }
            }
            Change::Pause => {
                if book.selected_id.as_ref() != Some(&id) {
                    return Err(STALE);
                }
                book.selected_id = None;
            }
            Change::Activate => {
                let g = &previous.ok_or(INVALID)?.goal;
                if !old.progress.get(&id).is_some_and(|p| available(g, p, now)) {
                    return Err("Goal unavailable. Check the station, log, confirmations and expiry.");
                }
                book.items.iter_mut().find(|s| s.goal.id == id).ok_or(INVALID)?.pinned = false;
                book.selected_id = Some(id);
            }
            Change::Pin(on) => {
                let saved = book.items.iter_mut().find(|s| s.goal.id == id).ok_or(INVALID)?;
                if !is_list(&saved.goal.spec) || book.selected_id.as_ref() == Some(&id)
                    || saved.station != old.station || (on && saved.goal.spec.expired(now))
                {
                    return Err("Choose an available saved call watchlist from this station.");
                }
                saved.pinned = on;
            }
            change => {
                if !old.station.ready() || previous.is_some_and(|s| s.station != old.station) {
                    return Err("Use the same station call and grid as this goal.");
                }
                let goal = match change {
                    Change::Save(mut spec) => {
                        spec.normalize(entities)?;
                        if spec.expired(now) || spec.expires_utc.is_some_and(|at| at > 253402300799) {
                            return Err("Choose a future expiry date");
                        }
                        if let Some(s) = previous.filter(|s| s.goal.spec.incremental() && spec.incremental()) {
                            let prior = &s.goal.spec;
                            if prior.kind != spec.kind || prior.bands != spec.bands || prior.modes != spec.modes {
                                return Err("Create a separate goal to change the scope of an existing baseline.");
                            }
                            Goal { spec, ..s.goal.clone() }
                        } else {
                            if spec.incremental() && old.log.is_none() {
                                return Err("Wait for the station log before setting a baseline.");
                            }
                            Goal::new(id.clone(), spec, now, old.log.as_deref().unwrap_or(&GoalLog::default()))
                        }
                    }
                    Change::Restart => {
                        let goal = &previous.ok_or(INVALID)?.goal;
                        if !goal.spec.incremental() || goal.spec.expired(now) {
                            return Err("Only unexpired new-grid and new-entity goals can start over.");
                        }
                        Goal::new(id.clone(), goal.spec.clone(), now, old.log.as_deref().ok_or("Wait for the station log.")?)
                    }
                    _ => return Err(INVALID),
                };
                if self.as_list && (!is_list(&goal.spec) || book.selected_id.as_ref() == Some(&id)) {
                    return Err("Use an ongoing call watchlist separate from the active goal.");
                }
                if let Some(saved) = book.items.iter_mut().find(|s| s.goal.id == id) {
                    saved.goal = goal;
                    saved.pinned = self.as_list;
                } else {
                    if book.items.len() >= MAX_GOALS {
                        return Err("Delete a saved goal before adding more than 32.");
                    }
                    book.items.push(Saved { goal, station: old.station.clone(), pinned: self.as_list });
                }
                if !self.as_list {
                    book.selected_id = Some(id);
                }
            }
        }
        Ok(Snapshot::build(Arc::new(book), old.station.clone(), old.log.clone()))
    }
}

pub(crate) fn perform(inner: &Mutex<Inner>, me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> ActionResult {
    match change(inner, me, action, value) {
        Ok(message) => ActionResult::ok_with(message),
        Err(message) => ActionResult::fail(message),
    }
}

fn change(inner: &Mutex<Inner>, mut me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> Result<String, &'static str> {
    if me.s.privacy_mode || me.goals.read_only {
        return Err("Goals are unavailable in privacy or read-only mode.");
    }
    if me.goals.busy {
        return Err("Another goal change is in progress.");
    }
    let request = Request::parse(action, value.ok_or(INVALID)?)?;
    if request.revision != me.goals.revision.to_string() {
        return Err(STALE);
    }
    if let Change::Preference(on) = request.change {
        if me.goals.current.book.selected_id != request.id {
            return Err(STALE);
        }
        if on && !me.can_prefer() {
            return Err("Select Automatic and Answer while idle and listen on a matching band and mode.");
        }
        me.goals.prefer = on;
        me.goals.revision += 1;
        return Ok(if on { "Answer first is on. Press Start to operate." } else { "Watching only" }.into());
    }
    let preview = action == "goalPreview";
    let old = me.goals.current.clone();
    let entities = me.goals.entities.clone();
    let path = me.goals.path.clone();
    me.goals.busy = true;
    drop(me);

    let result = request.apply(&old, &entities, qso_common::now() as i64).and_then(|next| {
        if !preview {
            next.book.write(&path, &entities)?;
        }
        Ok(next)
    });

    let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
    me.goals.busy = false;
    let next = result?;
    let current = Arc::ptr_eq(&old, &me.goals.current);
    if preview {
        if !current || me.s.privacy_mode {
            return Err(STALE);
        }
        let (g, p) = next.active().ok_or("Progress unavailable. Check the local log.")?;
        if !available(g, p, qso_common::now() as i64) {
            return Err("Confirmations unavailable. Check the local LoTW receipt fields.");
        }
        let n = me.goal_matches(g, p);
        let status = if g.complete(p) { "Already complete.".to_owned() } else { format!("{n} matching CQs heard recently.") };
        return Ok(format!(
            "{status} Watch keeps normal order. Answer first ranks new countries first, then goal matches, then the usual score."
        ));
    }

    // A concurrent station or log change must never install the old station's progress.
    if current && matches!(action, "goalSaveList" | "goalPin") {
        me.goals.revision += 1;
    } else {
        me.goals.changed();
    }
    if current {
        me.goals.current = Arc::new(next);
    } else {
        me.goals.current = Arc::new(Snapshot::build(next.book, me.goals.current.station.clone(), None));
        me.goals.loading = true;
        me.reload_log();
    }
    Ok(match action {
        "goalPin" | "goalSaveList" => "Watchlist updated",
        "goalDelete" => "Goal deleted",
        "goalPause" => "Goal paused",
        "goalRestart" => "Goal restarted",
        "goalActivate" => "Watching goal",
        _ => "Goal saved",
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station() -> Station {
        Station { call: "K1ABC".into(), grid: "FN42".into() }
    }

    fn save() -> Request {
        let spec = Spec {
            label: "Watch Japan".into(),
            kind: Kind::Call,
            targets: vec!["JA1ABC".into()],
            completion: Completion::Watch,
            count: 1,
            modes: vec!["FT8".into()],
            bands: vec!["15m".into()],
            notify: true,
            expires_utc: None,
        };
        Request { revision: "0".into(), id: None, change: Change::Save(spec), as_list: false }
    }

    #[test]
    fn watchlists_survive_reload_respect_scope_and_leave_hunt_alone() {
        let entities = BTreeSet::new();
        let initial = Snapshot::build(Arc::new(Book::empty()), station(), None);
        let active = save().apply(&initial, &entities, 5).unwrap();
        let mut req = save();
        req.as_list = true;
        let Change::Save(spec) = &mut req.change else { unreachable!() };
        spec.targets = vec!["VE7ABC".into()];
        spec.label = "Club".into();
        spec.expires_utc = Some(15);
        let next = req.apply(&active, &entities, 6).unwrap();
        let book = Arc::new(serde_json::from_slice(&serde_json::to_vec(&*next.book).unwrap()).unwrap());
        let other = Station { grid: "FN43".into(), ..station() };
        let reloaded = Snapshot::build(Arc::clone(&book), station(), None);
        let lists = |s: &Snapshot, b: &str, t| s.watchlists("VE7ABC", b, FtxMode::Ft8, t).join(",");
        assert_eq!(lists(&reloaded, "15m", 10), "Club");
        assert_eq!(lists(&reloaded, "20m", 10), "");
        assert_eq!(lists(&reloaded, "15m", 15), "");
        assert_eq!(lists(&Snapshot::build(book, other, None), "15m", 10), "");
        assert_eq!(reloaded.active().unwrap().0.id, "g1");
        assert!(!reloaded.matches(Candidate { call: "VE7ABC", grid: None, entity: None, band: "15m", mode: FtxMode::Ft8, reliable: true }, 10));
        let pause = Request::parse("goalPin", r#"{"expectedRevision":"2","id":"g2","enabled":false}"#).unwrap();
        assert_eq!(lists(&pause.apply(&reloaded, &entities, 11).unwrap(), "15m", 11), "");
    }

    #[test]
    fn conflicting_writers_and_damaged_files_preserve_the_original() {
        let directory = std::env::temp_dir().join(format!("qso-goals-{}-{}", std::process::id(), qso_common::now()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("goals-v1.json");
        let entities = BTreeSet::new();
        let snapshot = Snapshot::build(Arc::new(Book::load(&path, &entities).unwrap()), station(), None);
        let first = save().apply(&snapshot, &entities, 10).unwrap();
        let other = save().apply(&snapshot, &entities, 20).unwrap();
        first.book.write(&path, &entities).unwrap();
        assert!(other.book.write(&path, &entities).is_err());
        assert_eq!(Book::load(&path, &entities).unwrap().items[0].goal.created_utc, 10);
        let mut file = fs::read(&path).unwrap();
        file.truncate(file.len() / 2);
        fs::write(&path, &file).unwrap();
        let cty = CountryFile::default();
        let store = Goals::open(&directory, &Settings::default(), &cty);
        assert!(store.read_only && store.current.active().is_none());
        assert!(first.book.write(&path, &entities).is_err());
        assert_eq!(fs::read(&path).unwrap(), file);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unknown_entities_and_bad_specs_do_not_block_other_goals() {
        let directory = std::env::temp_dir().join(format!("qso-goals-skip-{}-{}", std::process::id(), qso_common::now()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("goals-v1.json");
        let entities: BTreeSet<String> = ["Japan".to_string()].into();
        let snapshot = Snapshot::build(Arc::new(Book::empty()), station(), None);
        let second = save().apply(&snapshot, &entities, 10).unwrap();
        let mut book = Book { items: second.book.items.clone(), ..Book::empty() };
        book.revision = second.book.revision;
        let mut entity_goal = book.items[0].clone();
        entity_goal.goal.spec.kind = Kind::NewEntity;
        entity_goal.goal.spec.targets.clear();
        entity_goal.goal.spec.completion = Completion::Worked;
        entity_goal.goal.baseline = ["Japan".to_string(), "Atlantis".to_string()].into();
        entity_goal.goal.id = "g1".into();
        let mut bad = book.items[0].clone();
        bad.goal.id = "g1".into();
        bad.goal.spec.label = String::new();
        book.items = vec![entity_goal, bad];
        book.revision = 2;
        book.selected_id = None;
        fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let loaded = Book::load(&path, &entities);
        // Both share an id here, so the duplicate is a hard failure; give the bad one its own.
        assert!(loaded.is_err());
        book.items[1].goal.id = "g2".into();
        fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
        let before2 = fs::read(&path).unwrap();
        let loaded = Book::load(&path, &entities).unwrap();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].goal.baseline, BTreeSet::from(["Japan".to_string()]));
        // Loading never rewrites the file.
        assert_eq!(fs::read(&path).unwrap(), before2);
        assert_ne!(before, before2);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn preview_and_mutations_reject_client_owned_fields() {
        for (action, value) in [
            ("goalDelete", r#"{"id":"g1","expectedRevision":"7","enabled":false}"#),
            ("goalActivate", r#"{"id":null,"expectedRevision":"7"}"#),
            ("goalPreference", r#"{"id":"g1","expectedRevision":"7","enabled":1}"#),
            ("goalRestart", r#"{"id":"g1","expectedRevision":"7","baseline":[]}"#),
            ("goalPreview", r#"{"id":null,"expectedRevision":"7","score":10}"#),
            ("goalPause", r#"{"id":"g1"}"#),
        ] {
            assert!(Request::parse(action, value).is_err(), "{action}");
        }
    }

    #[test]
    fn only_fresh_decodes_can_notify_once_per_target_and_band_in_ten_minutes() {
        let mut store = Goals::open(
            &std::env::temp_dir().join(format!("unused-goals-{}", std::process::id())),
            &Settings::default(),
            &CountryFile::default(),
        );
        let snapshot = Snapshot::build(Arc::new(Book::empty()), station(), None);
        store.current = Arc::new(save().apply(&snapshot, &store.entities, 0).unwrap());
        let cq = |slot| Decode::new(slot, FtxMode::Ft8, -17, 0., 1100, "CQ JA1ABC PM95", 21_074_000);
        for d in [cq(95), Decode { ap: 1, ..cq(100) }] {
            store.observe(&d, "JA1ABC", "Japan", 1501.);
            assert!(store.notice.is_none());
        }
        store.observe(&cq(100), "JA1ABC", "Japan", 1501.);
        assert!(store.notice.take().is_some());
        store.observe(&cq(139), "JA1ABC", "Japan", 2099.);
        assert!(store.notice.is_none());
        store.observe(&cq(140), "JA1ABC", "Japan", 2101.);
        assert!(store.notice.is_some());
    }
}

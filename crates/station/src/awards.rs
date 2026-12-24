//! Station-local confirmation import and the read-only awards view.

mod progress;
pub(crate) mod sync;

use crate::{api, core::Inner, files, web::ActionResult};
use qso_common::{Bands, FtxMode};
use qso_data::{
    confirmations::{valid_last_qsl, Qsl, Report, MAX_IMPORT_BYTES, MAX_SAVED_RECORDS, US_STATES},
    goal_log::{Fact, GoalLog, Match, MatchCounts, Matcher},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_STORE_BYTES: usize = 64 * 1024 * 1024;
const PREVIEW_LIFETIME: Duration = Duration::from_secs(300);
const STALE: &str = "The log, station, or confirmations changed. Preview the report again.";
const INVALID: &str = "Invalid confirmation import request.";
const DAMAGED: &str = "Cannot read confirmations-v1.json. Recover the file and restart. The original was preserved.";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    facts: BTreeSet<Qsl>,
    last_update_utc: Option<i64>,
    last_qsl: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Ledger {
    schema: u8,
    revision: u64,
    scopes: BTreeMap<String, Scope>,
}

impl Ledger {
    fn empty() -> Self {
        Self { schema: 1, revision: 0, scopes: BTreeMap::new() }
    }

    fn key(call: &str, grid: &str) -> String {
        format!("{call}:{grid}")
    }

    fn load(path: &Path) -> io::Result<Self> {
        let meta = match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::empty()),
            other => other?,
        };
        if !plain(&meta) || !meta.is_file() || meta.len() > MAX_STORE_BYTES as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = read_bounded(path, MAX_STORE_BYTES)?;
        let ledger: Ledger = serde_json::from_slice(&data)?;
        if ledger.schema != 1
            || ledger.revision == 0
            || ledger.scopes.len() > 256
            || ledger.scopes.values().map(|scope| scope.facts.len()).sum::<usize>() > MAX_SAVED_RECORDS
            || ledger.scopes.iter().any(|(key, scope)| {
                let Some((call, grid)) = key.split_once(':') else {
                    return true;
                };
                call != call.to_ascii_uppercase()
                    || grid != grid.to_ascii_uppercase()
                    || !GoalLog::valid_scope(call, grid)
                    || scope.last_update_utc.is_none_or(|utc| !(1..=253402300799).contains(&utc))
                    || scope.last_qsl.as_deref().is_some_and(|value| !valid_last_qsl(value))
                    || scope.facts.iter().any(|qsl| !qsl.valid() || qsl.station_call != call || !compatible_grid(qsl, grid))
            })
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(ledger)
    }

    fn write(&self, path: &Path) -> Result<(), &'static str> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .map_err(|_| "Cannot open the confirmation lock. Check folder permissions.")?;
        lock.try_lock().map_err(|_| "Another station is saving confirmations. Try again.")?;
        let old = Self::load(path).map_err(|_| DAMAGED)?;
        if old.revision.checked_add(1) != Some(self.revision) {
            return Err("Another instance changed confirmations. Restart to load them.");
        }
        let bytes = serde_json::to_vec(self).map_err(|_| "Could not encode confirmations.")?;
        if bytes.len() > MAX_STORE_BYTES
            || self.scopes.len() > 256
            || self.scopes.values().map(|scope| scope.facts.len()).sum::<usize>() > MAX_SAVED_RECORDS
        {
            return Err("Confirmation history exceeds the storage limit.");
        }
        files::replace_file(path, &bytes).map_err(|_| "Could not save confirmations. Check folder permissions and available space.")
    }

    pub(crate) fn apply(&self, log: GoalLog) -> GoalLog {
        match self.scopes.get(&Self::key(&log.station_call, &log.station_grid)) {
            Some(scope) => log.with_confirmations(&scope.facts, true),
            None => log,
        }
    }

    fn stage(&self, log: &GoalLog, report: Report) -> Result<(Self, MatchCounts, bool), &'static str> {
        let key = Self::key(&log.station_call, &log.station_grid);
        let mut next = self.clone();
        let scope = next.scopes.entry(key).or_default();
        let mut counts = MatchCounts { invalid: report.invalid + report.other_modes, ..MatchCounts::default() };
        let matcher = Matcher::new(log);
        let returned_facts = report.facts.len();
        let mut eligible = 0;
        for qsl in report.facts {
            if qsl.station_call != log.station_call || !compatible_grid(&qsl, &log.station_grid) {
                counts.unmatched += 1;
                continue;
            }
            eligible += 1;
            let status = matcher.find(&qsl);
            let is_new = scope.facts.insert(qsl);
            match status {
                Match::Matched(index) if log.entries[index].confirmation_conflict() => counts.ambiguous += 1,
                Match::Matched(index) if is_new && log.entries[index].confirmed => counts.updated += 1,
                Match::Matched(_) if is_new => counts.matched += 1,
                Match::Matched(_) => counts.unchanged += 1,
                Match::Ambiguous => counts.ambiguous += 1,
                Match::Unmatched => counts.unmatched += 1,
            }
        }
        let accept = eligible > 0 || (report.explicit_lotw && returned_facts == 0 && report.invalid == 0);
        if accept {
            next.revision = self.revision.checked_add(1).ok_or("Confirmation history revision exhausted.")?;
            scope.last_update_utc = Some(qso_common::now() as i64);
            if report.last_qsl.is_some() {
                scope.last_qsl = report.last_qsl;
            }
        }
        Ok((next, counts, accept))
    }
}

fn compatible_grid(qsl: &Qsl, grid: &str) -> bool {
    qsl.station_grid.is_empty() || qsl.station_grid.starts_with(grid) || grid.starts_with(&qsl.station_grid)
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject junctions and other reparse points as well as symlinks.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn read_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !plain(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

fn import_path(data: &Path, create: bool) -> Result<PathBuf, &'static str> {
    let dir = data.join("imports");
    if create {
        fs::create_dir_all(&dir).map_err(|_| "Could not create the station imports folder.")?;
    }
    let meta = dir.symlink_metadata().map_err(|_| "Open the station imports folder and place lotw.adi inside it.")?;
    if !meta.is_dir() || !plain(&meta) {
        return Err("The station imports folder must be a regular directory.");
    }
    Ok(dir.join("lotw.adi"))
}

fn read_import(data: &Path) -> Result<Vec<u8>, &'static str> {
    let path = import_path(data, false)?;
    let meta = path.symlink_metadata().map_err(|_| "Place the ADIF report at imports/lotw.adi.")?;
    if !meta.is_file() || !plain(&meta) {
        return Err("imports/lotw.adi must be a regular file.");
    }
    if meta.len() > MAX_IMPORT_BYTES as u64 {
        return Err("LoTW report exceeds 32 MiB. Split it into smaller reports.");
    }
    read_bounded(&path, MAX_IMPORT_BYTES).map_err(|error| {
        if error.kind() == io::ErrorKind::FileTooLarge {
            "LoTW report exceeds 32 MiB."
        } else {
            "Could not read imports/lotw.adi."
        }
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LogStamp(pub(crate) Vec<(PathBuf, Option<files::FileStamp>)>);

impl LogStamp {
    pub(crate) fn read() -> io::Result<Self> {
        Self::read_paths(&files::logs_read())
    }

    pub(crate) fn read_paths(paths: &[PathBuf]) -> io::Result<Self> {
        paths.iter().map(|path| Ok((path.clone(), files::FileStamp::read(path)?))).collect::<io::Result<_>>().map(Self)
    }
}

struct Preview {
    id: String,
    log_generation: u64,
    deadline: Instant,
    counts: MatchCounts,
    gains: Value,
    scope: String,
    accept: bool,
    file: Option<Vec<u8>>,
    log_stamp: Arc<LogStamp>,
    ledger: Arc<Ledger>,
}

pub(crate) struct Awards {
    data: PathBuf,
    sync: sync::SyncState,
    pub(crate) ledger: Arc<Ledger>,
    pub(crate) stamp: Option<Arc<LogStamp>>,
    preview: Option<Arc<Preview>>,
    read_only: bool,
    busy: bool,
    revision: u128,
}

impl Awards {
    pub fn open(data: &Path) -> Self {
        let loaded = Ledger::load(&data.join("confirmations-v1.json"));
        Self {
            data: data.to_owned(),
            sync: sync::SyncState::open(data),
            read_only: loaded.is_err(),
            ledger: Arc::new(loaded.unwrap_or_else(|_| Ledger::empty())),
            preview: None,
            stamp: None,
            busy: false,
            revision: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos(),
        }
    }

    /// A LoTW download or import is running.
    pub(crate) fn busy(&self) -> bool {
        self.busy
    }

    pub fn revision(&self) -> String {
        self.revision.to_string()
    }

    pub(crate) fn privacy_changed(&mut self) {
        self.sync.clear_notice();
        self.invalidate();
    }

    pub fn invalidate(&mut self) {
        self.preview = None;
        self.revision += 1;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    id: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DownloadRequest {
    expected_revision: String,
    login: String,
    password: String,
    since: String,
}

pub(crate) fn perform(inner: &Mutex<Inner>, me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> ActionResult {
    match change(inner, me, action, value) {
        Ok(message) => ActionResult::ok_with(message.to_owned()),
        Err(message) => ActionResult::fail(message),
    }
}

fn change(inner: &Mutex<Inner>, mut me: MutexGuard<'_, Inner>, action: &str, value: Option<&str>) -> Result<&'static str, &'static str> {
    if me.s.privacy_mode {
        return Err("Confirmation import is unavailable in privacy mode.");
    }
    let data = me.awards.data.clone();
    if matches!(action, "awardSync" | "awardAuto" | "awardForget") {
        return sync::action(inner, me, action, value);
    }
    if action == "awardOpenImports" && value.is_none() {
        drop(me);
        let path = import_path(&data, true)?;
        return if api::open_folder(&path) {
            Ok("Opened station imports folder.")
        } else {
            Err("Could not open the station imports folder.")
        };
    }
    if me.awards.read_only {
        return Err(DAMAGED);
    }
    if me.awards.busy {
        return Err("A confirmation import is already in progress.");
    }
    if action == "awardCancelImport" && value.is_none() {
        me.awards.invalidate();
        return Ok("Discarded confirmation preview.");
    }
    if action == "awardApplyImport" {
        let request: ApplyRequest = serde_json::from_str(value.ok_or(INVALID)?).map_err(|_| INVALID)?;
        let preview = me.awards.preview.clone().ok_or(STALE)?;
        if request.revision != me.awards.revision()
            || request.id != preview.id
            || preview.log_generation != me.log_generation
            || Instant::now() >= preview.deadline
        {
            return Err(STALE);
        }
        if !preview.accept {
            return Err("The report contains no valid confirmations for this station.");
        }
        me.awards.busy = true;
        drop(me);
        let current_file = preview.file.as_ref().is_none_or(|expected| read_import(&data).is_ok_and(|bytes| bytes == *expected));
        let current_log = LogStamp::read().is_ok_and(|stamp| stamp == *preview.log_stamp);
        let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
        if !current_file
            || !current_log
            || me.s.privacy_mode
            || preview.log_generation != me.log_generation
            || request.revision != me.awards.revision()
            || Instant::now() >= preview.deadline
        {
            me.awards.busy = false;
            me.awards.invalidate();
            return Err(STALE);
        }
        // Reserve this apply against the validated station and log revision. A later
        // scope or log change reloads from the new durable ledger, never the preview's index.
        me.awards.invalidate();
        drop(me);
        let result = preview.ledger.write(&data.join("confirmations-v1.json"));
        let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
        me.awards.busy = false;
        result?;
        me.awards.ledger = preview.ledger.clone();
        if !me.s.privacy_mode && !me.shutting_down && preview.log_generation == me.log_generation {
            me.awards.sync.record(preview.scope.clone(), preview.gains.clone());
        }
        if !me.shutting_down { me.reload_log(); }
        return Ok("Applied LoTW confirmations.");
    }

    let download = match action {
        "awardPreviewImport" if value.is_none() => None,
        "awardDownload" if !files::simulate() => {
            let request: DownloadRequest = serde_json::from_str(value.ok_or(INVALID)?).map_err(|_| INVALID)?;
            if request.expected_revision != me.awards.revision() {
                return Err(STALE);
            }
            Some(request)
        }
        "awardDownload" => return Err("LoTW download is unavailable during simulation."),
        _ => return Err(INVALID),
    };
    let (log, loading) = me.goals.evidence();
    let log = log
        .filter(|log| !loading && GoalLog::valid_scope(&log.station_call, &log.station_grid))
        .ok_or("Set the station call and grid and wait for the local log.")?;
    let log_stamp = me.awards.stamp.clone().ok_or("Reload the local log before previewing confirmations.")?;
    let ledger = me.awards.ledger.clone();
    let generation = me.log_generation;
    me.awards.busy = true;
    me.awards.invalidate();
    let revision = me.awards.revision;
    drop(me);

    let result = (|| {
        if !LogStamp::read().is_ok_and(|stamp| stamp == *log_stamp) {
            return Err("The local log changed. Reload the log before previewing confirmations.");
        }
        let (report, file) = if let Some(request) = download {
            (crate::lotw_download::fetch(&request.login, &request.password, &request.since)?, None)
        } else {
            let bytes = read_import(&data)?;
            let report = Report::parse(&bytes, false)?;
            (report, Some(bytes))
        };
        let (ledger, counts, accept) = ledger.stage(&log, report)?;
        if !LogStamp::read().is_ok_and(|stamp| stamp == *log_stamp) {
            return Err(STALE);
        }
        Ok(Preview {
            id: format!("p{revision}"),
            log_generation: generation,
            deadline: Instant::now() + PREVIEW_LIFETIME,
            counts,
            gains: progress::gains(&log, &ledger.apply((*log).clone())),
            scope: Ledger::key(&log.station_call, &log.station_grid),
            accept,
            file,
            log_stamp,
            ledger: Arc::new(ledger),
        })
    })();
    let mut me = inner.lock().unwrap_or_else(|e| e.into_inner());
    me.awards.busy = false;
    if me.log_generation != generation || me.awards.revision != revision || me.s.privacy_mode {
        return Err(STALE);
    }
    me.awards.preview = Some(Arc::new(result?));
    Ok("Confirmation preview ready.")
}

pub(crate) struct View {
    local: bool,
    hidden: bool,
    loading: bool,
    read_only: bool,
    busy: bool,
    scope: (String, String),
    revision: String,
    log: Option<Arc<GoalLog>>,
    entities: Arc<BTreeSet<String>>,
    ledger: Arc<Ledger>,
    preview: Option<Arc<Preview>>,
    sync: Option<Value>,
}

impl View {
    pub(crate) fn capture(me: &Inner, local: bool) -> Self {
        let (log, loading) = me.goals.evidence();
        Self {
            local,
            hidden: me.s.privacy_mode,
            scope: (me.s.my_call.trim().to_ascii_uppercase(), me.s.operating_grid().trim().to_ascii_uppercase()),
            loading,
            log,
            entities: me.goals.award_entities(),
            read_only: me.awards.read_only,
            busy: me.awards.busy,
            revision: me.awards.revision(),
            ledger: me.awards.ledger.clone(),
            preview: if local { me.awards.preview.clone() } else { None },
            sync: (local && !me.s.privacy_mode).then(|| me.awards.sync.snapshot(&sync::scope_key(me))),
        }
    }

    fn review(&self, log: Option<&GoalLog>) -> Value {
        const MAX_REVIEW: usize = 250;
        let Some(log) = log else {
            return json!({"entries": [], "truncated": false, "count": 0});
        };
        let mut count = 0;
        let mut entries = Vec::new();
        let matcher = Matcher::new(log);
        if let Some(scope) = self.ledger.scopes.get(&Ledger::key(&log.station_call, &log.station_grid)) {
            for qsl in &scope.facts {
                let reason = match matcher.find(qsl) {
                    Match::Ambiguous => "More than one local QSO or operating location matches.",
                    Match::Unmatched => "No compatible local QSO in this station scope.",
                    Match::Matched(_) => continue,
                };
                count += 1;
                if entries.len() < MAX_REVIEW {
                    entries.push(json!({
                        "call": qsl.call, "band": qsl.band, "mode": qsl.mode, "utc": qsl.utc,
                        "minutePrecision": qsl.minute_precision, "reason": reason,
                    }));
                }
            }
        }
        for fact in log.entries.iter().filter(|fact| fact.review()) {
            count += 1;
            if entries.len() < MAX_REVIEW {
                entries.push(json!({
                    "call": fact.call, "band": fact.band, "mode": fact.mode.name(), "utc": fact.utc,
                    "minutePrecision": fact.minute_precision, "reason": "Conflicting fields in contact or confirmation copies.",
                }));
            }
        }
        json!({"entries": entries, "truncated": count > MAX_REVIEW, "count": count})
    }
    pub(crate) fn json(self, query: &HashMap<String, String>) -> Value {
        let simulated = files::simulate();
        if self.hidden {
            return json!({"local": self.local, "available": false, "hidden": true, "simulated": simulated, "downloadEnabled": false, "contacts": [], "programs": []});
        }
        let mode = match query.get("mode").map(String::as_str) {
            None | Some("" | "all") => None,
            Some("FT8") => Some(FtxMode::Ft8),
            Some("FT4") => Some(FtxMode::Ft4),
            Some("FT2") => Some(FtxMode::Ft2),
            _ => return json!({"error": "Unsupported mode filter."}),
        };
        let log = self.log.as_deref();
        if query.get("exclusions").is_some_and(|value| value == "1") {
            let Some(log) = log.filter(|_| self.local && !self.loading) else {
                return json!({"entries": [], "count": 0, "truncated": false});
            };
            return json!({"entries": log.exclusions, "count": log.excluded, "truncated": log.excluded > log.exclusions.len()});
        }
        if query.get("review").is_some_and(|value| value == "1") {
            return self.review(log);
        }
        if let (Some(program), Some(unit)) = (query.get("program"), query.get("unit")) {
            let band = query.get("band").map_or("all", String::as_str);
            return details(log, program, unit, band, mode);
        }
        let bands: Vec<_> = Bands::all()
            .iter()
            .filter(|band| {
                FtxMode::ALL
                    .into_iter()
                    .any(|candidate| mode.is_none_or(|mode| mode == candidate) && Bands::supports(band.name, candidate))
            })
            .map(|band| band.name)
            .collect();
        let programs = log.map(|log| matrix(log, &self.entities, mode)).unwrap_or_default();
        let mut issues = Vec::new();
        if let Some(log) = log {
            if log.excluded > 0 {
                issues.push(format!("{} records outside this station, location, or mode scope.", log.excluded));
            }
            if log.review > 0 {
                issues.push(format!("{} contacts have conflicting log or confirmation evidence.", log.review));
            }
        }
        let preview = self.preview.filter(|preview| Instant::now() < preview.deadline).map(|preview| {
            let mut value = serde_json::to_value(&preview.counts).unwrap_or_default();
            if let Some(object) = value.as_object_mut() {
                object.insert("id".into(), json!(preview.id));
                object.insert("revision".into(), json!(self.revision));
                object.insert("canApply".into(), json!(preview.accept));
            }
            value
        });
        let station_ready = GoalLog::valid_scope(&self.scope.0, &self.scope.1);
        let error = if self.read_only {
            Some(DAMAGED)
        } else if !station_ready {
            Some("Set a valid station callsign and grid in Settings to match LoTW confirmations.")
        } else if log.is_none() && !self.loading {
            Some("Cannot read the local log for this station.")
        } else {
            None
        };
        issues.push(
            "Entity progress uses current ADIF codes with country-file estimates when no code is available. Dated eligibility and official credit require separate award review.".into(),
        );
        let last_update = self.ledger.scopes.get(&Ledger::key(&self.scope.0, &self.scope.1)).and_then(|scope| scope.last_update_utc);
        json!({
            "available": log.is_some() && station_ready, "loading": self.loading, "hidden": false, "local": self.local,
            "simulated": simulated, "downloadEnabled": self.local && !simulated && !self.read_only && station_ready,
            "readOnly": self.read_only, "busy": self.busy,
            "revision": self.revision, "scope": {"call": self.scope.0, "grid": self.scope.1, "modes": FtxMode::ALL.map(FtxMode::name)},
            "hasConfirmations": log.is_some_and(|log| log.has_confirmations),
            "totals": log.map(progress::totals), "sync": self.sync,
            "excluded": if self.local { log.map_or(0, |log| log.excluded) } else { 0 },
            "lastUpdateUtc": last_update, "error": error, "bands": bands, "programs": programs,
            "preview": preview, "issues": issues, "earliestUtc": log.and_then(|log| log.earliest), "latestUtc": log.and_then(|log| log.latest),
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Cell {
    worked: usize,
    confirmed: usize,
    review: bool,
}

impl Cell {
    pub(crate) fn add(&mut self, fact: &Fact) {
        self.worked += 1;
        self.confirmed += usize::from(fact.confirmed);
        self.review |= fact.review();
    }

    pub(crate) fn json(self, known: bool) -> Value {
        let status = match (self.worked, self.confirmed, self.review) {
            (_, _, true) => "review",
            (_, 1.., _) => "confirmed",
            (1.., _, _) => "worked",
            _ => "unworked",
        };
        json!({"status": status, "worked": self.worked, "confirmed": known.then_some(self.confirmed)})
    }
}

const PROGRAMS: [(&str, &str, Option<usize>); 3] =
    [("entity", "DXCC entity progress", Some(100)), ("state", "Worked All States progress", Some(50)), ("grid", "Grid progress", None)];

fn units<'a>(fact: &'a Fact, program: &str) -> impl Iterator<Item = &'a str> {
    let single = match program {
        "entity" => Some(fact.entity.as_str()),
        "state" => Some(fact.state.as_str()),
        _ => None,
    };
    let use_grids = program == "grid";
    single.into_iter().filter(|unit| !unit.is_empty()).chain(fact.grids().filter(move |_| use_grids))
}
fn matrix(log: &GoalLog, entities: &BTreeSet<String>, mode: Option<FtxMode>) -> Vec<Value> {
    PROGRAMS.iter().map(|&(id, label, target)| {
        let mut rows: BTreeMap<&str, (&str, BTreeMap<&str, Cell>)> = BTreeMap::new();
        match id {
            "entity" => rows.extend(entities.iter().map(|name| (name.as_str(), (name.as_str(), BTreeMap::new())))),
            "state" => rows.extend(US_STATES.map(|(code, name)| (code, (name, BTreeMap::new())))),
            _ => {}
        }
        for fact in log.entries.iter().filter(|fact| mode.is_none_or(|mode| mode == fact.mode)) {
            for unit in units(fact, id) {
                let (_, cells) = rows.entry(unit).or_insert_with(|| (unit, BTreeMap::new()));
                cells.entry("all").or_default().add(fact);
                cells.entry(&fact.band).or_default().add(fact);
            }
        }
        let mut worked = 0;
        let mut confirmed = 0;
        let mut review = 0;
        let mut by_band = BTreeMap::<&str, Cell>::new();
        let values = rows.into_iter().map(|(key, (name, cells))| {
            let all = cells.get("all").copied().unwrap_or_default();
            worked += usize::from(all.worked > 0);
            confirmed += usize::from(all.confirmed > 0);
            review += usize::from(all.review);
            let mut values = BTreeMap::from([("all", all.json(log.has_confirmations))]);
            for band in Bands::all() {
                if !FtxMode::ALL.into_iter().any(|candidate| mode.is_none_or(|mode| mode == candidate) && Bands::supports(band.name, candidate)) {
                    continue;
                }
                let cell = cells.get(band.name).copied().unwrap_or_default();
                let totals = by_band.entry(band.name).or_default();
                totals.worked += usize::from(cell.worked > 0);
                totals.confirmed += usize::from(cell.confirmed > 0);
                totals.review |= cell.review;
                if id != "grid" || cell.worked > 0 {
                    values.insert(band.name, cell.json(log.has_confirmations));
                }
            }
            json!({"id": key, "label": name, "cells": values})
        }).collect::<Vec<_>>();
        json!({
            "id": id, "label": label, "target": target, "worked": worked, "confirmed": log.has_confirmations.then_some(confirmed), "review": review,
            "rows": values, "byBand": by_band.into_iter().map(|(name, cell)| (name, cell.json(log.has_confirmations))).collect::<BTreeMap<_, _>>()
        })
    }).collect()
}

fn details(log: Option<&GoalLog>, program: &str, selected: &str, band: &str, mode: Option<FtxMode>) -> Value {
    const MAX_DETAILS: usize = 250;
    let Some(log) = log else {
        return json!({"contacts": [], "truncated": false});
    };
    let mut found: Vec<_> = log
        .entries
        .iter()
        .filter(|fact| {
            !selected.is_empty()
                && units(fact, program).any(|unit| unit == selected)
                && (band == "all" || fact.band == band)
                && mode.is_none_or(|mode| fact.mode == mode)
        })
        .collect();
    found.sort_unstable_by_key(|fact| std::cmp::Reverse(fact.utc));
    let count = found.len();
    let contacts: Vec<_> = found.into_iter().take(MAX_DETAILS).map(|fact| json!({
        "call": fact.call, "band": fact.band, "mode": fact.mode.name(), "utc": fact.utc,
        "confirmed": log.has_confirmations.then_some(fact.confirmed), "minutePrecision": fact.minute_precision,
        "grid": fact.grid, "boundaryGrids": fact.boundary_grids, "entity": fact.entity, "state": fact.state, "dxcc": fact.dxcc, "sources": fact.sources,
        "confirmationSources": fact.confirmation_sources, "review": fact.review(),
    })).collect();
    json!({"contacts": contacts, "truncated": count > MAX_DETAILS, "matchingContacts": count})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_detects_competing_writers_and_preserves_damaged_evidence() {
        let _alone = crate::TEST_CHILDREN.write().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("qso-confirmations-{}-{}", std::process::id(), qso_common::now()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("confirmations-v1.json");
        let log = GoalLog::load(&[], &qso_data::CountryFile::default(), "K1ABC", "FN42").unwrap();
        let report = || Report::parse(b"<programid:4>LoTW <app_lotw_numrec:1>0 <eoh>", true).unwrap();
        let original = Ledger::load(&path).unwrap();
        let (first, _, accept) = original.stage(&log, report()).unwrap();
        assert!(accept);
        first.write(&path).unwrap();
        assert!(first.write(&path).is_err());
        let current = Ledger::load(&path).unwrap();
        assert_eq!(current.revision, 1);
        let (next, _, _) = current.stage(&log, report()).unwrap();
        next.write(&path).unwrap();
        assert_eq!(Ledger::load(&path).unwrap().revision, 2);

        let damaged = br#"{"schema":1,"revision":3,broken"#;
        fs::write(&path, damaged).unwrap();
        assert!(Awards::open(&dir).read_only);
        assert_eq!(next.write(&path), Err(DAMAGED));
        assert_eq!(fs::read(&path).unwrap(), damaged);
        fs::remove_dir_all(dir).unwrap();
    }

    /// JS8 contacts are DATA at LoTW: a report of nothing else is still a sound one.
    #[test]
    fn a_report_of_other_modes_only_moves_the_checkpoint() {
        let log = GoalLog::load(&[], &qso_data::CountryFile::default(), "K1ABC", "FN42").unwrap();
        let ledger = Ledger::load(&std::env::temp_dir().join("qso-no-confirmations.json")).unwrap();
        let accepted = |mode: &str, date: &str| {
            let text = format!(
                "<programid:4>LoTW <app_lotw_lastqsl:19>2026-12-01 00:00:00 <app_lotw_numrec:1>1 <eoh>\
                 <station_callsign:5>K1ABC <call:5>W9XYZ <band:3>20m {mode} <qso_date:8>{date} <time_on:6>120000 <qsl_rcvd:1>Y <eor>"
            );
            let (_, counts, accepted) = ledger.stage(&log, Report::parse(text.as_bytes(), true).unwrap()).unwrap();
            assert!(accepted || counts.invalid == 1);
            accepted
        };
        assert!(accepted("<mode:4>DATA <app_lotw_mode:4>DATA", "20261130"));
        assert!(accepted("<mode:2>CW <app_lotw_mode:2>CW", "20261130"));
        assert!(!accepted("<mode:4>DATA <app_lotw_mode:4>DATA", "20261199"), "a damaged record");
        assert!(!accepted("", "20261130"), "no mode at all");
    }
}

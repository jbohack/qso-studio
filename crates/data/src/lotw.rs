//! LoTW uploads, signed by QSO Studio itself (qso-lotw) or through ARRL's TQSL app, with the
//! queue of QSOs waiting kept on disk.

use crate::util::{self, plural};
use qso_common::{adif, paths};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub use qso_lotw::location::StationLocation as LotwLocation;
use qso_lotw::batch::{Disposition, Item};
use qso_lotw::native::Native;
use qso_lotw::upload::Outcome;

/// A QSO waiting to go to LoTW: its call (for messages), its ADIF record, and when it was logged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub call: String,
    pub record: String,
    /// Seconds since 1970. Stored in lotw_queue.json as seconds since 2001 (the file's format
    /// from the start), so queues already on disk read as they were written.
    #[serde(with = "since_2001")]
    pub since: f64,
    /// The station location to sign with, when it isn't the usual one (a field grid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

mod since_2001 {
    use serde::{Deserialize, Deserializer, Serializer};
    /// 2001-01-01 00:00 UTC, Foundation's reference date.
    const REFERENCE: f64 = 978_307_200.0;
    pub fn serialize<S: Serializer>(t: &f64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(t - REFERENCE)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        Ok(f64::deserialize(d)? + REFERENCE)
    }
}

struct State {
    queue: Vec<Pending>,
    queue_needs_load: bool,
    queue_needs_save: bool,
    queue_error: Option<String>,
    busy: bool,
    last_result: String,
    last_upload: Option<f64>,
    retry_at: f64,
    last_failure: String,
}

/// Uploads logged QSOs to LoTW through ARRL's TQSL, as GridTracker does: each QSO is signed with
/// your TQSL station location and sent as soon as it's logged. QSOs wait in a queue kept on disk
/// while TQSL or the network isn't available, and are retried every few minutes. TQSL keeps its
/// own record of what it has uploaded, so a QSO is never sent to LoTW twice.
pub struct LoTW {
    queue_path: PathBuf,
    work_dir: PathBuf,
    state: Mutex<State>,
    version: AtomicU64,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    report: Mutex<Option<Report>>,
    /// Certificates, station locations and the upload record for the built-in signer.
    native: Mutex<Native>,
    /// "auto", "builtin" or "tqsl".
    signer: Mutex<String>,
    /// What's known about an installed TQSL, found off the station lock.
    tqsl: Mutex<TqslCache>,
}

#[derive(Default, Clone)]
struct TqslCache {
    path: Option<PathBuf>,
    locations: Vec<StationLocation>,
}

/// Which program signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Builtin,
    Tqsl(PathBuf),
}

const NOT_INSTALLED: &str = "TQSL isn't installed (get it from arrl.org/tqsl)";
const NO_LOCATION: &str = "Choose your station location in Settings › LoTW";
const NO_SIGNER: &str = "Add your LoTW certificate in Settings › LoTW, or install TQSL";

type Report = Arc<dyn Fn(String) + Send + Sync>;

/// What to tell the Station once the lock is let go.
#[derive(Default)]
struct Notes {
    reports: Vec<String>,
}

impl LoTW {
    /// The queue is `dir/lotw_queue.json`; upload files go in `dir/LoTW`.
    pub fn new(dir: &Path) -> LoTW {
        let queue_path = dir.join("lotw_queue.json");
        let (queue, queue_error) = match Self::load(&queue_path) {
            Ok(queue) => (queue, None),
            Err(error) => (Vec::new(), Some(format!("couldn't read the LoTW queue ({error})"))),
        };
        LoTW {
            queue_path,
            work_dir: dir.join("LoTW"),
            state: Mutex::new(State {
                queue,
                queue_needs_load: queue_error.is_some(),
                queue_needs_save: false,
                queue_error,
                busy: false,
                last_result: String::new(),
                last_upload: None,
                retry_at: f64::NEG_INFINITY,
                last_failure: String::new(),
            }),
            version: AtomicU64::new(0),
            on_change: Mutex::new(None),
            report: Mutex::new(None),
            native: Mutex::new(Native::open(dir, qso_lotw::config::bundled_shared())),
            signer: Mutex::new("auto".into()),
            tqsl: Mutex::new(TqslCache::default()),
        }
    }

    /// In QSO Studio's data folder.
    pub fn open_default() -> LoTW {
        Self::new(&paths::data_dir())
    }

    /// Called (no lock held, possibly on a background thread) when the queue or status changes.
    pub fn set_on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap() = Some(f);
    }

    /// Messages for the activity log ("LoTW: uploaded 1 QSO (K1ABC)").
    pub fn set_report(&self, f: Report) {
        *self.report.lock().unwrap() = Some(f);
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// How many QSOs are waiting.
    pub fn queued(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }

    /// An unreadable file or a failed final dequeue can require a retry even
    /// when no contacts are visible in the in-memory queue.
    pub fn storage_failed(&self) -> bool {
        self.state.lock().unwrap().queue_error.is_some()
    }

    pub fn queue(&self) -> Vec<Pending> {
        self.state.lock().unwrap().queue.clone()
    }

    pub fn busy(&self) -> bool {
        self.state.lock().unwrap().busy
    }

    pub fn last_result(&self) -> String {
        let st = self.state.lock().unwrap();
        st.queue_error.as_ref().unwrap_or(&st.last_result).clone()
    }

    pub fn last_upload(&self) -> Option<f64> {
        self.state.lock().unwrap().last_upload
    }

    fn emit(&self, notes: Notes, changed: bool) {
        let report = self.report.lock().unwrap().clone();
        if let Some(r) = report {
            for m in notes.reports {
                r(m);
            }
        }
        if changed {
            self.version.fetch_add(1, Ordering::SeqCst);
            let f = self.on_change.lock().unwrap().clone();
            if let Some(f) = f {
                f();
            }
        }
    }

    // MARK: TQSL

    /// Where TQSL is installed, if it is. QSO_STUDIO_TQSL overrides.
    pub fn find_tqsl() -> Option<PathBuf> {
        Self::tqsl_candidates().into_iter().find(|p| is_executable(p))
    }

    pub fn tqsl_candidates() -> Vec<PathBuf> {
        let home = util::home_dir();
        let mut v: Vec<PathBuf> = Vec::new();
        if let Some(p) = std::env::var_os("QSO_STUDIO_TQSL") {
            v.push(PathBuf::from(p));
        }
        if cfg!(target_os = "macos") {
            v.push("/Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl".into());
            v.push("/Applications/tqsl.app/Contents/MacOS/tqsl".into());
            v.push(home.join("Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl"));
            v.push(home.join("Applications/tqsl.app/Contents/MacOS/tqsl"));
            v.push("/opt/homebrew/bin/tqsl".into());
            v.push("/usr/local/bin/tqsl".into());
        } else if cfg!(windows) {
            for var in ["ProgramFiles(x86)", "ProgramFiles"] {
                if let Some(pf) = std::env::var_os(var) {
                    v.push(PathBuf::from(pf).join("TrustedQSL").join("tqsl.exe"));
                }
            }
            v.push(r"C:\Program Files (x86)\TrustedQSL\tqsl.exe".into());
            v.push(r"C:\Program Files\TrustedQSL\tqsl.exe".into());
        } else {
            v.push("/usr/bin/tqsl".into());
            v.push("/usr/local/bin/tqsl".into());
            v.push(home.join(".local/bin/tqsl"));
        }
        v
    }

    /// TQSL's settings folder: ~/.tqsl, or %APPDATA%\TrustedQSL on Windows.
    pub fn tqsl_dir() -> PathBuf {
        if cfg!(windows) {
            if let Some(a) = std::env::var_os("APPDATA") {
                return PathBuf::from(a).join("TrustedQSL");
            }
        }
        util::home_dir().join(".tqsl")
    }

    /// Station locations set up in TQSL, with their callsigns.
    pub fn station_locations() -> Vec<StationLocation> {
        match std::fs::read_to_string(Self::tqsl_dir().join("station_data")) {
            Ok(text) => parse_station_data(&text),
            Err(_) => Vec::new(),
        }
    }

    /// Looks for TQSL, its station locations and a newer configuration file. Reads files: call
    /// it at startup or on a background thread, never under the station lock.
    pub fn refresh_tqsl(&self) {
        let cache = TqslCache { path: Self::find_tqsl(), locations: Self::station_locations() };
        let cfg = qso_lotw::config::current();
        *self.tqsl.lock().unwrap() = cache;
        self.native.lock().unwrap().cfg = cfg;
        self.emit(Notes::default(), true);
    }

    /// Whether TQSL was found (as of the last refresh).
    pub fn tqsl_installed(&self) -> bool {
        self.tqsl.lock().unwrap().path.is_some()
    }

    /// TQSL's station locations (as of the last refresh).
    pub fn tqsl_locations(&self) -> Vec<StationLocation> {
        self.tqsl.lock().unwrap().locations.clone()
    }

    // MARK: Built-in signer

    /// "auto" (built in when a certificate is here, else TQSL), "builtin" or "tqsl".
    pub fn set_signer(&self, choice: &str) {
        let choice = if matches!(choice, "builtin" | "tqsl") { choice } else { "auto" };
        *self.signer.lock().unwrap() = choice.to_string();
    }

    pub fn signer(&self) -> String {
        self.signer.lock().unwrap().clone()
    }

    /// The program that signs now, or why none can.
    pub fn route(&self, location: &str) -> Result<Route, &'static str> {
        let tqsl = self.tqsl.lock().unwrap().path.clone();
        match self.signer().as_str() {
            "tqsl" => tqsl.map(Route::Tqsl).ok_or(NOT_INSTALLED),
            "builtin" => Ok(Route::Builtin),
            _ => {
                if self.native.lock().unwrap().has_certificate() {
                    Ok(Route::Builtin)
                } else if let Some(t) = tqsl {
                    Ok(Route::Tqsl(t))
                } else if location.is_empty() {
                    Err(NO_LOCATION)
                } else {
                    Err(NO_SIGNER)
                }
            }
        }
    }

    /// The built-in signer's state, for Settings (memory only).
    pub fn native_summary(&self, my_call: &str, location: &str) -> serde_json::Value {
        self.native.lock().unwrap().summary(my_call, location)
    }

    /// The built-in signer's station locations (memory only).
    pub fn native_locations(&self) -> Vec<LotwLocation> {
        self.native.lock().unwrap().locations()
    }

    /// Warnings about certificates and locations (memory only).
    pub fn health(&self, my_call: &str, location: &str) -> Vec<String> {
        self.native.lock().unwrap().health(my_call, location)
    }

    /// The station location for a contact at a field grid, if one matches (memory only).
    pub fn field_location(&self, call: &str, grid: &str) -> Option<String> {
        self.native.lock().unwrap().field_location(call, grid)
    }

    /// Replaces the network, for tests.
    pub fn set_transport(&self, t: Arc<dyn qso_lotw::upload::Transport>) {
        self.native.lock().unwrap().set_transport(t);
    }

    /// Certificate and location actions from Settings. Reads and writes files: call it without
    /// the station lock. Returns the message to show.
    pub fn perform(&self, action: &str, value: Option<&str>) -> Result<String, String> {
        let v: serde_json::Value = match value {
            Some(text) if text.trim_start().starts_with('{') => serde_json::from_str(text).map_err(|_| "Invalid LoTW action value")?,
            Some(text) => serde_json::Value::String(text.to_string()),
            None => serde_json::Value::Null,
        };
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let bytes = |k: &str| -> Result<Vec<u8>, String> {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.decode(text(k).trim()).map_err(|_| "The file couldn't be read".to_string())
        };
        let result = match action {
            "lotwImportTqsl" => {
                if paths::simulate() && std::env::var_os("TQSLDIR").is_none() {
                    return Err("Importing from TQSL is disabled in a dry run".into());
                }
                let dir = qso_lotw::tqsl_store::default_dir();
                // Read TQSL's files before taking the lock.
                let tqsl = qso_lotw::tqsl_store::TqslStore::read(&dir)?;
                self.native.lock().unwrap().import_tqsl(&tqsl)
            }
            "lotwImportP12" => {
                let data = bytes("data")?;
                self.native.lock().unwrap().import_p12(&data, &text("password"), &text("keyPassword"))
            }
            "lotwImportTq6" => {
                let data = bytes("data")?;
                self.native.lock().unwrap().import_tq6(&data)
            }
            "lotwUnlock" => self.native.lock().unwrap().unlock(&text("id"), &text("password")),
            "lotwLock" => {
                self.native.lock().unwrap().lock();
                Ok("Certificates locked".into())
            }
            "lotwRemoveCertificate" => self.native.lock().unwrap().remove_certificate(v.as_str().unwrap_or(&text("id"))),
            "lotwExportCertificate" => {
                let id = text("id");
                let data = self.native.lock().unwrap().export_p12(&id, &text("password"))?;
                let path = self.work_dir.join(format!("certificate-{}.p12", id.replace(|c: char| !c.is_ascii_alphanumeric(), "_")));
                qso_lotw::write_file_private(&path, &data).map_err(|e| format!("Couldn't save the backup ({e})"))?;
                Ok(format!("Saved the backup to {}", path.display()))
            }
            "lotwSaveLocation" => {
                let loc: LotwLocation = serde_json::from_value(v.get("location").cloned().unwrap_or_default()).map_err(|_| "Invalid station location")?;
                let replacing = v.get("replacing").and_then(|r| r.as_str()).filter(|r| !r.is_empty());
                self.native.lock().unwrap().save_location(replacing, &loc).map(|l| format!("Saved station location {}", l.name))
            }
            "lotwRemoveLocation" => {
                let name = v.as_str().map(str::to_string).unwrap_or_else(|| text("name"));
                self.native.lock().unwrap().remove_location(&name).map(|()| format!("Removed station location {name}"))
            }
            _ => Err("Unknown action".into()),
        };
        self.emit(Notes::default(), true);
        result
    }

    /// The editor's fields for a location (dependent lists filled in), for GET requests.
    pub fn location_form(&self, loc: &LotwLocation) -> serde_json::Value {
        self.native.lock().unwrap().location_form(loc)
    }

    /// DXCC entities for the location editor.
    pub fn entities(&self) -> serde_json::Value {
        self.native.lock().unwrap().entities()
    }

    // MARK: Queue

    pub fn add(&self, call: &str, record: &str) {
        self.add_at(call, record, None);
    }

    /// Queues a contact to sign with a particular station location (a field grid's).
    pub fn add_at(&self, call: &str, record: &str, location: Option<String>) {
        let mut notes = Notes::default();
        {
            let mut st = self.state.lock().unwrap();
            st.queue.push(Pending { call: call.into(), record: record.into(), since: qso_common::now(), location });
            st.queue_needs_save = true;
            st.retry_at = f64::NEG_INFINITY;
            self.persist_queue(&mut st, &mut notes);
        }
        self.emit(notes, true);
    }

    /// Sends what's waiting. Call it often: after a failure it waits 5 minutes (unless forced).
    pub fn pump(self: &Arc<Self>, location: &str, force: bool) {
        let mut notes = Notes::default();
        let batch: Vec<(usize, Pending)>;
        let route;
        {
            let mut st = self.state.lock().unwrap();
            if st.busy || (st.queue.is_empty() && st.queue_error.is_none()) || !(force || qso_common::now() >= st.retry_at) {
                return;
            }
            let recovering = st.queue_error.is_some();
            if !self.persist_queue(&mut st, &mut notes) || st.queue.is_empty() {
                let changed = !notes.reports.is_empty() || (recovering && st.queue_error.is_none());
                drop(st);
                self.emit(notes, changed);
                return;
            }
            route = match self.route(location) {
                Ok(Route::Tqsl(_)) if location.is_empty() => Err(NO_LOCATION),
                r => r,
            };
            let route_ok = match &route {
                Ok(r) => r.clone(),
                Err(p) => {
                    Self::fail(&mut st, p, &mut notes);
                    drop(st);
                    self.emit(notes, true);
                    return;
                }
            };
            // TQSL signs a batch with one location: contacts logged for another wait for the
            // built-in signer.
            batch = st
                .queue
                .iter()
                .cloned()
                .enumerate()
                .filter(|(_, p)| matches!(route_ok, Route::Builtin) || p.location.as_deref().is_none_or(|l| l == location))
                .collect();
            if batch.is_empty() {
                Self::fail(&mut st, "Contacts logged at a field grid need the built-in signer (Settings › LoTW)", &mut notes);
                drop(st);
                self.emit(notes, true);
                return;
            }
            st.busy = true;
        }
        self.emit(notes, true);
        let this = Arc::clone(self);
        let location = location.to_string();
        let route = route.unwrap_or(Route::Builtin);
        let spawned = std::thread::Builder::new().name("lotw".into()).spawn(move || match route {
            Route::Tqsl(tqsl) => {
                let records: Vec<String> = batch.iter().map(|(_, p)| p.record.clone()).collect();
                let (ok, message) = run_tqsl(&records, &tqsl, &location, &this.work_dir);
                let calls = batch.iter().map(|(_, p)| p.call.clone()).collect();
                if ok {
                    let done: Vec<usize> = batch.iter().map(|(i, _)| *i).collect();
                    this.finish(&done, Some((message, calls)), None, Vec::new());
                } else {
                    this.finish(&[], None, Some(message), Vec::new());
                }
            }
            Route::Builtin => this.sign_and_send(&batch, &location),
        });
        if spawned.is_err() {
            self.state.lock().unwrap().busy = false;
            self.emit(Notes::default(), true);
        }
    }

    /// The built-in signer's run (on the background thread): sign, send, then settle each
    /// queued contact.
    fn sign_and_send(&self, batch: &[(usize, Pending)], location: &str) {
        let items: Vec<Item> = batch
            .iter()
            .map(|(_, p)| Item { record: adif::parse(p.record.as_bytes()).into_iter().next().unwrap_or_default(), location: p.location.clone() })
            .collect();
        let snapshot = self.native.lock().unwrap().snapshot();
        let signed = snapshot.sign(&items, location, env!("CARGO_PKG_VERSION"));
        let mut done = Vec::new();
        let mut reports = Vec::new();
        let mut uploaded_calls = Vec::new();
        let mut failure = signed.first_waiting().map(str::to_string);
        for ((i, p), d) in batch.iter().zip(&signed.results) {
            match d {
                Disposition::Duplicate => done.push(*i),
                Disposition::Refused(why) => {
                    done.push(*i);
                    reports.push(format!("LoTW: didn't sign {} ({why})", p.call));
                }
                _ => {}
            }
        }
        let mut success = None;
        if let Some(file) = &signed.file {
            match snapshot.send(file, &self.work_dir) {
                Outcome::Accepted(_) => {
                    if let Err(e) = self.native.lock().unwrap().commit(&signed.entries) {
                        reports.push(format!("LoTW: couldn't record the upload ({e}). The log may send these QSOs again"));
                    }
                    for ((i, p), d) in batch.iter().zip(&signed.results) {
                        if *d == Disposition::Signed {
                            done.push(*i);
                            uploaded_calls.push(p.call.clone());
                        }
                    }
                    let n = uploaded_calls.len();
                    success = Some((format!("uploaded {n} QSO{}", plural(n)), uploaded_calls));
                }
                Outcome::Rejected(m) => failure = Some(format!("LoTW rejected the upload: {m}")),
                Outcome::Unexpected(m) | Outcome::Failed(m) => failure = Some(m),
            }
        } else if failure.is_none() && !done.is_empty() {
            let dupes = signed.count(|d| *d == Disposition::Duplicate);
            if dupes > 0 {
                let calls = batch.iter().zip(&signed.results).filter(|(_, d)| **d == Disposition::Duplicate).map(|((_, p), _)| p.call.clone()).collect();
                success = Some((if dupes == 1 { "already on LoTW".into() } else { format!("all {dupes} QSOs were already on LoTW") }, calls));
            }
        }
        self.finish(&done, success, failure, reports);
    }

    #[cfg(test)]
    fn finish_batch(&self, batch: &[Pending], ok: bool, message: &str) {
        if ok {
            let done: Vec<usize> = (0..batch.len()).collect();
            self.finish(&done, Some((message.to_string(), batch.iter().map(|p| p.call.clone()).collect())), None, Vec::new());
        } else {
            self.finish(&[], None, Some(message.to_string()), Vec::new());
        }
    }

    /// Settles a batch: `done` (indices into the queue as it was when the batch started; only
    /// additions can happen meanwhile) leave the queue.
    fn finish(&self, done: &[usize], success: Option<(String, Vec<String>)>, failure: Option<String>, reports: Vec<String>) {
        let mut notes = Notes::default();
        {
            let mut st = self.state.lock().unwrap();
            st.busy = false;
            let mut done = done.to_vec();
            done.sort_unstable();
            done.dedup();
            for i in done.iter().rev() {
                if *i < st.queue.len() {
                    st.queue.remove(*i);
                }
            }
            if let Some((message, calls)) = success {
                st.last_upload = Some(qso_common::now());
                st.last_failure.clear();
                st.last_result = message.clone();
                notes.reports.push(format!("LoTW: {message} ({})", calls.join(", ")));
            }
            notes.reports.extend(reports);
            if !done.is_empty() {
                st.queue_needs_save = true;
                self.persist_queue(&mut st, &mut notes);
            }
            if let Some(f) = failure {
                Self::fail(&mut st, &f, &mut notes);
            }
        }
        self.emit(notes, true);
    }

    /// Sends a whole log. TQSL skips every QSO it has already uploaded.
    pub fn upload_log(self: &Arc<Self>, log: &Path, location: &str) {
        let mut notes = Notes::default();
        let route;
        let records: Vec<String>;
        {
            let mut st = self.state.lock().unwrap();
            if st.busy {
                return;
            }
            route = match self.route(location) {
                Ok(Route::Tqsl(_)) if location.is_empty() => Err(NO_LOCATION),
                r => r,
            };
            if let Err(p) = route {
                Self::fail(&mut st, p, &mut notes);
                drop(st);
                self.emit(notes, true);
                return;
            }
            records = adif::records(log)
                .into_iter()
                .map(|r| {
                    let mut fields: Vec<(&str, String)> =
                        r.iter().filter(|(k, _)| !k.starts_with("app_")).map(|(k, v)| (k.as_str(), v.clone())).collect();
                    fields.sort_by(|a, b| a.0.cmp(b.0));
                    adif::record(&fields)
                })
                .collect();
            if records.is_empty() {
                notes.reports.push("LoTW: the log is empty".into());
                drop(st);
                self.emit(notes, false);
                return;
            }
            let through = if matches!(route, Ok(Route::Tqsl(_))) { "through TQSL" } else { "signed by QSO Studio" };
            notes.reports.push(format!("LoTW: sending the whole log ({} QSOs) {through}…", records.len()));
            st.busy = true;
        }
        self.emit(notes, true);
        let this = Arc::clone(self);
        let location = location.to_string();
        let route = route.unwrap_or(Route::Builtin);
        let spawned = std::thread::Builder::new().name("lotw".into()).spawn(move || {
            let (ok, message) = match route {
                Route::Tqsl(tqsl) => run_tqsl(&records, &tqsl, &location, &this.work_dir),
                Route::Builtin => this.sign_log(&records, &location),
            };
            {
                let mut st = this.state.lock().unwrap();
                st.busy = false;
                if ok {
                    st.last_upload = Some(qso_common::now());
                    st.last_result = message.clone();
                    st.last_failure.clear();
                }
            }
            this.emit(Notes { reports: vec![format!("LoTW: {message}")] }, true);
        });
        if spawned.is_err() {
            self.state.lock().unwrap().busy = false;
            self.emit(Notes::default(), true);
        }
    }

    /// The built-in signer's "Upload whole log": contacts already uploaded are skipped.
    fn sign_log(&self, records: &[String], location: &str) -> (bool, String) {
        let items: Vec<Item> = records
            .iter()
            .map(|r| Item { record: adif::parse(r.as_bytes()).into_iter().next().unwrap_or_default(), location: None })
            .collect();
        let snapshot = self.native.lock().unwrap().snapshot();
        let signed = snapshot.sign(&items, location, env!("CARGO_PKG_VERSION"));
        let n = signed.count(|d| *d == Disposition::Signed);
        let dupes = signed.count(|d| *d == Disposition::Duplicate);
        let refused = signed.count(|d| matches!(d, Disposition::Refused(_)));
        let waiting = signed.count(|d| matches!(d, Disposition::Waiting(_)));
        let mut notes = Vec::new();
        if dupes > 0 {
            notes.push(format!("{dupes} already on LoTW"));
        }
        if refused > 0 {
            notes.push(format!("{refused} not signed ({})", signed.first_refused().unwrap_or("")));
        }
        if waiting > 0 {
            notes.push(format!("{waiting} waiting ({})", signed.first_waiting().unwrap_or("")));
        }
        let extra = if notes.is_empty() { String::new() } else { format!("; {}", notes.join("; ")) };
        let Some(file) = &signed.file else {
            return (waiting == 0, format!("nothing new to upload{extra}"));
        };
        match snapshot.send(file, &self.work_dir) {
            Outcome::Accepted(_) => {
                let saved = self.native.lock().unwrap().commit(&signed.entries);
                let warn = if saved.is_err() { " (couldn't record the upload)" } else { "" };
                (true, format!("uploaded {n} QSO{}{extra}{warn}", plural(n)))
            }
            Outcome::Rejected(m) => (false, format!("LoTW rejected the upload: {m}")),
            Outcome::Unexpected(m) | Outcome::Failed(m) => (false, m),
        }
    }

    fn fail(st: &mut State, message: &str, notes: &mut Notes) {
        st.retry_at = qso_common::now() + 300.0;
        st.last_result = message.to_string();
        if message != st.last_failure {
            st.last_failure = message.to_string();
            let n = st.queue.len();
            notes.reports.push(format!("LoTW: {message}. {n} QSO{} waiting, retrying every 5 minutes", plural(n)));
        }
    }

    fn load(path: &Path) -> io::Result<Vec<Pending>> {
        match fs::read(path) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn persist_queue(&self, st: &mut State, notes: &mut Notes) -> bool {
        let result = (|| {
            if st.queue_needs_load {
                let mut saved = Self::load(&self.queue_path)
                    .map_err(|error| format!("couldn't read the LoTW queue ({error})"))?;
                saved.append(&mut st.queue);
                st.queue = saved;
                st.queue_needs_load = false;
            }
            if st.queue_needs_save {
                self.save(&st.queue).map_err(|error| format!("couldn't save the LoTW queue ({error})"))?;
                st.queue_needs_save = false;
            }
            Ok::<(), String>(())
        })();
        match result {
            Ok(()) => {
                if st.queue_error.take().is_some() {
                    st.retry_at = f64::NEG_INFINITY;
                }
                true
            }
            Err(mut message) => {
                if st.queue_needs_save && !st.queue.is_empty() {
                    message.push_str(". New uploads may be only in memory. Keep QSO Studio open until the queue is saved");
                }
                st.retry_at = qso_common::now() + 300.0;
                if st.queue_error.as_ref() != Some(&message) {
                    notes.reports.push(format!("LoTW: {message}. Queue storage will be retried in 5 minutes"));
                    st.queue_error = Some(message);
                }
                false
            }
        }
    }

    fn save(&self, queue: &[Pending]) -> io::Result<()> {
        if let Some(dir) = self.queue_path.parent() {
            fs::create_dir_all(dir)?;
        }
        let data = serde_json::to_vec(queue)?;
        // Replace only after a complete write. The caller can hold the station
        // lock, so keep the existing atomic rename without a blocking disk sync.
        let tmp = self.queue_path.with_extension("json.tmp");
        let result = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, &self.queue_path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Shown in Settings and sent to the web page on every refresh.
    pub fn status(&self) -> String {
        let st = self.state.lock().unwrap();
        if st.busy {
            return "Uploading…".into();
        }
        if !st.queue.is_empty() {
            let n = st.queue.len();
            let result = st.queue_error.as_ref().unwrap_or(&st.last_result);
            let extra = if result.is_empty() { String::new() } else { format!(" · {result}") };
            return format!("{n} QSO{} waiting{extra}", plural(n));
        }
        if let Some(error) = &st.queue_error {
            return error.clone();
        }
        if let Some(t) = st.last_upload {
            let extra = if st.last_result.is_empty() { String::new() } else { format!(", {}", st.last_result) };
            return format!("Up to date · last upload {}{extra}", util::local_hhmm(t));
        }
        "Up to date".into()
    }
}

/// A station location set up in TQSL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationLocation {
    pub name: String,
    pub call: String,
}

/// TQSL's station_data: `<StationData name="Home">…<CALL>K1ABC</CALL>…</StationData>`.
pub fn parse_station_data(text: &str) -> Vec<StationLocation> {
    let mut out = Vec::new();
    for block in text.split("<StationData ").skip(1) {
        let Some(n) = block.find("name=\"") else { continue };
        let rest = &block[n + 6..];
        let Some(e) = rest.find('"') else { continue };
        let name = rest[..e].to_string();
        let mut call = String::new();
        if let (Some(c), Some(ce)) = (block.find("<CALL>"), block.find("</CALL>")) {
            if c + 6 <= ce {
                call = block[c + 6..ce].to_string();
            }
        }
        out.push(StationLocation { name, call });
    }
    out
}

fn is_executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && runnable(&m))
}

#[cfg(unix)]
fn runnable(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn runnable(_: &std::fs::Metadata) -> bool {
    true
}

/// TQSL's exit status, as a result for the queue: (uploaded, message).
pub fn tqsl_result(code: Option<i32>, killed: bool, n: usize, detail: &str) -> (bool, String) {
    // Killed (by us, or by a signal): its status must not read as TQSL's own (9 is "uploaded")
    // and drop the queue.
    if killed || code.is_none() {
        return (false, "TQSL was stopped before it finished (it took too long, or was quit)".into());
    }
    match code.unwrap_or(-1) {
        0 => (true, format!("uploaded {n} QSO{}", plural(n))),
        8 => (true, if n == 1 { "already on LoTW".into() } else { format!("all {n} QSOs were already on LoTW") }),
        9 => (true, "uploaded the new QSOs (the rest were already on LoTW)".into()),
        11 => (false, "couldn't reach LoTW".into()),
        2 => (false, format!("LoTW rejected the upload: {detail}")),
        c => (false, format!("TQSL error {c}: {detail}")),
    }
}

/// The last line of TQSL's output that says something (not its "Final Status" line).
pub fn tqsl_detail(output: &str) -> String {
    output
        .split(['\n', '\r'])
        .rfind(|l| !l.starts_with("Final Status") && !l.trim().is_empty())
        .unwrap_or("")
        .to_string()
}

// MARK: Running TQSL

fn run_tqsl(records: &[String], tqsl: &Path, location: &str, work_dir: &Path) -> (bool, String) {
    let _ = std::fs::create_dir_all(work_dir);
    let stamp = qso_common::now() as i64;
    let file = work_dir.join(format!("upload-{stamp}.adi"));
    let out_file = work_dir.join(format!("upload-{stamp}.log"));
    let body = String::from("QSO Studio LoTW upload\n<adif_ver:5>3.1.7 <programid:10>QSO Studio <eoh>\n") + &records.concat();
    let result = (|| -> std::io::Result<(bool, String)> {
        std::fs::write(&file, body)?;
        let out = std::fs::File::create(&out_file)?;
        let mut cmd = Command::new(tqsl);
        // -x exit when done, -d no date-range prompt, -q quiet, -a compliant: sign the QSOs
        // that match the station location and skip ones already uploaded, -u upload.
        cmd.args(["-x", "-d", "-q", "-a", "compliant", "-l", location, "-u"])
            .arg(&file)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn()?;
        // A stuck TQSL (a dialog waiting for someone) is stopped, and killed if that's ignored,
        // so `busy` can't stay set for good.
        let start = Instant::now();
        let mut killed = false;
        let mut asked_to_stop: Option<Instant> = None;
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break s;
            }
            if start.elapsed() > Duration::from_secs(180) {
                killed = true;
                match asked_to_stop {
                    None => {
                        asked_to_stop = Some(Instant::now());
                        if !terminate(&child) {
                            let _ = child.kill();
                        }
                    }
                    Some(t) if t.elapsed() > Duration::from_secs(10) => {
                        let _ = child.kill();
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let text = String::from_utf8_lossy(&std::fs::read(&out_file).unwrap_or_default()).into_owned();
        let (ok, message) = tqsl_result(status.code(), killed, records.len(), &tqsl_detail(&text));
        if ok {
            let _ = std::fs::remove_file(&file);
        }
        Ok((ok, message))
    })();
    let _ = std::fs::remove_file(&out_file);
    let outcome = result.unwrap_or_else(|e| (false, format!("couldn't run TQSL ({e})")));
    // Keep the folder tidy: failed upload files older than a week go.
    if let Ok(items) = std::fs::read_dir(work_dir) {
        let week_ago = SystemTime::now() - Duration::from_secs(7 * 86_400);
        for item in items.flatten() {
            let modified = item.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::now());
            if modified < week_ago {
                let _ = std::fs::remove_file(item.path());
            }
        }
    }
    outcome
}

/// Asks TQSL to quit (SIGTERM). Windows has no such request: false, and it's killed.
fn terminate(child: &std::process::Child) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = child;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qso-data-lotw-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn queue_persists() {
        let dir = temp("queue");
        let l = Arc::new(LoTW::new(&dir));
        assert_eq!(l.status(), "Up to date");
        l.add("K1ABC", "<call:5>K1ABC <eor>\n");
        l.add("W9XYZ", "<call:5>W9XYZ <eor>\n");
        assert_eq!(l.status(), "2 QSOs waiting");
        assert!(l.version() >= 2);
        let again = LoTW::new(&dir);
        let q = again.queue();
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].call, "K1ABC");
        assert!((q[0].since - qso_common::now()).abs() < 60.0);
        // Stored as seconds since 2001.
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("lotw_queue.json")).unwrap()).unwrap();
        let since = raw[0]["since"].as_f64().unwrap();
        assert!((since - (qso_common::now() - 978_307_200.0)).abs() < 60.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_queues_already_on_disk() {
        let q: Vec<Pending> =
            serde_json::from_str(r#"[{"call":"K1ABC","record":"<call:5>K1ABC <eor>\n","since":786000000.5}]"#).unwrap();
        assert_eq!(q[0].since, 786_000_000.5 + 978_307_200.0);
    }

    #[test]
    fn corrupt_queue_is_preserved_until_it_can_be_reloaded() {
        let dir = temp("corrupt-queue");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lotw_queue.json");
        let damaged = br#"[{"call":"K1ABC""#;
        fs::write(&path, damaged).unwrap();
        let l = Arc::new(LoTW::new(&dir));
        assert!(l.status().contains("couldn't read the LoTW queue"));
        assert!(l.storage_failed());
        assert_eq!(l.queued(), 0);
        l.add("W9XYZ", "<call:5>W9XYZ <eor>\n");
        assert_eq!(fs::read(&path).unwrap(), damaged);
        assert_eq!(l.queued(), 1);
        assert!(l.status().contains("couldn't read the LoTW queue"));
        assert!(l.status().contains("only in memory"));

        fs::write(&path, br#"[{"call":"K1ABC","record":"<call:5>K1ABC <eor>\n","since":786000000.5}]"#).unwrap();
        l.pump("", true);
        let queue = LoTW::new(&dir).queue();
        assert_eq!(queue.iter().map(|q| q.call.as_str()).collect::<Vec<_>>(), ["K1ABC", "W9XYZ"]);
        assert_eq!(queue[0].since, 786_000_000.5 + 978_307_200.0);
        assert!(!l.status().contains("couldn't read the LoTW queue"));
        assert!(!l.storage_failed());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_enqueue_write_preserves_previous_queue_and_retries() {
        let dir = temp("failed-enqueue");
        let l = Arc::new(LoTW::new(&dir));
        l.add("K1ABC", "<call:5>K1ABC <eor>\n");
        let tmp = l.queue_path.with_extension("json.tmp");
        fs::create_dir(&tmp).unwrap();
        l.add("W9XYZ", "<call:5>W9XYZ <eor>\n");
        assert_eq!(l.queued(), 2);
        assert!(l.status().contains("couldn't save the LoTW queue"));
        assert_eq!(LoTW::new(&dir).queued(), 1);
        fs::remove_dir(&tmp).unwrap();
        l.pump("", true);
        assert_eq!(LoTW::new(&dir).queued(), 2);
        assert!(!l.status().contains("couldn't save the LoTW queue"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_dequeue_write_retries_even_with_empty_queue() {
        let dir = temp("failed-dequeue");
        let l = Arc::new(LoTW::new(&dir));
        l.add("K1ABC", "<call:5>K1ABC <eor>\n");
        let batch = l.queue();
        l.finish_batch(&batch, false, "couldn't reach LoTW");
        assert_eq!(LoTW::new(&dir).queue(), batch);
        assert_eq!(l.queue(), batch);

        let tmp = l.queue_path.with_extension("json.tmp");
        fs::create_dir(&tmp).unwrap();
        l.finish_batch(&batch, true, "uploaded 1 QSO");
        assert_eq!(l.queued(), 0);
        assert_eq!(LoTW::new(&dir).queued(), 1);
        assert!(l.storage_failed());
        assert!(l.status().contains("couldn't save the LoTW queue"));
        fs::remove_dir(&tmp).unwrap();
        l.pump("", false);
        assert_eq!(LoTW::new(&dir).queued(), 1);
        l.state.lock().unwrap().retry_at = f64::NEG_INFINITY;
        l.pump("", false);
        assert_eq!(LoTW::new(&dir).queued(), 0);
        assert!(!l.storage_failed());
        assert!(l.status().starts_with("Up to date"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn completed_batch_preserves_identical_entry_added_during_upload() {
        let dir = temp("identical-entry");
        let l = LoTW::new(&dir);
        l.add("K1ABC", "<call:5>K1ABC <eor>\n");
        let batch = l.queue();
        l.state.lock().unwrap().queue.push(batch[0].clone());
        l.finish_batch(&batch, true, "uploaded 1 QSO");
        assert_eq!(l.queue(), batch);
        assert_eq!(LoTW::new(&dir).queue(), batch);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_location_fails_and_waits() {
        let dir = temp("fail");
        let l = Arc::new(LoTW::new(&dir));
        let reports = Arc::new(Mutex::new(Vec::<String>::new()));
        let r2 = Arc::clone(&reports);
        l.set_report(Arc::new(move |m| r2.lock().unwrap().push(m)));
        l.add("K1ABC", "<call:5>K1ABC <eor>\n");
        l.pump("", false);
        let msg = reports.lock().unwrap()[0].clone();
        // TQSL isn't installed here, or no location is set: either way it says so and waits.
        assert!(msg == format!("LoTW: {NOT_INSTALLED}. 1 QSO waiting, retrying every 5 minutes")
            || msg == format!("LoTW: {NO_LOCATION}. 1 QSO waiting, retrying every 5 minutes"), "{msg}");
        assert!(l.status().starts_with("1 QSO waiting · "));
        l.pump("", false); // waits 5 minutes: nothing new
        l.pump("", true); // forced: the same failure isn't reported twice
        assert_eq!(reports.lock().unwrap().len(), 1);
        assert!(!l.busy());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exit_codes_and_output() {
        assert_eq!(tqsl_result(Some(0), false, 1, ""), (true, "uploaded 1 QSO".into()));
        assert_eq!(tqsl_result(Some(8), false, 3, ""), (true, "all 3 QSOs were already on LoTW".into()));
        assert_eq!(tqsl_result(Some(8), false, 1, ""), (true, "already on LoTW".into()));
        assert!(tqsl_result(Some(9), false, 2, "").0);
        assert!(!tqsl_result(Some(9), true, 2, "").0); // killed: not "uploaded"
        assert!(!tqsl_result(None, false, 2, "").0);
        assert_eq!(tqsl_result(Some(11), false, 1, ""), (false, "couldn't reach LoTW".into()));
        assert_eq!(tqsl_result(Some(2), false, 1, "bad cert"), (false, "LoTW rejected the upload: bad cert".into()));
        assert_eq!(tqsl_result(Some(4), false, 1, "x"), (false, "TQSL error 4: x".into()));
        assert_eq!(tqsl_detail("Signing...\nNo QSOs to upload\n\nFinal Status: Success(0)\n"), "No QSOs to upload");
    }

    #[test]
    fn station_data() {
        let text = r#"<StationDataFile>
<StationData name="Home">
  <CALL>K1ABC</CALL>
  <GRIDSQUARE>FN42</GRIDSQUARE>
</StationData>
<StationData name="Portable">
</StationData>
</StationDataFile>"#;
        assert_eq!(
            parse_station_data(text),
            vec![
                StationLocation { name: "Home".into(), call: "K1ABC".into() },
                StationLocation { name: "Portable".into(), call: String::new() }
            ]
        );
    }

    struct Lotw {
        answer: qso_lotw::upload::Sent,
        posts: Mutex<Vec<Vec<u8>>>,
    }

    impl qso_lotw::upload::Transport for Lotw {
        fn post(&self, url: &str, _: &str, body: &[u8]) -> qso_lotw::upload::Sent {
            assert_eq!(url, "https://lotw.arrl.org/lotw/upload");
            self.posts.lock().unwrap().push(body.to_vec());
            self.answer.clone()
        }
    }

    fn accepted() -> qso_lotw::upload::Sent {
        qso_lotw::upload::Sent::Response(200, "<!-- .UPL. accepted --><!-- .UPLMESSAGE. File queued -->".into())
    }

    type Harness = (Arc<LoTW>, Arc<Lotw>, Arc<Mutex<Vec<String>>>, PathBuf);

    /// A LoTW with the fictional K1ABC's certificates and locations, a fake network, and the
    /// activity log collected.
    fn builtin(name: &str, answer: qso_lotw::upload::Sent, unlock: bool) -> Harness {
        let dir = temp(name);
        let l = Arc::new(LoTW::new(&dir));
        l.set_signer("builtin");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../lotw/tests/fixtures/tqsl-store");
        let tqsl = qso_lotw::tqsl_store::TqslStore::read(&fixtures).unwrap();
        l.native.lock().unwrap().import_tqsl(&tqsl).unwrap();
        if unlock {
            l.perform("lotwUnlock", Some(r#"{"id":"K1ABC","password":"test-pass"}"#)).unwrap();
        }
        let net = Arc::new(Lotw { answer, posts: Mutex::new(Vec::new()) });
        l.set_transport(net.clone());
        let reports = Arc::new(Mutex::new(Vec::<String>::new()));
        let r2 = Arc::clone(&reports);
        l.set_report(Arc::new(move |m| r2.lock().unwrap().push(m)));
        (l, net, reports, dir)
    }

    fn ft8(call: &str, grid: &str) -> String {
        adif::record(&[
            ("call", call.into()),
            ("mode", "FT8".into()),
            ("qso_date", "20261214".into()),
            ("time_on", "224944".into()),
            ("band", "20m".into()),
            ("freq", "14.076740".into()),
            ("station_callsign", "K1ABC".into()),
            ("my_gridsquare", grid.into()),
        ])
    }

    fn settle(l: &LoTW) {
        let start = Instant::now();
        while l.busy() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn builtin_signer_uploads_and_settles_each_contact() {
        let (l, net, reports, dir) = builtin("builtin", accepted(), true);
        assert_eq!(l.route("Home"), Ok(Route::Builtin));
        l.add("W9XYZ", &ft8("W9XYZ", "FN31"));
        l.add("Q1XYZ", &ft8("Q1XYZ", "FN31"));
        l.add_at("N0CALL", &ft8("N0CALL", "FN42"), Some("Portable".into()));
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 0);
        let posts = net.posts.lock().unwrap().clone();
        assert_eq!(posts.len(), 1);
        let body = String::from_utf8_lossy(&posts[0]);
        assert!(body.contains("name=\"upfile\"; filename=\"<TQSLUpl ") && body.contains(".tq8\""));
        let log = reports.lock().unwrap().clone();
        assert!(log.contains(&"LoTW: didn't sign Q1XYZ (Invalid amateur CALL (Q1XYZ))".to_string()), "{log:?}");
        assert!(log.contains(&"LoTW: uploaded 2 QSOs (W9XYZ, N0CALL)".to_string()), "{log:?}");
        // The upload record makes the same contact a duplicate: nothing is sent.
        l.add("W9XYZ", &ft8("W9XYZ", "FN31"));
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 0);
        assert_eq!(net.posts.lock().unwrap().len(), 1);
        assert!(reports.lock().unwrap().last().unwrap().starts_with("LoTW: already on LoTW (W9XYZ)"));
        // The accepted file isn't kept.
        assert_eq!(fs::read_dir(dir.join("LoTW")).map(|d| d.count()).unwrap_or(0), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn builtin_signer_keeps_contacts_it_cannot_send() {
        let (l, net, reports, dir) = builtin("builtin-down", qso_lotw::upload::Sent::Failed("timed out".into()), true);
        l.add("W9XYZ", &ft8("W9XYZ", "FN31"));
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 1);
        assert_eq!(LoTW::new(&dir).queued(), 1);
        assert_eq!(net.posts.lock().unwrap().len(), 1);
        assert_eq!(reports.lock().unwrap().last().unwrap(), "LoTW: couldn't reach LoTW (timed out). 1 QSO waiting, retrying every 5 minutes");
        // The next attempt signs again: the unsent file isn't kept.
        assert_eq!(fs::read_dir(dir.join("LoTW")).map(|d| d.count()).unwrap_or(0), 0);
        // Not retried before 5 minutes unless forced.
        l.pump("Home", false);
        settle(&l);
        assert_eq!(net.posts.lock().unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn builtin_signer_waits_for_the_password() {
        let (l, net, reports, dir) = builtin("builtin-locked", accepted(), false);
        l.add("W9XYZ", &ft8("W9XYZ", "FN31"));
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 1);
        assert!(net.posts.lock().unwrap().is_empty());
        assert_eq!(
            reports.lock().unwrap().last().unwrap(),
            "LoTW: Enter the password for K1ABC's LoTW certificate in Settings › LoTW. 1 QSO waiting, retrying every 5 minutes"
        );
        assert_eq!(l.perform("lotwUnlock", Some(r#"{"id":"K1ABC","password":"nope"}"#)).unwrap_err(), "Wrong password for the private key");
        l.perform("lotwUnlock", Some(r#"{"id":"K1ABC","password":"test-pass"}"#)).unwrap();
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn builtin_signer_refuses_a_contact_at_another_location() {
        let (l, net, reports, dir) = builtin("builtin-qth", accepted(), true);
        // Logged at FN42 but the chosen location is at FN31: not signed at the wrong place.
        l.add("W9XYZ", &ft8("W9XYZ", "FN42"));
        l.pump("Home", true);
        settle(&l);
        assert_eq!(l.queued(), 0);
        assert!(net.posts.lock().unwrap().is_empty());
        assert!(reports.lock().unwrap().iter().any(|m| m.starts_with("LoTW: didn't sign W9XYZ (W9XYZ doesn't match station location Home: logged at grid FN42")));
        assert_eq!(l.field_location("K1ABC", "FN42"), Some("Portable".into()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_signer_prefers_a_certificate() {
        let dir = temp("auto");
        let l = LoTW::new(&dir);
        assert_eq!(l.signer(), "auto");
        assert_eq!(l.route(""), Err(NO_LOCATION));
        assert_eq!(l.route("Home"), Err(NO_SIGNER));
        l.set_signer("tqsl");
        assert_eq!(l.route("Home"), Err(NOT_INSTALLED));
        l.set_signer("nonsense");
        assert_eq!(l.signer(), "auto");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../lotw/tests/fixtures/tqsl-store");
        l.native.lock().unwrap().import_tqsl(&qso_lotw::tqsl_store::TqslStore::read(&fixtures).unwrap()).unwrap();
        assert_eq!(l.route("Home"), Ok(Route::Builtin));
        let _ = fs::remove_dir_all(dir);
    }

}

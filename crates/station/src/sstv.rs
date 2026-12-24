//! SSTV monitor: listens on an SSTV calling frequency and decodes the pictures sent there.
//!
//! Like WSPR it takes the receiver. It holds the radio's receive-only lease, so nothing can
//! transmit or move the dial, and QSO controls are paused. The radio stays in its data USB
//! mode: a lower-sideband frequency is heard on a USB dial 3.5 kHz below it, and the decoder
//! takes the mirrored audio. A worker thread reads the audio and decodes it without the
//! station lock. It saves each picture as a PNG in the data folder's `sstv` folder and keeps
//! a preview of the one arriving. Stopping returns the radio to the dial it was on.

use crate::core::Inner;
use crate::files::simulate;
use crate::web::ActionResult;
use qso_audio::RxState;
use qso_radio::{Radio, ReceiveReading};
use qso_sstv::{Decoder, Event, Mode, Picture, MIRROR_HZ, RATE};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Pictures kept in the folder; the oldest beyond this are deleted.
const KEEP: usize = 500;
/// Pictures listed on the page.
const LIST: usize = 120;
/// How often the preview of a picture arriving is redrawn.
const PREVIEW_EVERY: Duration = Duration::from_millis(1000);
/// How long the radio may take to reach the dial over CAT.
const MOVE_LIMIT: Duration = Duration::from_secs(12);
/// How long the operator has to set the dial by hand when CAT can't.
const MANUAL_LIMIT: Duration = Duration::from_secs(90);
/// How long to keep trying to listen again after sending.
const RESUME_LIMIT: Duration = Duration::from_secs(10);
/// How long the dial may read wrong before listening stops.
const DIAL_GRACE: Duration = Duration::from_secs(3);

pub(crate) struct Preset {
    pub(crate) id: &'static str,
    pub(crate) band: &'static str,
    pub(crate) hz: u64,
    pub(crate) lsb: bool,
    note: &'static str,
}

/// Where SSTV is heard: lower sideband below 10 MHz, upper above.
const PRESETS: &[Preset] = &[
    Preset { id: "80m", band: "80m", hz: 3_845_000, lsb: true, note: "Americas" },
    Preset { id: "80m-eu", band: "80m", hz: 3_735_000, lsb: true, note: "Europe" },
    Preset { id: "40m", band: "40m", hz: 7_171_000, lsb: true, note: "Americas" },
    Preset { id: "40m-eu", band: "40m", hz: 7_165_000, lsb: true, note: "Europe" },
    Preset { id: "20m", band: "20m", hz: 14_230_000, lsb: false, note: "Calling frequency" },
    Preset { id: "20m-alt", band: "20m", hz: 14_233_000, lsb: false, note: "" },
    Preset { id: "15m", band: "15m", hz: 21_340_000, lsb: false, note: "" },
    Preset { id: "10m", band: "10m", hz: 28_680_000, lsb: false, note: "" },
];

impl Preset {
    pub(crate) fn find(id: &str) -> Option<&'static Preset> {
        PRESETS.iter().find(|p| p.id == id)
    }

    /// The radio's (USB) dial.
    pub(crate) fn dial(&self) -> u64 {
        if self.lsb {
            self.hz - MIRROR_HZ as u64
        } else {
            self.hz
        }
    }

    pub(crate) fn sideband(&self) -> &'static str {
        if self.lsb {
            "LSB"
        } else {
            "USB"
        }
    }

    pub(crate) fn label(&self) -> String {
        format!("{} · {:.3} MHz {}", self.band, self.hz as f64 / 1e6, self.sideband())
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id, "band": self.band, "hz": self.hz, "sideband": self.sideband(),
            "dialHz": self.dial(), "label": self.label(), "note": self.note,
        })
    }
}

/// A picture saved in the folder.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Saved {
    name: String,
    utc: i64,
    hz: u64,
    mode: Mode,
    complete: bool,
    /// A picture QSO Studio sent, kept as a record.
    sent: bool,
}

impl Saved {
    fn file_name(utc: i64, hz: u64, mode: Mode, complete: bool, sent: bool) -> String {
        let stamp = chrono::DateTime::from_timestamp(utc, 0).unwrap_or_default().format("%Y%m%d-%H%M%SZ");
        let tag = if sent { "_sent" } else if complete { "" } else { "_partial" };
        format!("{stamp}_{hz}_{}{tag}.png", mode.slug())
    }

    /// Only names QSO Studio writes: anything else in the folder is left alone.
    fn parse(name: &str) -> Option<Saved> {
        let stem = name.strip_suffix(".png")?;
        let mut parts = stem.split('_');
        let stamp = parts.next()?;
        let hz = parts.next()?.parse::<u64>().ok().filter(|hz| (1_000_000..=500_000_000).contains(hz))?;
        let mode = Mode::from_slug(parts.next()?)?;
        let (complete, sent) = match parts.next() {
            None => (true, false),
            Some("partial") => (false, false),
            Some("sent") => (true, true),
            Some(_) => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        let utc = chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%SZ").ok()?.and_utc().timestamp();
        let saved = Saved { name: name.to_owned(), utc, hz, mode, complete, sent };
        (Saved::file_name(utc, hz, mode, complete, sent) == name).then_some(saved)
    }

    fn json(&self) -> Value {
        let band = band_name(self.hz);
        json!({
            "name": self.name, "utc": self.utc, "hz": self.hz, "band": band,
            "sideband": if self.hz < 10_000_000 { "LSB" } else { "USB" },
            "mode": self.mode.name(), "width": self.mode.width(), "height": self.mode.height(),
            "complete": self.complete, "sent": self.sent,
        })
    }
}

/// The picture arriving.
struct Arriving {
    mode: Mode,
    since: f64,
    rows: usize,
    png: Option<Arc<Vec<u8>>>,
    /// Bumped with each new preview, so the page fetches it again.
    preview: u64,
    /// Recognised partway through by its line rhythm (its VIS code missed): drawn from the first
    /// line heard, so how far it has to go isn't known.
    joined: bool,
}

/// What the worker shares with the station and the web server.
pub(crate) struct Monitor {
    dir: PathBuf,
    loaded: bool,
    /// Newest first.
    pictures: Vec<Saved>,
    arriving: Option<Arriving>,
    /// Pictures received since listening started.
    heard: usize,
    previews: u64,
    pub(crate) version: u64,
    error: Option<String>,
}

impl Monitor {
    pub(crate) fn new(data: &Path) -> Arc<Mutex<Monitor>> {
        Arc::new(Mutex::new(Monitor {
            dir: data.join("sstv"),
            loaded: false,
            pictures: Vec::new(),
            arriving: None,
            heard: 0,
            previews: 0,
            version: 0,
            error: None,
        }))
    }

    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let mut pictures: Vec<Saved> = std::fs::read_dir(&self.dir)
            .map(|entries| {
                entries.flatten().filter_map(|e| e.file_name().to_str().and_then(Saved::parse)).collect()
            })
            .unwrap_or_default();
        pictures.sort_by(|a, b| b.utc.cmp(&a.utc).then_with(|| b.name.cmp(&a.name)));
        self.pictures = pictures;
        self.prune();
    }

    fn prune(&mut self) {
        while self.pictures.len() > KEEP {
            if let Some(old) = self.pictures.pop() {
                let _ = std::fs::remove_file(self.dir.join(&old.name));
            }
        }
    }

    fn changed(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// Notes the outcome of writing a picture's file, which is done without the lock held.
    fn stored(&mut self, name: String, written: std::io::Result<()>, heard: bool) {
        match written {
            Ok(()) => {
                if let Some(saved) = Saved::parse(&name) {
                    self.pictures.retain(|p| p.name != name);
                    self.pictures.insert(0, saved);
                }
                self.prune();
                self.heard += heard as usize;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Couldn't save the picture: {e}")),
        }
        self.changed();
    }

    fn delete(&mut self, name: &str) -> Result<(), &'static str> {
        self.load();
        let Some(i) = self.pictures.iter().position(|p| p.name == name) else {
            return Err("That picture isn't in the SSTV folder.");
        };
        match std::fs::remove_file(self.dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Couldn't delete the picture."),
        }
        self.pictures.remove(i);
        self.changed();
        Ok(())
    }
}

/// Saves a picture's PNG in the folder. The file is written with the monitor unlocked, so a slow
/// disk never holds up the station.
fn store(monitor: &Mutex<Monitor>, name: String, png: &[u8], heard: bool) {
    let dir = {
        let mut m = lock(monitor);
        m.load();
        m.dir.clone()
    };
    let written = std::fs::create_dir_all(&dir).and_then(|()| write_new(&dir.join(&name), png));
    lock(monitor).stored(name, written, heard);
}

fn save(monitor: &Mutex<Monitor>, picture: &Picture, png: &[u8], utc: i64, hz: u64) {
    store(monitor, Saved::file_name(utc, hz, picture.mode, picture.complete, false), png, true);
}

/// Keeps a record of a picture sent, encoded and written in the background.
pub(crate) fn save_sent(monitor: &Arc<Mutex<Monitor>>, mode: Mode, rgb: Arc<Vec<u8>>, utc: i64, hz: u64) {
    let monitor = Arc::clone(monitor);
    let job = move || {
        let picture = Picture { mode, width: mode.width(), height: mode.height(), rgb: rgb.to_vec(), rows: mode.height(), complete: true, offset_hz: 0.0, slant_ppm: 0.0 };
        store(&monitor, Saved::file_name(utc, hz, mode, true, true), &picture.png(), false);
    };
    let _ = std::thread::Builder::new().name("sstv-save".into()).spawn(job);
}

fn band_name(hz: u64) -> Option<String> {
    Some(qso_common::Bands::name(hz)).filter(|name| !name.ends_with(" MHz"))
}

/// Writes the whole file or nothing under its name.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("png.part");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub(crate) fn lock(m: &Mutex<Monitor>) -> MutexGuard<'_, Monitor> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for the radio to report the dial after a CAT move.
    Moving,
    /// CAT can't move it: waiting for the operator to set the dial.
    TuneByHand,
    Listening,
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub(crate) struct Session {
    preset: &'static Preset,
    /// The dial before listening started, to return to.
    from_hz: u64,
    generation: u64,
    phase: Phase,
    since: Instant,
    started: f64,
    off_dial: Option<Instant>,
    worker: Option<Worker>,
}

impl Session {
    fn stop_worker(&mut self) {
        if let Some(w) = self.worker.take() {
            w.stop.store(true, Ordering::SeqCst);
            // Waited for (it checks every 100 ms), so a stale worker can't touch the monitor
            // once the next session has started.
            let _ = w.handle.join();
        }
    }
}

/// Listening again after a picture was sent, once the radio reports its dial.
#[derive(Clone, Copy)]
pub(crate) struct Resume {
    /// Where to listen: another one may be chosen meanwhile.
    pub(crate) preset: &'static Preset,
    /// The dial the picture was sent on, where the radio still is.
    pub(crate) sent_on: u64,
    /// The dial before listening started, to return to.
    pub(crate) from_hz: u64,
    pub(crate) until: Instant,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl Inner {
    /// A session of its own (WSPR, SSTV or JS8) has the radio: QSO controls are paused.
    pub(crate) fn rx_locked(&self) -> bool {
        self.wspr_locked() || self.sstv_active() || self.js8.is_some()
    }

    /// Listening, sending, or about to listen again after sending.
    pub(crate) fn sstv_active(&self) -> bool {
        self.sstv.is_some() || self.sstv_sending() || self.sstv_resume.is_some()
    }

    pub(crate) fn sstv_blocks(&self, action: &str, value: Option<&str>) -> bool {
        self.sstv_active()
            && !matches!(
                action,
                "halt" | "stop" | "disconnect" | "dismissNotice" | "dismissSwr" | "sstvStart" | "sstvStop" | "sstvDelete"
                    | "sstvReveal" | "sstvSend"
            )
            && !(action == "set" && value == Some("privacyMode=1"))
    }

    pub(crate) fn sstv_block_reason(&self) -> &'static str {
        if self.sstv_sending() {
            "Stop sending the SSTV picture before changing station controls."
        } else {
            "Stop the SSTV monitor before changing station controls."
        }
    }

    /// Why SSTV can't start now, or the dial reading it would start from.
    fn sstv_issue(&self) -> Result<ReceiveReading, &'static str> {
        if self.shutting_down {
            return Err("QSO Studio is shutting down.");
        }
        if self.s.privacy_mode {
            return Err("Turn off Privacy mode before monitoring SSTV.");
        }
        if self.wspr_locked() || self.beacon.is_some() || self.scout.locked() || self.js8.is_some() {
            return Err("Stop WSPR, JS8 or Band Scout before monitoring SSTV.");
        }
        if !self.radio_connected() {
            return Err("Connect the radio before monitoring SSTV.");
        }
        if self.receiver_busy() {
            return Err("Stop operating and let any transmission or tuning finish first.");
        }
        if !simulate() && (!matches!(self.rx.state(), RxState::Running(_)) || self.rx.status().all_zero) {
            return Err("Start receiving radio audio (Settings › Audio) before monitoring SSTV.");
        }
        if !simulate() && Radio::wsjtx_running() {
            return Err("Close WSJT-X first: both would control the radio.");
        }
        self.radio.receive_reading().ok_or("Wait for the radio to report its dial, then try again.")
    }

    pub(crate) fn sstv_start(&mut self, value: Option<&str>) -> ActionResult {
        let Some(preset) = value.and_then(Preset::find) else {
            return ActionResult::fail("Choose an SSTV frequency.");
        };
        // About to listen again after sending: on the new frequency instead.
        if let Some(resume) = self.sstv_resume.as_mut() {
            resume.preset = preset;
            self.sstv_version = self.sstv_version.wrapping_add(1);
            return ActionResult::ok();
        }
        // Already listening: move to the new frequency under the same lease. The dial is set even
        // if it reads right: that also selects data USB, and follows a move still on its way.
        if let Some(session) = self.sstv.as_mut() {
            if std::ptr::eq(session.preset, preset) {
                return ActionResult::ok();
            }
            session.stop_worker();
            let generation = session.generation;
            session.preset = preset;
            session.since = Instant::now();
            session.off_dial = None;
            session.phase = if self.radio.scout_set_dial(generation, preset.dial()) || self.radio.dial_hz() == preset.dial() {
                Phase::Moving
            } else {
                Phase::TuneByHand
            };
            lock(&self.sstv_monitor).arriving = None;
            self.sstv_version = self.sstv_version.wrapping_add(1);
            self.log(format!("SSTV monitor: moving to {}.", preset.label()));
            return ActionResult::ok();
        }
        let read = match self.sstv_issue() {
            Ok(read) => read,
            Err(reason) => return ActionResult::fail(reason),
        };
        if !self.radio.begin_receive_only() {
            return ActionResult::fail("Wait for the radio to finish what it's doing, then try again.");
        }
        // A reading taken before the lease must still be the current one.
        if !self.radio.receive_reading().is_some_and(|now| now.hz == read.hz && now.generation == read.generation) {
            self.radio.end_receive_only();
            return ActionResult::fail("Wait for the radio to report its dial, then try again.");
        }
        let phase = if self.radio.scout_set_dial(read.generation, preset.dial()) || read.hz == preset.dial() {
            Phase::Moving
        } else {
            Phase::TuneByHand
        };
        {
            let mut m = lock(&self.sstv_monitor);
            m.load();
            m.heard = 0;
            m.arriving = None;
            m.error = None;
            m.changed();
        }
        self.sstv = Some(Session {
            preset,
            from_hz: read.hz,
            generation: read.generation,
            phase,
            since: Instant::now(),
            started: qso_common::now(),
            off_dial: None,
            worker: None,
        });
        self.sstv_version = self.sstv_version.wrapping_add(1);
        self.reset_listening();
        self.log(match phase {
            Phase::TuneByHand => format!("SSTV monitor: set the radio to {:.3} MHz USB to listen on {}.", preset.dial() as f64 / 1e6, preset.label()),
            _ => format!("SSTV monitor: tuning to {}. Transmit controls locked.", preset.label()),
        });
        ActionResult::ok()
    }

    /// Stops listening and sending.
    pub(crate) fn sstv_stop(&mut self) {
        self.sstv_send_cancel("SSTV transmission stopped.");
        self.sstv_finish("SSTV monitor stopped.");
    }

    pub(crate) fn sstv_finish(&mut self, reason: &str) {
        let moving = self.sstv.as_ref().is_some_and(|s| s.phase == Phase::Moving);
        let (dial, from_hz) = match self.sstv_resume.take() {
            // Stopped before it listened again after sending.
            Some(resume) => {
                self.sstv_version = self.sstv_version.wrapping_add(1);
                (resume.sent_on, resume.from_hz)
            }
            None => match self.sstv_release() {
                Some((preset, from_hz)) => (preset.dial(), from_hz),
                None => return,
            },
        };
        self.return_dial(dial, from_hz, moving);
        self.log(reason);
    }

    /// Back to where the radio was, if it's still where SSTV or JS8 put it. A move there still on
    /// its way (`moving`) isn't on the dial yet: the return follows it.
    pub(crate) fn return_dial(&mut self, target: u64, from_hz: u64, moving: bool) {
        if from_hz != target && self.radio_connected() && (moving || self.radio.dial_hz() == target) {
            self.radio.set_dial(from_hz);
        }
    }

    /// Ends listening and gives the radio back, leaving the dial where it is. Returns where the
    /// monitor was listening and the dial it started from.
    pub(crate) fn sstv_release(&mut self) -> Option<(&'static Preset, u64)> {
        let mut session = self.sstv.take()?;
        session.stop_worker();
        self.radio.end_receive_only();
        lock(&self.sstv_monitor).arriving = None;
        self.sstv_version = self.sstv_version.wrapping_add(1);
        self.reset_listening();
        Some((session.preset, session.from_hz))
    }

    /// Listening again after sending, returning in the end to the dial before either. The radio
    /// may need a moment after key-up to report its dial: tried again for a few seconds.
    pub(crate) fn sstv_resume(&mut self, preset: &'static Preset, from_hz: u64) {
        self.sstv_resume = Some(Resume { preset, sent_on: preset.dial(), from_hz, until: Instant::now() + RESUME_LIMIT });
        self.sstv_try_resume();
    }

    fn sstv_try_resume(&mut self) {
        let Some(Resume { preset, sent_on, from_hz, until }) = self.sstv_resume else { return };
        if self.sstv.is_some() || self.sstv_sending() {
            self.sstv_resume = None;
            return;
        }
        if self.sstv_issue().is_err() && Instant::now() < until && self.radio_connected() && !self.s.privacy_mode {
            return;
        }
        self.sstv_resume = None;
        let started = self.sstv_start(Some(preset.id));
        match self.sstv.as_mut() {
            Some(session) if started.ok => session.from_hz = from_hz,
            _ => {
                self.log(format!("SSTV monitor didn't resume after sending: {}", started.message));
                self.return_dial(sent_on, from_hz, false);
            }
        }
    }

    pub(crate) fn sstv_delete(&mut self, value: Option<&str>) -> ActionResult {
        if self.s.privacy_mode {
            return ActionResult::fail("Turn off Privacy mode to change SSTV pictures.");
        }
        let Some(name) = value else { return ActionResult::fail("Choose a picture.") };
        match lock(&self.sstv_monitor).delete(name) {
            Ok(()) => ActionResult::ok(),
            Err(reason) => ActionResult::fail(reason),
        }
    }

    /// Shows a saved picture (or the folder) in the system's file manager.
    pub(crate) fn sstv_reveal(&mut self, value: Option<&str>) -> ActionResult {
        if self.s.privacy_mode {
            return ActionResult::fail("Turn off Privacy mode to see SSTV pictures.");
        }
        let mut m = lock(&self.sstv_monitor);
        m.load();
        let path = match value {
            Some(name) => match m.pictures.iter().find(|p| p.name == name) {
                Some(saved) => m.dir.join(&saved.name),
                None => return ActionResult::fail("That picture isn't in the SSTV folder."),
            },
            None => {
                let _ = std::fs::create_dir_all(&m.dir);
                m.dir.join(".")
            }
        };
        drop(m);
        if crate::api::open_folder(&path) {
            ActionResult::ok()
        } else {
            ActionResult::fail("Couldn't open the folder.")
        }
    }

    pub(crate) fn sstv_tick(&mut self) {
        self.sstv_try_resume();
        let Some(session) = self.sstv.as_ref() else { return };
        let reason = if self.shutting_down {
            Some("SSTV monitor stopped: QSO Studio is shutting down.")
        } else if self.s.privacy_mode {
            Some("SSTV monitor stopped for Privacy mode.")
        } else if !self.radio_connected() {
            Some("SSTV monitor stopped: the radio disconnected.")
        } else if self.receiver_busy() {
            Some("SSTV monitor stopped: the station started operating or tuning.")
        } else if !simulate() && !matches!(self.rx.state(), RxState::Running(_)) {
            Some("SSTV monitor stopped: the radio audio input stopped.")
        } else if session.worker.as_ref().is_some_and(|w| w.handle.is_finished()) {
            Some("SSTV monitor stopped: the decoder stopped responding.")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.sstv_finish(reason);
            return;
        }
        let dial = session.preset.dial();
        let generation = session.generation;
        let on_dial = self.radio.receive_reading().is_some_and(|r| r.hz == dial && r.generation == generation);
        let session = self.sstv.as_mut().expect("checked above");
        match session.phase {
            Phase::Moving | Phase::TuneByHand if on_dial => {
                let worker = match start_worker(self.rx.as_ref(), &self.sstv_monitor, session.preset) {
                    Ok(worker) => worker,
                    Err(_) => {
                        self.sstv_finish("SSTV monitor stopped: couldn't start the decoder.");
                        return;
                    }
                };
                session.worker = Some(worker);
                session.phase = Phase::Listening;
                session.since = Instant::now();
                let label = session.preset.label();
                self.sstv_version = self.sstv_version.wrapping_add(1);
                self.log(format!("SSTV monitor: listening on {label}."));
            }
            Phase::Moving if session.since.elapsed() > MOVE_LIMIT => {
                if self.radio.dial_hz() != dial {
                    session.phase = Phase::TuneByHand;
                    session.since = Instant::now();
                    self.sstv_version = self.sstv_version.wrapping_add(1);
                } else {
                    self.sstv_finish("SSTV monitor stopped: the radio didn't confirm the dial.");
                }
            }
            Phase::TuneByHand if session.since.elapsed() > MANUAL_LIMIT => {
                self.sstv_finish("SSTV monitor stopped: the radio wasn't set to the SSTV dial.");
            }
            Phase::Listening if !on_dial => {
                let since = *session.off_dial.get_or_insert_with(Instant::now);
                if since.elapsed() > DIAL_GRACE {
                    self.sstv_finish("SSTV monitor stopped: the radio's dial changed.");
                }
            }
            Phase::Listening => session.off_dial = None,
            _ => {}
        }
    }

    /// For the page's state: listening or sending (QSO controls are paused for either).
    pub(crate) fn sstv_state(&self) -> Value {
        let sending = self.sstv_send_state();
        let Some(session) = self.sstv.as_ref() else {
            if let Some(Resume { preset, .. }) = self.sstv_resume {
                return json!({
                    "phase": "moving", "preset": preset.id, "label": preset.label(), "dialHz": preset.dial(),
                    "receiving": null, "sending": null,
                });
            }
            return if sending.is_null() { Value::Null } else { json!({"phase": "sending", "sending": sending}) };
        };
        let receiving = lock(&self.sstv_monitor).arriving.as_ref().map(|a| a.mode.name());
        json!({
            "phase": match session.phase { Phase::Moving => "moving", Phase::TuneByHand => "tuneByHand", Phase::Listening => "listening" },
            "preset": session.preset.id, "label": session.preset.label(), "dialHz": session.preset.dial(),
            "receiving": receiving, "sending": sending,
        })
    }

    pub(crate) fn sstv_versions(&self) -> u64 {
        self.sstv_version.wrapping_add(lock(&self.sstv_monitor).version)
    }

    pub(crate) fn web_sstv(&self, local: bool) -> Value {
        if self.s.privacy_mode {
            return json!({"privacy": true, "local": local});
        }
        let reason = if self.sstv.is_some() || self.sstv_resume.is_some() { "" } else { self.sstv_issue().err().unwrap_or_default() };
        let mut m = lock(&self.sstv_monitor);
        m.load();
        let arriving = m.arriving.as_ref().map(|a| json!({
            "mode": a.mode.name(), "since": a.since, "rows": a.rows, "height": a.mode.height(),
            "width": a.mode.width(), "seconds": a.mode.duration(), "preview": a.png.as_ref().map(|_| a.preview),
            "joined": a.joined,
        }));
        json!({
            "local": local, "simulated": simulate(), "privacy": false,
            "ready": reason.is_empty(), "reason": reason,
            "presets": PRESETS.iter().map(Preset::json).collect::<Vec<_>>(),
            "dialHz": self.radio.dial_hz(),
            "session": self.sstv_resume.map(|Resume { preset: p, .. }| json!({
                "preset": p.id, "label": p.label(), "dialHz": p.dial(), "hz": p.hz, "sideband": p.sideband(),
                "started": qso_common::now(), "phase": "moving", "heard": m.heard,
            })).or_else(|| self.sstv.as_ref().map(|s| json!({
                "preset": s.preset.id, "label": s.preset.label(), "dialHz": s.preset.dial(), "hz": s.preset.hz,
                "sideband": s.preset.sideband(), "started": s.started,
                "phase": match s.phase { Phase::Moving => "moving", Phase::TuneByHand => "tuneByHand", Phase::Listening => "listening" },
                "heard": m.heard,
            }))),
            "arriving": arriving,
            "pictures": m.pictures.iter().take(LIST).map(Saved::json).collect::<Vec<_>>(),
            "send": local.then(|| {
                // Listening is no obstacle: the monitor pauses for the transmission.
                let reason = if self.sstv_sending() { None } else { self.sstv_send_issue() };
                json!({
                    "ready": reason.is_none(), "reason": reason.unwrap_or_default(), "sending": self.sstv_send_state(),
                    "call": self.s.my_call, "grid": self.s.operating_grid(), "txMaxHz": self.s.tx_max_hz, "split": self.s.split_fake_it,
                    "highestTone": { "usb": qso_sstv::highest_tone(false), "lsb": qso_sstv::highest_tone(true) },
                    "modes": Mode::all().iter().map(|m| json!({
                        "id": m.slug(), "name": m.name(), "width": m.width(), "height": m.height(), "seconds": qso_sstv::seconds(*m),
                    })).collect::<Vec<_>>(),
                })
            }),
            "total": m.pictures.len(),
            "folder": local.then(|| m.dir.display().to_string()),
            "error": m.error,
        })
    }

}

/// The PNG for `/api/sstv-image`: a saved picture by name, or the preview of the one arriving.
/// Says whether it's a preview (never cached) or a saved picture (never changes). Only names in
/// the list are read, so a request can't reach another file.
pub(crate) fn image(monitor: &Mutex<Monitor>, name: Option<&str>) -> Option<(Vec<u8>, bool)> {
    let mut m = lock(monitor);
    match name {
        None => m.arriving.as_ref().and_then(|a| a.png.as_ref()).map(|png| (png.as_ref().clone(), true)),
        Some(name) => {
            m.load();
            let saved = m.pictures.iter().find(|p| p.name == name)?;
            let path = m.dir.join(&saved.name);
            drop(m);
            std::fs::read(path).ok().map(|bytes| (bytes, false))
        }
    }
}

/// The audio the worker decodes.
enum Source {
    Radio {
        read: Box<dyn Fn(f64, usize) -> (Vec<f32>, bool) + Send>,
        newest: Box<dyn Fn() -> f64 + Send>,
    },
    /// A dry run: pictures sent in turn, in real time.
    Simulated,
}

fn start_worker(rx: &qso_audio::RxAudio, monitor: &Arc<Mutex<Monitor>>, preset: &'static Preset) -> std::io::Result<Worker> {
    let source = if simulate() {
        Source::Simulated
    } else {
        Source::Radio { read: Box::new(rx.period_reader()), newest: Box::new(rx.newest_reader()) }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let (stop, monitor) = (Arc::clone(&stop), Arc::clone(monitor));
        std::thread::Builder::new().name("sstv-rx".into()).spawn(move || run(source, stop, monitor, preset))?
    };
    Ok(Worker { stop, handle })
}

fn run(source: Source, stop: Arc<AtomicBool>, monitor: Arc<Mutex<Monitor>>, preset: &'static Preset) {
    let mut decoder = Decoder::new(preset.lsb);
    let mut last_preview = Instant::now();
    let mut handle = |decoder: &mut Decoder, events: Vec<Event>| {
        for event in events {
            match event {
                Event::Started(mode) => {
                    let joined = decoder.joined();
                    let mut m = lock(&monitor);
                    m.arriving = Some(Arriving { mode, since: qso_common::now(), rows: 0, png: None, preview: 0, joined });
                    m.changed();
                    // Drawn at once: a picture recognised partway has lines to show already.
                    last_preview = Instant::now().checked_sub(PREVIEW_EVERY).unwrap_or(last_preview);
                }
                Event::Finished(picture) => {
                    let since = lock(&monitor).arriving.take().map_or(qso_common::now(), |a| a.since);
                    save(&monitor, &picture, &picture.png(), since as i64, preset.hz);
                }
                Event::Discarded(_) => {
                    let mut m = lock(&monitor);
                    m.arriving = None;
                    m.changed();
                }
            }
        }
        if decoder.receiving().is_some() && last_preview.elapsed() >= PREVIEW_EVERY {
            last_preview = Instant::now();
            if let Some(picture) = decoder.picture() {
                let changed = lock(&monitor).arriving.as_ref().is_some_and(|a| a.rows != picture.rows || a.png.is_none());
                if changed {
                    let png = Arc::new(picture.png());
                    let mut m = lock(&monitor);
                    let preview = m.previews.wrapping_add(1);
                    m.previews = preview;
                    if let Some(a) = m.arriving.as_mut() {
                        a.rows = picture.rows;
                        a.png = Some(png);
                        a.preview = preview;
                    }
                    m.changed();
                }
            }
        }
    };
    match source {
        Source::Radio { read, newest } => {
            let chunk = (0.25 * RATE) as i64;
            let mut next: Option<i64> = None;
            while !stop.load(Ordering::SeqCst) {
                let end = (newest() * RATE).floor() as i64;
                if end <= 0 {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                let at = *next.get_or_insert(end - chunk);
                if end - at > (20.0 * RATE) as i64 || end < at {
                    // Fell far behind, or the clock went back: start again from now.
                    let events = decoder.gap();
                    handle(&mut decoder, events);
                    next = Some(end - chunk);
                    continue;
                }
                if end - at < chunk {
                    std::thread::sleep(Duration::from_millis(60));
                    continue;
                }
                let n = ((end - at) as usize).min(RATE as usize);
                let (samples, whole) = read(at as f64 / RATE, n);
                next = Some(at + n as i64);
                let events = if whole && samples.iter().all(|x| x.is_finite()) {
                    decoder.push(&samples)
                } else {
                    decoder.gap()
                };
                handle(&mut decoder, events);
            }
        }
        Source::Simulated => {
            let mut turn = 0usize;
            let mut audio: Vec<f32> = Vec::new();
            let mut at = 0usize;
            let mut noise = 0x9e37_79b9_7f4a_7c15u64;
            let mut clock = Instant::now();
            while !stop.load(Ordering::SeqCst) {
                if at >= audio.len() {
                    audio = simulated_transmission(turn, preset.lsb);
                    turn += 1;
                    at = 0;
                }
                std::thread::sleep(Duration::from_millis(100));
                let due = (clock.elapsed().as_secs_f64() * RATE) as usize;
                clock = Instant::now();
                let n = due.min(audio.len() - at).max(1);
                let mut samples = audio[at..at + n].to_vec();
                at += n;
                for x in &mut samples {
                    noise ^= noise << 13;
                    noise ^= noise >> 7;
                    noise ^= noise << 17;
                    *x += ((noise >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.08;
                }
                let events = decoder.push(&samples);
                handle(&mut decoder, events);
            }
        }
    }
    // Stopped: keep what arrived of a picture, if there's enough of it.
    let events = decoder.gap();
    handle(&mut decoder, events);
    let mut m = lock(&monitor);
    m.arriving = None;
    m.changed();
}

/// A dry run's next transmission: 8 s of quiet, then a picture.
fn simulated_transmission(turn: usize, lsb: bool) -> Vec<f32> {
    const MODES: [Mode; 4] = [Mode::Robot36, Mode::MartinM2, Mode::ScottieS2, Mode::Pd50];
    let mode = MODES[turn % MODES.len()];
    let image = if turn.is_multiple_of(2) { landscape(mode) } else { qso_sstv::test_card(mode) };
    let picture = if lsb {
        qso_sstv::encode_mapped(mode, &image, RATE, |f| MIRROR_HZ - f)
    } else {
        qso_sstv::encode(mode, &image, RATE)
    };
    let mut audio = vec![0.0; (8.0 * RATE) as usize];
    // Every fifth, tuned in to a third of the way through: no VIS code, recognised by its lines.
    let from = if turn % 5 == 4 { picture.len() / 3 } else { 0 };
    audio.extend(&picture[from..]);
    audio
}

/// A simple synthetic scene for dry runs: sky, sun, hills and water.
fn landscape(mode: Mode) -> Vec<u8> {
    let (w, h) = (mode.width(), mode.height());
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
            let hill = 0.62 + 0.06 * (fx * 9.0).sin() + 0.03 * (fx * 23.0 + 1.0).sin();
            let sun = ((fx - 0.72).powi(2) + ((fy - 0.32) * h as f64 / w as f64).powi(2)).sqrt();
            let px = if fy > 0.82 {
                let shimmer = 0.5 + 0.5 * (fx * 60.0 + fy * 40.0).sin();
                [20 + (30.0 * shimmer) as u8, 60 + (40.0 * shimmer) as u8, 120 + (60.0 * shimmer) as u8]
            } else if fy > hill {
                let shade = (1.0 - (fy - hill) * 2.0).clamp(0.4, 1.0);
                [(40.0 * shade) as u8, (130.0 * shade) as u8, (50.0 * shade) as u8]
            } else if sun < 0.07 {
                [255, 214, 90]
            } else {
                let t = fy / hill;
                [(90.0 + 150.0 * t) as u8, (140.0 + 60.0 * t) as u8, (230.0 - 70.0 * t) as u8]
            };
            rgb.extend_from_slice(&px);
        }
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_valid_and_lower_sideband_dials_sit_below() {
        for p in PRESETS {
            assert_eq!(band_name(p.hz).as_deref(), Some(p.band), "{}", p.id);
            assert_eq!(band_name(p.dial()).as_deref(), Some(p.band), "{}", p.id);
            assert_eq!(p.lsb, p.hz < 10_000_000, "{}", p.id);
        }
        assert_eq!(Preset::find("40m").unwrap().dial(), 7_167_500);
        assert!(Preset::find("nope").is_none());
    }

    #[test]
    fn the_dry_run_pictures_decode_on_both_sidebands_one_joined_partway() {
        for lsb in [false, true] {
            for turn in 0..5 {
                let mut decoder = Decoder::new(lsb);
                let mut audio = simulated_transmission(turn, lsb);
                audio.extend(vec![0.0; (8.0 * RATE) as usize]);
                let (mut joined, mut pictures) = (None, Vec::new());
                for chunk in audio.chunks(3000) {
                    for event in decoder.push(chunk) {
                        match event {
                            Event::Started(_) => joined = Some(decoder.joined()),
                            Event::Finished(p) => pictures.push(p),
                            Event::Discarded(m) => panic!("turn {turn}: {} discarded", m.name()),
                        }
                    }
                }
                pictures.extend(decoder.gap().into_iter().filter_map(|e| if let Event::Finished(p) = e { Some(p) } else { None }));
                assert_eq!(pictures.len(), 1, "turn {turn}, lsb {lsb}");
                let p = &pictures[0];
                if turn == 4 {
                    assert_eq!(joined, Some(true), "lsb {lsb}");
                    assert!(!p.complete && p.rows.abs_diff(p.height * 2 / 3) <= 4, "lsb {lsb}: {} rows", p.rows);
                } else {
                    assert_eq!(joined, Some(false), "turn {turn}, lsb {lsb}");
                    assert!(p.complete, "turn {turn}, lsb {lsb}: {} rows", p.rows);
                }
            }
        }
    }

    #[test]
    fn only_our_own_file_names_are_listed() {
        let name = Saved::file_name(1_766_000_000, 14_230_000, Mode::MartinM1, true, false);
        assert_eq!(name, "20251217-193320Z_14230000_MartinM1.png");
        let saved = Saved::parse(&name).unwrap();
        assert_eq!((saved.utc, saved.hz, saved.mode, saved.complete), (1_766_000_000, 14_230_000, Mode::MartinM1, true));
        let partial = Saved::file_name(1_766_000_000, 7_171_000, Mode::Pd120, false, false);
        assert!(!Saved::parse(&partial).unwrap().complete);
        let sent = Saved::file_name(1_766_000_000, 7_171_000, Mode::Pd120, true, true);
        assert!(sent.ends_with("_PD120_sent.png"));
        assert!(Saved::parse(&sent).unwrap().sent);
        for bad in ["../x.png", "20251217-193320Z_14230000_MartinM1.jpg", "20251217-193320Z_14230000_Nope.png",
            "20251217-193320Z_14230000_MartinM1_extra.png", "2025-12-17_14230000_MartinM1.png", "x/20251217-193320Z_14230000_MartinM1.png"] {
            assert!(Saved::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn saving_listing_and_deleting() {
        let dir = std::env::temp_dir().join(format!("qso-sstv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sstv")).unwrap();
        std::fs::write(dir.join("sstv").join("notes.txt"), "kept").unwrap();
        let monitor = Monitor::new(&dir);
        let mode = Mode::Robot36;
        let picture = Picture { mode, width: 320, height: 240, rgb: qso_sstv::test_card(mode), rows: 240, complete: true, offset_hz: 0.0, slant_ppm: 0.0 };
        let png = picture.png();
        {
            save(&monitor, &picture, &png, 1_766_000_000, 14_230_000);
            save(&monitor, &picture, &png, 1_766_000_100, 14_230_000);
            let m = lock(&monitor);
            assert_eq!(m.pictures.len(), 2);
            assert_eq!(m.pictures[0].utc, 1_766_000_100, "newest first");
            assert_eq!(m.heard, 2);
        }
        // A fresh monitor finds them, and ignores other files.
        let again = Monitor::new(&dir);
        let mut m = lock(&again);
        m.load();
        assert_eq!(m.pictures.len(), 2);
        let name = m.pictures[1].name.clone();
        assert!(m.delete("notes.txt").is_err());
        m.delete(&name).unwrap();
        assert_eq!(m.pictures.len(), 1);
        assert!(!dir.join("sstv").join(&name).exists());
        assert!(dir.join("sstv").join("notes.txt").exists());
        drop(m);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

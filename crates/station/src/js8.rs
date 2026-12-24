//! JS8: keyboard-to-keyboard messages that JS8Call can read and send.
//!
//! Like the SSTV monitor it takes the receiver: it holds the radio's receive-only lease on a JS8
//! dial, and QSO controls are paused. A worker thread decodes every speed at once without the
//! station lock, each period twice: as soon as its frames end, so an answer can start in the next
//! period, and again when the period is over, for late signals. Sending (`js8_tx`) borrows the
//! lease for one supervised transmission; the worker keeps going and skips what was sent over.

use crate::core::Inner;
use crate::files::simulate;
use crate::js8_tx::{Auto, Sending, Waiting};
use crate::web::ActionResult;
use qso_audio::RxState;
use qso_common::{Bands, Calls};
use qso_js8::{Assembler, Decoder, Frame, Message, Speed, State, RATE};
use qso_radio::{Radio, ReceiveReading};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Messages kept for the page.
const KEEP: usize = 300;
/// How long a station stays in the list after it was last heard.
const HEARD_SECONDS: f64 = 3600.0;
/// How long the radio may take to reach the dial over CAT.
const MOVE_LIMIT: Duration = Duration::from_secs(12);
/// How long the operator has to set the dial by hand when CAT can't.
const MANUAL_LIMIT: Duration = Duration::from_secs(90);
/// How long the dial may read wrong before listening stops.
const DIAL_GRACE: Duration = Duration::from_secs(3);
/// How long to keep trying to take the receiver back after sending.
const RETAKE_LIMIT: Duration = Duration::from_secs(12);
/// The audio searched, Hz.
const LOW: f64 = 200.0;
const HIGH: f64 = 4000.0;
/// The first look at a period comes this long after a frame on time has ended.
const EARLY: f64 = 0.35;
/// The message file is set aside as `messages-old.txt` at this size.
const FILE_LIMIT: u64 = 4_000_000;

/// The JS8 dial frequencies (USB), as JS8Call has them.
pub(crate) struct Preset {
    pub(crate) id: &'static str,
    pub(crate) hz: u64,
}

const PRESETS: &[Preset] = &[
    Preset { id: "160m", hz: 1_842_000 },
    Preset { id: "80m", hz: 3_578_000 },
    Preset { id: "40m", hz: 7_078_000 },
    Preset { id: "30m", hz: 10_130_000 },
    Preset { id: "20m", hz: 14_078_000 },
    Preset { id: "17m", hz: 18_104_000 },
    Preset { id: "15m", hz: 21_078_000 },
    Preset { id: "12m", hz: 24_922_000 },
    Preset { id: "10m", hz: 28_078_000 },
    Preset { id: "6m", hz: 50_318_000 },
    Preset { id: "2m", hz: 144_178_000 },
];

impl Preset {
    pub(crate) fn find(id: &str) -> Option<&'static Preset> {
        PRESETS.iter().find(|p| p.id == id)
    }

    pub(crate) fn label(&self) -> String {
        format!("{} · {:.3} MHz", self.id, self.hz as f64 / 1e6)
    }
}

/// A line of the message list: one received, or one sent.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// For a message received, the listening session and the assembler's number; none for one sent.
    received: Option<(u64, u64)>,
    id: u64,
    dial: u64,
    utc: f64,
    speed: Speed,
    hz: f32,
    snr: Option<i32>,
    from: String,
    to: String,
    text: String,
    state: State,
    lost: usize,
    kind: &'static str,
    /// It failed its checksum, or a frame in it may be a false decode.
    doubtful: bool,
    to_me: bool,
}

impl Entry {
    fn json(&self) -> Value {
        json!({
            "id": self.id, "utc": self.utc, "mine": self.received.is_none(), "speed": self.speed.name(), "hz": self.hz.round() as i64,
            "snr": self.snr, "from": self.from, "to": self.to, "text": self.text, "kind": self.kind, "lost": self.lost,
            "state": match self.state { State::Receiving => "receiving", State::Complete => "complete", State::Cut => "cut" },
            "doubtful": self.doubtful, "toMe": self.to_me,
        })
    }

    /// As it goes into the message file.
    fn line(&self) -> String {
        let stamp = chrono::DateTime::from_timestamp(self.utc as i64, 0).unwrap_or_default().format("%Y-%m-%d %H:%M:%S");
        let snr = self.snr.map_or("Tx".into(), qso_js8::report);
        let from = if self.from.is_empty() { "?" } else { &self.from };
        let to = if self.to.is_empty() { String::new() } else { format!("{} ", self.to) };
        let cut = if self.state == State::Cut { " …" } else { "" };
        format!("{stamp}  {:.6} MHz  {snr}  {}  {from}: {to}{}{cut}\n", (self.dial as f64 + f64::from(self.hz)) / 1e6, self.speed.name(), self.text)
    }
}

/// What a message says after its address: the command, its number and its text.
pub(crate) fn wording(m: &Message) -> String {
    let grid = m.grid.as_deref().unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    if m.heartbeat {
        parts.push("HEARTBEAT".into());
    }
    parts.push(m.cq.into());
    if m.heartbeat || !m.cq.is_empty() {
        parts.push(grid.into());
    }
    if let Some(command) = m.command {
        parts.push(command.text().trim().into());
        if let Some(n) = m.number {
            let report = command == qso_js8::Command::SNR || command == qso_js8::Command::HEARTBEAT_SNR;
            parts.push(if report { qso_js8::report(n) } else { n.to_string() });
        }
    }
    parts.push(m.text.trim().into());
    parts.retain(|p| !p.is_empty());
    parts.join(" ")
}

/// A station heard since listening started.
#[derive(Clone, Debug)]
struct Station {
    call: String,
    utc: f64,
    speed: Speed,
    hz: f32,
    snr: i32,
    grid: String,
    /// How it last reported hearing us.
    report: Option<i32>,
}

/// What the worker shares with the station and the page.
pub(crate) struct Monitor {
    dir: PathBuf,
    dial: u64,
    entries: VecDeque<Entry>,
    next: u64,
    stations: HashMap<String, Station>,
    /// Signals lately: when, their lowest tone and width in Hz.
    signals: Vec<(f64, f64, f64)>,
    /// Counts the times listening began: each numbers its messages from 1 again.
    session: u64,
    /// When a contact with each station was last logged.
    logged: HashMap<String, f64>,
    /// Finished messages the station hasn't looked at yet.
    finished: Vec<Message>,
    /// A message to us is still arriving.
    arriving: bool,
    /// When we transmitted, UTC: what was heard then isn't decoded.
    sent: Vec<(f64, f64)>,
    /// Lines for the message file, written by the worker.
    lines: Vec<String>,
    error: Option<String>,
    pub(crate) version: u64,
}

impl Monitor {
    pub(crate) fn new(data: &Path) -> Arc<Mutex<Monitor>> {
        Arc::new(Mutex::new(Monitor {
            dir: data.join("js8"),
            dial: 0,
            entries: VecDeque::new(),
            next: 0,
            stations: HashMap::new(),
            signals: Vec::new(),
            session: 0,
            logged: HashMap::new(),
            finished: Vec::new(),
            arriving: false,
            sent: Vec::new(),
            lines: Vec::new(),
            error: None,
            version: 0,
        }))
    }

    /// Listening on a dial begins.
    fn begin(&mut self, dial: u64) {
        if self.dial != dial {
            self.stations.clear();
            self.signals.clear();
        }
        self.dial = dial;
        self.session += 1;
        self.finished.clear();
        self.arriving = false;
        self.error = None;
        self.changed();
    }

    /// Listening ended: nothing more of a message arrives.
    fn end(&mut self) {
        for e in self.entries.iter_mut().filter(|e| e.state == State::Receiving) {
            e.state = State::Cut;
            self.lines.push(e.line());
        }
        self.finished.clear();
        self.arriving = false;
        self.changed();
    }

    fn changed(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    fn push(&mut self, mut entry: Entry) {
        self.next += 1;
        entry.id = self.next;
        self.entries.push_front(entry);
        self.entries.truncate(KEEP);
    }

    /// Takes in a message received, or more of one.
    fn heard(&mut self, m: &Message, me: &str) {
        let to_me = !m.to.is_empty() && Calls::same(&m.to, me);
        let utc = m.start as f64;
        let entry = Entry {
            received: Some((self.session, m.id)), id: 0, dial: self.dial, utc, speed: m.speed, hz: m.hz, snr: Some(m.snr), from: m.from.clone(), to: m.to.clone(),
            text: wording(m), state: m.state, lost: m.lost,
            kind: if m.heartbeat || m.command == Some(qso_js8::Command::HEARTBEAT_SNR) { "heartbeat" } else if !m.cq.is_empty() { "cq" } else { "message" },
            doubtful: m.suspect || m.checked == Some(false), to_me,
        };
        if m.state != State::Receiving {
            self.lines.push(entry.line());
        }
        match self.entries.iter_mut().find(|e| e.received == entry.received) {
            Some(old) => *old = Entry { id: old.id, ..entry },
            None => self.push(entry),
        }
        let last = (m.last + m.speed.period() as i64) as f64;
        self.signals.retain(|(at, _, _)| last - at < 180.0);
        self.signals.push((last, f64::from(m.hz), m.speed.bandwidth()));
        // A doubtful decode doesn't put a call sign in the list.
        if !m.suspect && Calls::is_callsign(&m.from) {
            let s = self.stations.entry(m.from.clone()).or_insert_with(|| Station {
                call: m.from.clone(), utc: last, speed: m.speed, hz: m.hz, snr: m.snr, grid: String::new(), report: None,
            });
            (s.utc, s.speed, s.hz, s.snr) = (last, m.speed, m.hz, m.snr);
            if let Some(grid) = &m.grid {
                s.grid = grid.clone();
            }
            if to_me && matches!(m.command, Some(qso_js8::Command::SNR | qso_js8::Command::HEARTBEAT_SNR)) {
                s.report = m.number.or(s.report);
            }
        }
        self.stations.retain(|_, s| last - s.utc < HEARD_SECONDS);
        if m.state != State::Receiving {
            self.finished.push(m.clone());
        }
        self.changed();
    }

    /// Records a transmission, whole or cut short.
    pub(crate) fn sent(&mut self, waiting: &Waiting, me: &str, utc: f64, whole: bool) {
        let entry = Entry {
            received: None, id: 0, dial: self.dial, utc, speed: waiting.speed, hz: waiting.hz as f32, snr: None, from: me.into(), to: String::new(),
            text: waiting.text.strip_prefix(&format!("{me}: ")).unwrap_or(&waiting.text).into(),
            state: if whole { State::Complete } else { State::Cut }, lost: 0, kind: if waiting.beacon { "heartbeat" } else { "message" },
            doubtful: false, to_me: false,
        };
        self.lines.push(entry.line());
        self.push(entry);
        self.changed();
    }

    /// The radio is (or was) keyed between these times.
    pub(crate) fn keyed(&mut self, from: f64, until: f64) {
        self.sent.retain(|(_, end)| from - end < 120.0);
        self.sent.push((from, until));
    }

    /// The transmission under way ended early.
    pub(crate) fn unkeyed(&mut self, now: f64) {
        if let Some((_, until)) = self.sent.last_mut() {
            *until = until.min(now);
        }
    }

    pub(crate) fn take_finished(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.finished)
    }

    pub(crate) fn arriving(&self) -> bool {
        self.arriving
    }

    /// Stations heard, latest first.
    pub(crate) fn stations(&self) -> Vec<&str> {
        let mut all: Vec<&Station> = self.stations.values().collect();
        all.sort_by(|a, b| b.utc.total_cmp(&a.utc).then_with(|| a.call.cmp(&b.call)));
        all.into_iter().map(|s| s.call.as_str()).collect()
    }

    /// Whether anything was heard within `width` Hz above `hz` lately.
    pub(crate) fn occupied(&self, hz: f64, width: f64) -> bool {
        self.signals.iter().any(|(_, low, w)| *low < hz + width + 5.0 && low + w > hz - 5.0)
    }

    /// Ours to `call`, on this dial.
    fn sent_to(&self, call: &str) -> impl Iterator<Item = &Entry> + use<'_> {
        let call = call.to_string();
        self.entries.iter().filter(move |e| e.received.is_none() && e.dial == self.dial && e.text.split(' ').next().is_some_and(|to| Calls::same(to, &call)))
    }

    /// When contact with `call` began: its first message to us or ours to it within the hour, on
    /// this dial and since the last contact logged with it. Heartbeats and reports to them don't
    /// begin one.
    pub(crate) fn contact_start(&self, call: &str, now: f64) -> Option<f64> {
        let since = self.logged.iter().filter(|(c, _)| Calls::same(c, call)).map(|(_, at)| *at).fold(now - 3600.0, f64::max);
        let theirs = self.entries.iter().filter(|e| e.dial == self.dial && e.to_me && Calls::same(&e.from, call));
        theirs.chain(self.sent_to(call)).filter(|e| e.utc > since && e.kind != "heartbeat").map(|e| e.utc).reduce(f64::min)
    }

    /// The offset last sent on: to `call`, or else to anyone.
    pub(crate) fn sent_hz(&self, call: &str) -> Option<f32> {
        self.sent_to(call).next().or_else(|| self.entries.iter().find(|e| e.received.is_none() && e.dial == self.dial)).map(|e| e.hz)
    }

    pub(crate) fn logged(&mut self, call: &str, now: f64) {
        self.logged.retain(|_, at| now - *at < 3600.0);
        self.logged.insert(call.to_string(), now);
    }
}

/// Takes in a whole message as if it had just been decoded.
#[cfg(test)]
pub(crate) fn hear(monitor: &Mutex<Monitor>, me: &str, from: &str, text: &str, speed: Speed, start: i64) {
    let mut assembler = Assembler::default();
    for (i, frame) in qso_js8::frames(qso_js8::Sender { call: from, grid: "EN61" }, "", text, speed).into_iter().enumerate() {
        let decode = qso_js8::Decode { frame, hz: 1500.0, snr: -7, dt: 0.0, quality: 0.9 };
        let messages = assembler.add(speed, start + (i * speed.period()) as i64, &decode);
        deliver(&assembler, &messages, monitor, me);
    }
}

pub(crate) fn lock(m: &Mutex<Monitor>) -> MutexGuard<'_, Monitor> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Appends the finished messages to the file, with the monitor unlocked.
fn write_lines(monitor: &Mutex<Monitor>) {
    let (lines, dir) = {
        let mut m = lock(monitor);
        if m.lines.is_empty() {
            return;
        }
        (std::mem::take(&mut m.lines).concat(), m.dir.clone())
    };
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("messages.txt");
        if std::fs::metadata(&path).is_ok_and(|f| f.len() > FILE_LIMIT) {
            std::fs::rename(&path, dir.join("messages-old.txt"))?;
        }
        std::fs::OpenOptions::new().create(true).append(true).open(&path)?.write_all(lines.as_bytes())
    };
    let error = write().err().map(|e| format!("Couldn't save the messages: {e}"));
    let mut m = lock(monitor);
    if m.error != error {
        m.error = error;
        m.changed();
    }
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
    pub(crate) preset: &'static Preset,
    /// The dial before JS8 started, to return to.
    from_hz: u64,
    generation: u64,
    phase: Phase,
    since: Instant,
    started: f64,
    off_dial: Option<Instant>,
    worker: Option<Worker>,
    /// We hold the receive-only lease; otherwise it's lent to a transmission or being retaken.
    leased: bool,
    /// Since when the lease has been wanted back.
    retake: Option<Instant>,
    pub(crate) tx: Option<Sending>,
    pub(crate) auto: Auto,
}

impl Session {
    fn stop_worker(&mut self) {
        if let Some(w) = self.worker.take() {
            w.stop.store(true, Ordering::SeqCst);
            // Waited for, so a stale worker can't touch the monitor once the next one has started.
            let _ = w.handle.join();
        }
    }

    pub(crate) fn listening(&self) -> bool {
        self.phase == Phase::Listening && self.leased
    }

    fn phase_name(&self) -> &'static str {
        match self.phase {
            _ if self.tx.is_some() => "sending",
            Phase::Moving => "moving",
            Phase::TuneByHand => "tuneByHand",
            Phase::Listening => "listening",
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl Inner {
    pub(crate) fn js8_blocks(&self, action: &str, value: Option<&str>) -> bool {
        self.js8.is_some()
            && !matches!(
                action,
                "halt" | "stop" | "disconnect" | "dismissNotice" | "dismissSwr" | "js8Start" | "js8Stop" | "js8Send" | "js8Cancel"
                    | "js8Auto" | "js8Log" | "js8Folder"
            )
            && !(action == "set" && value == Some("privacyMode=1"))
    }

    /// Why JS8 can't start now, or the dial reading it would start from.
    fn js8_issue(&self) -> Result<ReceiveReading, &'static str> {
        if self.shutting_down {
            return Err("QSO Studio is shutting down.");
        }
        if self.s.privacy_mode {
            return Err("Turn off Privacy mode before using JS8.");
        }
        if self.wspr_locked() || self.beacon.is_some() || self.scout.locked() || self.sstv_active() {
            return Err("Stop WSPR, SSTV or Band Scout before using JS8.");
        }
        if !self.radio_connected() {
            return Err("Connect the radio before using JS8.");
        }
        if self.receiver_busy() {
            return Err("Stop operating and let any transmission or tuning finish first.");
        }
        if !simulate() && (!matches!(self.rx.state(), RxState::Running(_)) || self.rx.status().all_zero) {
            return Err("Start receiving radio audio (Settings › Audio) before using JS8.");
        }
        if !simulate() && Radio::wsjtx_running() {
            return Err("Close WSJT-X first: both would control the radio.");
        }
        self.radio.receive_reading().ok_or("Wait for the radio to report its dial, then try again.")
    }

    pub(crate) fn js8_start(&mut self, value: Option<&str>) -> ActionResult {
        let Some(preset) = value.and_then(Preset::find) else {
            return ActionResult::fail("Choose a JS8 frequency.");
        };
        // Already listening: move to the new frequency under the same lease.
        if let Some(session) = self.js8.as_mut() {
            if std::ptr::eq(session.preset, preset) {
                return ActionResult::ok();
            }
            if session.tx.is_some() || !session.leased {
                return ActionResult::fail("Wait for the transmission to finish, or stop it, before changing the frequency.");
            }
            session.stop_worker();
            let generation = session.generation;
            session.preset = preset;
            session.since = Instant::now();
            session.off_dial = None;
            // Automatic sending was switched on for the other frequency.
            session.auto.off();
            session.phase = if self.radio.scout_set_dial(generation, preset.hz) || self.radio.dial_hz() == preset.hz {
                Phase::Moving
            } else {
                Phase::TuneByHand
            };
            lock(&self.js8_monitor).end();
            write_lines(&self.js8_monitor);
            self.js8_version = self.js8_version.wrapping_add(1);
            self.log(format!("JS8: moving to {}.", preset.label()));
            return ActionResult::ok();
        }
        let read = match self.js8_issue() {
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
        // Set even if the dial reads right: that also selects data USB.
        let phase = if self.radio.scout_set_dial(read.generation, preset.hz) || read.hz == preset.hz {
            Phase::Moving
        } else {
            Phase::TuneByHand
        };
        self.js8 = Some(Session {
            preset,
            from_hz: read.hz,
            generation: read.generation,
            phase,
            since: Instant::now(),
            started: qso_common::now(),
            off_dial: None,
            worker: None,
            leased: true,
            retake: None,
            tx: None,
            auto: Auto::default(),
        });
        self.js8_version = self.js8_version.wrapping_add(1);
        self.reset_listening();
        self.log(match phase {
            Phase::TuneByHand => format!("JS8: set the radio to {:.3} MHz USB to listen on {}.", preset.hz as f64 / 1e6, preset.id),
            _ => format!("JS8: tuning to {}. FT8 and FT4 controls locked.", preset.label()),
        });
        ActionResult::ok()
    }

    /// Stops sending and listening, and returns the radio to where it was.
    pub(crate) fn js8_finish(&mut self, reason: &str) {
        self.js8_cancel("JS8 transmission stopped.");
        let Some(mut session) = self.js8.take() else { return };
        session.stop_worker();
        if session.leased {
            self.radio.end_receive_only();
        }
        lock(&self.js8_monitor).end();
        write_lines(&self.js8_monitor);
        self.js8_version = self.js8_version.wrapping_add(1);
        self.reset_listening();
        self.return_dial(session.preset.hz, session.from_hz, session.phase == Phase::Moving);
        self.log(reason);
    }

    /// Lends the receive-only lease to a transmission.
    pub(crate) fn js8_lend(&mut self) {
        if let Some(session) = self.js8.as_mut() {
            if std::mem::take(&mut session.leased) {
                self.radio.end_receive_only();
            }
            session.retake = None;
        }
    }

    pub(crate) fn js8_tick(&mut self, now: f64) {
        let Some(session) = self.js8.as_ref() else { return };
        let sending = session.tx.is_some();
        let reason = if self.shutting_down {
            Some("JS8 stopped: QSO Studio is shutting down.")
        } else if self.s.privacy_mode {
            Some("JS8 stopped for Privacy mode.")
        } else if !self.radio_connected() {
            Some("JS8 stopped: the radio disconnected.")
        } else if !simulate() && self.wsjtx_running {
            Some("JS8 stopped: WSJT-X started.")
        } else if !sending && session.leased && self.swr_alert.is_none() && self.receiver_busy() {
            Some("JS8 stopped: the station started operating or tuning.")
        } else if !simulate() && !matches!(self.rx.state(), RxState::Running(_)) {
            Some("JS8 stopped: the radio audio input stopped.")
        } else if session.worker.as_ref().is_some_and(|w| w.handle.is_finished()) {
            Some("JS8 stopped: the decoder stopped responding.")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.js8_finish(reason);
            return;
        }
        if sending {
            self.js8_send_tick(now);
            return;
        }
        if !session.leased {
            // After sending: the radio may need a moment after key-up to report its dial.
            let since = session.retake.unwrap_or_else(Instant::now);
            let idle = !self.tx.is_playing() && !self.radio.transmitting();
            let reading = self.radio.receive_reading().filter(|_| idle);
            let taken = reading.is_some_and(|_| self.radio.begin_receive_only());
            let session = self.js8.as_mut().expect("checked above");
            session.retake = Some(since);
            if let Some(reading) = reading.filter(|_| taken) {
                session.leased = true;
                session.generation = reading.generation;
                session.retake = None;
                session.off_dial = None;
            } else if since.elapsed() > RETAKE_LIMIT {
                self.js8_finish("JS8 stopped: the radio didn't report its dial after sending.");
            }
            return;
        }
        let (dial, generation) = (session.preset.hz, session.generation);
        let on_dial = self.radio.receive_reading().is_some_and(|r| r.hz == dial && r.generation == generation);
        let session = self.js8.as_mut().expect("checked above");
        match session.phase {
            Phase::Moving | Phase::TuneByHand if on_dial => {
                lock(&self.js8_monitor).begin(dial);
                let Ok(worker) = start_worker(self.rx.as_ref(), &self.js8_monitor, self.s.my_call.trim()) else {
                    self.js8_finish("JS8 stopped: couldn't start the decoder.");
                    return;
                };
                session.worker = Some(worker);
                session.phase = Phase::Listening;
                session.since = Instant::now();
                let label = session.preset.label();
                self.js8_version = self.js8_version.wrapping_add(1);
                self.log(format!("JS8: listening on {label}."));
            }
            Phase::Moving if session.since.elapsed() > MOVE_LIMIT => {
                if self.radio.dial_hz() != dial {
                    session.phase = Phase::TuneByHand;
                    session.since = Instant::now();
                    self.js8_version = self.js8_version.wrapping_add(1);
                } else {
                    self.js8_finish("JS8 stopped: the radio didn't confirm the dial.");
                }
            }
            Phase::TuneByHand if session.since.elapsed() > MANUAL_LIMIT => {
                self.js8_finish("JS8 stopped: the radio wasn't set to the JS8 dial.");
            }
            Phase::Listening if !on_dial => {
                let since = *session.off_dial.get_or_insert_with(Instant::now);
                if since.elapsed() > DIAL_GRACE {
                    self.js8_finish("JS8 stopped: the radio's dial changed.");
                }
            }
            Phase::Listening => {
                session.off_dial = None;
                self.js8_automatic(now);
            }
            _ => {}
        }
    }

    /// For the page's state.
    pub(crate) fn js8_state(&self) -> Value {
        self.js8.as_ref().map_or(Value::Null, |s| {
            json!({
                "phase": s.phase_name(), "label": s.preset.label(), "dialHz": s.preset.hz,
                "sending": self.js8_send_state(), "automatic": s.auto.on(),
            })
        })
    }

    pub(crate) fn js8_versions(&self) -> u64 {
        self.js8_version.wrapping_add(lock(&self.js8_monitor).version)
    }

    pub(crate) fn web_js8(&self, local: bool) -> Value {
        if self.s.privacy_mode {
            return json!({"privacy": true, "local": local});
        }
        let reason = if self.js8.is_some() { "" } else { self.js8_issue().err().unwrap_or_default() };
        let send = local.then(|| {
            let reason = self.js8_send_issue();
            json!({
                "ready": reason.is_none(), "reason": reason.unwrap_or_default(),
                "call": self.s.my_call, "grid": self.s.operating_grid(), "txMaxHz": self.s.tx_max_hz,
            })
        });
        let m = lock(&self.js8_monitor);
        let mut stations: Vec<&Station> = m.stations.values().collect();
        stations.sort_by(|a, b| b.utc.total_cmp(&a.utc).then_with(|| a.call.cmp(&b.call)));
        json!({
            "local": local, "simulated": simulate(), "privacy": false,
            "ready": reason.is_empty(), "reason": reason,
            "presets": PRESETS.iter().map(|p| json!({"id": p.id, "label": p.label(), "hz": p.hz})).collect::<Vec<_>>(),
            "speeds": Speed::ALL.iter().map(|s| json!({"name": s.name(), "period": s.period(), "bandwidth": s.bandwidth()})).collect::<Vec<_>>(),
            "dialHz": self.radio.dial_hz(),
            "session": self.js8.as_ref().map(|s| json!({
                "preset": s.preset.id, "label": s.preset.label(), "dialHz": s.preset.hz, "started": s.started, "phase": s.phase_name(),
                "auto": s.auto.json(),
            })),
            "sending": self.js8_send_state(),
            "send": send,
            "messages": m.entries.iter().map(Entry::json).collect::<Vec<_>>(),
            "stations": stations.iter().map(|s| json!({
                "call": s.call, "utc": s.utc, "speed": s.speed.name(), "hz": s.hz.round() as i64, "snr": s.snr, "grid": s.grid, "report": s.report,
            })).collect::<Vec<_>>(),
            "folder": local.then(|| m.dir.display().to_string()),
            "error": m.error,
        })
    }

    /// Opens the folder with the message file.
    pub(crate) fn js8_folder(&mut self) -> ActionResult {
        if self.s.privacy_mode {
            return ActionResult::fail("Turn off Privacy mode to see JS8 messages.");
        }
        let dir = lock(&self.js8_monitor).dir.clone();
        let _ = std::fs::create_dir_all(&dir);
        if crate::api::open_folder(&dir.join(".")) {
            ActionResult::ok()
        } else {
            ActionResult::fail("Couldn't open the folder.")
        }
    }
}

/// The band of a JS8 dial, as a log names it.
pub(crate) fn band(hz: u64) -> String {
    Bands::name(hz)
}

/// Reads `count` samples from a UTC time, and says whether they're all there.
type Read = Box<dyn Fn(f64, usize) -> (Vec<f32>, bool) + Send>;

fn start_worker(rx: &qso_audio::RxAudio, monitor: &Arc<Mutex<Monitor>>, me: &str) -> std::io::Result<Worker> {
    let (read, newest): (Read, Box<dyn Fn() -> f64 + Send>) = if simulate() {
        let band = Simulated::new(me);
        (Box::new(move |from, count| (band.audio(from, count), true)), Box::new(qso_common::now))
    } else {
        (Box::new(rx.period_reader()), Box::new(rx.newest_reader()))
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (stopped, monitor, me) = (Arc::clone(&stop), Arc::clone(monitor), me.to_string());
    let handle = std::thread::Builder::new().name("js8-rx".into()).spawn(move || {
        let mut listener = Listener::new(newest());
        while !stopped.load(Ordering::SeqCst) {
            listener.step(newest(), &read, &monitor, &me);
            write_lines(&monitor);
            std::thread::sleep(Duration::from_millis(50));
        }
    })?;
    Ok(Worker { stop, handle })
}

/// One speed's periods in turn.
struct Track {
    decoder: Decoder,
    /// The start of the period being heard, UTC.
    slot: i64,
    /// Its first look has been taken.
    looked: bool,
    seen: Vec<Frame>,
}

impl Track {
    fn next_slot(speed: Speed, now: f64) -> i64 {
        // A period whose first frame hasn't started yet is still heard whole.
        let period = speed.period() as i64;
        ((now - speed.start()).max(0.0).ceil() as i64 + period - 1) / period * period
    }
}

/// Decodes the periods as their audio arrives.
struct Listener {
    tracks: Vec<Track>,
    assembler: Assembler,
}

impl Listener {
    fn new(now: f64) -> Self {
        // The shortest first: its answers are due soonest.
        let tracks = Speed::ALL.iter().rev().map(|&speed| Track {
            decoder: Decoder::new(speed), slot: Track::next_slot(speed, now), looked: false, seen: Vec::new(),
        });
        Listener { tracks: tracks.collect(), assembler: Assembler::default() }
    }

    /// `now` is the time of the newest audio.
    fn step(&mut self, now: f64, read: &Read, monitor: &Mutex<Monitor>, me: &str) {
        for track in &mut self.tracks {
            let speed = track.decoder.speed();
            let period = speed.period() as i64;
            let slot = track.slot as f64;
            if now < slot - 2.0 * period as f64 || now > slot + 60.0 {
                // The clock moved, or the audio stopped for a while: start again from now.
                (track.slot, track.looked) = (Track::next_slot(speed, now), false);
                track.seen.clear();
                let cut = self.assembler.end(speed);
                deliver(&self.assembler, &cut, monitor, me);
                continue;
            }
            let on_air = (slot + speed.start(), slot + speed.start() + speed.duration());
            let due = if track.looked { slot + period as f64 } else { on_air.1 + EARLY };
            if now < due + 0.02 {
                continue;
            }
            let ours = lock(monitor).sent.iter().any(|(from, until)| *from < on_air.1 - 0.1 && *until > on_air.0 + 0.1);
            let mut messages = Vec::new();
            if !ours {
                let (audio, whole) = read(slot, ((due - slot) * RATE as f64) as usize);
                if whole {
                    for decode in track.decoder.decode(&audio, LOW, HIGH) {
                        if !track.seen.contains(&decode.frame) {
                            track.seen.push(decode.frame);
                            messages.extend(self.assembler.add(speed, track.slot, &decode));
                        }
                    }
                }
            }
            if track.looked {
                messages.extend(self.assembler.expire(speed, track.slot));
                track.slot += period;
                track.seen.clear();
            }
            track.looked = !track.looked;
            deliver(&self.assembler, &messages, monitor, me);
        }
    }
}

/// Hands messages that changed to the station.
fn deliver(assembler: &Assembler, messages: &[Message], monitor: &Mutex<Monitor>, me: &str) {
    if messages.is_empty() {
        return;
    }
    let mut m = lock(monitor);
    for message in messages {
        // Our own signal, from another receiver or a monitor output.
        if message.from.is_empty() || !Calls::same(&message.from, me) {
            m.heard(message, me);
        }
    }
    m.arriving = assembler.open().iter().any(|o| Calls::same(&o.to, me));
}

/// A dry run's band: made-up stations, over and over, in real time.
struct Simulated {
    /// Seconds into the cycle, and the audio.
    signals: Vec<(f64, Vec<f32>)>,
}

impl Simulated {
    const CYCLE: i64 = 180;

    fn new(me: &str) -> Self {
        let me = if me.is_empty() { "N0CALL" } else { me };
        let cast: [(i64, &str, &str, &str, Speed, f64, f32); 9] = [
            (0, "K1ABC", "FN42", "CQ CQ CQ FN42", Speed::Normal, 1210.0, 0.05),
            (15, "W9XYZ", "EN61", "K1ABC SNR -09", Speed::Normal, 1210.0, 0.03),
            (30, "K1ABC", "FN42", "W9XYZ MSG THE NET MEETS ON WEDNESDAY AT 0100 UTC ON 80M", Speed::Normal, 1210.0, 0.05),
            (0, "KD0TST", "EN34", "HB EN34", Speed::Normal, 742.0, 0.012),
            (60, "KD0TST", "EN34", &format!("{me} SNR?"), Speed::Normal, 1660.0, 0.02),
            (120, "KD0TST", "EN34", &format!("{me} HELLO FROM MINNESOTA, NICE SIGNAL TONIGHT"), Speed::Fast, 1660.0, 0.02),
            (20, "W1TST", "FN31", "CQ CQ CQ FN31", Speed::Fast, 2105.0, 0.03),
            (48, "W1TST", "FN31", "W9XYZ HW CPY?", Speed::Turbo, 2350.0, 0.04),
            (90, "W9XYZ", "EN61", "HB EN61", Speed::Slow, 610.0, 0.008),
        ];
        let mut signals = Vec::new();
        for (at, call, grid, text, speed, hz, level) in cast {
            for (i, frame) in qso_js8::frames(qso_js8::Sender { call, grid }, "", text, speed).iter().enumerate() {
                let start = (at + (i * speed.period()) as i64) as f64 + speed.start() + 0.12;
                signals.push((start, qso_js8::audio(frame, speed, hz, RATE as f64, level)));
            }
        }
        Simulated { signals }
    }

    fn audio(&self, from: f64, count: usize) -> Vec<f32> {
        let at = (from.rem_euclid(Self::CYCLE as f64) * RATE as f64).round() as i64;
        let mut noise = from.to_bits() | 1;
        let mut out: Vec<f32> = (0..count).map(|_| {
            noise ^= noise << 13;
            noise ^= noise >> 7;
            noise ^= noise << 17;
            ((noise >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.06
        }).collect();
        for (start, audio) in &self.signals {
            let start = (start * RATE as f64) as i64;
            // This cycle's, and one that runs on from the last or into the next.
            for shift in [-1, 0, 1] {
                let begin = start + shift * Self::CYCLE * RATE as i64 - at;
                let (skip, to) = ((-begin).max(0) as usize, begin.max(0) as usize);
                if to < out.len() && skip < audio.len() {
                    for (o, s) in out[to..].iter_mut().zip(&audio[skip..]) {
                        *o += s;
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Everything heard in `seconds` of the dry run's band.
    fn listen(me: &str, sent: &[(f64, f64)], seconds: i64) -> Arc<Mutex<Monitor>> {
        let band = Simulated::new(me);
        let read: Read = Box::new(move |from, count| (band.audio(from, count), true));
        let dir = std::env::temp_dir().join(format!("qso-js8-{}-{}", std::process::id(), sent.len()));
        let monitor = Monitor::new(&dir);
        lock(&monitor).begin(7_078_000);
        lock(&monitor).sent = sent.to_vec();
        let begin = 180.0 * 1_000_000.0;
        let mut listener = Listener::new(begin);
        for i in 0..=seconds * 5 {
            listener.step(begin + i as f64 / 5.0, &read, &monitor, me);
        }
        monitor
    }

    #[test]
    fn a_whole_band_is_heard_at_every_speed() {
        let monitor = listen("N0CALL", &[], 185);
        let m = lock(&monitor);
        let heard: Vec<(String, String, String, State)> =
            m.entries.iter().map(|e| (e.from.clone(), e.to.clone(), e.text.clone(), e.state)).collect();
        for (from, to, text) in [
            ("K1ABC", "@ALLCALL", "CQ CQ CQ FN42"),
            ("W9XYZ", "K1ABC", "SNR -09"),
            ("K1ABC", "W9XYZ", "MSG THE NET MEETS ON WEDNESDAY AT 0100 UTC ON 80M"),
            ("KD0TST", "@HB", "HEARTBEAT EN34"),
            ("KD0TST", "N0CALL", "SNR?"),
            ("KD0TST", "N0CALL", "HELLO FROM MINNESOTA, NICE SIGNAL TONIGHT"),
            ("W1TST", "@ALLCALL", "CQ CQ CQ FN31"),
            ("W1TST", "W9XYZ", "HW CPY?"),
            ("W9XYZ", "@HB", "HEARTBEAT EN61"),
        ] {
            assert!(heard.iter().any(|h| *h == (from.into(), to.into(), text.into(), State::Complete)), "{from} {to} {text}: {heard:?}");
        }
        assert!(m.entries.iter().all(|e| !e.doubtful && e.to_me == (e.to == "N0CALL")));
        assert_eq!(m.stations.len(), 4);
        assert_eq!(m.stations["KD0TST"].grid, "EN34");
        assert!(m.occupied(1230.0, 50.0) && !m.occupied(900.0, 50.0));
        // Each finished message goes to the file once.
        assert_eq!(m.lines.len(), m.finished.len());
        assert_eq!(m.lines.iter().filter(|l| l.contains("KD0TST: N0CALL SNR?")).count(), 1);
    }

    /// JS8Call's recordings of the band, one after another, as the receiver would bring them.
    #[test]
    fn recordings_off_the_air_become_messages() {
        let mut band = Vec::new();
        for name in ["A_1_4", "A_2_9"] {
            let bytes = std::fs::read(format!("{}/../js8/tests/recordings/{name}.wav", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
            band.extend(bytes[data..].as_chunks::<2>().0.iter().take(15 * RATE).map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0));
        }
        let begin = 180.0 * 1_000_000.0;
        let read: Read = Box::new(move |from, count| {
            let at = ((from - begin) * RATE as f64).round() as usize;
            ((at..at + count).map(|i| band.get(i).copied().unwrap_or(0.0)).collect(), true)
        });
        let monitor = Monitor::new(&std::env::temp_dir().join(format!("qso-js8-air-{}", std::process::id())));
        lock(&monitor).begin(7_078_000);
        let mut listener = Listener::new(begin);
        for i in 0..=35 * 5 {
            listener.step(begin + f64::from(i) / 5.0, &read, &monitor, "K1ABC");
        }
        let m = lock(&monitor);
        let heartbeats = m.entries.iter().filter(|e| e.text.starts_with("HEARTBEAT")).count();
        assert!(m.entries.len() >= 13 && heartbeats >= 8, "{:?}", m.entries);
        assert!(m.entries.iter().all(|e| e.state == State::Complete && e.speed == Speed::Normal && !e.from.is_empty()), "{:?}", m.entries);
        assert_eq!(m.lines.len(), m.entries.len(), "each once");
    }

    #[test]
    fn what_was_sent_over_is_not_decoded() {
        let begin = 180.0 * 1_000_000.0;
        let monitor = listen("N0CALL", &[(begin + 0.1, begin + 13.5)], 32);
        let m = lock(&monitor);
        assert!(!m.entries.iter().any(|e| e.kind == "cq" && e.speed == Speed::Normal), "{:?}", m.entries);
        assert!(m.entries.iter().any(|e| e.from == "W9XYZ" && e.text == "SNR -09"));
    }

    #[test]
    fn our_own_signal_is_not_a_station() {
        let monitor = listen("K1ABC", &[], 16);
        assert!(!lock(&monitor).stations.contains_key("K1ABC"));
    }

    #[test]
    fn periods_start_on_the_clock() {
        assert_eq!(Track::next_slot(Speed::Normal, 1500.2), 1500);
        assert_eq!(Track::next_slot(Speed::Normal, 1500.6), 1515);
        assert_eq!(Track::next_slot(Speed::Turbo, 1501.0), 1506);
        assert_eq!(Track::next_slot(Speed::Slow, 1499.0), 1500);
    }

    /// Each time listening begins, messages are numbered from 1 again.
    #[test]
    fn a_new_session_keeps_the_earlier_messages() {
        let monitor = Monitor::new(&std::env::temp_dir());
        lock(&monitor).begin(7_078_000);
        hear(&monitor, "K1ABC", "W9XYZ", "K1ABC SNR?", Speed::Fast, 1000);
        lock(&monitor).end();
        lock(&monitor).begin(7_078_000);
        hear(&monitor, "K1ABC", "KD0TST", "K1ABC GRID?", Speed::Fast, 2000);
        let m = lock(&monitor);
        assert_eq!(m.entries.iter().map(|e| e.from.as_str()).collect::<Vec<_>>(), ["KD0TST", "W9XYZ"]);
    }

    #[test]
    fn a_contact_starts_on_its_own_dial_after_the_last_one() {
        let monitor = Monitor::new(&std::env::temp_dir());
        lock(&monitor).begin(7_078_000);
        hear(&monitor, "K1ABC", "W9XYZ", "K1ABC SNR?", Speed::Fast, 1000);
        assert_eq!(lock(&monitor).contact_start("W9XYZ", 1100.0), Some(1000.0));
        lock(&monitor).begin(14_078_000);
        assert_eq!(lock(&monitor).contact_start("W9XYZ", 1100.0), None);
        hear(&monitor, "K1ABC", "W9XYZ", "K1ABC HEARTBEAT SNR -09", Speed::Fast, 1200);
        hear(&monitor, "K1ABC", "W9XYZ", "K1ABC HELLO", Speed::Fast, 1500);
        assert_eq!(lock(&monitor).contact_start("W9XYZ", 1600.0), Some(1500.0));
        lock(&monitor).logged("W9XYZ", 1600.0);
        assert_eq!(lock(&monitor).contact_start("W9XYZ", 1700.0), None);
    }

    #[test]
    fn a_message_cut_short_by_stopping_is_kept() {
        let monitor = Monitor::new(&std::env::temp_dir());
        lock(&monitor).begin(7_078_000);
        let frames = qso_js8::frames(qso_js8::Sender { call: "W9XYZ", grid: "EN61" }, "", "K1ABC THE NET MEETS ON WEDNESDAY", Speed::Fast);
        assert!(frames.len() > 1);
        let mut assembler = Assembler::default();
        let messages = assembler.add(Speed::Fast, 1000, &qso_js8::Decode { frame: frames[0], hz: 1500.0, snr: -7, dt: 0.0, quality: 0.9 });
        deliver(&assembler, &messages, &monitor, "K1ABC");
        assert!(lock(&monitor).lines.is_empty());
        assert!(lock(&monitor).arriving());
        lock(&monitor).end();
        assert!(lock(&monitor).lines[0].ends_with(" …\n"));
        // The clock set back ends it too.
        let messages = assembler.end(Speed::Fast);
        deliver(&assembler, &messages, &monitor, "K1ABC");
        assert_eq!(messages[0].state, State::Cut);
        assert!(!lock(&monitor).arriving());
    }

    #[test]
    fn messages_are_kept_in_a_file() {
        let dir = std::env::temp_dir().join(format!("qso-js8-file-{}", std::process::id()));
        let monitor = Monitor::new(&dir);
        lock(&monitor).lines.push("one\n".into());
        write_lines(&monitor);
        lock(&monitor).lines.push("two\n".into());
        write_lines(&monitor);
        assert_eq!(std::fs::read_to_string(dir.join("js8/messages.txt")).unwrap(), "one\ntwo\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dials_are_on_their_bands() {
        for p in PRESETS {
            assert_eq!(band(p.hz), p.id);
        }
    }
}

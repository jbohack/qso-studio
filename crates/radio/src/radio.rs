//! The radio over CAT: `Radio`.
//!
//! Any radio `rig` has a protocol for (Yaesu, Kenwood / Elecraft / Flex, Icom CI-V, the FT-817
//! family, and every Hamlib radio through rigctld). Never connects by itself: the port is opened
//! only when you press Connect, and not while WSJT-X is running (it owns the radio then).
//!
//! Threading:
//! - one CAT thread owns the port's read handle and does everything that waits for an answer
//!   (connect, polling, dial changes, the tuner, split checks), in order, from a command channel;
//! - writes go through a second handle to the same port, under the `io` lock, from any thread:
//!   `key_line` sends PTT straight to the radio instead of queueing behind a poll (a poll can
//!   wait up to 0.4 s for an answer), so the transmitter is keyed when the audio starts;
//! - what the radio reports is a `RadioStatus` behind its own lock, with a version number bumped
//!   on every change;
//! - callbacks (`on_split_problem`, `on_change`) run on a small events thread of their own, never
//!   under a lock and never holding up the CAT thread.

use crate::link::{Link, SerialLink, TcpLink};
use crate::rig::{self, hamlib, Port, Protocol, RigKind, RigSpec, TuneStart, Tuner};
use crate::{ports, safety, wsjtx_watch};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "lowercase")]
pub enum State {
    Disconnected,
    /// Connected, with the radio's model.
    Connected(String),
    /// Why connecting failed, or contact was lost.
    Failed(String),
}

impl State {
    pub fn is_connected(&self) -> bool {
        matches!(self, State::Connected(_))
    }
}

/// The highest readings during the current (or last) transmission.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct TxPeaks {
    pub po: i32,
    pub alc: i32,
    pub swr: Option<f64>,
    pub readings: u32,
    /// The SWR in the latest reading (None if that reading had none).
    pub last_swr: Option<f64>,
}

/// Everything the radio reports, as one snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RadioStatus {
    pub state: State,
    /// `state.is_connected()`, for JSON readers.
    pub connected: bool,
    pub dial_hz: u64,
    pub transmitting: bool,
    pub power_w: Option<i32>,
    pub swr: Option<f64>,
    /// The radio's power-output and ALC meters while transmitting, 0-100 % of the meter scale.
    pub po_meter: Option<i32>,
    pub alc_meter: Option<i32>,
    pub tx_peaks: TxPeaks,
    /// The radio's antenna tuner is tuning (CAT "AC" answers P3 = 2).
    pub tuner_tuning: bool,
    /// The radio is transmitting without QSO Studio keying it ("TX" answers 2): its tuner tuning,
    /// MOX, or the mic's PTT.
    pub transmitting_on_its_own: bool,
    pub rig_id: String,
    /// Test mode: no serial port at all; "PTT" only flips `transmitting`.
    pub simulated: bool,
}

impl Default for RadioStatus {
    fn default() -> Self {
        RadioStatus {
            state: State::Disconnected,
            connected: false,
            dial_hz: 0,
            transmitting: false,
            power_w: None,
            swr: None,
            po_meter: None,
            alc_meter: None,
            tx_peaks: TxPeaks::default(),
            tuner_tuning: false,
            transmitting_on_its_own: false,
            rig_id: String::new(),
            simulated: false,
        }
    }
}

/// How the transmitter is keyed. CAT is the default; RTS / DTR are for radios or setups that key
/// by a serial line (the FT-991A's Standard port, an interface cable); VOX leaves it to the radio,
/// which keys on the audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PttMethod {
    #[default]
    Cat,
    Rts,
    Dtr,
    Vox,
}

impl PttMethod {
    pub fn from_name(s: &str) -> Option<PttMethod> {
        [PttMethod::Cat, PttMethod::Rts, PttMethod::Dtr, PttMethod::Vox].into_iter().find(|m| m.name() == s.to_ascii_lowercase())
    }

    pub fn name(self) -> &'static str {
        match self {
            PttMethod::Cat => "cat",
            PttMethod::Rts => "rts",
            PttMethod::Dtr => "dtr",
            PttMethod::Vox => "vox",
        }
    }

    fn is_line(self) -> bool {
        matches!(self, PttMethod::Rts | PttMethod::Dtr)
    }
}

/// How to reach the radio.
#[derive(Debug, Clone, PartialEq)]
pub struct RigConfig {
    pub kind: RigKind,
    /// The serial port (a networked Hamlib model uses `address` instead).
    pub port: String,
    pub baud: u32,
    /// Icom CI-V address (None: found by asking).
    pub civ_address: Option<u8>,
    /// Hamlib's model number (`RigKind::Hamlib`).
    pub hamlib_model: u32,
    /// "host:port": a running rigctld (`RigKind::Rigctld`), or a networked Hamlib model (FLRig…).
    pub address: String,
    pub ptt: PttMethod,
    /// A separate port whose RTS / DTR keys the radio (None: the CAT port's own line).
    pub ptt_port: Option<String>,
}

impl Default for RigConfig {
    fn default() -> Self {
        RigConfig {
            kind: RigKind::Auto,
            port: String::new(),
            baud: 38_400,
            civ_address: None,
            hamlib_model: 0,
            address: String::new(),
            ptt: PttMethod::Cat,
            ptt_port: None,
        }
    }
}

impl RigConfig {
    /// Where the radio is, for messages ("cu.usbserial-01D137C10", "rigctld at 127.0.0.1:4532").
    pub fn place(&self) -> String {
        match self.kind {
            RigKind::Rigctld => format!("rigctld at {}", self.rigctld_address()),
            RigKind::Hamlib if self.port.is_empty() && !self.address.is_empty() => self.address.clone(),
            _ => ports::display_name(&self.port).to_string(),
        }
    }

    pub fn rigctld_address(&self) -> String {
        if self.address.trim().is_empty() {
            "127.0.0.1:4532".into()
        } else {
            self.address.trim().to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct RadioOptions {
    /// Where the receive dial is kept while it's moved for split, so a restart after a kill
    /// mid-transmission can put it back. None: not kept.
    pub restore_file: Option<PathBuf>,
    /// Install the crash-time unkey handlers on connect (signals, panic hook, atexit).
    pub safety_handlers: bool,
}

impl Default for RadioOptions {
    fn default() -> Self {
        RadioOptions {
            restore_file: Some(qso_common::paths::data_dir().join("split-restore-dial-hz.txt")),
            safety_handlers: true,
        }
    }
}

pub type TextCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// The default for `max_seconds`, the longest the transmitter stays keyed.
pub const DEFAULT_MAX_SECONDS: f64 = 16.0;
/// The longest an SSTV picture may keep the transmitter keyed: PD290, the longest mode, takes
/// 290.2 s with its VIS code, plus the relay lead and the tail.
pub const MAX_IMAGE_SECONDS: f64 = 300.0;

pub struct Radio {
    inner: Arc<Inner>,
    cat_thread: Option<JoinHandle<()>>,
    events_thread: Option<JoinHandle<()>>,
}

/// Idle physical readback from a completed CAT poll.
#[derive(Clone, Copy, Debug)]
pub struct ReceiveReading {
    pub hz: u64,
    pub generation: u64,
    pub at: Instant,
}

struct Published {
    receive: Option<ReceiveReading>,
    status: RadioStatus,
    /// Bumped by every connect and disconnect: a connect that finishes after a disconnect, or
    /// after a newer connect, mustn't mark the radio connected.
    generation: u64,
}

impl Published {
    fn set_state(&mut self, s: State) {
        self.status.connected = s.is_connected();
        self.status.state = s;
    }
}

struct Inner {
    published: Mutex<Published>,
    version: AtomicU64,
    change_pending: AtomicBool,
    io: Mutex<Io>,
    simulated: bool,
    cmd: Sender<Msg>,
    events: Sender<Event>,
    on_split_problem: Mutex<Option<TextCallback>>,
    on_change: Mutex<Option<ChangeCallback>>,
    ptt_config: Mutex<(PttMethod, Option<String>)>,
    opts: RadioOptions,
}

/// Guards serial writes and the PTT line state, which any thread may touch.
struct Io {
    writer: Option<Box<dyn Link>>,
    /// The radio's commands, once it has said what it is.
    proto: Option<Arc<dyn Protocol>>,
    /// A separate port whose RTS / DTR keys the radio (None: the CAT port's own lines, if used).
    ptt_line: Option<Box<dyn Link>>,
    ptt: PttMethod,
    /// This port is the one the crash-time handlers unkey.
    global: bool,
    cmd: Sender<Msg>,
    // Only the timer keys. A CAT check authorizes a single planned move.
    // Block further attempts after an unverified dial setting until a successful set or reconnect.
    dial_failed: bool,
    check_id: u64,
    checked: Option<(u64, i64, Instant)>,
    line_keyed: bool,
    /// QSO Studio keyed the radio and hasn't unkeyed it yet: its unkey is then confirmed (a lost
    /// frame is sent again). Never set for a radio keyed by someone else.
    keyed_by_us: bool,
    /// Tags CI-V readback so an old reply cannot affect a later key or connection.
    unkey_id: u64,
    confirming_unkey: bool,
    closing: bool,
    /// An unkey that couldn't be written: tried again on every poll until it is.
    unkey_owed: bool,
    receive_only: bool,
    tx_generation: u64,
    cat_mutations: usize,
    line_deadline: Option<Instant>,
    beacon_watch: Option<(u64, Instant)>,
    unkeyed_at: Option<Instant>,
    /// When the tuner was first seen tuning.
    tuner_since: Option<Instant>,
    own_tx: bool,
    /// Split operation, "Fake It" as in WSJT-X (Settings › Radio › Split operation): while
    /// transmitting, the dial is moved by `split_shift` Hz (a multiple of 500) so the Tx audio
    /// stays between 1500 and 2000 Hz, and moved back for receiving.
    split_shift: i64,
    /// The receive dial to come back to.
    rx_dial: u64,
    /// Bumped on every move: a poll's FA read across one is dropped.
    shift_gen: u64,
    /// The radio may answer FA with the old dial just after a move.
    moved_at: Option<Instant>,
    /// Moved back but not yet read back: don't learn the dial.
    restore_pending: bool,
    /// The radio didn't follow a move: no split until reconnected.
    split_failed: bool,
}

enum Msg {
    /// `silent`: the message when nothing answers.
    Connect { gen: u64, spec: RigSpec, silent: String, open: Opener },
    Disconnect(Option<Sender<()>>),
    SetDial(u64),
    AutoTune,
    PollFaster(f64),
    At(Instant, Task),
    Persist(Option<u64>),
    Shutdown,
}

#[derive(Debug, Clone, Copy)]
enum KeyGuard {
    Exact(u64, f64),
    Beacon(u64),
}

#[derive(Debug, Clone, Copy)]
enum Task {
    CheckTx { id: u64, dial: u64, shift: i64, expires: Instant, exact: bool, beacon: bool },
    RestoreDial(u32),
    VerifyMove(i64, u32),
    /// Wakes the CAT thread when the PTT watchdog is due.
    Watchdog,
    /// Checks our own unkey took (attempt number): sends it again if the radio still reads keyed.
    ConfirmUnkey(u64, u32),
}

enum Event {
    Changed,
    Problem(String),
    Quit,
}

type Opener = Box<dyn FnOnce() -> Result<Opened, String> + Send>;

struct Opened {
    cat: Box<dyn Link>,
    ptt_line: Option<Box<dyn Link>>,
    ptt: PttMethod,
    /// The rigctld started for this radio (stopped when the port closes).
    daemon: Option<hamlib::Daemon>,
}

/// Delay before asking the radio whether an unkey took, and between at most two repeats.
/// CAT read timeouts can extend the confirmation past these delays.
const CONFIRM_FIRST: Duration = Duration::from_millis(80);
const CONFIRM_REPEAT: Duration = Duration::from_millis(100);
const CONFIRM_MAX_REPEATS: u32 = 2;

fn elapsed(t: Option<Instant>) -> Duration {
    t.map(|t| t.elapsed()).unwrap_or(Duration::MAX)
}

/// A caller's number of seconds as a Duration, within an hour. A NaN (a bad time calculation
/// upstream) must not panic inside `Duration::from_secs_f64` with the radio locked, or leave
/// the transmitter with no time limit: it gets the default limit.
fn limit_seconds(seconds: f64) -> Duration {
    let s = if seconds.is_nan() { DEFAULT_MAX_SECONDS } else { seconds.clamp(0.0, 3600.0) };
    Duration::from_secs_f64(s)
}

fn shifted(hz: u64, shift: i64) -> u64 {
    (hz as i64 + shift).max(0) as u64
}

impl Io {
    /// Writes a command; the caller holds `io`.
    fn send_locked(&mut self, b: &[u8]) -> bool {
        match self.writer.as_mut() {
            Some(w) => w.write_all(b).is_ok(),
            None => false,
        }
    }

    /// The command that sets the dial (empty before the radio is known).
    fn freq_cmd(&self, hz: u64) -> Vec<u8> {
        self.proto.as_ref().map(|p| p.set_freq(hz)).unwrap_or_default()
    }

    fn send_freq_locked(&mut self, hz: u64) -> bool {
        let cmd = self.freq_cmd(hz);
        !cmd.is_empty() && self.send_locked(&cmd)
    }

    fn ptt_locked(&mut self, on: bool) -> bool {
        match self.ptt {
            PttMethod::Cat => {
                self.proto.as_ref().map(|p| p.ptt(on)).is_some_and(|cmd| self.send_locked(&cmd))
            }
            PttMethod::Vox => true,
            PttMethod::Rts | PttMethod::Dtr => {
                let dtr = self.ptt == PttMethod::Dtr;
                let link = match self.ptt_line.as_mut() {
                    Some(l) => Some(l),
                    None => self.writer.as_mut(),
                };
                link.is_some_and(|l| if dtr { l.set_dtr(on) } else { l.set_rts(on) }.is_ok())
            }
        }
    }

    fn schedule(&self, after: Duration, task: Task) {
        let _ = self.cmd.send(Msg::At(Instant::now() + after, task));
    }

    /// Arms (or clears) the crash-time restore of the receive dial. The caller holds `io`.
    fn arm_restore(&mut self, hz: Option<u64>) {
        if self.global {
            match hz {
                Some(h) => safety::arm_restore(Some(&self.freq_cmd(h))),
                None => safety::arm_restore(None),
            }
        }
        let _ = self.cmd.send(Msg::Persist(hz));
    }

    fn beacon_ready(&self) -> bool {
        !self.receive_only && !self.line_keyed && !self.own_tx && self.tuner_since.is_none()
            && !self.dial_failed && !self.split_failed && self.split_shift == 0 && !self.restore_pending
            && self.cat_mutations == 0 && self.ptt != PttMethod::Vox
    }

    fn cancel_check(&mut self) {
        if self.split_shift != 0 {
            self.unkey_locked(false);
        } else {
            self.check_id += 1;
            self.checked = None;
        }
    }

    /// Unkeys and, if the dial was moved for split, moves it back: right away when the port is
    /// about to close, otherwise 0.1 s later (the FT-991 can miss a frequency change sent right
    /// after TX0) and read back. The caller holds `io`.
    fn unkey_locked(&mut self, immediate: bool) {
        self.check_id += 1;
        self.checked = None;
        let confirm = self.keyed_by_us && self.ptt == PttMethod::Cat
            && self.proto.as_ref().is_some_and(|p| p.resends_lost_unkey());
        let wrote = self.ptt_locked(false);
        self.unkey_owed = !confirm && !wrote && self.writer.is_some();
        // A CI-V off frame can be lost despite a successful write. Keep ownership until
        // readback so disconnect can finish the release even if it overtakes the check.
        if confirm && !self.confirming_unkey && !immediate {
            self.confirming_unkey = true;
            self.schedule(CONFIRM_FIRST, Task::ConfirmUnkey(self.unkey_id, 0));
        } else if !confirm {
            self.keyed_by_us = false;
        }
        if self.split_shift == 0 && !(immediate && self.restore_pending) {
            return;
        }
        self.split_shift = 0;
        self.shift_gen += 1;
        self.moved_at = Some(Instant::now());
        self.restore_pending = true;
        if !confirm {
            if immediate {
                self.restore_on_close();
            } else {
                self.schedule(Duration::from_millis(100), Task::RestoreDial(1));
            }
        }
    }

    fn restore_on_close(&mut self) {
        if self.restore_pending && self.rx_dial > 0 {
            thread::sleep(Duration::from_millis(100));
            if self.send_freq_locked(self.rx_dial) {
                self.arm_restore(None);
            }
        }
    }

    /// When the PTT watchdog is next due: the transmission's time limit, or a beacon's next
    /// confirmation from its station.
    fn watchdog_due(&self) -> Option<Instant> {
        let beacon = self.beacon_watch.map(|(_, d)| d);
        match (self.line_deadline, beacon) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The PTT watchdog: unkeys once it's due. True if it did. The caller holds `io`.
    fn watchdog_locked(&mut self) -> bool {
        if self.writer.is_none() || self.watchdog_due().is_none_or(|d| Instant::now() < d) {
            return false;
        }
        self.line_keyed = false;
        self.line_deadline = None;
        self.beacon_watch = None;
        self.unkey_locked(false);
        true
    }
}

impl Inner {
    fn io(&self) -> MutexGuard<'_, Io> {
        self.io.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn published(&self) -> MutexGuard<'_, Published> {
        self.published.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes what's published; `f` says whether anything changed. Only what changed counts:
    /// every bump redraws whoever watches.
    fn update(&self, f: impl FnOnce(&mut Published) -> bool) {
        let changed = f(&mut self.published());
        if changed {
            self.changed();
        }
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        if !self.change_pending.swap(true, Ordering::SeqCst) {
            let _ = self.events.send(Event::Changed);
        }
    }

    fn problem(&self, text: impl Into<String>) {
        let _ = self.events.send(Event::Problem(text.into()));
    }

    fn send(&self, b: &[u8]) -> bool {
        self.io().send_locked(b)
    }

    fn is_connected(&self) -> bool {
        self.published().status.state.is_connected()
    }

    /// Runs the PTT watchdog and publishes its unkey. Also run before every CAT command, so a
    /// slow poll (several commands, each up to 0.4 s, 1.5 s through rigctld) can't hold the
    /// transmitter past its time.
    fn watchdog(&self) {
        let unkeyed = self.io().watchdog_locked();
        if unkeyed {
            self.update(|p| {
                let ch = p.status.transmitting;
                p.status.transmitting = false;
                ch
            });
        }
    }
}

impl Default for Radio {
    fn default() -> Self {
        Self::new()
    }
}

impl Radio {
    pub fn new() -> Radio {
        Self::with_options(RadioOptions::default())
    }

    /// A virtual radio whose transport cannot be replaced by a real one.
    pub fn new_simulated(dial_hz: u64) -> Radio {
        let opts = RadioOptions { restore_file: None, safety_handlers: false };
        Self::create(opts, Some(dial_hz))
    }

    pub fn with_options(opts: RadioOptions) -> Radio {
        Self::create(opts, None)
    }

    fn create(opts: RadioOptions, simulated_dial: Option<u64>) -> Radio {
        let mut published = Published { status: RadioStatus::default(), generation: 0, receive: None };
        if let Some(dial_hz) = simulated_dial {
            published.status.simulated = true;
            published.status.dial_hz = dial_hz;
            published.status.rig_id = "Simulated radio".into();
            published.set_state(State::Connected(published.status.rig_id.clone()));
        }
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let inner = Arc::new(Inner {
            published: Mutex::new(published),
            version: AtomicU64::new(1),
            change_pending: AtomicBool::new(false),
            io: Mutex::new(Io {
                writer: None,
                proto: None,
                ptt_line: None,
                ptt: PttMethod::Cat,
                global: false,
                cmd: cmd_tx.clone(),
                dial_failed: false,
                check_id: 0,
                checked: None,
                line_keyed: false,
                keyed_by_us: false,
                unkey_id: 0,
                confirming_unkey: false,
                closing: false,
                unkey_owed: false,
                receive_only: false,
                tx_generation: 0,
                cat_mutations: 0,
                line_deadline: None,
                beacon_watch: None,
                unkeyed_at: None,
                tuner_since: None,
                own_tx: false,
                split_shift: 0,
                rx_dial: 0,
                shift_gen: 0,
                moved_at: None,
                restore_pending: false,
                split_failed: false,
            }),
            simulated: simulated_dial.is_some(),
            cmd: cmd_tx,
            events: ev_tx,
            on_split_problem: Mutex::new(None),
            on_change: Mutex::new(None),
            ptt_config: Mutex::new((PttMethod::Cat, None)),
            opts,
        });
        let cat = Cat::new(inner.clone(), cmd_rx);
        let cat_thread = thread::Builder::new().name("qso-radio-cat".into()).spawn(move || cat.run()).ok();
        let ev_inner = inner.clone();
        let events_thread = thread::Builder::new()
            .name("qso-radio-events".into())
            .spawn(move || events_loop(ev_inner, ev_rx))
            .ok();
        Radio { inner, cat_thread, events_thread }
    }

    // MARK: Published

    /// A snapshot of everything published.
    pub fn status(&self) -> RadioStatus {
        self.inner.published().status.clone()
    }

    /// Bumped whenever `status()` changes.
    pub fn version(&self) -> u64 {
        self.inner.version.load(Ordering::SeqCst)
    }

    pub fn state(&self) -> State {
        self.inner.published().status.state.clone()
    }
    pub fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    pub fn dial_hz(&self) -> u64 {
        self.inner.published().status.dial_hz
    }
    pub fn transmitting(&self) -> bool {
        self.inner.published().status.transmitting
    }
    pub fn power_w(&self) -> Option<i32> {
        self.inner.published().status.power_w
    }
    pub fn swr(&self) -> Option<f64> {
        self.inner.published().status.swr
    }
    pub fn po_meter(&self) -> Option<i32> {
        self.inner.published().status.po_meter
    }
    pub fn alc_meter(&self) -> Option<i32> {
        self.inner.published().status.alc_meter
    }
    pub fn tx_peaks(&self) -> TxPeaks {
        self.inner.published().status.tx_peaks
    }
    /// Dry runs: a meter reading from the simulated radio while it "transmits".
    pub fn simulate_reading(&self, swr: f64) {
        if !self.simulated() {
            return;
        }
        self.inner.update(|p| {
            if !p.status.transmitting {
                return false;
            }
            p.status.swr = Some(swr);
            let t = &mut p.status.tx_peaks;
            t.swr = Some(t.swr.unwrap_or(0.0).max(swr));
            t.last_swr = Some(swr);
            t.readings += 1;
            true
        });
    }
    pub fn tuner_tuning(&self) -> bool {
        self.inner.published().status.tuner_tuning
    }
    pub fn transmitting_on_its_own(&self) -> bool {
        self.inner.published().status.transmitting_on_its_own
    }
    pub fn rig_id(&self) -> String {
        self.inner.published().status.rig_id.clone()
    }
    pub fn simulated(&self) -> bool {
        self.inner.simulated
    }

    /// The receive dial is known and the radio follows split moves, so a transmission can use split.
    pub fn split_ready(&self) -> bool {
        let io = self.inner.io();
        !self.simulated() && io.writer.is_some() && io.rx_dial > 0 && !io.split_failed
    }

    /// True while the radio is busy transmitting by itself (its tuner, say): QSO Studio mustn't key
    /// over it. A tuner that still reads "tuning" after 30 s no longer holds transmissions back.
    pub fn busy_on_its_own(&self) -> bool {
        let io = self.inner.io();
        io.own_tx || io.tuner_since.is_some_and(|t| t.elapsed() < Duration::from_secs(30))
    }

    /// Told (on the radio's events thread) when the radio didn't follow a split dial move, or
    /// refused to tune.
    pub fn set_on_split_problem(&self, f: Option<TextCallback>) {
        *self.inner.on_split_problem.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// Told (on the radio's events thread) after `status()` changes; several changes in a row
    /// may come as one call.
    pub fn set_on_change(&self, f: Option<ChangeCallback>) {
        *self.inner.on_change.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// How to key the transmitter for `connect_link` (tests); `connect` takes it from its
    /// `RigConfig`. `ptt_port`: a separate port whose RTS or DTR keys the radio; None: the CAT
    /// port's own line.
    pub fn set_ptt_method(&self, method: PttMethod, ptt_port: Option<String>) {
        *self.inner.ptt_config.lock().unwrap_or_else(|e| e.into_inner()) = (method, ptt_port.filter(|p| !p.trim().is_empty()));
    }

    /// The serial ports to offer.
    pub fn ports() -> Vec<String> {
        ports::ports()
    }

    /// WSJT-X is running and owns the radio.
    pub fn wsjtx_running() -> bool {
        wsjtx_watch::wsjtx_running()
    }

    // MARK: Connect

    pub fn connect(&self, cfg: &RigConfig) {
        if self.simulated() {
            self.inner.update(|p| {
                p.generation += 1;
                p.set_state(State::Connected(p.status.rig_id.clone()));
                true
            });
            return;
        }
        if Self::wsjtx_running() {
            self.inner.update(|p| {
                p.set_state(State::Failed("WSJT-X is running and owns the radio. Quit WSJT-X first.".into()));
                true
            });
            return;
        }
        if self.inner.opts.safety_handlers {
            safety::install();
        }
        let label = match cfg.kind {
            RigKind::Hamlib => hamlib::model(cfg.hamlib_model).map(|m| m.display()).unwrap_or_else(|| format!("Hamlib model {}", cfg.hamlib_model)),
            _ => String::new(),
        };
        let spec = RigSpec { kind: cfg.kind, civ_address: cfg.civ_address, hamlib_label: label };
        let silent = match cfg.kind {
            RigKind::Fx4cr => format!("No F5BUD V2 reply on {}. Check the FX-4CR CAT port (CH340), 115200 baud and firmware.", cfg.place()),
            RigKind::Hamlib => "No answer from the radio through Hamlib: check the model, port and baud rate".to_string(),
            RigKind::Rigctld => format!("No answer from the radio through {}", cfg.place()),
            _ => format!("No answer from the radio on {} at {} baud", cfg.place(), cfg.baud),
        };
        let cfg = cfg.clone();
        self.start_connect(spec, silent, Box::new(move || open(&cfg)));
    }

    /// Connects over any link (tests use an in-memory radio). No WSJT-X check, no handlers.
    pub fn connect_link(&self, name: &str, baud: u32, link: Box<dyn Link>) {
        self.connect_link_as(RigKind::Auto, name, baud, link);
    }

    /// As `connect_link`, speaking `kind`'s commands.
    pub fn connect_link_as(&self, kind: RigKind, name: &str, baud: u32, link: Box<dyn Link>) {
        let ptt = self.inner.ptt_config.lock().unwrap_or_else(|e| e.into_inner()).0;
        let silent = format!("No answer from the radio on {} at {baud} baud", ports::display_name(name));
        let spec = RigSpec { kind, ..RigSpec::default() };
        self.start_connect(spec, silent, Box::new(move || Ok(Opened { cat: link, ptt_line: None, ptt, daemon: None })));
    }

    fn start_connect(&self, spec: RigSpec, silent: String, open: Opener) {
        if self.simulated() {
            return;
        }
        let gen = {
            let mut p = self.inner.published();
            p.generation += 1;
            p.generation
        };
        let _ = self.inner.cmd.send(Msg::Connect { gen, spec, silent, open });
    }

    pub fn disconnect(&self) {
        self.request_disconnect(None);
    }

    /// Requests disconnect and signals when the CAT worker has released its handles.
    pub fn disconnect_with_completion(&self) -> Receiver<()> {
        let (done, completion) = mpsc::channel();
        self.request_disconnect(Some(done));
        completion
    }

    fn request_disconnect(&self, done: Option<Sender<()>>) {
        if self.simulated() {
            self.inner.update(|p| {
                p.generation += 1;
                p.set_state(State::Disconnected);
                p.status.transmitting = false;
                true
            });
            self.key_line(false, 0.0, 0);
            if let Some(done) = done {
                let _ = done.send(());
            }
            return;
        }
        self.inner.update(|p| {
            p.generation += 1;
            p.status.tuner_tuning = false;
            p.status.transmitting_on_its_own = false;
            p.set_state(State::Disconnected);
            p.status.transmitting = false;
            p.status.dial_hz = 0;
            true
        });
        {
            let mut io = self.inner.io();
            io.own_tx = false;
            io.tuner_since = None;
        }
        let _ = self.inner.cmd.send(Msg::Disconnect(done));
    }

    // MARK: Commands

    /// Acquire the receive-only gate under the same lock that dispatches key-on.
    pub fn begin_receive_only(&self) -> bool {
        let p = self.inner.published();
        let mut io = self.inner.io();
        if !p.status.connected || p.status.transmitting || io.line_keyed || io.own_tx || io.tuner_since.is_some()
            || io.split_shift != 0 || io.restore_pending || io.split_failed || io.cat_mutations != 0 || io.receive_only
        {
            return false;
        }
        // Retire any queued FX-4CR preflight before it can shift the dial.
        // A split already in progress was rejected above.
        io.cancel_check();
        io.receive_only = true;
        io.tx_generation = io.tx_generation.wrapping_add(1);
        true
    }

    pub fn end_receive_only(&self) {
        let mut io = self.inner.io();
        if io.receive_only {
            // A request captured during listening must also stay invalid after release.
            io.tx_generation = io.tx_generation.wrapping_add(1);
            io.receive_only = false;
        }
    }

    pub fn tx_generation(&self) -> u64 {
        self.inner.io().tx_generation
    }

    /// A physical idle readback, or a synchronous observation from a simulated radio.
    pub fn receive_reading(&self) -> Option<ReceiveReading> {
        let p = self.inner.published();
        if !p.status.connected || p.status.transmitting || p.status.dial_hz == 0 {
            return None;
        }
        let io = self.inner.io();
        if io.line_keyed || io.own_tx || io.tuner_since.is_some() || io.cat_mutations != 0
            || io.split_shift != 0 || io.restore_pending || io.split_failed
        {
            return None;
        }
        if self.simulated() {
            return Some(ReceiveReading { hz: p.status.dial_hz, generation: p.generation, at: Instant::now() });
        }
        p.receive.filter(|r| {
            r.generation == p.generation && r.hz == p.status.dial_hz &&
                r.at.elapsed() <= Duration::from_secs(3) && io.moved_at.is_none_or(|moved| r.at > moved)
        })
    }

    /// Change only the simulated dial, with a current receive-only lease.
    pub fn scout_simulate_dial(&self, generation: u64, hz: u64) -> bool {
        if !self.simulated() {
            return false;
        }
        let mut moved = false;
        self.inner.update(|p| {
            if p.generation != generation || !p.status.connected || !self.inner.io().receive_only {
                return false;
            }
            p.status.dial_hz = hz;
            moved = true;
            true
        });
        moved
    }

    /// Band Scout's dial change: only with its current receive-only lease, while nothing is or may
    /// be transmitting and the dial isn't shifted for split. The simulated radio moves at once; a
    /// real one is told over CAT and confirmed by the next idle readback (`receive_reading`
    /// ignores readings from before the move). False: the operator sets the dial by hand.
    pub fn scout_set_dial(&self, generation: u64, hz: u64) -> bool {
        if self.simulated() {
            return self.scout_simulate_dial(generation, hz);
        }
        let p = self.inner.published();
        let mut io = self.inner.io();
        if p.generation != generation || !p.status.connected || p.status.transmitting || !io.receive_only
            || io.line_keyed || io.own_tx || io.tuner_since.is_some() || io.split_shift != 0 || io.restore_pending
            || io.split_failed || io.writer.is_none() || io.proto.is_none()
        {
            return false;
        }
        io.cat_mutations += 1;
        if self.inner.cmd.send(Msg::SetDial(hz)).is_err() {
            io.cat_mutations -= 1;
            return false;
        }
        true
    }

    fn queue_mutation(&self, msg: Msg) {
        let mut io = self.inner.io();
        if !io.receive_only {
            if matches!(msg, Msg::SetDial(_)) && io.proto.as_ref().is_some_and(|p| p.is_fx4cr()) && !io.line_keyed {
                io.cancel_check();
            }
            io.cat_mutations += 1;
            if self.inner.cmd.send(msg).is_err() {
                io.cat_mutations -= 1;
            }
        }
    }

    /// Sets the dial (and the data mode: DATA-USB, USB-D…). Mid-transmission with the dial moved for split, the move is
    /// kept and the dial comes back to `hz`.
    pub fn set_dial(&self, hz: u64) {
        if !self.inner.is_connected() {
            return;
        }
        if self.simulated() {
            self.inner.update(|p| {
                if self.inner.io().receive_only {
                    return false;
                }
                let ch = p.status.dial_hz != hz;
                p.status.dial_hz = hz;
                ch
            });
            return;
        }
        self.queue_mutation(Msg::SetDial(hz));
    }

    /// Keys or unkeys the transmitter. `max_seconds` is a hard limit: the radio is unkeyed then
    /// even if nothing else does it.
    pub fn ptt(&self, on: bool, max_seconds: f64, split_shift: i64) {
        self.key_line(on, max_seconds, split_shift);
    }

    /// FX-4CR callers must use plan_key followed by scheduled_key_with_check for key-up.
    /// Keys or unkeys right now, from any thread. The command goes straight to the radio rather
    /// than waiting behind polling (a poll can wait up to 0.4 s for an answer), so the transmitter
    /// is keyed when the audio starts, as WSJT-X does.
    /// With `split_shift` (split, Fake It), the dial is moved by that many Hz before keying, as
    /// WSJT-X does, and back after unkeying.
    pub fn key_line(&self, on: bool, max_seconds: f64, split_shift: i64) {
        self.key_line_checked(on, max_seconds, split_shift, None, None, None);
    }

    /// Prepare a one-shot key request for this connection only. A true result
    /// means the software accepted the request, not that RF was measured.
    pub fn scheduled_key(self: &Arc<Self>, max_seconds: f64, split_shift: i64) -> impl FnOnce() -> bool + Send + 'static {
        self.scheduled_key_with_check(max_seconds, split_shift, None)
    }

    /// Require both the original connection and, on the FX-4CR, the latest CAT readback.
    pub fn scheduled_key_with_check(
        self: &Arc<Self>, max_seconds: f64, shift: i64, ticket: Option<u64>,
    ) -> impl FnOnce() -> bool + Send + 'static {
        self.key_request(max_seconds, shift, ticket, None)
    }

    /// Only keys an intact-frame transmission with verified CAT and sufficient audio lead.
    pub fn scheduled_exact_key(
        self: &Arc<Self>, max_seconds: f64, shift: i64, ticket: Option<u64>, dial: u64, latest: f64,
    ) -> impl FnOnce() -> bool + Send + 'static {
        self.key_request(max_seconds, shift, ticket, Some((dial, latest)))
    }

    fn key_request(
        self: &Arc<Self>, max_seconds: f64, shift: i64, ticket: Option<u64>, exact: Option<(u64, f64)>,
    ) -> impl FnOnce() -> bool + Send + 'static {
        let radio = self.clone();
        // Capture both the connection and the receive-only lease generation.
        // A job issued before a survey must not key even after it ends.
        let expected = {
            let state = self.inner.published();
            (state.generation, self.tx_generation())
        };
        move || radio.key_line_checked(true, max_seconds, shift, Some(expected), ticket, exact.map(|(d, t)| KeyGuard::Exact(d, t)))
    }

    pub fn is_fx4cr(&self) -> bool {
        self.inner.io().proto.as_ref().is_some_and(|p| p.is_fx4cr())
    }

    /// Reserve a CAT check before PTT. No port waits on the caller's thread.
    /// Present the ticket at key-up or cancel it when the plan changes.
    pub fn plan_key(&self, dial: u64, shift: i64, until_key: Duration) -> Option<u64> {
        self.plan_check(dial, shift, until_key, false)
    }

    pub fn plan_exact_key(&self, dial: u64, shift: i64, until_key: Duration) -> Option<u64> {
        self.plan_check(dial, shift, until_key, true)
    }

    fn plan_check(&self, dial: u64, shift: i64, until_key: Duration, exact: bool) -> Option<u64> {
        let mut io = self.inner.io();
        if io.receive_only || (!io.proto.as_ref()?.is_fx4cr() && !exact) {
            return None;
        }
        if !io.line_keyed && io.split_shift != 0 {
            io.cancel_check();
        }
        io.check_id += 1;
        io.checked = None;
        let id = io.check_id;
        let expires = Instant::now() + until_key + Duration::from_millis(100);
        io.schedule(until_key.saturating_sub(Duration::from_millis(150)), Task::CheckTx { id, dial, shift, expires, exact, beacon: false });
        Some(id)
    }

    /// The identity of the current CAT connection, used to stop a beacon even
    /// if a reconnect completed between station ticks.
    pub fn connection_generation(&self) -> u64 {
        self.inner.published().generation
    }

    /// Prepare a fresh readback of the operator's dial, with no CAT dial writes.
    /// Voice-operated PTT cannot enforce cancellation and is excluded.
    pub fn plan_beacon_key(&self, dial: u64, until_key: Duration) -> Option<u64> {
        let state = self.inner.published();
        let mut io = self.inner.io();
        if !state.status.connected || state.status.dial_hz != dial || dial == 0
            || !io.beacon_ready()
            || (!self.simulated() && io.proto.as_ref().is_none_or(|p| !p.reads_own_tx()))
        {
            return None;
        }
        io.check_id += 1;
        io.checked = None;
        let id = io.check_id;
        let expires = Instant::now() + until_key + Duration::from_millis(100);
        if self.simulated() {
            // No radio was read, so nothing goes stale: the station's own limit on late keying applies.
            io.checked = Some((dial, 0, expires + Duration::from_secs(2)));
        } else {
            io.schedule(until_key.saturating_sub(Duration::from_millis(650)), Task::CheckTx {
                id, dial, shift: 0, expires, exact: false, beacon: true,
            });
        }
        Some(id)
    }

    pub fn scheduled_beacon_key(
        self: &Arc<Self>, dial: u64, max_seconds: f64, ticket: u64,
    ) -> impl FnOnce() -> bool + Send + 'static {
        // WSPR-2 occupies 110.6 seconds, plus the relay lead and the tail.
        // This independent ceiling also covers a lost station or timing task.
        self.supervised_key(dial, max_seconds.min(113.0), ticket)
    }

    /// An SSTV picture: keyed like a WSPR frame (a fresh simplex readback first, the dial confirmed
    /// throughout and the station's heartbeat every 2 s), for as long as the picture lasts.
    pub fn scheduled_image_key(
        self: &Arc<Self>, dial: u64, max_seconds: f64, ticket: u64,
    ) -> impl FnOnce() -> bool + Send + 'static {
        self.supervised_key(dial, max_seconds.min(MAX_IMAGE_SECONDS), ticket)
    }

    fn supervised_key(self: &Arc<Self>, dial: u64, bounded_seconds: f64, ticket: u64) -> impl FnOnce() -> bool + Send + 'static {
        let radio = self.clone();
        let expected = (self.connection_generation(), self.tx_generation());
        move || radio.key_line_checked(true, bounded_seconds, 0, Some(expected), Some(ticket), Some(KeyGuard::Beacon(dial)))
    }

    /// When the transmitter's hard keying limit runs out.
    #[cfg(test)]
    pub(crate) fn key_deadline(&self) -> Option<Instant> {
        self.inner.io().line_deadline
    }

    /// A live station must confirm the same dial throughout a WSPR frame.
    pub fn refresh_beacon_watchdog(&self, dial: u64) -> bool {
        let state = self.inner.published();
        let mut io = self.inner.io();
        if !io.line_keyed || !state.status.connected || state.status.dial_hz != dial {
            return false;
        }
        if let Some((want, deadline)) = &mut io.beacon_watch {
            if *want == dial && Instant::now() < *deadline {
                *deadline = Instant::now() + Duration::from_secs(2);
                return true;
            }
        }
        false
    }

    pub fn cancel_check(&self, ticket: Option<u64>) {
        let Some(ticket) = ticket else { return };
        let mut io = self.inner.io();
        if ticket == io.check_id && !io.line_keyed {
            io.cancel_check();
        }
    }

    fn key_line_checked(
        &self, on: bool, max_seconds: f64, shift: i64, expected: Option<(u64, u64)>, ticket: Option<u64>, guard: Option<KeyGuard>,
    ) -> bool {
        let simulated = self.simulated();
        let (exact, beacon_dial) = match guard {
            Some(KeyGuard::Exact(dial, latest)) => (Some((dial, latest)), None),
            Some(KeyGuard::Beacon(dial)) => (None, Some(dial)),
            None => (None, None),
        };
        // State and command together under one lock, so two threads keying and unkeying at once
        // can't leave the radio keyed with no watchdog deadline.
        let generation = {
            // A timer can fire after disconnect or loss of contact. Take the
            // locks in connect's order, then release published before any I/O.
            // A release must always be allowed, even on a failed link.
            let state = on.then(|| self.inner.published());
            if state.as_ref().is_some_and(|p| !p.status.connected || expected.is_some_and(|(g, _)| g != p.generation)) {
                return false;
            }
            let mut io = self.inner.io();
            if on && (io.closing || io.receive_only || expected.is_some_and(|(_, g)| io.tx_generation != g)) {
                return false;
            }
            if let Some((dial, latest)) = exact {
                if qso_common::now() > latest || !state.as_ref().is_some_and(|p| p.status.dial_hz == dial)
                    || (!simulated && (ticket.is_none() || io.cat_mutations != 0 || io.dial_failed))
                {
                    if ticket == Some(io.check_id) && !io.line_keyed {
                        io.cancel_check();
                    }
                    return false;
                }
            }
            if let Some(dial) = beacon_dial {
                if !io.beacon_ready() || state.as_ref().is_none_or(|p| p.status.dial_hz != dial) {
                    return false;
                }
            }
            let generation = state.map(|p| p.generation);
            if on && !simulated && io.proto.is_none() {
                return false;
            }
            if on && (ticket.is_some() || io.proto.as_ref().is_some_and(|p| p.is_fx4cr())) {
                if ticket != Some(io.check_id) || io.line_keyed {
                    return false;
                }
                if !io.checked.take().is_some_and(|(dial, offset, expires)| {
                    (dial == io.rx_dial || simulated && beacon_dial == Some(dial))
                        && beacon_dial.is_none_or(|want| want == dial)
                        && shift == offset && shift == io.split_shift && Instant::now() < expires
                }) {
                    io.cancel_check();
                    return false;
                }
            }
            if on && !simulated && shift != 0 && (io.rx_dial == 0 || io.split_failed) {
                // The audio was made for a moved dial that can't be moved now: sending it unmoved
                // would put the signal up to 1.5 kHz off. Don't key.
                drop(io);
                self.inner.problem("Transmission skipped: the radio's dial couldn't be moved for split.");
                return false;
            }
            let was_keyed = io.line_keyed;
            io.line_keyed = on;
            io.beacon_watch = beacon_dial.map(|dial| (dial, Instant::now() + Duration::from_secs(2)));
            io.line_deadline = on.then(|| Instant::now() + limit_seconds(max_seconds));
            if !on {
                io.unkeyed_at = Some(Instant::now());
            } else if let Some(due) = io.watchdog_due().filter(|_| !simulated) {
                io.schedule(due.saturating_duration_since(Instant::now()), Task::Watchdog);
            }
            if !simulated {
                if on {
                    // The dial first, then PTT: the radio never transmits while its frequency changes.
                    let moving = shift != io.split_shift;
                    let dial_sent = if moving {
                        if was_keyed {
                            io.ptt_locked(false);
                            thread::sleep(Duration::from_millis(100));
                        }
                        // Armed before the move: a crash just after it still puts the dial back.
                        if shift != 0 {
                            let rx = io.rx_dial;
                            io.arm_restore(Some(rx));
                        }
                        let to = shifted(io.rx_dial, shift);
                        let sent = io.send_freq_locked(to);
                        // A partly written move can still need to be undone.
                        if sent || shift != 0 {
                            io.split_shift = shift;
                        }
                        io.shift_gen += 1;
                        io.moved_at = Some(Instant::now());
                        io.restore_pending = false;
                        sent
                    } else {
                        true
                    };
                    let key_problem = if !dial_sent {
                        io.split_failed = true;
                        Some("Transmission skipped: the radio's dial couldn't be moved for split.")
                    } else {
                        io.unkey_id = io.unkey_id.wrapping_add(1);
                        io.confirming_unkey = false;
                        // A partial PTT write can still key the radio.
                        io.keyed_by_us = true;
                        (!io.ptt_locked(true)).then_some("Transmission skipped: the radio couldn't be keyed.")
                    };
                    if let Some(problem) = key_problem {
                        io.line_keyed = false;
                        io.line_deadline = None;
                        io.beacon_watch = None;
                        io.unkey_locked(false);
                        drop(io);
                        self.inner.update(|p| {
                            let ch = p.status.transmitting;
                            p.status.transmitting = false;
                            ch
                        });
                        self.inner.problem(problem);
                        return false;
                    }
                    if moving {
                        // Back on the receive dial: nothing to restore any more.
                        if shift == 0 {
                            io.arm_restore(None);
                        }
                        io.schedule(Duration::from_millis(80), Task::VerifyMove(shift, 1));
                    }
                } else {
                    io.unkey_locked(false);
                }
            }
            generation
        };
        let mut accepted = false;
        self.inner.update(|p| {
            if generation.is_some_and(|g| !p.status.connected || p.generation != g) {
                return false;
            }
            accepted = true;
            let mut ch = false;
            if on && !p.status.transmitting {
                p.status.tx_peaks = TxPeaks::default();
                ch = true;
            }
            if p.status.transmitting != on {
                // unkeyed several times per Tx: publish once
                p.status.transmitting = on;
                ch = true;
            }
            ch
        });
        accepted
    }

    /// Starts the radio's automatic antenna tuner (it transmits briefly to tune).
    pub fn auto_tune(&self) {
        if !self.inner.is_connected() || self.simulated() {
            return;
        }
        self.queue_mutation(Msg::AutoTune);
    }

    /// Polls every 0.25 s for a while (an antenna tuner retuning from memory can be done in
    /// under a second), then back to once a second.
    pub fn poll_faster(&self, seconds: f64) {
        let _ = self.inner.cmd.send(Msg::PollFaster(seconds));
    }
}

/// Unkeys (and puts a split dial back), closes the port and stops the threads.
impl Drop for Radio {
    fn drop(&mut self) {
        let _ = self.inner.cmd.send(Msg::Shutdown);
        let me = thread::current().id();
        if let Some(t) = self.cat_thread.take() {
            let _ = t.join();
        }
        let _ = self.inner.events.send(Event::Quit);
        if let Some(t) = self.events_thread.take() {
            // A callback that upgraded a Weak<Radio> can end up dropping the last one, on the
            // events thread itself: it then ends by itself after this call.
            if t.thread().id() != me {
                let _ = t.join();
            }
        }
    }
}

fn events_loop(inner: Arc<Inner>, rx: Receiver<Event>) {
    while let Ok(ev) = rx.recv() {
        match ev {
            Event::Changed => {
                inner.change_pending.store(false, Ordering::SeqCst);
                let cb = inner.on_change.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
            Event::Problem(text) => {
                let cb = inner.on_split_problem.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(cb) = cb {
                    cb(&text);
                }
            }
            Event::Quit => break,
        }
    }
}

/// Opens what `cfg` says: a serial port, or rigctld (started here, or already running).
fn open(cfg: &RigConfig) -> Result<Opened, String> {
    match cfg.kind {
        RigKind::Hamlib => open_hamlib(cfg),
        RigKind::Rigctld => open_rigctld(cfg),
        _ => {
            if cfg.port.is_empty() {
                return Err("Choose the radio's serial port".into());
            }
            open_serial(&cfg.port, cfg.baud, cfg.kind, cfg.ptt, cfg.ptt_port.as_deref())
        }
    }
}

/// A separate port for RTS / DTR keying (None: keying isn't by a line, or it's `cat_port`'s own).
fn open_ptt_line(cat_port: &str, baud: u32, ptt: PttMethod, ptt_port: Option<&str>) -> Result<Option<Box<dyn Link>>, String> {
    let separate = ptt_port.filter(|p| ports::normalize(p) != ports::normalize(cat_port));
    match (ptt.is_line(), separate) {
        (true, Some(p)) => Ok(Some(Box::new(SerialLink::open_lines(p, baud).map_err(|e| open_error(p, &e))?))),
        _ => Ok(None),
    }
}

/// Starts rigctld for the chosen Hamlib model. RTS / DTR keying is rigctld's to do (it holds the
/// port); QSO Studio still keys through it, by CAT.
fn open_hamlib(cfg: &RigConfig) -> Result<Opened, String> {
    if cfg.hamlib_model == 0 {
        return Err("Choose your radio's model".into());
    }
    let port = match hamlib::port_type(cfg.hamlib_model) {
        hamlib::PortType::Serial if cfg.port.is_empty() => return Err("Choose the radio's serial port".into()),
        hamlib::PortType::Serial => cfg.port.clone(),
        hamlib::PortType::Network if cfg.address.trim().is_empty() => return Err("Enter the address (host:port) Hamlib reaches the radio at".into()),
        hamlib::PortType::Network => cfg.address.trim().to_string(),
        hamlib::PortType::Other => String::new(),
    };
    let line = cfg.ptt.is_line().then(|| hamlib::PttLine {
        line: if cfg.ptt == PttMethod::Dtr { "DTR" } else { "RTS" },
        port: cfg.ptt_port.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| cfg.port.clone()),
    });
    let daemon = hamlib::start(cfg.hamlib_model, &port, cfg.baud, line.as_ref())?;
    let link = TcpLink::connect(&daemon.addr, Duration::from_secs(2)).map_err(|e| format!("Couldn't reach rigctld ({e})"))?;
    let ptt = if cfg.ptt == PttMethod::Vox { PttMethod::Vox } else { PttMethod::Cat };
    Ok(Opened { cat: Box::new(link), ptt_line: None, ptt, daemon: Some(daemon) })
}

/// A rigctld that's already running. Keying by a line needs a port of its own (rigctld holds the radio's).
fn open_rigctld(cfg: &RigConfig) -> Result<Opened, String> {
    let addr = cfg.rigctld_address();
    if cfg.ptt.is_line() && cfg.ptt_port.as_deref().unwrap_or("").is_empty() {
        return Err("With rigctld, key by CAT or VOX, or choose a separate port for RTS / DTR".into());
    }
    let link = TcpLink::connect(&addr, Duration::from_secs(3)).map_err(|e| format!("Couldn't reach rigctld at {addr} ({e})"))?;
    let ptt_line = open_ptt_line("", cfg.baud, cfg.ptt, cfg.ptt_port.as_deref())?;
    Ok(Opened { cat: Box::new(link), ptt_line, ptt: cfg.ptt, daemon: None })
}

/// Opens the CAT port (and a separate PTT port, if keying by RTS / DTR on another port).
fn open_serial(port: &str, baud: u32, kind: RigKind, ptt: PttMethod, ptt_port: Option<&str>) -> Result<Opened, String> {
    // Resolve the interface before opening it: some systems assert RTS on open.
    let keep_low = kind == RigKind::Fx4cr || (matches!(kind, RigKind::Kenwood | RigKind::Auto)
        && rig::fx4cr::possible_port(port, baud, &ports::port_infos()));
    let mut cat_link = SerialLink::open(port, baud, kind.two_stop_bits()).map_err(|e| open_error(port, &e))?;
    if keep_low {
        cat_link.set_rts(false).map_err(|e| format!("Couldn't lower RTS on {port}: {e}"))?;
    }
    let ptt_line = open_ptt_line(port, baud, ptt, ptt_port)?;
    // Opening a port on macOS and Linux raises DTR and RTS; Windows leaves them low, and an FT-991A
    // with CAT RTS enabled (or a radio wanting RTS / CTS handshake) then doesn't answer. Raise
    // them, except a line that keys the radio.
    let same_port_line = ptt_line.is_none() && ptt.is_line();
    if cfg!(windows) {
        if !(same_port_line && ptt == PttMethod::Dtr) {
            let _ = cat_link.set_dtr(true);
        }
        if !(keep_low || same_port_line && ptt == PttMethod::Rts) {
            let _ = cat_link.set_rts(true);
        }
    }
    if same_port_line {
        let _ = if ptt == PttMethod::Dtr { cat_link.set_dtr(false) } else { cat_link.set_rts(false) };
    }
    Ok(Opened { cat: Box::new(cat_link), ptt_line, ptt, daemon: None })
}

fn open_error(port: &str, e: &serialport::Error) -> String {
    let busy = e.kind() == serialport::ErrorKind::NoDevice && ports::port_exists(port)
        || e.description.to_ascii_lowercase().contains("busy");
    if busy {
        format!("{port} is in use by another app")
    } else {
        format!("Couldn't open {port}: {}", e.description)
    }
}

// MARK: The CAT thread

/// The CAT thread's port: asks through the shared writer (so a PTT command is never interleaved
/// with a query) and reads on its own handle.
struct CatPort<'a> {
    reader: &'a mut Box<dyn Link>,
    inner: &'a Inner,
}

impl Port for CatPort<'_> {
    fn ask(&mut self, cmd: &[u8], wait: Duration, done: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        self.inner.watchdog();
        let _ = self.reader.clear_input();
        if !self.inner.send(cmd) {
            return None;
        }
        Some(self.listen(wait, done))
    }

    fn send(&mut self, cmd: &[u8]) -> bool {
        self.inner.watchdog();
        self.inner.send(cmd)
    }

    fn listen(&mut self, wait: Duration, done: &dyn Fn(&[u8]) -> bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            match self.reader.read(&mut buf) {
                Ok(n) if n > 0 => {
                    out.extend_from_slice(&buf[..n]);
                    if done(&out) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break, // port gone (unplugged, rigctld quit): don't spin
            }
        }
        out
    }
}

struct Cat {
    inner: Arc<Inner>,
    rx: Receiver<Msg>,
    reader: Option<Box<dyn Link>>,
    proto: Option<Arc<dyn Protocol>>,
    daemon: Option<hamlib::Daemon>,
    polling: bool,
    poll_gen: u64,
    next_poll: Instant,
    interval: Duration,
    /// Polling every 0.25 s.
    poll_fast: bool,
    fast_until: Option<Instant>,
    n: u64,
    // Models that don't answer about their tuner or transmitting stop being asked.
    ac_misses: u32,
    /// The radio has answered a question about its tuner on this connection.
    tuner_answered: bool,
    tx_misses: u32,
    own_streak: u32,
    tasks: Vec<(Instant, Task)>,
}

impl Cat {
    fn new(inner: Arc<Inner>, rx: Receiver<Msg>) -> Cat {
        Cat {
            inner,
            rx,
            reader: None,
            proto: None,
            daemon: None,
            polling: false,
            poll_gen: 0,
            next_poll: Instant::now(),
            interval: Duration::from_secs(1),
            poll_fast: false,
            fast_until: None,
            n: 0,
            ac_misses: 0,
            tuner_answered: false,
            tx_misses: 0,
            own_streak: 0,
            tasks: Vec::new(),
        }
    }

    fn run(mut self) {
        loop {
            let now = Instant::now();
            let next = self.next_deadline();
            let msg = match next {
                Some(d) if d <= now => None,
                Some(d) => match self.rx.recv_timeout(d - now) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match self.rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
            };
            if let Some(m) = msg {
                if !self.handle(m) {
                    return;
                }
            }
            while let Ok(m) = self.rx.try_recv() {
                if !self.handle(m) {
                    return;
                }
            }
            self.run_due();
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let task = self.tasks.iter().map(|t| t.0).min();
        let poll = self.polling.then_some(self.next_poll);
        // A beacon's watchdog moves later with each confirmation: its scheduled task can be early.
        let watchdog = {
            let io = self.inner.io();
            io.writer.as_ref().and(io.watchdog_due())
        };
        [task, poll, watchdog].into_iter().flatten().min()
    }

    fn run_due(&mut self) {
        loop {
            self.inner.watchdog();
            let now = Instant::now();
            let due = self
                .tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.0 <= now)
                .min_by_key(|(_, t)| t.0)
                .map(|(i, _)| i);
            let Some(i) = due else { break };
            let (_, task) = self.tasks.remove(i);
            match task {
                Task::CheckTx { id, dial, shift, expires, exact, beacon } => self.check_tx(id, dial, shift, expires, exact, beacon),
                Task::RestoreDial(attempt) => self.restore_dial(attempt),
                Task::VerifyMove(shift, attempt) => self.verify_move(shift, attempt),
                Task::Watchdog => self.inner.watchdog(),
                Task::ConfirmUnkey(id, attempt) => {
                    self.confirm_unkey(id, attempt, true);
                }
            }
        }
        let now = Instant::now();
        if self.polling && now >= self.next_poll {
            self.next_poll += self.interval;
            if self.next_poll < now {
                self.next_poll = now + self.interval;
            }
            self.poll();
        }
    }

    /// False: stop the thread.
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            Msg::Connect { gen, spec, silent, open } => self.connect(gen, &spec, silent, open),
            Msg::Disconnect(done) => {
                self.polling = false;
                self.release();
                self.close_port();
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
            Msg::SetDial(hz) => {
                self.set_dial(hz);
                self.inner.io().cat_mutations -= 1;
            }
            Msg::AutoTune => {
                self.auto_tune();
                self.inner.io().cat_mutations -= 1;
            }
            Msg::PollFaster(s) => self.poll_faster(s),
            Msg::At(at, task) => {
                // A new plan supersedes any outstanding check. Keep the queue bounded
                // when the operator repeatedly changes contacts before a slot.
                if matches!(task, Task::CheckTx { .. }) {
                    self.tasks.retain(|(_, t)| !matches!(t, Task::CheckTx { .. }));
                }
                self.tasks.push((at, task));
            }
            Msg::Persist(hz) => self.persist(hz),
            Msg::Shutdown => {
                self.polling = false;
                self.release();
                // The unkey put a split dial back and queued "nothing to restore": record it
                // now, or the next connect would move the dial back to a stale frequency.
                while let Ok(m) = self.rx.try_recv() {
                    if let Msg::Persist(hz) = m {
                        self.persist(hz);
                    }
                }
                self.close_port();
                return false;
            }
        }
        true
    }

    /// Unkeys (and puts a split dial back) before the port closes. A rigctld started for this
    /// radio is stopped with the port, so its answer is waited for first (1.5 s at most): stopped
    /// before carrying out the unkey, it would leave a radio keyed by CAT transmitting.
    fn release(&mut self) {
        let (vox, confirm) = {
            let mut io = self.inner.io();
            if io.writer.is_none() {
                return;
            }
            io.closing = true;
            let confirm = (io.keyed_by_us && io.ptt == PttMethod::Cat
                && io.proto.as_ref().is_some_and(|p| p.resends_lost_unkey()))
                .then_some(io.unkey_id);
            io.line_keyed = false;
            io.line_deadline = None;
            io.beacon_watch = None;
            io.unkey_locked(true);
            (io.ptt == PttMethod::Vox, confirm)
        };
        if let Some(id) = confirm {
            // The port closes next, so the CAT thread completes these bounded checks itself.
            thread::sleep(CONFIRM_FIRST);
            for attempt in 0..=CONFIRM_MAX_REPEATS {
                if !self.confirm_unkey(id, attempt, false) {
                    break;
                }
                thread::sleep(CONFIRM_REPEAT);
            }
        }
        if self.daemon.is_some() && !vox {
            self.with(|p, port| p.confirm_unkey(port));
        }
    }

    fn connect(&mut self, gen: u64, spec: &RigSpec, silent: String, open: Opener) {
        self.polling = false; // never two pollers (and two watchdogs)
        // Reconnecting: whatever the old port keyed mustn't stay on the air once it's closed.
        self.release();
        self.close_port();
        let err = match open() {
            Err(e) => Some(e),
            Ok(o) => self.install(o).err(),
        };
        let found = if err.is_none() {
            let reader = self.reader.as_mut().expect("installed");
            rig::identify(spec, &mut CatPort { reader, inner: &self.inner })
        } else {
            None
        };
        let err = if found.as_ref().is_some_and(|(proto, _)| proto.is_fx4cr())
            && !matches!(self.inner.io().ptt, PttMethod::Cat | PttMethod::Rts)
        {
            Some("Choose CAT or RTS for the FX-4CR".into())
        } else {
            err
        };
        let mut close = false;
        {
            let inner = self.inner.clone();
            let mut p = inner.published();
            if gen != p.generation {
                return; // superseded: its port is closed (or reused) by the next message
            }
            p.status.transmitting = false; // the old port was unkeyed, the new one is below
            match (err, found) {
                (Some(e), _) => {
                    close = true;
                    p.set_state(State::Failed(e));
                }
                (None, None) => {
                    close = true;
                    p.set_state(State::Failed(silent));
                }
                (None, Some((proto, name))) => {
                    {
                        let mut io = self.inner.io();
                        if io.global {
                            safety::set_unkey(&proto.ptt(false));
                        }
                        io.proto = Some(proto.clone());
                        // Nothing of ours is on the air yet: a key left by a lost link or a
                        // killed QSO Studio would otherwise read as the radio transmitting on its
                        // own, which is never unkeyed.
                        io.ptt_locked(false);
                    }
                    self.proto = Some(proto);
                    p.status.power_w = None;
                    p.status.rig_id = name;
                    let rig = p.status.rig_id.clone();
                    p.set_state(State::Connected(rig));
                    self.start_polling(gen);
                }
            }
        }
        self.inner.changed();
        if close {
            self.close_port();
        }
    }

    fn install(&mut self, o: Opened) -> Result<(), String> {
        let writer = o.cat.try_clone().map_err(|e| format!("Couldn't use the port: {e}"))?;
        let raw = writer.raw_handle();
        let ptt_raw = o.ptt_line.as_ref().and_then(|l| l.raw_handle()).or(raw);
        let socket = writer.is_socket();
        let mut io = self.inner.io();
        io.global = raw.is_some();
        if io.global {
            safety::set_unkey(&[]); // until the radio has said what it is
            safety::set_cat_handle(raw, socket);
            match o.ptt {
                m if m.is_line() => safety::set_ptt_line(ptt_raw, m == PttMethod::Dtr),
                _ => safety::set_ptt_line(None, false),
            }
        }
        io.closing = false;
        io.writer = Some(writer);
        io.ptt_line = o.ptt_line;
        io.ptt = o.ptt;
        drop(io);
        self.reader = Some(o.cat);
        self.daemon = o.daemon;
        Ok(())
    }

    fn close_port(&mut self) {
        // A confirmation of the old link's unkey must not read the next link.
        self.tasks.retain(|(_, t)| !matches!(t, Task::ConfirmUnkey(..)));
        self.reader = None;
        self.proto = None;
        let mut io = self.inner.io();
        if io.global {
            safety::set_cat_handle(None, false);
            safety::set_unkey(&[]);
            safety::set_ptt_line(None, false);
            safety::disarm_restore();
        }
        io.global = false;
        io.writer = None;
        io.proto = None;
        io.ptt_line = None;
        io.dial_failed = false;
        io.check_id += 1;
        io.checked = None;
        io.line_keyed = false;
        io.keyed_by_us = false;
        io.unkey_id = io.unkey_id.wrapping_add(1);
        io.confirming_unkey = false;
        io.unkey_owed = false; // the next connect unkeys
        io.line_deadline = None;
        io.beacon_watch = None;
        // learnt again on the next connect
        io.rx_dial = 0;
        io.split_shift = 0;
        io.shift_gen += 1;
        io.restore_pending = false;
        io.split_failed = false;
        drop(io);
        // Last, once nothing can be sent through it: stops a rigctld started for this radio.
        self.daemon = None;
    }

    /// Runs `f` with the radio's commands and the port (None when not connected).
    fn with<R>(&mut self, f: impl FnOnce(&dyn Protocol, &mut dyn Port) -> R) -> Option<R> {
        let proto = self.proto.clone()?;
        let reader = self.reader.as_mut()?;
        let mut port = CatPort { reader, inner: &self.inner };
        Some(f(&*proto, &mut port))
    }

    fn read_freq(&mut self) -> Option<u64> {
        self.with(|p, port| p.read_freq(port)).flatten()
    }

    fn set_dial(&mut self, hz: u64) {
        // The FT-991 can miss a frequency change sent right after TX0.
        let settle = {
            let io = self.inner.io();
            io.unkeyed_at.filter(|_| !io.line_keyed).and_then(|at| (at + Duration::from_millis(100)).checked_duration_since(Instant::now()))
        };
        if let Some(settle) = settle {
            thread::sleep(settle);
        }
        // Mid-transmission with the dial moved for split: keep the move, come back to `hz`.
        let moved = {
            let mut io = self.inner.io();
            io.checked = None;
            io.rx_dial = hz;
            io.shift_gen += 1;
            io.moved_at = Some(Instant::now());
            let moved = io.split_shift;
            io.send_freq_locked(shifted(hz, moved));
            moved
        };
        self.with(|p, port| p.set_data_mode(port));
        let dial = self.read_freq().map(|f| shifted(f, -moved));
        if self.proto.as_ref().is_some_and(|p| p.is_fx4cr()) {
            let mut io = self.inner.io();
            io.dial_failed = dial != Some(hz);
            if io.dial_failed {
                io.cancel_check();
                self.inner.problem("FX-4CR dial change failed. Check VFO A and select the band again before transmitting.");
            }
        }
        if let Some(d) = dial {
            self.inner.update(|p| {
                let ch = p.status.dial_hz != d;
                p.status.dial_hz = d;
                ch
            });
        }
    }

    fn auto_tune(&mut self) {
        let Some(started) = self.with(|p, port| p.start_tune(port)) else { return };
        self.poll_faster(10.0);
        match started {
            TuneStart::Started => {}
            TuneStart::Refused => self.inner.problem(
                "The radio refused to start its antenna tuner. Check its screen (some bands have no tuner: 2 m and 70 cm on the FT-991A).",
            ),
            TuneStart::NotSupported => {
                self.inner.problem("This radio's tuner can't be started over CAT here: start it on the radio.")
            }
        }
    }

    fn poll_faster(&mut self, seconds: f64) {
        let until = Instant::now() + limit_seconds(seconds);
        self.fast_until = Some(self.fast_until.map_or(until, |f| f.max(until)));
        if !self.poll_fast {
            self.poll_fast = true;
            if self.polling {
                self.next_poll = Instant::now() + Duration::from_millis(100);
                self.interval = Duration::from_millis(250);
            }
        }
    }

    fn persist(&self, hz: Option<u64>) {
        let Some(path) = &self.inner.opts.restore_file else { return };
        match hz {
            Some(h) => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, h.to_string());
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn saved_restore(&self) -> Option<u64> {
        let path = self.inner.opts.restore_file.as_ref()?;
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    fn check_tx(&mut self, id: u64, dial: u64, shift: i64, expires: Instant, exact: bool, beacon: bool) {
        let valid = |io: &Io| {
            !io.receive_only && io.check_id == id && io.rx_dial == dial && dial != 0 && !io.line_keyed && !io.dial_failed
                && !io.own_tx && !io.restore_pending && Instant::now() < expires
                && (!beacon || io.beacon_ready())
        };
        let no_tuner = self.no_tuner();
        if !valid(&self.inner.io())
            || (exact && self.read_freq() != Some(dial))
            || !self.with(|p, port| {
            if beacon && !p.is_fx4cr() {
                (!p.reads_tuner() || no_tuner || p.read_tuner(port).is_some_and(|t| t != Tuner::Tuning))
                    && (!p.reads_own_tx() || p.read_own_tx(port) == Some(false))
                    && p.read_freq(port) == Some(dial)
            } else {
                p.check_tx(port, dial)
            }
        }).unwrap_or(false) {
            return;
        }
        if shift != 0 {
            let want = shifted(dial, shift);
            {
                let mut io = self.inner.io();
                if !valid(&io) || io.split_failed || io.split_shift != 0 {
                    return;
                }
                io.arm_restore(Some(dial));
                io.split_shift = shift;
                io.shift_gen += 1;
                io.moved_at = Some(Instant::now());
                if !io.send_freq_locked(want) {
                    io.split_failed = true;
                    io.cancel_check();
                    return;
                }
            }
            if self.read_freq() != Some(want) || !self.with(|p, port| p.check_tx(port, want)).unwrap_or(false) {
                let mut io = self.inner.io();
                if io.check_id == id {
                    io.split_failed = true;
                    io.cancel_check();
                    self.inner.problem("Split readback failed. Transmission stopped and split disabled until reconnect.");
                }
                return;
            }
        }
        let mut io = self.inner.io();
        if valid(&io) && io.split_shift == shift {
            io.checked = Some((dial, shift, expires));
        }
    }

    /// Checks our release and repeats PTT off when the radio is still keyed or its reply
    /// was lost. Returns true when another check is due. Closing the port handles the
    /// waits synchronously, and the normal stop path schedules them on the CAT thread.
    fn confirm_unkey(&mut self, id: u64, attempt: u32, schedule: bool) -> bool {
        let valid = |io: &Io| io.writer.is_some() && !io.line_keyed && io.keyed_by_us && io.unkey_id == id;
        if !valid(&self.inner.io()) {
            return false;
        }
        let keyed = self.with(|p, port| p.read_own_tx(port)).flatten();
        let mut io = self.inner.io();
        // The PTT timer can start and stop another transmission while the CAT thread reads.
        if !valid(&io) {
            return false;
        }
        if keyed == Some(false) {
            io.keyed_by_us = false;
            io.confirming_unkey = false;
            if io.restore_pending {
                if schedule {
                    io.schedule(Duration::from_millis(100), Task::RestoreDial(1));
                } else {
                    io.restore_on_close();
                }
            }
            return false;
        }
        if attempt >= CONFIRM_MAX_REPEATS {
            io.confirming_unkey = false;
            drop(io);
            self.inner.problem(if keyed == Some(true) {
                "The radio still looks keyed after QSO Studio told it to stop transmitting. Check it and unkey it by hand."
            } else {
                "QSO Studio couldn't confirm the radio stopped transmitting. Check it and unkey it by hand if needed."
            });
            return false;
        }
        io.ptt_locked(false);
        if schedule {
            io.schedule(CONFIRM_REPEAT, Task::ConfirmUnkey(id, attempt + 1));
        }
        true
    }

    /// Puts the dial back to the receive dial and checks it took.
    fn restore_dial(&mut self, attempt: u32) {
        let want = {
            let mut io = self.inner.io();
            if io.keyed_by_us {
                return;
            }
            if io.writer.is_none() || io.line_keyed || io.split_shift != 0 || io.rx_dial == 0 {
                io.restore_pending = false;
                return;
            }
            let want = io.rx_dial;
            io.send_freq_locked(want);
            io.shift_gen += 1;
            io.moved_at = Some(Instant::now());
            want
        };
        let got = self.read_freq();
        {
            let mut io = self.inner.io();
            let still_idle = !io.line_keyed && io.split_shift == 0;
            if got == Some(want) || !still_idle {
                if got == Some(want) {
                    io.arm_restore(None);
                }
                io.restore_pending = false;
                return;
            }
        }
        if attempt < 3 {
            self.inner.io().schedule(Duration::from_millis(200), Task::RestoreDial(attempt + 1));
        } else {
            {
                let mut io = self.inner.io();
                io.restore_pending = false;
                io.split_failed = true;
                io.dial_failed = true;
            }
            self.inner.problem(format!(
                "The radio didn't go back to {:.3} MHz after transmitting (split): check its dial. Split is off until the radio reconnects.",
                want as f64 / 1e6
            ));
        }
    }

    /// Checks a split move before keying took; once more if not, then gives up on this
    /// transmission.
    fn verify_move(&mut self, shift: i64, attempt: u32) {
        let want = {
            let io = self.inner.io();
            if io.writer.is_none() || !io.line_keyed || io.split_shift != shift || io.rx_dial == 0 {
                return;
            }
            shifted(io.rx_dial, shift)
        };
        let got = self.read_freq();
        if got == Some(want) {
            return;
        }
        {
            let mut io = self.inner.io();
            if !io.line_keyed || io.split_shift != shift {
                return;
            }
            if attempt < 2 {
                io.send_freq_locked(want);
                io.shift_gen += 1;
                io.moved_at = Some(Instant::now());
                io.schedule(Duration::from_millis(80), Task::VerifyMove(shift, attempt + 1));
                return;
            }
            // Off frequency: don't let the signal go out there.
            io.line_keyed = false;
            io.line_deadline = None;
            io.unkeyed_at = Some(Instant::now());
            io.split_failed = true;
            io.unkey_locked(false);
        }
        self.inner.update(|p| {
            let ch = p.status.transmitting;
            p.status.transmitting = false;
            ch
        });
        self.inner.problem(
            "The radio didn't move its dial for split, so that transmission was stopped. Split is off until the radio reconnects.",
        );
    }

    // MARK: Polling

    fn start_polling(&mut self, gen: u64) {
        self.polling = true;
        self.poll_gen = gen;
        self.next_poll = Instant::now() + Duration::from_millis(200);
        self.interval = Duration::from_secs(1);
        self.n = 0;
        self.ac_misses = 0;
        self.tuner_answered = false;
        self.tx_misses = 0;
        self.own_streak = 0;
    }

    /// It never answered whether its tuner is tuning (many programs that pose as a Kenwood
    /// don't): it has none to wait for. One that did answer, and stopped, is still asked and waited
    /// for.
    fn no_tuner(&self) -> bool {
        self.ac_misses >= 3 && !self.tuner_answered
    }

    fn poll(&mut self) {
        if self.reader.is_none() {
            return;
        }
        self.n += 1;
        let n = self.n;
        self.inner.watchdog();
        let (gen0, keyed, settled) = {
            let mut io = self.inner.io();
            // Only an unkey of ours that failed is sent again: never one over the mic's PTT.
            if io.unkey_owed && !io.line_keyed && io.ptt_locked(false) {
                io.unkey_owed = false;
            }
            // our own Tx has fully ended
            let settled = elapsed(io.unkeyed_at) > Duration::from_millis(1500);
            (io.shift_gen, io.line_keyed, settled)
        };
        let fa = self.read_freq();
        let read_at = Instant::now();
        let beacon_dial_lost = {
            let mut io = self.inner.io();
            // A fresh failed or mismatched read while continuously keyed
            // revokes the beacon, even before the station sees the poll.
            let lost = keyed && io.line_keyed && io.beacon_watch.is_some_and(|(want, _)| fa != Some(want));
            if lost {
                io.line_keyed = false;
                io.line_deadline = None;
                io.beacon_watch = None;
                io.unkey_locked(false);
            }
            lost
        };
        if beacon_dial_lost {
            self.inner.update(|p| {
                let changed = p.status.transmitting;
                p.status.transmitting = false;
                changed
            });
        }
        // The receive dial: FA less any split move, and only if no move happened during the read.
        let saved = if n == 1 { self.saved_restore() } else { None };
        let dial = {
            let mut io = self.inner.io();
            let same_move = io.shift_gen == gen0 && elapsed(io.moved_at) > Duration::from_millis(600) && !io.restore_pending;
            let moved = io.split_shift;
            let mut dial = if same_move { fa.map(|f| shifted(f, -moved)) } else { None };
            if let (1, Some(f), false, 0, Some(saved)) = (n, fa, keyed, moved, saved) {
                // Quit or killed mid-transmission with the dial moved for split: put it back
                // (only if it's within a split move of where it was).
                if f != saved && (f as i64 - saved as i64).abs() <= 1500 {
                    io.send_freq_locked(saved);
                    io.shift_gen += 1;
                    io.moved_at = Some(Instant::now());
                    dial = None;
                }
                io.arm_restore(None);
            }
            if let (Some(d), 0) = (dial, moved) {
                io.rx_dial = d;
            }
            dial
        };
        // The antenna tuner. A miss counts only when the dial was read: a radio that's off (or
        // busy) for a few polls mustn't lose this for good.
        let proto = self.proto.clone();
        let reads_tuner = proto.as_ref().is_some_and(|p| p.reads_tuner());
        let reads_own_tx = proto.as_ref().is_some_and(|p| p.reads_own_tx());
        let mut tuner_now = false;
        let mut tuner_idle = !reads_tuner || self.no_tuner();
        if reads_tuner && !self.no_tuner() {
            match self.with(|p, port| p.read_tuner(port)).flatten() {
                Some(t) => {
                    self.ac_misses = 0;
                    self.tuner_answered = true;
                    tuner_now = t == Tuner::Tuning;
                    tuner_idle = !tuner_now;
                }
                None if fa.is_some() => self.ac_misses = self.ac_misses.saturating_add(1),
                None => {}
            }
        }
        // Transmitting by itself (its tuner, MOX, the mic's PTT). Asked only when QSO Studio
        // hasn't keyed it lately, and believed on two polls in a row (or with the tuner tuning).
        let mut own_rx = false;
        if reads_own_tx && !keyed && settled && self.tx_misses < 3 {
            match self.with(|p, port| p.read_own_tx(port)).flatten() {
                Some(own) => {
                    self.tx_misses = 0;
                    own_rx = !own;
                    self.own_streak = if own { self.own_streak + 1 } else { 0 };
                }
                None if fa.is_some() => self.tx_misses += 1,
                None => {}
            }
        } else {
            self.own_streak = 0;
        }
        let own_now = self.own_streak >= 2 || (self.own_streak >= 1 && tuner_now);
        {
            let mut io = self.inner.io();
            io.own_tx = own_now;
            if tuner_now {
                if io.tuner_since.is_none() {
                    io.tuner_since = Some(Instant::now());
                }
            } else {
                io.tuner_since = None;
            }
        }
        let on_air = keyed || tuner_now || own_now;
        let now = Instant::now();
        if tuner_now || own_now {
            let until = now + Duration::from_secs(2);
            self.fast_until = Some(self.fast_until.map_or(until, |f| f.max(until)));
        }
        if self.poll_fast && self.fast_until.is_none_or(|f| now > f) {
            self.poll_fast = false;
            self.next_poll = now + Duration::from_secs(1);
            self.interval = Duration::from_secs(1);
        }
        let pc = if n % 5 == 1 { self.with(|p, port| p.read_power(port)).flatten() } else { None };
        let meters = if on_air { self.with(|p, port| p.read_meters(port)).unwrap_or_default() } else { rig::Meters::default() };
        let (swr, po, alc) = (meters.swr, meters.po, meters.alc);
        if fa.is_none() && n > 3 {
            // Several polls with no answer: the radio was turned off or unplugged.
            if !self.with(|p, port| p.alive(port)).unwrap_or(false) {
                self.lost();
                return;
            }
        }
        let gen = self.poll_gen;
        self.inner.update(|p| {
            if p.generation != gen {
                return false;
            }
            let io = self.inner.io();
            p.receive = dial.filter(|hz| *hz > 0 && own_rx && tuner_idle && !io.line_keyed &&
                io.shift_gen == gen0 && io.split_shift == 0 && !io.restore_pending)
                .map(|hz| ReceiveReading { hz, generation: gen, at: read_at });
            drop(io);
            let s = &mut p.status;
            let before = s.clone();
            if let Some(d) = dial {
                s.dial_hz = d;
            }
            if let Some(pc) = pc {
                s.power_w = Some(pc);
            }
            s.tuner_tuning = tuner_now;
            s.transmitting_on_its_own = own_now;
            let new_swr = swr.or(if !s.transmitting && !on_air { None } else { s.swr });
            s.swr = new_swr;
            s.po_meter = if on_air { po } else { None };
            s.alc_meter = if on_air { alc } else { None };
            if keyed && (po.is_some() || alc.is_some() || swr.is_some()) {
                let t = &mut s.tx_peaks;
                t.po = t.po.max(po.unwrap_or(0));
                t.alc = t.alc.max(alc.unwrap_or(0));
                if let Some(swr) = swr {
                    t.swr = Some(t.swr.unwrap_or(0.0).max(swr));
                }
                t.last_swr = swr;
                t.readings += 1;
            }
            // Only what changed: each change redraws whoever watches.
            *s != before
        });
    }

    fn lost(&mut self) {
        self.polling = false;
        let gen = self.poll_gen;
        self.inner.update(|p| {
            if p.generation != gen {
                return false;
            }
            p.status.tuner_tuning = false;
            p.status.transmitting_on_its_own = false;
            p.set_state(State::Failed("Lost contact with the radio".into()));
            p.status.transmitting = false;
            true
        });
        {
            let mut io = self.inner.io();
            io.own_tx = false;
            io.tuner_since = None;
        }
        // Unkey first, in case it can still hear us (a CAT hiccup mid-transmission).
        self.release();
        self.close_port();
    }
}

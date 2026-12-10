//! The radio over CAT: Sources/App/Radio.swift's `Radio` class.
//!
//! Yaesu FT-991 / FT-991A (and most newer Yaesu rigs: FT-710, FTdx10, FTdx101) over CAT.
//! Never connects by itself: the port is opened only when you press Connect, and not while
//! WSJT-X is running (it owns the radio then).
//!
//! Threading (the Swift serial DispatchQueue + `io` NSLock + main-thread @Published):
//! - one CAT thread owns the port's read handle and does everything that waits for an answer
//!   (connect, polling, dial changes, the tuner, split checks), in order, from a command channel;
//! - writes go through a second handle to the same port, under the `io` lock, from any thread:
//!   `key_line` sends PTT straight to the radio instead of queueing behind a poll (a poll can
//!   wait up to 0.4 s for an answer), so the transmitter is keyed when the audio starts;
//! - what the Swift class publishes is a `RadioStatus` behind its own lock, with a version number
//!   bumped on every change;
//! - callbacks (`on_split_problem`, `on_change`) run on a small events thread of their own, never
//!   under a lock and never holding up the CAT thread.

use crate::cat::{self, Tuner};
use crate::link::{Link, SerialLink};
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
}

/// Everything the Swift class publishes, as one snapshot.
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

/// How the transmitter is keyed. The Swift app keys by CAT only ("TX1;" / "TX0;"); RTS / DTR
/// are for radios or setups that key by a serial line (the FT-991A's Standard port, say).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PttMethod {
    #[default]
    Cat,
    Rts,
    Dtr,
}

#[derive(Debug, Clone)]
pub struct RadioOptions {
    /// Where the receive dial is kept while it's moved for split, so a restart after a kill
    /// mid-transmission can put it back (the Swift "splitRestoreDialHz" default). None: not kept.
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

/// The Swift default for `maxSeconds`.
pub const DEFAULT_MAX_SECONDS: f64 = 16.0;

const COMMAND_WAIT: Duration = Duration::from_millis(400);
const CHECKED_WAIT: Duration = Duration::from_millis(250);

pub struct Radio {
    inner: Arc<Inner>,
    cat_thread: Option<JoinHandle<()>>,
    events_thread: Option<JoinHandle<()>>,
}

struct Published {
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
    simulated: AtomicBool,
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
    /// A separate port whose RTS / DTR keys the radio (None: the CAT port's own lines, if used).
    ptt_line: Option<Box<dyn Link>>,
    ptt: PttMethod,
    /// This port is the one the crash-time handlers unkey.
    global: bool,
    cmd: Sender<Msg>,
    line_keyed: bool,
    line_deadline: Option<Instant>,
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
    Connect { gen: u64, label: String, baud: u32, open: Opener },
    Disconnect,
    SetDial(u64),
    AutoTune,
    PollFaster(f64),
    At(Instant, Task),
    Persist(Option<u64>),
    Shutdown,
}

#[derive(Debug, Clone, Copy)]
enum Task {
    RestoreDial(u32),
    VerifyMove(i64, u32),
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
}

fn elapsed(t: Option<Instant>) -> Duration {
    t.map(|t| t.elapsed()).unwrap_or(Duration::MAX)
}

fn shifted(hz: u64, shift: i64) -> u64 {
    (hz as i64 + shift).max(0) as u64
}

impl Io {
    /// Writes a command; the caller holds `io`.
    fn send_locked(&mut self, s: &str) -> bool {
        match self.writer.as_mut() {
            Some(w) => w.write_all(s.as_bytes()).is_ok(),
            None => false,
        }
    }

    fn ptt_locked(&mut self, on: bool) {
        match self.ptt {
            PttMethod::Cat => {
                self.send_locked(if on { "TX1;" } else { "TX0;" });
            }
            PttMethod::Rts | PttMethod::Dtr => {
                let dtr = self.ptt == PttMethod::Dtr;
                let link = match self.ptt_line.as_mut() {
                    Some(l) => Some(l),
                    None => self.writer.as_mut(),
                };
                if let Some(l) = link {
                    let _ = if dtr { l.set_dtr(on) } else { l.set_rts(on) };
                }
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
                Some(h) => safety::arm_restore(Some(cat::fa_command(h).as_bytes())),
                None => safety::arm_restore(None),
            }
        }
        let _ = self.cmd.send(Msg::Persist(hz));
    }

    /// Unkeys and, if the dial was moved for split, moves it back: right away when the port is
    /// about to close, otherwise 0.1 s later (the FT-991 can miss a frequency change sent right
    /// after TX0) and read back. The caller holds `io`.
    fn unkey_locked(&mut self, immediate: bool) {
        self.ptt_locked(false);
        if self.split_shift == 0 {
            return;
        }
        self.split_shift = 0;
        self.shift_gen += 1;
        self.moved_at = Some(Instant::now());
        if immediate {
            if self.rx_dial > 0 {
                thread::sleep(Duration::from_millis(100));
                let cmd = cat::fa_command(self.rx_dial);
                self.send_locked(&cmd);
            }
            self.arm_restore(None);
            return;
        }
        self.restore_pending = true;
        self.schedule(Duration::from_millis(100), Task::RestoreDial(1));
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

    fn send(&self, s: &str) -> bool {
        self.io().send_locked(s)
    }

    fn is_connected(&self) -> bool {
        self.published().status.state.is_connected()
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

    pub fn with_options(opts: RadioOptions) -> Radio {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let inner = Arc::new(Inner {
            published: Mutex::new(Published { status: RadioStatus::default(), generation: 0 }),
            version: AtomicU64::new(1),
            change_pending: AtomicBool::new(false),
            io: Mutex::new(Io {
                writer: None,
                ptt_line: None,
                ptt: PttMethod::Cat,
                global: false,
                cmd: cmd_tx.clone(),
                line_keyed: false,
                line_deadline: None,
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
            simulated: AtomicBool::new(false),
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
        self.inner.simulated.load(Ordering::SeqCst)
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
    /// may come as one call (the Swift objectWillChange sink).
    pub fn set_on_change(&self, f: Option<ChangeCallback>) {
        *self.inner.on_change.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// How to key the transmitter, from the next connect. `ptt_port`: a separate port whose RTS
    /// or DTR keys the radio (the FT-991A's Standard port); None: the CAT port's own line.
    pub fn set_ptt_method(&self, method: PttMethod, ptt_port: Option<String>) {
        *self.inner.ptt_config.lock().unwrap_or_else(|e| e.into_inner()) = (method, ptt_port.filter(|p| !p.trim().is_empty()));
    }

    /// The serial ports to offer (the Swift `Radio.ports()`).
    pub fn ports() -> Vec<String> {
        ports::ports()
    }

    /// WSJT-X is running and owns the radio.
    pub fn wsjtx_running() -> bool {
        wsjtx_watch::wsjtx_running()
    }

    // MARK: Connect

    /// For dry runs (QSOSTUDIO_SIMULATE=1): behaves as connected, never touches a port.
    pub fn simulate(&self, dial_hz: u64) {
        self.inner.simulated.store(true, Ordering::SeqCst);
        self.inner.update(|p| {
            p.status.simulated = true;
            p.status.dial_hz = dial_hz;
            p.status.rig_id = "Simulated radio".into();
            let id = p.status.rig_id.clone();
            p.set_state(State::Connected(id));
            true
        });
    }

    pub fn connect(&self, port: &str, baud: u32) {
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
        let (ptt, ptt_port) = self.inner.ptt_config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let p = port.to_string();
        self.start_connect(port, baud, Box::new(move || open_serial(&p, baud, ptt, ptt_port.as_deref())));
    }

    /// Connects over any link (tests use an in-memory radio). No WSJT-X check, no handlers.
    pub fn connect_link(&self, name: &str, baud: u32, link: Box<dyn Link>) {
        let ptt = self.inner.ptt_config.lock().unwrap_or_else(|e| e.into_inner()).0;
        self.start_connect(name, baud, Box::new(move || Ok(Opened { cat: link, ptt_line: None, ptt })));
    }

    fn start_connect(&self, label: &str, baud: u32, open: Opener) {
        let gen = {
            let mut p = self.inner.published();
            p.generation += 1;
            p.generation
        };
        let _ = self.inner.cmd.send(Msg::Connect { gen, label: label.to_string(), baud, open });
    }

    pub fn disconnect(&self) {
        if self.inner.simulated.swap(false, Ordering::SeqCst) {
            self.inner.update(|p| {
                p.status.simulated = false;
                p.set_state(State::Disconnected);
                true
            });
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
        let _ = self.inner.cmd.send(Msg::Disconnect);
    }

    // MARK: Commands

    /// Sets the dial (and DATA-USB). Mid-transmission with the dial moved for split, the move is
    /// kept and the dial comes back to `hz`.
    pub fn set_dial(&self, hz: u64) {
        if !self.inner.is_connected() {
            return;
        }
        if self.simulated() {
            self.inner.update(|p| {
                let ch = p.status.dial_hz != hz;
                p.status.dial_hz = hz;
                ch
            });
            return;
        }
        let _ = self.inner.cmd.send(Msg::SetDial(hz));
    }

    /// Keys or unkeys the transmitter. `max_seconds` is a hard limit: the radio is unkeyed then
    /// even if nothing else does it.
    pub fn ptt(&self, on: bool, max_seconds: f64, split_shift: i64) {
        if !self.inner.is_connected() && on {
            return;
        }
        self.key_line(on, max_seconds, split_shift);
    }

    /// Keys or unkeys right now, from any thread. The command goes straight to the radio rather
    /// than waiting behind polling (a poll can wait up to 0.4 s for an answer), so the transmitter
    /// is keyed when the audio starts, as WSJT-X does.
    /// With `split_shift` (split, Fake It), the dial is moved by that many Hz before keying, as
    /// WSJT-X does, and back after unkeying.
    pub fn key_line(&self, on: bool, max_seconds: f64, split_shift: i64) {
        let shift = split_shift;
        let simulated = self.simulated();
        // State and command together under one lock, so two threads keying and unkeying at once
        // can't leave the radio keyed with no watchdog deadline.
        {
            let mut io = self.inner.io();
            if on && !simulated && shift != 0 && (io.rx_dial == 0 || io.split_failed) {
                // The audio was made for a moved dial that can't be moved now: sending it unmoved
                // would put the signal up to 1.5 kHz off. Don't key.
                drop(io);
                self.inner.problem("Transmission skipped: the radio's dial couldn't be moved for split.");
                return;
            }
            let was_keyed = io.line_keyed;
            io.line_keyed = on;
            io.line_deadline = on.then(|| Instant::now() + Duration::from_secs_f64(max_seconds.clamp(0.0, 3600.0)));
            if !on {
                io.unkeyed_at = Some(Instant::now());
            }
            if !simulated {
                if on {
                    // The dial first, then PTT: the radio never transmits while its frequency changes.
                    let moving = shift != io.split_shift;
                    if moving {
                        if was_keyed {
                            io.ptt_locked(false);
                            thread::sleep(Duration::from_millis(100));
                        }
                        // Armed before the move: a crash just after it still puts the dial back.
                        if shift != 0 {
                            let rx = io.rx_dial;
                            io.arm_restore(Some(rx));
                        }
                        let cmd = cat::fa_command(shifted(io.rx_dial, shift));
                        io.send_locked(&cmd);
                        io.split_shift = shift;
                        io.shift_gen += 1;
                        io.moved_at = Some(Instant::now());
                        io.restore_pending = false;
                    }
                    io.ptt_locked(true);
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
        }
        self.inner.update(|p| {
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
    }

    /// Starts the radio's automatic antenna tuner (it transmits briefly to tune).
    pub fn auto_tune(&self) {
        if !self.inner.is_connected() || self.simulated() {
            return;
        }
        let _ = self.inner.cmd.send(Msg::AutoTune);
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

/// Opens the CAT port (and a separate PTT port, if keying by RTS / DTR on another port).
fn open_serial(port: &str, baud: u32, ptt: PttMethod, ptt_port: Option<&str>) -> Result<Opened, String> {
    let mut cat_link = SerialLink::open(port, baud).map_err(|e| open_error(port, &e))?;
    let separate = ptt_port.filter(|p| ports::normalize(p) != ports::normalize(port));
    let ptt_line: Option<Box<dyn Link>> = match (ptt, separate) {
        (PttMethod::Cat, _) | (_, None) => None,
        (_, Some(p)) => Some(Box::new(SerialLink::open_lines(p, baud).map_err(|e| open_error(p, &e))?)),
    };
    // Opening a port on macOS and Linux raises DTR and RTS (the Swift app ran like that); Windows
    // leaves them low, and an FT-991A with CAT RTS enabled then doesn't answer. Raise them, except
    // a line that keys the radio.
    let same_port_line = ptt_line.is_none() && ptt != PttMethod::Cat;
    if cfg!(windows) {
        if !(same_port_line && ptt == PttMethod::Dtr) {
            let _ = cat_link.set_dtr(true);
        }
        if !(same_port_line && ptt == PttMethod::Rts) {
            let _ = cat_link.set_rts(true);
        }
    }
    if same_port_line {
        let _ = if ptt == PttMethod::Dtr { cat_link.set_dtr(false) } else { cat_link.set_rts(false) };
    }
    Ok(Opened { cat: Box::new(cat_link), ptt_line, ptt })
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

struct Cat {
    inner: Arc<Inner>,
    rx: Receiver<Msg>,
    reader: Option<Box<dyn Link>>,
    polling: bool,
    poll_gen: u64,
    next_poll: Instant,
    interval: Duration,
    /// Polling every 0.25 s.
    poll_fast: bool,
    fast_until: Option<Instant>,
    n: u64,
    // Models that don't answer AC or TX stop being asked.
    ac_misses: u32,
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
            polling: false,
            poll_gen: 0,
            next_poll: Instant::now(),
            interval: Duration::from_secs(1),
            poll_fast: false,
            fast_until: None,
            n: 0,
            ac_misses: 0,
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
        match (task, poll) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn run_due(&mut self) {
        loop {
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
                Task::RestoreDial(attempt) => self.restore_dial(attempt),
                Task::VerifyMove(shift, attempt) => self.verify_move(shift, attempt),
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
            Msg::Connect { gen, label, baud, open } => self.connect(gen, &label, baud, open),
            Msg::Disconnect => {
                self.polling = false;
                self.unkey_now();
                self.close_port();
            }
            Msg::SetDial(hz) => self.set_dial(hz),
            Msg::AutoTune => self.auto_tune(),
            Msg::PollFaster(s) => self.poll_faster(s),
            Msg::At(at, task) => self.tasks.push((at, task)),
            Msg::Persist(hz) => self.persist(hz),
            Msg::Shutdown => {
                self.polling = false;
                self.unkey_now();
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

    fn unkey_now(&mut self) {
        let mut io = self.inner.io();
        if io.writer.is_some() {
            io.unkey_locked(true);
        }
    }

    fn connect(&mut self, gen: u64, label: &str, baud: u32, open: Opener) {
        self.polling = false; // never two pollers (and two watchdogs)
        self.close_port();
        let err = match open() {
            Err(e) => Some(e),
            Ok(o) => self.install(o).err(),
        };
        let id = if err.is_none() { self.command("ID;") } else { None };
        let mut close = false;
        {
            let inner = self.inner.clone();
            let mut p = inner.published();
            if gen != p.generation {
                return; // superseded: its port is closed (or reused) by the next message
            }
            match (err, id) {
                (Some(e), _) => p.set_state(State::Failed(e)),
                (None, None) => {
                    close = true;
                    p.set_state(State::Failed(format!(
                        "No answer from the radio on {} at {baud} baud",
                        ports::display_name(label)
                    )));
                }
                (None, Some(id)) => {
                    p.status.rig_id = cat::model(&id);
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
        let mut io = self.inner.io();
        io.global = raw.is_some();
        if io.global {
            safety::set_cat_handle(raw);
            match o.ptt {
                PttMethod::Cat => safety::set_ptt_line(None, false),
                m => safety::set_ptt_line(ptt_raw, m == PttMethod::Dtr),
            }
        }
        io.writer = Some(writer);
        io.ptt_line = o.ptt_line;
        io.ptt = o.ptt;
        drop(io);
        self.reader = Some(o.cat);
        Ok(())
    }

    fn close_port(&mut self) {
        self.reader = None;
        let mut io = self.inner.io();
        if io.global {
            safety::set_cat_handle(None);
            safety::set_ptt_line(None, false);
            safety::disarm_restore();
        }
        io.global = false;
        io.writer = None;
        io.ptt_line = None;
        // learnt again on the next connect
        io.rx_dial = 0;
        io.split_shift = 0;
        io.shift_gen += 1;
        io.restore_pending = false;
        io.split_failed = false;
    }

    /// Sends a query and reads the answer up to ";" (None after ~0.4 s of silence or "?;").
    fn command(&mut self, q: &str) -> Option<String> {
        let out = self.exchange(q, COMMAND_WAIT)?;
        (out.ends_with(';') && out != "?;").then_some(out)
    }

    /// Sends a command that normally has no answer; false if the radio answers "?;" (rejected).
    fn send_checked(&mut self, cmd: &str) -> bool {
        self.exchange(cmd, CHECKED_WAIT).is_some_and(|out| out != "?;")
    }

    fn exchange(&mut self, q: &str, wait: Duration) -> Option<String> {
        let inner = &self.inner;
        let reader = self.reader.as_mut()?;
        let _ = reader.clear_input();
        if !inner.send(q) {
            return None;
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            match reader.read(&mut buf) {
                Ok(n) if n > 0 => {
                    out.extend_from_slice(&buf[..n]);
                    if out.last() == Some(&b';') {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break, // port gone (unplugged): don't spin for 0.4 s
            }
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn set_dial(&mut self, hz: u64) {
        // Mid-transmission with the dial moved for split: keep the move, come back to `hz`.
        let moved = {
            let mut io = self.inner.io();
            io.rx_dial = hz;
            io.shift_gen += 1;
            io.moved_at = Some(Instant::now());
            let moved = io.split_shift;
            let cmd = cat::fa_command(shifted(hz, moved));
            io.send_locked(&cmd);
            moved
        };
        self.inner.send("MD0C;"); // DATA-USB
        let dial = self.command("FA;").and_then(|r| cat::number(&r, "FA")).map(|f| shifted(f, -moved));
        if let Some(d) = dial {
            self.inner.update(|p| {
                let ch = p.status.dial_hz != d;
                p.status.dial_hz = d;
                ch
            });
        }
    }

    fn auto_tune(&mut self) {
        // "AC00x;": x = 0 tuner off, 1 on. The FT-991A ignores "start tuning" with its tuner
        // switched off, so switch it on first (that's what pressing Antenna Tuner asks for).
        if self.command("AC;").as_deref().and_then(cat::tuner) == Some(Tuner::Off) {
            self.inner.send("AC001;");
            thread::sleep(Duration::from_millis(300));
        }
        let accepted = self.send_checked("AC002;");
        self.poll_faster(10.0);
        if !accepted {
            self.inner.problem(
                "The radio refused to start its antenna tuner. Check its screen (on 2 m and 70 cm the FT-991A has no tuner).",
            );
        }
    }

    fn poll_faster(&mut self, seconds: f64) {
        let until = Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 3600.0));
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

    /// Puts the dial back to the receive dial and checks it took.
    fn restore_dial(&mut self, attempt: u32) {
        let want = {
            let mut io = self.inner.io();
            if io.writer.is_none() || io.line_keyed || io.split_shift != 0 || io.rx_dial == 0 {
                io.restore_pending = false;
                return;
            }
            let want = io.rx_dial;
            io.send_locked(&cat::fa_command(want));
            io.shift_gen += 1;
            io.moved_at = Some(Instant::now());
            want
        };
        let got = self.command("FA;").and_then(|r| cat::number(&r, "FA"));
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
        let got = self.command("FA;").and_then(|r| cat::number(&r, "FA"));
        if got == Some(want) {
            return;
        }
        {
            let mut io = self.inner.io();
            if !io.line_keyed || io.split_shift != shift {
                return;
            }
            if attempt < 2 {
                io.send_locked(&cat::fa_command(want));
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
        self.tx_misses = 0;
        self.own_streak = 0;
    }

    fn poll(&mut self) {
        if self.reader.is_none() {
            return;
        }
        self.n += 1;
        let n = self.n;
        // PTT watchdog.
        let (expired, gen0, keyed, settled) = {
            let mut io = self.inner.io();
            let expired = io.line_deadline.is_some_and(|d| Instant::now() > d);
            if expired {
                io.line_keyed = false;
                io.line_deadline = None;
                io.unkey_locked(false);
            }
            // our own Tx has fully ended
            let settled = elapsed(io.unkeyed_at) > Duration::from_millis(1500);
            (expired, io.shift_gen, io.line_keyed, settled)
        };
        if expired {
            self.inner.update(|p| {
                let ch = p.status.transmitting;
                p.status.transmitting = false;
                ch
            });
        }
        let fa = self.command("FA;").and_then(|r| cat::number(&r, "FA"));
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
                    io.send_locked(&cat::fa_command(saved));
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
        // The antenna tuner: "AC00x;", x = 0 off, 1 on, 2 tuning. A miss counts only when FA
        // was answered: a radio that's off (or busy) for a few polls mustn't lose these for good.
        let mut tuner_now = false;
        if self.ac_misses < 3 {
            match self.command("AC;").as_deref().and_then(cat::tuner) {
                Some(t) => {
                    self.ac_misses = 0;
                    tuner_now = t == Tuner::Tuning;
                }
                None if fa.is_some() => self.ac_misses += 1,
                None => {}
            }
        }
        // Transmitting by itself: "TX2;" (radio Tx on, CAT Tx off). Asked only when QSO Studio
        // hasn't keyed it lately, and believed on two polls in a row (or with the tuner tuning).
        if !keyed && settled && self.tx_misses < 3 {
            match self.command("TX;") {
                Some(r) if r.starts_with("TX") => {
                    self.tx_misses = 0;
                    self.own_streak = if cat::transmitting_by_itself(&r) { self.own_streak + 1 } else { 0 };
                }
                _ if fa.is_some() => self.tx_misses += 1,
                _ => {}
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
        let pc = if n % 5 == 1 { self.command("PC;").and_then(|r| cat::number(&r, "PC")).map(|v| v as i32) } else { None };
        let mut swr = None;
        if on_air {
            if let Some(rm) = self.command("RM6;").and_then(|r| cat::meter(&r, "RM6")) {
                swr = Some(cat::swr_from_meter(rm));
            }
        }
        let (mut po, mut alc) = (None, None);
        if on_air {
            po = self.command("RM5;").and_then(|r| cat::meter(&r, "RM5")).map(cat::meter_percent);
            alc = self.command("RM4;").and_then(|r| cat::meter(&r, "RM4")).map(cat::meter_percent);
        }
        if fa.is_none() && n > 3 {
            // Several polls with no answer: the radio was turned off or unplugged.
            if self.command("ID;").is_none() {
                self.lost();
                return;
            }
        }
        let gen = self.poll_gen;
        self.inner.update(|p| {
            if p.generation != gen {
                return false;
            }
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
            if keyed && (po.is_some() || alc.is_some()) {
                let t = &mut s.tx_peaks;
                t.po = t.po.max(po.unwrap_or(0));
                t.alc = t.alc.max(alc.unwrap_or(0));
                if let Some(swr) = swr {
                    t.swr = Some(t.swr.unwrap_or(0.0).max(swr));
                }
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
            // Unkey first, in case it can still hear us (a CAT hiccup mid-transmission).
            io.unkey_locked(true);
        }
        self.close_port();
    }
}

//! Sending JS8: one supervised transmission per message, keyed like an SSTV picture.
//!
//! A message's frames go out in consecutive periods under one key-down (JS8Call's "Hold PTT
//! between frames"), so the radio is checked once, before the first, and none can miss its start.
//! Between frames the audio is silent. The dial must keep reading back the same and the station
//! must keep confirming the transmission, or the radio unkeys itself.
//!
//! Nothing is sent that the operator didn't type or switch on. Answers to other stations and
//! heartbeats are off when JS8 starts, and go off again on Stop, Halt Tx, any fault, a change of
//! frequency, and an hour without the operator.

use crate::beacon::{self, Clock, Frame as Keyed, Hardware, Kind, Samples, KEYED};
use crate::core::Inner;
use crate::files::simulate;
use crate::js8::{self, lock, Preset};
use crate::sstv_tx::supervise;
use crate::web::ActionResult;
use qso_common::{Calls, Geo};
use qso_ftx::QSORecord;
use qso_js8::{Command, Frame, Message, Sender, Speed};
use qso_radio::{PttMethod, Radio};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the radio may take to report its dial once it's free.
const READY_LIMIT: Duration = Duration::from_secs(15);
/// The longest message, so that it ends well inside the radio's keying ceiling (300 s).
const LONGEST_SECONDS: f64 = 285.0;
/// The transmission is armed this long before its key-up.
const ARM_BEFORE: f64 = 4.0;
/// Automatic sending ends after this long without the operator.
const ATTENDED: Duration = Duration::from_secs(3600);
/// An answer that couldn't be sent by now is dropped.
const STALE: f64 = 90.0;
/// Where heartbeats and their answers go, Hz, as JS8Call has it.
const HEARTBEATS: (f64, f64) = (500.0, 1000.0);
/// A station's heartbeat is answered at most this often, in seconds.
const ANSWER_EVERY: f64 = 240.0;

/// Which switch lets QSO Studio send a message by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Reply,
    Report,
    Heartbeat,
}

/// A message ready to go out.
#[derive(Clone, Debug)]
pub(crate) struct Waiting {
    frames: Vec<Frame>,
    /// Exactly as it's sent.
    pub(crate) text: String,
    /// As it was asked for: sending this again gives the same frames.
    given: String,
    /// What sends it, if not the operator.
    source: Option<Source>,
    pub(crate) speed: Speed,
    pub(crate) hz: f64,
    /// A heartbeat, or an answer to one.
    pub(crate) beacon: bool,
    made: f64,
}

impl Waiting {
    fn new(sender: Sender, to: &str, asked: &str, speed: Speed, hz: f64, now: f64) -> Option<Waiting> {
        let frames = qso_js8::frames(sender, to, asked, speed);
        let text: String = frames.iter().map(|f| f.content().text()).collect();
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut waiting = Waiting { frames, text: words.join(" "), given: qso_js8::clean(asked), source: None, speed, hz, beacon: false, made: now };
        // The address was added to it.
        if !to.is_empty() && !waiting.given.starts_with(to) && waiting.body(sender.call).starts_with(to) {
            waiting.given = format!("{to} {}", waiting.given);
        }
        (!waiting.frames.is_empty()).then_some(waiting)
    }

    fn automatic(self, source: Source, made: f64) -> Waiting {
        Waiting { beacon: source != Source::Reply, source: Some(source), made, ..self }
    }

    /// Without our own call sign, which every message carries anyway.
    fn body(&self, me: &str) -> &str {
        self.text.strip_prefix(me.trim().to_uppercase().as_str()).and_then(|t| t.strip_prefix(": ")).unwrap_or(&self.text)
    }

    fn seconds(&self) -> f64 {
        ((self.frames.len() - 1) * self.speed.period()) as f64 + self.speed.duration()
    }

    /// The whole transmission, the first frame's first symbol first.
    fn audio(&self, rate: f64, gain: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity((self.seconds() * rate) as usize + 1);
        for (i, frame) in self.frames.iter().enumerate() {
            out.resize(((i * self.speed.period()) as f64 * rate).round() as usize, 0.0);
            out.extend(qso_js8::audio(frame, self.speed, self.hz, rate, gain));
        }
        out
    }
}

/// What QSO Studio may send by itself.
pub(crate) struct Auto {
    /// Answer SNR?, GRID?, INFO?, STATUS?, HEARING? and AGN? sent to us, and acknowledge MSG.
    reply: bool,
    /// Answer heartbeats with a report.
    ack: bool,
    /// Minutes between heartbeats; 0 for none.
    heartbeat: u32,
    info: String,
    status: String,
    hz: f64,
    speed: Speed,
    next_heartbeat: f64,
    /// The operator last did something here.
    touched: Instant,
    waiting: VecDeque<Waiting>,
    /// The last message to each station, for AGN?.
    last: HashMap<String, String>,
    answered: HashMap<String, f64>,
}

impl Default for Auto {
    fn default() -> Self {
        Auto {
            reply: false, ack: false, heartbeat: 0, info: String::new(), status: String::new(), hz: 1500.0, speed: Speed::Normal,
            next_heartbeat: 0.0, touched: Instant::now(), waiting: VecDeque::new(), last: HashMap::new(), answered: HashMap::new(),
        }
    }
}

impl Auto {
    pub(crate) fn on(&self) -> bool {
        self.reply || self.ack || self.heartbeat > 0
    }

    pub(crate) fn off(&mut self) {
        (self.reply, self.ack, self.heartbeat) = (false, false, 0);
        self.waiting.clear();
    }

    fn wants(&self, source: Source) -> bool {
        match source {
            Source::Reply => self.reply,
            Source::Report => self.ack,
            Source::Heartbeat => self.heartbeat > 0,
        }
    }

    /// Remembers a message that went out, for AGN?. An AGN? of ours isn't worth repeating, and
    /// two stations would send it back and forth without end.
    fn remember(&mut self, sent: &Waiting, me: &str) {
        let mut words = sent.body(me).split(' ');
        if let (Some(to), Some(next)) = (words.next(), words.next()) {
            if Calls::is_callsign(to) && next != "AGN?" {
                self.last.insert(to.to_string(), sent.given.clone());
            }
        }
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "reply": self.reply, "ack": self.ack, "heartbeat": self.heartbeat, "info": self.info, "status": self.status,
            "nextHeartbeat": (self.heartbeat > 0).then_some(self.next_heartbeat),
        })
    }

    /// The answer to a message, if it asks for one and answers are on.
    fn answer(&self, m: &Message, me: &str, grid: &str, heard: &[&str]) -> Option<String> {
        // Only a whole message to our own call sign: never a group's, nor a doubtful copy.
        if !self.reply || !m.sound() || !Calls::same(&m.to, me) || !Calls::is_callsign(&m.from) || Calls::same(&m.from, me) {
            return None;
        }
        let from = &m.from;
        let told = |word: &str, text: &str| (!text.is_empty()).then(|| format!("{from} {word} {text}"));
        match m.command? {
            Command::SNR_QUERY => Some(format!("{from} SNR {}", qso_js8::report(m.snr))),
            Command::GRID_QUERY => told("GRID", grid),
            Command::INFO_QUERY => told("INFO", &self.info),
            Command::STATUS_QUERY => told("STATUS", &self.status),
            Command::HEARING_QUERY => {
                let others: Vec<&str> = heard.iter().filter(|c| !Calls::same(c, from) && !Calls::same(c, me)).take(4).copied().collect();
                told("HEARING", &others.join(" "))
            }
            Command::AGAIN_QUERY => self.last.get(from).cloned(),
            Command::MSG => Some(format!("{from} ACK")),
            _ => None,
        }
    }
}

enum Stage {
    /// Waiting for the radio's dial, the audio, and the period to come near.
    Preparing { since: Instant },
    Armed(Keyed),
}

pub(crate) struct Sending {
    waiting: Waiting,
    audio: Option<Receiver<Samples>>,
    samples: Option<Samples>,
    sample_rate: f64,
    stage: Stage,
    hardware: Option<Hardware>,
    clock: Clock,
    heartbeat: Arc<AtomicU64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendRequest {
    preset: String,
    speed: String,
    hz: f64,
    to: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AutoRequest {
    preset: String,
    speed: String,
    hz: f64,
    reply: bool,
    ack: bool,
    heartbeat: u32,
    info: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LogRequest {
    call: String,
    grid: String,
    sent: String,
    rcvd: String,
}

/// A report as logged: `-12`, `+03`. Empty stays empty.
fn logged_report(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Some(String::new());
    }
    typed.parse::<i32>().ok().filter(|n| (-60..=60).contains(n)).map(qso_js8::report)
}

/// When the first symbol of the next transmission that can still be keyed in time plays.
fn next_start(speed: Speed, now: f64, lead: f64) -> f64 {
    let period = speed.period() as f64;
    ((now + lead + 1.0 - speed.start()) / period).ceil() * period + speed.start()
}

/// The lowest tone for a heartbeat: somewhere in their range where nothing was heard lately.
fn heartbeat_offset(occupied: impl Fn(f64, f64) -> bool, width: f64, now: f64) -> f64 {
    let places = ((HEARTBEATS.1 - HEARTBEATS.0 - width) / 10.0) as usize + 1;
    // Starts looking somewhere else each time, so stations don't all settle on the same place.
    let from = (now * 1000.0) as usize * 7919 % places;
    let at = |i: usize| HEARTBEATS.0 + 10.0 * ((from + i) % places) as f64;
    (0..places).map(at).find(|hz| !occupied(*hz, width)).unwrap_or(at(0))
}

impl Inner {
    pub(crate) fn js8_sending(&self) -> Option<&Sending> {
        self.js8.as_ref().and_then(|s| s.tx.as_ref())
    }

    /// Why nothing can be sent now.
    pub(crate) fn js8_send_issue(&self) -> Option<&'static str> {
        let Some(session) = self.js8.as_ref() else { return Some("Start listening first.") };
        let me = self.s.my_call.trim().to_uppercase();
        if session.tx.is_some() {
            Some("A message is being sent.")
        } else if self.swr_alert.is_some() {
            Some("Check the antenna: the SWR was too high.")
        } else if !session.listening() || self.receiver_busy() {
            Some("Wait for the radio to be ready.")
        } else if !simulate() && Radio::wsjtx_running() {
            Some("Close WSJT-X first: both would control the radio.")
        } else if self.s.ptt_method == PttMethod::Vox {
            Some("Select CAT, RTS or DTR PTT to send JS8: VOX can't be stopped from here.")
        } else if me.is_empty() {
            Some("Set your call sign in Settings before sending.")
        } else if qso_js8::form(&me).is_none() {
            Some("JS8 can't send this call sign.")
        } else if !simulate() && self.s.audio_out.trim().is_empty() {
            Some("Choose the radio's audio output in Settings › Audio.")
        } else {
            None
        }
    }

    fn js8_message(&self, to: &str, text: &str, speed: Speed, hz: f64, now: f64) -> Result<Waiting, String> {
        let grid = grid4(self.s.operating_grid());
        let sender = Sender { call: self.s.my_call.trim(), grid: &grid };
        let to = to.trim().to_uppercase();
        if !to.is_empty() && qso_js8::form(&to).is_none() {
            return Err(format!("JS8 can't address {to}."));
        }
        let waiting = Waiting::new(sender, &to, text, speed, hz, now).ok_or("Type a message.")?;
        if waiting.seconds() > LONGEST_SECONDS {
            return Err("That's too long for one transmission. Shorten it, or use a faster speed.".into());
        }
        Ok(waiting)
    }

    /// How a message would go out, for the page as it's typed.
    pub(crate) fn js8_preview(&self, q: &HashMap<String, String>) -> Value {
        let get = |k: &str| q.get(k).map_or("", String::as_str);
        let Some(speed) = Speed::from_name(get("speed")).filter(|_| !self.s.privacy_mode) else { return Value::Null };
        // More than any transmission holds needn't be worked out.
        let text: String = get("text").chars().take(2000).collect();
        match self.js8_message(get("to"), &text, speed, 1500.0, 0.0) {
            Ok(w) => json!({"text": w.text, "frames": w.frames.len(), "seconds": (w.frames.len() * speed.period()), "error": ""}),
            Err(error) => json!({"text": "", "frames": 0, "seconds": 0, "error": error}),
        }
    }

    /// The highest offset at a speed.
    fn js8_top(&self, speed: Speed) -> f64 {
        f64::from(self.s.tx_max_hz).min(3900.0) - speed.bandwidth()
    }

    fn js8_offset_issue(&self, speed: Speed, hz: f64) -> Option<String> {
        let top = self.js8_top(speed);
        (!(300.0..=top).contains(&hz)).then(|| format!("Choose an offset from 300 to {top:.0} Hz (Highest Tx audio is {} Hz).", self.s.tx_max_hz))
    }

    /// The parts every request names: it must be for the frequency being listened to.
    fn js8_checked(&self, preset: &str, speed: &str, hz: f64) -> Result<Speed, String> {
        let here = self.js8.as_ref().map(|s| s.preset.id);
        if here.is_none() || here != Preset::find(preset).map(|p| p.id) {
            return Err("The frequency changed. Check it and try again.".into());
        }
        let speed = Speed::from_name(speed).ok_or("Choose a speed.")?;
        self.js8_offset_issue(speed, hz).map_or(Ok(speed), Err)
    }

    pub(crate) fn js8_send(&mut self, value: Option<&str>) -> ActionResult {
        let Some(request) = value.and_then(|v| serde_json::from_str::<SendRequest>(v).ok()) else {
            return ActionResult::fail("Type a message and choose where to send it.");
        };
        if let Some(reason) = self.js8_send_issue() {
            return ActionResult::fail(reason);
        }
        let message = self
            .js8_checked(&request.preset, &request.speed, request.hz)
            .and_then(|speed| self.js8_message(&request.to, &request.text, speed, request.hz, qso_common::now()));
        let mut message = match message {
            Ok(message) => message,
            Err(reason) => return ActionResult::fail(reason),
        };
        message.beacon = message.frames.iter().any(|f| matches!(f.content(), qso_js8::Content::Beacon { cq: "", .. }));
        if let Some(session) = self.js8.as_mut() {
            session.auto.touched = Instant::now();
        }
        match self.js8_begin(message) {
            Ok(()) => ActionResult::ok(),
            Err(reason) => ActionResult::fail(reason),
        }
    }

    pub(crate) fn js8_auto(&mut self, value: Option<&str>) -> ActionResult {
        let Some(request) = value.and_then(|v| serde_json::from_str::<AutoRequest>(v).ok()) else {
            return ActionResult::fail("Choose what to send automatically.");
        };
        let on = request.reply || request.ack || request.heartbeat > 0;
        if !matches!(request.heartbeat, 0 | 10 | 15 | 30 | 60) {
            return ActionResult::fail("Choose how often to send a heartbeat.");
        }
        let was = self.js8.as_ref().map_or((false, false, 0), |s| (s.auto.reply, s.auto.ack, s.auto.heartbeat));
        let now = (request.reply, request.ack, request.heartbeat);
        let adds = (now.0 && !was.0) || (now.1 && !was.1) || (now.2 > 0 && now.2 != was.2);
        // Switching something off always works, whatever else is on the page.
        let checked = match self.js8_checked(&request.preset, &request.speed, request.hz) {
            Ok(speed) => Some((request.hz, speed)),
            Err(_) if !on || (!adds && now != was) => None,
            Err(reason) => return ActionResult::fail(reason),
        };
        // Being in the middle of a transmission is no obstacle.
        if let Some(reason) = self.js8_send_issue().filter(|_| adds && self.js8_sending().is_none()) {
            return ActionResult::fail(reason);
        }
        let short = |text: &str| qso_js8::clean(text).trim().chars().take(80).collect::<String>().trim().to_string();
        let Some(session) = self.js8.as_mut() else { return ActionResult::fail("Start listening first.") };
        let auto = &mut session.auto;
        if request.heartbeat > 0 && request.heartbeat != auto.heartbeat {
            auto.next_heartbeat = qso_common::now();
        }
        (auto.reply, auto.ack, auto.heartbeat) = (request.reply, request.ack, request.heartbeat);
        (auto.info, auto.status) = (short(&request.info), short(&request.status));
        auto.touched = Instant::now();
        if let Some((hz, speed)) = checked {
            (auto.hz, auto.speed) = (hz, speed);
        }
        // What was only going out because of a switch now off doesn't. On the air, it finishes.
        let mut waiting = std::mem::take(&mut auto.waiting);
        waiting.retain(|w| w.source.is_none_or(|s| auto.wants(s)));
        auto.waiting = waiting;
        let unwanted = session.tx.as_ref().is_some_and(|tx| {
            // Gone out whole counts too, if no tick has seen it yet: it's still to be recorded.
            let out = matches!(&tx.stage, Stage::Armed(frame) if matches!(frame.state.load(Ordering::Acquire), KEYED | beacon::RELEASING | beacon::FINISHED));
            !out && tx.waiting.source.is_some_and(|s| !session.auto.wants(s))
        });
        if unwanted {
            self.js8_cancel("JS8: an automatic message waiting to go out was dropped.");
        }
        self.js8_version = self.js8_version.wrapping_add(1);
        if was != now {
            let mut what = Vec::new();
            if request.reply {
                what.push("answers to questions".to_string());
            }
            if request.ack {
                what.push("reports to heartbeats".to_string());
            }
            if request.heartbeat > 0 {
                what.push(format!("a heartbeat every {} min", request.heartbeat));
            }
            self.log(if on { format!("JS8: sending {} automatically.", what.join(", ")) } else { "JS8: automatic sending off.".into() });
        }
        ActionResult::ok()
    }

    fn js8_begin(&mut self, waiting: Waiting) -> Result<(), String> {
        let Some(session) = self.js8.as_ref() else { return Err("Start listening first.".into()) };
        let dial = session.preset.hz;
        if self.fx4cr_profile() && !qso_radio::rig::fx4cr::supports_tx(dial) {
            return Err("The FX-4CR can't transmit on that frequency.".into());
        }
        if let Some(err) = self.open_tx_audio() {
            return Err(err);
        }
        let sample_rate = self.tx.sample_rate();
        if !(8_000.0..=192_000.0).contains(&sample_rate) {
            return Err("Sending JS8 needs an audio output from 8 to 192 kHz.".into());
        }
        // Off the station thread: a long message is several million samples.
        let (send, audio) = mpsc::sync_channel(1);
        let (gain, job) = (self.gain(), waiting.clone());
        let encode = move || {
            let _ = send.send(Arc::new(job.audio(sample_rate, gain)));
        };
        if std::thread::Builder::new().name("js8-encode".into()).spawn(encode).is_err() {
            return Err("Couldn't prepare the message's audio.".into());
        }
        self.js8_lend();
        self.log(format!("JS8: sending \"{}\" at {:.0} Hz, {}.", waiting.text, waiting.hz, waiting.speed.name()));
        let at = Instant::now();
        let session = self.js8.as_mut().expect("checked above");
        session.tx = Some(Sending {
            waiting,
            audio: Some(audio),
            samples: None,
            sample_rate,
            stage: Stage::Preparing { since: at },
            hardware: None,
            clock: Clock { utc: qso_common::now(), time: at },
            heartbeat: Arc::new(AtomicU64::new(0)),
        });
        self.js8_version = self.js8_version.wrapping_add(1);
        Ok(())
    }

    /// Stops the transmission at once; listening goes on.
    pub(crate) fn js8_cancel(&mut self, reason: &str) {
        let Some(sending) = self.js8.as_mut().and_then(|s| s.tx.take()) else { return };
        let now = qso_common::now();
        if let Stage::Armed(frame) = sending.stage {
            let keyed = frame.state.load(Ordering::Acquire) == KEYED;
            let play_at = frame.play_at;
            frame.cancel(&self.radio, &self.tx);
            let mut m = lock(&self.js8_monitor);
            m.unkeyed(now);
            if keyed && now > play_at {
                m.sent(&sending.waiting, &self.s.my_call.trim().to_uppercase(), play_at, false);
            }
        }
        self.js8_version = self.js8_version.wrapping_add(1);
        self.log(reason);
    }

    /// Stop sending, and Halt Tx: ends the transmission and everything automatic.
    pub(crate) fn js8_halt(&mut self) {
        if let Some(session) = self.js8.as_mut() {
            if session.auto.on() {
                session.auto.off();
                self.js8_version = self.js8_version.wrapping_add(1);
                self.log("JS8: automatic sending off.");
            }
            self.js8_cancel("JS8 transmission stopped.");
        }
    }

    fn js8_failed(&mut self, reason: &str) {
        self.js8_halt();
        self.log(format!("JS8 transmission stopped: {reason}"));
        self.notice = Some(format!("The JS8 transmission stopped. {reason}"));
    }

    pub(crate) fn js8_send_tick(&mut self, now: f64) {
        let Some(sending) = self.js8_sending() else { return };
        let at = Instant::now();
        let interlock = if self.swr_alert.is_some() {
            Some("The SWR is too high.")
        } else if !simulate() && Radio::wsjtx_running() {
            Some("WSJT-X started.")
        } else if !sending.clock.current(&sending.heartbeat, now, at) {
            Some("The computer's clock jumped or the station stopped responding.")
        } else {
            None
        };
        if let Some(reason) = interlock {
            self.js8_failed(reason);
            return;
        }
        let delay = self.s.tx_delay;
        let Some(session) = self.js8.as_mut() else { return };
        let dial = session.preset.hz;
        let Some(sending) = session.tx.as_mut() else { return };
        sending.heartbeat.store(sending.clock.elapsed_ms(at), Ordering::Release);
        if let Some(audio) = &sending.audio {
            match audio.try_recv() {
                Ok(samples) => (sending.samples, sending.audio) = (Some(samples), None),
                Err(TryRecvError::Disconnected) => {
                    self.js8_failed("The message's audio couldn't be prepared.");
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let since = match &mut sending.stage {
            Stage::Armed(frame) => {
                match supervise(frame, sending.hardware.as_ref(), dial, now, &self.radio, &self.tx) {
                    Ok(false) => {}
                    Ok(true) => self.js8_sent(),
                    Err(reason) => self.js8_failed(reason),
                }
                return;
            }
            Stage::Preparing { since } => since,
        };
        let reading = self.radio.receive_reading().filter(|r| r.hz == dial);
        let (Some(reading), Some(samples)) = (reading, sending.samples.clone()) else {
            if since.elapsed() > READY_LIMIT {
                self.js8_failed("The radio didn't confirm its dial in time.");
            }
            return;
        };
        *since = at;
        let lead = beacon::lead(&self.tx, delay);
        let play_at = next_start(sending.waiting.speed, now, lead);
        if play_at - lead - now > ARM_BEFORE {
            return;
        }
        let hardware = Hardware {
            generation: reading.generation,
            radio_lease: self.radio.tx_generation(),
            output_epoch: self.tx.epoch(),
            sample_rate: sending.sample_rate,
        };
        match beacon::arm(Kind::Long, &self.radio, &self.tx, sending.clock, &sending.heartbeat, &hardware, dial, play_at, delay, samples) {
            Ok(frame) => {
                lock(&self.js8_monitor).keyed(play_at - lead, frame.audio_end + 0.4);
                sending.stage = Stage::Armed(frame);
                sending.hardware = Some(hardware);
            }
            Err(reason) => self.js8_failed(reason),
        }
    }

    /// The message went out whole: listen again.
    fn js8_sent(&mut self) {
        let me = self.s.my_call.trim().to_uppercase();
        let Some(session) = self.js8.as_mut() else { return };
        let Some(sending) = session.tx.take() else { return };
        let Stage::Armed(frame) = &sending.stage else { return };
        session.auto.remember(&sending.waiting, &me);
        lock(&self.js8_monitor).sent(&sending.waiting, &me, frame.play_at, true);
        self.js8_version = self.js8_version.wrapping_add(1);
    }

    /// Answers and heartbeats, while listening.
    pub(crate) fn js8_automatic(&mut self, now: f64) {
        let me = self.s.my_call.trim().to_uppercase();
        let grid = grid4(self.s.operating_grid());
        let sender = Sender { call: &me, grid: &grid };
        let highest = Speed::ALL.map(|speed| (speed, self.js8_top(speed)));
        let Some(session) = self.js8.as_mut() else { return };
        let auto = &mut session.auto;
        let mut m = lock(&self.js8_monitor);
        let finished = m.take_finished();
        if !auto.on() {
            return;
        }
        if auto.touched.elapsed() > ATTENDED {
            auto.off();
            drop(m);
            self.js8_version = self.js8_version.wrapping_add(1);
            let text = "JS8's automatic sending was switched off after an hour without anyone at the page. Switch it on again to continue.";
            self.log(text);
            self.notice = Some(text.into());
            return;
        }
        for message in &finished {
            // When it ended: one that finished before a long transmission is too old to answer.
            let made = (message.last + message.speed.period() as i64) as f64;
            if now - made >= STALE {
                continue;
            }
            if let Some(text) = auto.answer(message, &me, &grid, &m.stations()) {
                // At the speed it was asked at, which the other station is sure to hear.
                // A faster one is wider: it may not fit as high as the offset chosen.
                let top = highest.iter().find(|(speed, _)| *speed == message.speed).map_or(auto.hz, |(_, top)| *top);
                auto.waiting.extend(Waiting::new(sender, "", &text, message.speed, auto.hz.min(top), now).map(|w| w.automatic(Source::Reply, made)));
            }
            let known = auto.answered.get(&message.from).is_some_and(|at| now - at < ANSWER_EVERY);
            if auto.ack && message.heartbeat && message.sound() && !known && Calls::is_callsign(&message.from) {
                auto.answered.insert(message.from.clone(), now);
                let width = message.speed.bandwidth();
                let hz = heartbeat_offset(|hz, w| m.occupied(hz, w), width, now);
                let text = format!("{} HEARTBEAT SNR {}", message.from, qso_js8::report(message.snr));
                auto.waiting.extend(Waiting::new(sender, "", &text, message.speed, hz, now).map(|w| w.automatic(Source::Report, made)));
            }
        }
        if auto.heartbeat > 0 && now >= auto.next_heartbeat && !auto.waiting.iter().any(|w| w.source == Some(Source::Heartbeat)) {
            auto.next_heartbeat = now + f64::from(auto.heartbeat) * 60.0;
            let hz = heartbeat_offset(|hz, w| m.occupied(hz, w), auto.speed.bandwidth(), now);
            let text = format!("HB {grid}");
            auto.waiting.extend(Waiting::new(sender, "", text.trim(), auto.speed, hz, now).map(|w| w.automatic(Source::Heartbeat, now)));
            self.js8_version = self.js8_version.wrapping_add(1);
        }
        auto.waiting.retain(|w| now - w.made < STALE && w.seconds() < LONGEST_SECONDS);
        // Heartbeats wait while someone is in the middle of a message to us.
        let arriving = m.arriving();
        let next = auto.waiting.iter().position(|w| !(w.beacon && arriving));
        drop(m);
        if next.is_none() || self.js8_send_issue().is_some() {
            return;
        }
        let waiting = next.and_then(|i| self.js8.as_mut().and_then(|s| s.auto.waiting.remove(i)));
        if let Some(waiting) = waiting {
            if let Some(reason) = self.js8_offset_issue(waiting.speed, waiting.hz) {
                self.js8_failed(&reason);
            } else if let Err(reason) = self.js8_begin(waiting) {
                self.js8_failed(&reason);
            }
        }
    }

    /// Logs a contact, as MFSK with submode JS8.
    pub(crate) fn js8_log(&mut self, value: Option<&str>) -> ActionResult {
        let Some(request) = value.and_then(|v| serde_json::from_str::<LogRequest>(v).ok()) else {
            return ActionResult::fail("Enter the contact's call sign and reports.");
        };
        let Some(dial) = self.js8.as_ref().map(|s| s.preset.hz) else {
            return ActionResult::fail("Log the contact while JS8 is on its frequency.");
        };
        let call = request.call.trim().to_uppercase();
        if !Calls::is_callsign(&call) || Calls::same(&call, self.s.my_call.trim()) {
            return ActionResult::fail("Enter the other station's call sign.");
        }
        let grid = request.grid.trim().to_uppercase();
        if !grid.is_empty() && !(grid.is_ascii() && matches!(grid.len(), 4 | 6) && Geo::coordinate(&grid).is_some()) {
            return ActionResult::fail("Enter a 4 or 6 character grid, or none.");
        }
        let (Some(sent), Some(rcvd)) = (logged_report(&request.sent), logged_report(&request.rcvd)) else {
            return ActionResult::fail("Enter each report as a number of dB, such as -12.");
        };
        let now = qso_common::now();
        let (start, hz) = {
            let mut m = lock(&self.js8_monitor);
            let found = (m.contact_start(&call, now).unwrap_or(now), m.sent_hz(&call));
            m.logged(&call, now);
            found
        };
        let hz = hz.map_or_else(|| self.js8.as_ref().map_or(1500.0, |s| s.auto.hz), f64::from);
        self.log_js8(QSORecord {
            call, grid, sent, rcvd, start, end: now, band: js8::band(dial), mode: Default::default(), dial_hz: dial,
            tx_freq: hz as i32, manual: true, answered_cq: false,
        });
        ActionResult::ok()
    }

    pub(crate) fn js8_send_state(&self) -> Value {
        let Some(sending) = self.js8_sending() else { return Value::Null };
        let (phase, starts, ends) = match &sending.stage {
            Stage::Preparing { .. } => ("waiting", None, None),
            Stage::Armed(frame) => (
                if frame.state.load(Ordering::Acquire) == KEYED { "transmitting" } else { "waiting" },
                Some(frame.play_at),
                Some(frame.audio_end),
            ),
        };
        json!({
            "phase": phase, "text": sending.waiting.text, "speed": sending.waiting.speed.name(), "hz": sending.waiting.hz.round() as i64,
            "frames": sending.waiting.frames.len(), "period": sending.waiting.speed.period(), "starts": starts, "ends": ends,
            "automatic": sending.waiting.source.is_some(),
        })
    }
}

fn grid4(grid: &str) -> String {
    grid.trim().chars().take(4).collect::<String>().to_uppercase()
}

#[cfg(test)]
impl Inner {
    /// Tests: a fifth of a second of tone, starting soon, in place of the message.
    pub(crate) fn js8_send_shorten(&mut self) {
        if let Some(sending) = self.js8.as_mut().and_then(|s| s.tx.as_mut()) {
            sending.audio = None;
            sending.samples = Some(Arc::new(vec![0.1; (0.2 * sending.sample_rate) as usize]));
            sending.waiting.speed = Speed::Turbo;
        }
    }

    /// The transmission ended, and no tick has seen it yet.
    pub(crate) fn js8_went_out(&self) -> bool {
        self.js8_sending().is_some_and(|tx| matches!(&tx.stage, Stage::Armed(frame) if frame.state.load(Ordering::Acquire) == beacon::FINISHED))
    }

    pub(crate) fn js8_unattended(&mut self) {
        if let Some(session) = self.js8.as_mut() {
            session.auto.touched = Instant::now().checked_sub(ATTENDED + Duration::from_secs(1)).expect("the computer has been up for an hour");
        }
    }

    pub(crate) fn js8_waiting(&self) -> Vec<String> {
        self.js8.as_ref().map(|s| s.auto.waiting.iter().map(|w| w.text.clone()).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qso_js8::{Assembler, Decode, Decoder, State, RATE};

    const ME: Sender = Sender { call: "K1ABC", grid: "FN42" };

    /// What we'd receive if `from` sent `text`.
    fn from(call: &str, text: &str) -> Message {
        let mut assembler = Assembler::default();
        let mut got = None;
        for (i, frame) in qso_js8::frames(Sender { call, grid: "EN61" }, "", text, Speed::Fast).into_iter().enumerate() {
            let decode = Decode { frame, hz: 1500.0, snr: -7, dt: 0.0, quality: 0.9 };
            got = assembler.add(Speed::Fast, 10 * i as i64, &decode).pop();
        }
        got.unwrap()
    }

    #[test]
    fn questions_to_us_are_answered_as_js8call_does() {
        let mut auto = Auto { reply: true, info: "10W DIPOLE".into(), ..Auto::default() };
        auto.last.insert("W9XYZ".into(), "W9XYZ HELLO".into());
        let heard = ["W9XYZ", "KD0TST", "K1ABC", "N1TST", "N2TST", "N3TST", "N4TST"];
        let answer = |auto: &Auto, text: &str| auto.answer(&from("W9XYZ", text), "K1ABC", "FN42", &heard);
        for (asked, answered) in [
            ("K1ABC SNR?", Some("W9XYZ SNR -07")),
            ("K1ABC GRID?", Some("W9XYZ GRID FN42")),
            ("K1ABC INFO?", Some("W9XYZ INFO 10W DIPOLE")),
            // No status set: nothing to say.
            ("K1ABC STATUS?", None),
            ("K1ABC HEARING?", Some("W9XYZ HEARING KD0TST N1TST N2TST N3TST")),
            ("K1ABC AGN?", Some("W9XYZ HELLO")),
            ("K1ABC MSG CALL ME TOMORROW", Some("W9XYZ ACK")),
            // Not questions, not to us, or to everybody.
            ("K1ABC SNR -12", None),
            ("K1ABC ACK", None),
            ("K1ABC HELLO THERE", None),
            ("K1ABC MSG TO:N1TST HELLO", None),
            ("KD0TST SNR?", None),
            ("@ALLCALL SNR?", None),
            ("CQ CQ CQ EN61", None),
            ("HB EN61", None),
        ] {
            assert_eq!(answer(&auto, asked).as_deref(), answered, "{asked}");
        }
        assert!(auto.answer(&from("K1ABC", "K1ABC SNR?"), "K1ABC", "FN42", &heard).is_none(), "ourselves");
        let mut doubtful = from("W9XYZ", "K1ABC SNR?");
        doubtful.suspect = true;
        assert!(auto.answer(&doubtful, "K1ABC", "FN42", &heard).is_none());
        doubtful = Message { state: State::Cut, suspect: false, ..doubtful };
        assert!(auto.answer(&doubtful, "K1ABC", "FN42", &heard).is_none());
        auto.off();
        assert!(answer(&auto, "K1ABC SNR?").is_none() && !auto.on());
    }

    /// The offset a contact is logged at: the last sent on, to them if there was one.
    #[test]
    fn the_offset_sent_on_is_remembered() {
        let monitor = js8::Monitor::new(&std::env::temp_dir());
        let send = |to: &str, hz: f64| lock(&monitor).sent(&Waiting::new(ME, to, "HELLO", Speed::Fast, hz, 0.0).unwrap(), "K1ABC", 0.0, true);
        assert_eq!(lock(&monitor).sent_hz("W9XYZ"), None);
        send("W9XYZ", 2000.0);
        send("KD0TST", 900.0);
        assert_eq!(lock(&monitor).sent_hz("W9XYZ"), Some(2000.0));
        assert_eq!(lock(&monitor).sent_hz("N1TST"), Some(900.0), "the last one to anybody");
    }

    /// AGN? is answered with the message before it, the same frames again, and never with AGN?.
    #[test]
    fn the_last_message_is_repeated_as_it_was_sent() {
        let sent = |to: &str, text: &str| Waiting::new(ME, to, text, Speed::Fast, 1500.0, 0.0).unwrap();
        for (to, text) in [("W9XYZ", "MSG MEET ON 40M"), ("", "W9XYZ MSG MEET ON 40M"), ("W9XYZ", "w9xyz hello again"), ("W9XYZ", "SNR -07")] {
            let mut auto = Auto { reply: true, ..Auto::default() };
            let first = sent(to, text);
            auto.remember(&first, "K1ABC");
            auto.remember(&sent("W9XYZ", "AGN?"), "K1ABC");
            let again = auto.answer(&from("W9XYZ", "K1ABC AGN?"), "K1ABC", "FN42", &[]).expect(text);
            assert_eq!(sent("", &again).frames, first.frames, "{text}");
        }
        let mut auto = Auto { reply: true, ..Auto::default() };
        auto.remember(&sent("W9XYZ", "AGN?"), "K1ABC");
        assert!(auto.answer(&from("W9XYZ", "K1ABC AGN?"), "K1ABC", "FN42", &[]).is_none());
    }

    /// The transmission is one stretch of audio with each frame at its own period's start.
    #[test]
    fn a_long_message_is_heard_frame_by_frame() {
        let w = Waiting::new(ME, "W9XYZ", "THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG TWICE", Speed::Turbo, 1200.0, 0.0).unwrap();
        assert!(w.frames.len() > 2);
        assert_eq!(w.text, "K1ABC: W9XYZ THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG TWICE");
        let audio = w.audio(RATE as f64, 0.5);
        assert!((audio.len() as f64 / RATE as f64 - w.seconds()).abs() < 0.001);
        let mut band = vec![0.0; (Speed::Turbo.start() * RATE as f64) as usize];
        band.extend(audio);
        let decoder = Decoder::new(Speed::Turbo);
        let got: Vec<Frame> =
            band.chunks(Speed::Turbo.period() * RATE).flat_map(|p| decoder.decode(p, 200.0, 4000.0)).map(|d| d.frame).collect();
        assert_eq!(got, w.frames);
    }

    #[test]
    fn transmissions_start_on_the_next_period_they_can_make() {
        // Normal, 0.4 s of lead: 1.4 s is needed before 1515.5.
        assert_eq!(next_start(Speed::Normal, 1514.0, 0.4), 1515.5);
        assert_eq!(next_start(Speed::Normal, 1514.2, 0.4), 1530.5);
        assert_eq!(next_start(Speed::Turbo, 1500.0, 0.4), 1506.1);
        for speed in Speed::ALL {
            // An answer to a frame copied at the first look makes the very next period.
            let copied = speed.start() + speed.duration() + 0.45;
            let next = next_start(speed, copied + 0.1, 0.4);
            assert_eq!(next, speed.period() as f64 + speed.start(), "{speed:?}");
        }
    }

    #[test]
    fn the_longest_message_fits_under_the_radio_keying_ceiling() {
        const { assert!(LONGEST_SECONDS + 2.0 < qso_radio::MAX_IMAGE_SECONDS) };
        let long = "ABC ".repeat(400);
        for speed in Speed::ALL {
            assert!(Waiting::new(ME, "", &long, speed, 1000.0, 0.0).unwrap().seconds() > LONGEST_SECONDS);
        }
    }

    #[test]
    fn heartbeats_find_a_clear_place() {
        for now in 0..50 {
            let hz = heartbeat_offset(|hz, w| hz < 800.0 && hz + w > 500.0, 50.0, now as f64 * 1.37);
            assert!((800.0..=950.0).contains(&hz), "{hz}");
            let full = heartbeat_offset(|_, _| true, 160.0, now as f64);
            assert!((500.0..=840.0).contains(&full));
        }
    }

    #[test]
    fn reports_are_logged_the_same_way() {
        assert_eq!(logged_report(" -7 ").as_deref(), Some("-07"));
        assert_eq!(logged_report("+3").as_deref(), Some("+03"));
        assert_eq!(logged_report("").as_deref(), Some(""));
        assert!(logged_report("599").is_none() && logged_report("x").is_none());
    }
}

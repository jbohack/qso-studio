//! Supervised WSPR-2 transmission. Session plans and frame authorization are
//! process-local. WSPR never creates a QSO plan, contact, or upload.
use crate::core::{Inner, PTT_LEAD};
use crate::files::simulate;
use crate::timer::{self, WorkItem};
use crate::web::ActionResult;
use qso_audio::{RxAudio, RxState, TxAudio};
use qso_ftx::wspr;
use qso_radio::{PttMethod, Radio};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const POWERS: &[i32] = &wspr::POWERS;

const PERIOD: i64 = 120;
const START_OFFSET: i64 = 1;
const FRAME_SECONDS: f64 = 162.0 * 8192.0 / 12_000.0;
const PREPARE_SECONDS: f64 = 3.0;
const FIRST_SLOT_LEAD: f64 = 6.0;
const MAX_KEY_LATE: f64 = 0.08;
const RELEASE_MARGIN: f64 = 0.35;
/// The longest PTT lead (a slow audio output needs more), and the notice `arm` needs before keying.
pub(crate) const MAX_LEAD: f64 = 1.0;
pub(crate) const KEY_NOTICE: f64 = 0.9;
const CLOCK_TOLERANCE: f64 = 0.25;
const TICK_TIMEOUT: u64 = 400;

/// How far off a keying, the clock and the station's tick may be.
struct Limits {
    key_late: f64,
    clock: f64,
    tick_ms: u64,
}

#[cfg(test)]
static CI_LIMITS: OnceLock<Limits> = OnceLock::new();

/// Only the isolated station controls test sends SSTV and JS8 in real time. GitHub's macOS
/// runners can pause its entire process for tenths of a second, including the PTT thread.
#[cfg(test)]
pub(crate) fn allow_ci_stalls() {
    if simulate() && std::env::var_os("CI").is_some() {
        CI_LIMITS.get_or_init(|| Limits { key_late: 1.5, clock: 1.5, tick_ms: 5_000 });
    }
}

fn limits() -> &'static Limits {
    #[cfg(test)]
    if let Some(limits) = CI_LIMITS.get() {
        return limits;
    }
    &Limits { key_late: MAX_KEY_LATE, clock: CLOCK_TOLERANCE, tick_ms: TICK_TIMEOUT }
}

pub(crate) const ARMED: u8 = 0;
pub(crate) const KEYED: u8 = 1;
pub(crate) const RELEASING: u8 = 2;
pub(crate) const FINISHED: u8 = 3;
pub(crate) const FAILED: u8 = 4;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    dial_hz: u64,
    call: String,
    grid: String,
    hz: u16,
    dbm: i32,
    percent: u16,
    periods: u16,
}

impl Request {
    fn cadence(&self) -> Result<i64, &'static str> {
        if !(1410..=1590).contains(&self.hz) || !POWERS.contains(&self.dbm) || !(1..=30).contains(&self.periods) {
            return Err("Choose a WSPR tone from 1410 to 1590 Hz, a standard power and 1 to 30 periods.");
        }
        match self.percent {
            10 => Ok(10),
            20 => Ok(5),
            25 => Ok(4),
            _ => Err("Choose a WSPR beacon duty of 10%, 20% or 25%."),
        }
    }
}

pub(crate) type Samples = Arc<Vec<f32>>;

struct EncodeJob {
    request: Request,
    sample_rate: f64,
    gain: f32,
    send: SyncSender<Option<Samples>>,
    cancelled: Arc<AtomicBool>,
}

struct Encoding {
    results: Receiver<Option<Samples>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Encoding {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

enum Waveform {
    Encoding(Encoding),
    Ready(Samples),
}

impl Waveform {
    fn start(request: &Request, sample_rate: f64, gain: f32) -> Result<Self, &'static str> {
        static WORKER: OnceLock<Option<SyncSender<EncodeJob>>> = OnceLock::new();
        let worker = WORKER.get_or_init(|| {
            let (queue, input) = mpsc::sync_channel::<EncodeJob>(1);
            std::thread::Builder::new().name("wspr-encode".into()).spawn(move || {
                for job in input {
                    if job.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let request = job.request;
                    let samples = wspr::encode(&request.call, &request.grid, request.dbm, f64::from(request.hz), job.sample_rate)
                        .filter(|s| (s.len() as f64 / job.sample_rate - FRAME_SECONDS).abs() <= 1.0 / job.sample_rate)
                        .map(|mut s| {
                            for sample in &mut s {
                                *sample *= job.gain;
                            }
                            Arc::new(s)
                        });
                    let _ = job.send.try_send(samples);
                }
            }).ok().map(|_| queue)
        });
        let Some(worker) = worker else { return Err("Could not start the WSPR audio encoder."); };
        let (send, results) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = EncodeJob { request: request.clone(), sample_rate, gain, send, cancelled: cancelled.clone() };
        worker.try_send(job).map_err(|_| "The WSPR encoder is completing earlier work. Try again in a moment.")?;
        Ok(Self::Encoding(Encoding { results, cancelled }))
    }

    fn ready(&mut self) -> Result<Option<Samples>, &'static str> {
        if let Self::Encoding(encoding) = self {
            match encoding.results.try_recv() {
                Ok(Some(samples)) => *self = Self::Ready(samples),
                Ok(None) => return Err("The WSPR encoder did not produce a complete frame."),
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => return Err("The WSPR audio encoder stopped."),
            }
        }
        match self {
            Self::Ready(samples) => Ok(Some(samples.clone())),
            Self::Encoding(_) => unreachable!(),
        }
    }
}

/// The station's clock when a session started: a UTC jump or a station that stopped ticking
/// (its heartbeat) cancels a transmission.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
    pub(crate) utc: f64,
    pub(crate) time: Instant,
}

impl Clock {
    pub(crate) fn elapsed_ms(self, time: Instant) -> u64 {
        time.saturating_duration_since(self.time).as_millis() as u64
    }

    fn valid(self, utc: f64, time: Instant) -> bool {
        ((utc - self.utc) - time.saturating_duration_since(self.time).as_secs_f64()).abs() <= limits().clock
    }

    pub(crate) fn current(self, heartbeat: &AtomicU64, utc: f64, time: Instant) -> bool {
        self.valid(utc, time)
            && self.elapsed_ms(time).saturating_sub(heartbeat.load(Ordering::Acquire)) <= limits().tick_ms
    }
}

/// One supervised transmission: key-up and key-down on the timing thread, the audio played only
/// while permitted.
pub(crate) struct Frame {
    ticket: u64,
    on: Arc<WorkItem>,
    off: Arc<WorkItem>,
    permit: Arc<AtomicBool>,
    pub(crate) state: Arc<AtomicU8>,
    pub(crate) play_at: f64,
    pub(crate) audio_end: f64,
    pub(crate) started: bool,
}

impl Frame {
    pub(crate) fn cancel(self, radio: &Arc<Radio>, tx: &TxAudio) {
        self.on.cancel();
        self.off.cancel();
        self.permit.store(false, Ordering::Release);
        radio.cancel_check(Some(self.ticket));
        tx.stop();
        // Releasing via the same timing thread also catches key-up which was
        // already in flight when the operator pressed Halt.
        let radio = radio.clone();
        if radio.transmitting() {
            radio.key_line(false, 0.0, 0);
        }
        timer::run_soon(move || {
            if radio.transmitting() {
                radio.key_line(false, 0.0, 0);
            }
        });
    }
}

/// The radio connection, lease and audio output a transmission was confirmed for.
pub(crate) struct Hardware {
    pub(crate) generation: u64,
    pub(crate) radio_lease: u64,
    pub(crate) output_epoch: u64,
    pub(crate) sample_rate: f64,
}

/// What a frame is: how long the radio may stay keyed, and how errors read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Wspr,
    /// A picture or a message: minutes at most, however long its audio is.
    Long,
}

pub(crate) struct Beacon {
    request: Request,
    start: i64,
    end: i64,
    next: i64,
    cadence: i64,
    sent: usize,
    clock: Clock,
    heartbeat: Arc<AtomicU64>,
    hardware: Hardware,
    waveform: Waveform,
    frame: Option<Frame>,
}

impl Beacon {
    fn first_slot(now: f64) -> i64 {
        // Leave time to prepare a full on-time transmission, even just before
        // a UTC boundary.
        (((now + FIRST_SLOT_LEAD) / PERIOD as f64).ceil() as i64) * PERIOD
    }

    fn new(request: Request, cadence: i64, clock: Clock, hardware: Hardware, waveform: Waveform) -> Self {
        let start = Self::first_slot(clock.utc);
        Self {
            end: start + i64::from(request.periods) * PERIOD, request, start, next: start, cadence, sent: 0,
            clock, heartbeat: Arc::new(AtomicU64::new(0)), hardware, waveform, frame: None,
        }
    }

    /// A selected transmit period is excluded from reception even if the
    /// radio has not keyed yet.
    pub(crate) fn reserves_period(&self, start: i64) -> bool {
        (self.start..self.end).contains(&start) && (start - self.start) % (self.cadence * PERIOD) == 0
    }

    fn defer_until(&mut self, earliest: Instant) {
        let wait = earliest.saturating_duration_since(self.clock.time).as_secs_f64();
        let start = Self::first_slot(self.clock.utc + wait);
        let delay = start - self.start;
        self.start += delay;
        self.end += delay;
        self.next += delay;
    }

    fn cooldown_after(&self, slot: i64) -> Instant {
        let elapsed = (slot + self.cadence * PERIOD) as f64 - FIRST_SLOT_LEAD - self.clock.utc;
        self.clock.time + Duration::from_secs_f64(elapsed)
    }

    fn snapshot(&self) -> Value {
        let state = self.frame.as_ref().map(|f| (f.state.load(Ordering::Acquire), f.play_at as i64));
        let next_tx = match state {
            Some((ARMED, play_at)) => Some(play_at),
            _ => self.reserves_period(self.next).then_some(self.next + START_OFFSET),
        };
        json!({
            "phase": if state.is_some_and(|(phase, _)| phase == KEYED) { "transmitting" } else { "waiting" },
            "dialHz": self.request.dial_hz, "hz": self.request.hz, "dbm": self.request.dbm,
            "percent": self.request.percent, "periods": self.request.periods, "sent": self.sent,
            "start": self.start, "end": self.end,
            "nextTx": next_tx,
        })
    }

    fn advance(&mut self) {
        self.next += self.cadence * PERIOD;
    }

    fn poll(&mut self, now: f64, at: Instant, radio: &Arc<Radio>, tx: &Arc<TxAudio>, delay: f64) -> Result<bool, &'static str> {
        if !self.clock.current(&self.heartbeat, now, at) {
            return Err("The station clock jumped or the station stopped responding.");
        }
        self.heartbeat.store(self.clock.elapsed_ms(at), Ordering::Release);
        if !radio.is_connected() || radio.connection_generation() != self.hardware.generation || radio.tx_generation() != self.hardware.radio_lease
            || radio.dial_hz() != self.request.dial_hz
        {
            return Err("The radio connection or the confirmed WSPR dial changed.");
        }
        if radio.busy_on_its_own() || radio.tuner_tuning() {
            return Err("The radio is transmitting by itself or the tuner started.");
        }
        if !simulate() && (!tx.is_open() || tx.epoch() != self.hardware.output_epoch) {
            return Err("The transmit audio output changed or stopped.");
        }
        if let Some(frame) = &mut self.frame {
            match frame.state.load(Ordering::Acquire) {
                FAILED => return Err("PTT or transmit audio could not start on time. Check the radio and dial."),
                FINISHED => {
                    if !frame.started && !simulate() {
                        return Err("The audio stream did not confirm a complete start.");
                    }
                    self.frame = None;
                    self.sent += 1;
                }
                KEYED => {
                    if !radio.refresh_beacon_watchdog(self.request.dial_hz)
                        && !matches!(frame.state.load(Ordering::Acquire), RELEASING | FINISHED)
                    {
                        return Err("The transmitter stopped before the WSPR frame ended.");
                    }
                    if !simulate() && !frame.started && now > frame.play_at {
                        frame.started = tx.last_play().is_some_and(|play| {
                            play.requested == frame.play_at && play.skipped_samples == 0
                        });
                        if !frame.started && now > frame.play_at + 0.2 {
                            return Err("The transmit audio missed its WSPR start time.");
                        }
                    }
                    if !simulate() && frame.started && now + tx.latency() + 0.25 < frame.audio_end && !tx.is_playing() {
                        return Err("Transmit audio stopped during the WSPR frame.");
                    }
                }
                _ => {}
            }
        }
        if now >= self.end as f64 {
            return Ok(false);
        }
        let waveform = self.waveform.ready()?;
        if self.reserves_period(self.next) && now >= self.next as f64 - PREPARE_SECONDS && self.frame.is_none() {
            let Some(samples) = waveform else { return Err("The WSPR audio wasn't ready before the scheduled frame."); };
            self.frame = Some(self.arm(radio, tx, delay, samples)?);
            self.advance();
        }
        Ok(true)
    }

    fn arm(&self, radio: &Arc<Radio>, tx: &Arc<TxAudio>, delay: f64, samples: Samples) -> Result<Frame, &'static str> {
        let play_at = (self.next + START_OFFSET) as f64;
        arm(Kind::Wspr, radio, tx, self.clock, &self.heartbeat, &self.hardware, self.request.dial_hz, play_at, delay, samples)
    }
}

/// How long before its audio a transmission keys the radio.
pub(crate) fn lead(tx: &TxAudio, delay: f64) -> f64 {
    PTT_LEAD.max(delay).max(tx.latency() + 0.2)
}

/// Arms one transmission of `samples` on `dial`, its audio starting at `play_at` (UTC): PTT is
/// planned after a fresh readback of the dial and keyed on the timing thread, and released after
/// the audio. Only keys while the station's clock and heartbeat stay current.
#[allow(clippy::too_many_arguments)]
pub(crate) fn arm(
    kind: Kind, radio: &Arc<Radio>, tx: &Arc<TxAudio>, clock: Clock, heartbeat: &Arc<AtomicU64>, hardware: &Hardware,
    dial: u64, play_at: f64, delay: f64, samples: Samples,
) -> Result<Frame, &'static str> {
    let wspr = kind == Kind::Wspr;
    let dry = simulate();
    let lead = lead(tx, delay);
    let key_at = play_at - lead;
    let audio_end = play_at + samples.len() as f64 / hardware.sample_rate;
    let off_at = audio_end + RELEASE_MARGIN;
    if lead > MAX_LEAD || key_at - qso_common::now() < KEY_NOTICE {
        return Err(if wspr { "The audio output or clock cannot meet the WSPR start time." } else { "The audio output can't start the transmission in time." });
    }
    let permit = Arc::new(AtomicBool::new(false));
    if !dry && !tx.play_complete(samples, play_at, permit.clone()) {
        return Err(if wspr { "The audio output refused the WSPR frame." } else { "The audio output refused the transmission." });
    }
    let until_key = Duration::from_secs_f64((key_at - qso_common::now()).max(0.0));
    // Keep the simulated ticket valid for the same extra time as the test's PTT deadline.
    #[cfg(test)]
    let until_key = if radio.simulated() {
        until_key + Duration::from_secs_f64(limits().key_late - MAX_KEY_LATE)
    } else {
        until_key
    };
    let ticket = match radio.plan_beacon_key(dial, until_key) {
        Some(ticket) => ticket,
        None => {
            tx.stop();
            return Err(if wspr { "WSPR could not verify the radio for simplex transmission." } else { "Couldn't verify the radio's dial and transmit state before keying." });
        }
    };
    let state = Arc::new(AtomicU8::new(ARMED));
    let on = {
        let heartbeat = heartbeat.clone();
        let state = state.clone();
        let permit = permit.clone();
        let radio = radio.clone();
        let tx = tx.clone();
        let output_epoch = hardware.output_epoch;
        let connection = hardware.generation;
        let radio_lease = hardware.radio_lease;
        let seconds = off_at - key_at + 0.5;
        let key: Box<dyn FnOnce() -> bool + Send> = if wspr {
            Box::new(radio.scheduled_beacon_key(dial, seconds, ticket))
        } else {
            Box::new(radio.scheduled_image_key(dial, seconds, ticket))
        };
        WorkItem::new(move || {
            let audio_ready = dry || (tx.is_open() && tx.epoch() == output_epoch && !Radio::wsjtx_running());
            let radio_ready = radio.connection_generation() == connection && radio.tx_generation() == radio_lease;
            let utc = qso_common::now();
            if !audio_ready || !radio_ready || utc < key_at || utc >= key_at + limits().key_late
                || !clock.current(&heartbeat, utc, Instant::now())
                || (!dry && utc + tx.latency() + 0.08 >= play_at) || !key()
            {
                radio.cancel_check(Some(ticket));
                tx.stop();
                state.store(FAILED, Ordering::Release);
                return;
            }
            if !dry && qso_common::now() + tx.latency() + 0.05 >= play_at {
                radio.key_line(false, 0.0, 0);
                tx.stop();
                state.store(FAILED, Ordering::Release);
                return;
            }
            permit.store(true, Ordering::Release);
            state.store(KEYED, Ordering::Release);
        })
    };
    let off = {
        let radio = radio.clone();
        let state = state.clone();
        let permit = permit.clone();
        WorkItem::new(move || {
            if state.compare_exchange(KEYED, RELEASING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                permit.store(false, Ordering::Release);
                let completed = radio.transmitting();
                radio.key_line(false, 0.0, 0);
                state.store(if completed { FINISHED } else { FAILED }, Ordering::Release);
            }
        })
    };
    radio.poll_faster(off_at - qso_common::now());
    timer::run_at(key_at, on.clone());
    timer::run_at(off_at, off.clone());
    Ok(Frame { ticket, on, off, permit, state, play_at, audio_end, started: dry })
}

impl Inner {
    pub(crate) fn beacon_state(&self) -> Value {
        self.beacon.as_ref().map_or(Value::Null, Beacon::snapshot)
    }

    pub(crate) fn beacon_readiness(&self) -> Result<(), String> {
        let dial = self.radio.dial_hz();
        let reason = if self.shutting_down || self.s.privacy_mode || self.beacon.is_some() || self.rx_locked() || self.super_hound.is_some() || self.scout.locked() {
            "Close the other operating session and turn off Privacy mode before starting WSPR."
        } else if !self.radio_connected() || crate::wspr::wspr_band(dial).is_none()
            || self.radio.receive_reading().is_none_or(|r| r.hz != dial)
        {
            "Connect the radio and verify its receive dial on a WSPR preset."
        } else if !self.wspr_dial_supported(dial) {
            "The FX-4CR cannot transmit on this WSPR preset."
        } else if self.receiver_busy() || (!simulate() && Radio::wsjtx_running()) {
            "Stop operating and release WSJT-X before starting WSPR."
        } else if self.s.ptt_method == PttMethod::Vox {
            "Select CAT, RTS or DTR PTT before starting WSPR."
        } else if !wspr::valid_message(&self.s.my_call, &grid4(self.s.operating_grid()), 0) {
            "Set a standard WSPR callsign and Maidenhead locator in Settings."
        } else if !simulate() && (!input_running(&self.rx) || self.s.audio_out.trim().is_empty()) {
            "Check the radio's audio input and output before starting WSPR."
        } else {
            return Ok(());
        };
        Err(reason.into())
    }

    pub(crate) fn beacon_start(&mut self, value: Option<&str>) -> ActionResult {
        let Some(request) = value.and_then(|v| serde_json::from_str::<Request>(v).ok()) else {
            return ActionResult::fail("Confirm the WSPR dial, tone, power, duty and duration.");
        };
        let cadence = match request.cadence() {
            Ok(cadence) => cadence,
            Err(reason) => return ActionResult::fail(reason),
        };
        if let Err(reason) = self.beacon_readiness() {
            return ActionResult::fail(reason);
        }
        if request.call != self.s.my_call || request.grid != grid4(self.s.operating_grid()) {
            return ActionResult::fail("The confirmed WSPR callsign or grid no longer matches station Settings.");
        }
        let Some(reading) = self.radio.receive_reading().filter(|r| r.hz == request.dial_hz) else {
            return ActionResult::fail("Confirm the WSPR preset matches the radio's current dial.");
        };
        // The highest of the four audio tones is just over two hertz above
        // center. WSPR always keeps the dial fixed, regardless of Fake It.
        if i32::from(request.hz) + 3 > self.s.tx_max_hz {
            return ActionResult::fail("Choose a WSPR tone below the station's Highest Tx audio setting.");
        }
        if let Some(err) = self.open_tx_audio() {
            return ActionResult::fail(err);
        }
        let sample_rate = self.tx.sample_rate();
        // Keep one frame in memory. Refuse unusual rates before allocating a
        // 110.6 s waveform.
        if !(8_000.0..=192_000.0).contains(&sample_rate) {
            return ActionResult::fail("WSPR requires an audio output from 8 to 192 kHz.");
        }
        let waveform = match Waveform::start(&request, sample_rate, self.gain()) {
            Ok(waveform) => waveform,
            Err(reason) => return ActionResult::fail(reason),
        };
        if self.radio.connection_generation() != reading.generation || self.radio.dial_hz() != request.dial_hz {
            return ActionResult::fail("The confirmed WSPR dial or radio connection changed.");
        }
        let clock = Clock { utc: qso_common::now(), time: Instant::now() };
        let hardware = Hardware {
            generation: reading.generation,
            radio_lease: self.radio.tx_generation(),
            output_epoch: self.tx.epoch(),
            sample_rate,
        };
        let mut session = Beacon::new(request, cadence, clock, hardware, waveform);
        if let Some(earliest) = self.beacon_cooldown {
            session.defer_until(earliest);
        }
        if self.wspr_between_frames(reading, session.start, session.end).is_err() {
            return ActionResult::fail("Could not start the WSPR decoder.");
        }
        self.beacon = Some(session);
        self.reset_listening();
        self.log("WSPR beacon armed for the confirmed dial.");
        ActionResult::ok()
    }

    pub(crate) fn beacon_stop(&mut self) {
        self.finish_beacon("WSPR beacon stopped.");
    }

    fn finish_beacon(&mut self, reason: &str) {
        if let Some(beacon) = self.beacon.take() {
            self.wspr = None;
            self.wspr_version = self.wspr_version.wrapping_add(1);
            if let Some(frame) = beacon.frame {
                frame.cancel(&self.radio, &self.tx);
            }
            self.reset_listening();
            self.log(reason);
        }
    }

    pub(crate) fn beacon_tick(&mut self, now: f64) {
        let Some(beacon) = &mut self.beacon else { return };
        if self.s.privacy_mode || self.swr_alert.is_some()
            || (!simulate() && (Radio::wsjtx_running() || !input_running(&self.rx)))
        {
            self.finish_beacon("WSPR beacon stopped after an interlock changed.");
            return;
        }
        let slot = beacon.next;
        let result = beacon.poll(now, Instant::now(), &self.radio, &self.tx, self.s.tx_delay);
        if beacon.next > slot {
            // A Stop followed immediately by Start must not shorten the
            // selected duty-cycle interval between two possible key-ups.
            self.beacon_cooldown = Some(beacon.cooldown_after(slot));
        }
        match result {
            Ok(true) => {}
            // No further key-ups are possible. Drain the final RX result first.
            Ok(false) if self.wspr.is_some() => {}
            Ok(false) => self.finish_beacon("WSPR beacon session finished."),
            Err(reason) => {
                self.finish_beacon(reason);
                self.notice = Some(format!("WSPR beacon stopped. {reason}"));
            }
        }
    }
}

fn input_running(rx: &RxAudio) -> bool {
    matches!(rx.state(), RxState::Running(_)) && rx.silent_for() < 2.0
}

fn grid4(grid: &str) -> String {
    grid.chars().take(4).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_request_is_bounded_to_standard_periods_tones_and_power() {
        let frame = |hz, dbm, percent, periods| Request { dial_hz: 14_095_600, call: "K1ABC".into(), grid: "FN42".into(), hz, dbm, percent, periods };
        assert_eq!(frame(1410, 0, 10, 1).cadence(), Ok(10));
        assert_eq!(frame(1500, 20, 20, 2).cadence(), Ok(5));
        assert_eq!(frame(1590, 30, 25, 30).cadence(), Ok(4));
        for invalid in [
            frame(1409, 0, 10, 1),
            frame(1591, 0, 10, 1),
            frame(1500, 2, 10, 1),
            frame(1500, 0, 26, 1),
            frame(1500, 0, 25, 0),
            frame(1500, 0, 25, 31),
        ] {
            assert!(invalid.cadence().is_err(), "{invalid:?}");
        }
        assert!(serde_json::from_str::<Request>(r#"{"dialHz":14095600,"call":"K1ABC","grid":"FN42","hz":1500,"dbm":10,"percent":25,"periods":30,"skipChecks":true}"#).is_err());
    }

    #[test]
    fn beacon_starts_on_even_utc_minutes_with_a_finite_cadence() {
        let time = Instant::now();
        let clock = Clock { utc: 119.0, time };
        let request = Request { dial_hz: 14_095_600, call: "K1ABC".into(), grid: "FN42".into(), hz: 1500, dbm: 20, percent: 25, periods: 9 };
        let hardware = Hardware { generation: 0, radio_lease: 0, output_epoch: 0, sample_rate: 12_000.0 };
        let mut beacon = Beacon::new(request, 4, clock, hardware, Waveform::Ready(Arc::new(vec![])));
        assert_eq!(Beacon::first_slot(113.9), 120);
        assert_eq!(beacon.start, 240);
        assert_eq!(beacon.end, 1320);
        assert!(!beacon.reserves_period(360));
        assert!(!beacon.reserves_period(239));
        assert!(beacon.reserves_period(240));
        assert_eq!(clock.elapsed_ms(beacon.cooldown_after(240)), 595_000);
        for start in [241, 721, 1201] {
            assert_eq!(beacon.snapshot()["nextTx"], start);
            beacon.advance();
        }
        assert!(beacon.snapshot()["nextTx"].is_null());
    }

    #[test]
    fn beacon_worker_produces_complete_pre_scaled_audio_for_the_live_session() {
        let request = Request { dial_hz: 14_095_600, call: "K1ABC".into(), grid: "FN42".into(), hz: 1500, dbm: 20, percent: 25, periods: 1 };
        let old = Waveform::start(&request, 12_000.0, 0.3).unwrap();
        drop(old);
        let mut current = Waveform::start(&request, 12_000.0, 0.1).unwrap_or_else(|_| {
            // An abandoned result may still be moving through the bounded
            // worker queue. Start again once that canceled job drops out.
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(job) = Waveform::start(&request, 12_000.0, 0.1) {
                    break job;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let samples = loop {
            if let Some(samples) = current.ready().unwrap() {
                break samples;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(samples.len(), 162 * 8192);
        let peak = samples.iter().copied().map(f32::abs).fold(0.0, f32::max);
        assert!((0.02..=0.1).contains(&peak), "{peak}");
    }

    #[test]
    fn beacon_frame_cancellation_withdraws_both_timer_jobs_and_audio_permit() {
        let dial = 14_095_600;
        let radio = Arc::new(Radio::new_simulated(dial));
        let tx = TxAudio::new();
        for keyed in [false, true] {
            let ticket = radio.plan_beacon_key(dial, Duration::from_secs(1)).unwrap();
            let key = radio.scheduled_beacon_key(dial, 112.0, ticket);
            let permit = Arc::new(AtomicBool::new(false));
            let on = {
                let permit = permit.clone();
                WorkItem::new(move || {
                    assert!(key());
                    permit.store(true, Ordering::Release);
                })
            };
            let off = WorkItem::new(|| panic!("cancelled off task ran"));
            let frame = Frame {
                ticket, on: on.clone(), off: off.clone(), permit: permit.clone(),
                state: Arc::new(AtomicU8::new(ARMED)), play_at: 0.0, audio_end: 0.0, started: false,
            };
            if keyed {
                on.perform();
                assert!(radio.transmitting() && permit.load(Ordering::Acquire));
            }
            frame.cancel(&radio, &tx);
            assert!(on.is_cancelled() && off.is_cancelled());
            assert!(!permit.load(Ordering::Acquire));
            on.perform();
            off.perform();
            assert!(!radio.transmitting());
            let (done, released) = std::sync::mpsc::channel();
            timer::run_soon(move || done.send(()).unwrap());
            released.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }

    #[test]
    fn beacon_clock_interlock_rejects_stale_station_and_utc_jumps() {
        let time = Instant::now();
        let clock = Clock { utc: 200.0, time };
        let heartbeat = AtomicU64::new(30);
        assert!(clock.current(&heartbeat, 200.05, time + Duration::from_millis(50)));
        assert!(!clock.current(&heartbeat, 201.0, time + Duration::from_millis(50)));
        assert!(!clock.current(&heartbeat, 199.9, time + Duration::from_millis(350)));
        assert!(!clock.current(&heartbeat, 200.5, time + Duration::from_millis(500)));
    }
}

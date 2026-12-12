//! WSPR-2 listens on one operator-selected dial. The station owns the receive-only
//! lease and validates the capture identity. A single worker copies and decodes
//! complete UTC periods without holding the station lock.
use crate::core::Inner;
use crate::files::simulate;
use crate::web::ActionResult;
use qso_audio::{RxAudio, RxState};
use qso_radio::{Radio, ReceiveReading};
use serde::Deserialize;
use crate::wspr_history::{self, Observation as Spot};
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

const PERIOD: i64 = 120;
const SAMPLES: usize = PERIOD as usize * RxAudio::RATE as usize;
const AUDIO_GRACE: f64 = 0.5;
const MAX_CLOCK_STEP: f64 = 5.0;
const DECODE_TIMEOUT: f64 = 30.0;
const MAX_ROWS: usize = 200;

// WSJT-X Working Frequencies, USB dial. The 6m preset is listed there for Regions 2 and 3.
const PRESETS: &[(&str, u64)] = &[
    ("160m", 1_836_600),
    ("80m", 3_568_600),
    ("40m", 7_038_600),
    ("30m", 10_138_700),
    ("20m", 14_095_600),
    ("17m", 18_104_600),
    ("15m", 21_094_600),
    ("12m", 24_924_600),
    ("10m", 28_124_600),
    ("6m", 50_293_000),
    ("2m", 144_489_000),
    ("70cm", 432_300_000),
];

pub(crate) fn wspr_band(dial: u64) -> Option<&'static str> {
    PRESETS
        .iter()
        .find_map(|&(band, hz)| (hz == dial).then_some(band))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    dial_hz: u64,
    start: i64,
    end: i64,
    upload: bool,
    #[serde(default)]
    call: String,
    #[serde(default)]
    grid: String,
}

impl Options {
    fn first_period(&self, now: f64) -> Option<i64> {
        // Integer bounds keep conversion to/from f64 unambiguous, even for malformed input.
        const LAST_UTC: i64 = 253_402_300_799; // 9999-12-31T23:59:59Z
        if !(0..=LAST_UTC).contains(&self.start)
            || !(0..=LAST_UTC).contains(&self.end)
            || (self.start != 0 && self.start < now.floor() as i64)
        {
            return None;
        }
        let first = (now.max(self.start as f64) / PERIOD as f64).ceil() as i64 * PERIOD;
        (first + PERIOD <= LAST_UTC && (self.end == 0 || first + PERIOD <= self.end))
            .then_some(first)
    }
}

pub(crate) type Received = Spot;

#[derive(Clone, Copy)]
struct Job {
    session: u64,
    utc: i64,
}

struct Outcome {
    job: Job,
    // None is missing/unusable audio. Some(empty) is a valid observation.
    spots: Option<Vec<qso_ftx::wspr::Spot>>,
}

pub(crate) struct Decoder {
    jobs: SyncSender<Job>,
    outcomes: Receiver<Outcome>,
    busy: bool,
}

impl Decoder {
    fn start(rx: &RxAudio) -> std::io::Result<Self> {
        Self::with_decode(rx, qso_ftx::wspr::decode)
    }

    pub(crate) fn with_decode(
        rx: &RxAudio,
        decode: impl Fn(&[f32]) -> Vec<qso_ftx::wspr::Spot> + Send + 'static,
    ) -> std::io::Result<Self> {
        let read = rx.period_reader();
        let (jobs, input) = mpsc::sync_channel::<Job>(1);
        let (output, outcomes) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("wspr-rx".into())
            .spawn(move || {
                for job in input {
                    let (samples, continuous) = read(job.utc as f64, SAMPLES);
                    let spots = (continuous && samples.iter().all(|v| v.is_finite()))
                        .then(|| decode(&samples));
                    if output.send(Outcome { job, spots }).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            jobs,
            outcomes,
            busy: false,
        })
    }

    fn send(&mut self, job: Job) -> Result<(), ()> {
        self.jobs.try_send(job).map_err(|_| ())?;
        self.busy = true;
        Ok(())
    }

    fn poll(&mut self) -> Result<Option<Outcome>, ()> {
        match self.outcomes.try_recv() {
            Ok(output) => {
                self.busy = false;
                Ok(Some(output))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(()),
        }
    }
}

pub(crate) struct WsprSession {
    id: u64,
    dial: u64,
    generation: u64,
    start: i64,
    end: i64,
    upload: bool,
    previous: f64,
    next: i64,
    pending: Option<i64>,
    periods: usize,
    skipped: usize,
}

impl WsprSession {
    fn phase(&self, now: f64) -> &'static str {
        if self.pending.is_some() {
            "decoding"
        } else if now < self.start as f64 {
            "scheduled"
        } else {
            "listening"
        }
    }

    fn slot_due(&self, now: f64, audio_end: f64) -> bool {
        let complete = (self.next + PERIOD) as f64;
        (self.end == 0 || self.next + PERIOD <= self.end)
            && now >= complete
            && (audio_end >= complete || now >= complete + AUDIO_GRACE)
    }

    fn finished(&self, now: f64) -> bool {
        self.end != 0
            && now >= self.end as f64
            && self.next + PERIOD > self.end
            && self.pending.is_none()
    }
}

impl Inner {
    pub(crate) fn on_wspr_dial(&self) -> bool {
        self.radio_connected() && wspr_band(self.radio.dial_hz()).is_some()
    }

    pub(crate) fn wspr_lookup(&self, call: Option<&str>) -> ActionResult {
        if self.s.privacy_mode || call != Some(self.s.my_call.as_str()) {
            return ActionResult::fail("Check your station identity before looking up reports.");
        }
        match self.wspr_reports.request(&self.s.my_call) {
            Ok(()) => ActionResult::ok(),
            Err(reason) => ActionResult::fail(reason),
        }
    }

    pub(crate) fn wspr_dial(&mut self, value: Option<&str>) -> ActionResult {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Dial { from_hz: u64, dial_hz: u64 }
        let Some(req) = value.and_then(|v| serde_json::from_str::<Dial>(v).ok()) else {
            return ActionResult::fail("Choose a WSPR dial.");
        };
        let read = match self.wspr_receiver() {
            Ok(read) => read,
            Err(reason) => return ActionResult::fail(reason),
        };
        if req.from_hz != read.hz || !self.wspr_dial_supported(req.dial_hz)
            || (!simulate() && Radio::wsjtx_running())
        {
            return ActionResult::fail("Check the receiver and select the dial again.");
        }
        self.reset_listening();
        self.radio.set_dial(req.dial_hz);
        ActionResult::ok_with("WSPR dial requested. Check the readback before starting.")
    }

    pub(crate) fn wspr_locked(&self) -> bool {
        self.wspr.is_some() && self.beacon.is_none()
    }

    pub(crate) fn wspr_blocks(&self, action: &str, value: Option<&str>) -> bool {
        self.wspr_locked()
            && !matches!(
                action,
                "halt" | "stop" | "disconnect" | "dismissNotice" | "dismissSwr" | "wsprStop" | "wsprReports"
            )
            && !(action == "set" && value == Some("privacyMode=1"))
    }

    pub(crate) fn wspr_dial_supported(&self, dial: u64) -> bool {
        wspr_band(dial).is_some()
            && (!self.fx4cr_profile() || qso_radio::rig::fx4cr::supports_tx(dial))
    }

    pub(crate) fn wspr_dial_readiness(&self) -> Result<(), &'static str> {
        self.wspr_receiver().map(|_| ())
    }

    fn wspr_receiver(&self) -> Result<ReceiveReading, &'static str> {
        if self.shutting_down {
            return Err("QSO Studio is shutting down.");
        }
        if self.s.privacy_mode {
            return Err("Turn off Privacy mode before listening for WSPR.");
        }
        if self.wspr_locked() || self.scout.locked() {
            return Err("Stop the other receiver session before starting WSPR.");
        }
        if !self.radio_connected() {
            return Err("Connect the radio before listening for WSPR.");
        }
        if self.receiver_busy() {
            return Err("Stop operation and resolve pending transmission, tuning or SWR alerts.");
        }
        if !simulate()
            && (!matches!(self.rx.state(), RxState::Running(_)) || self.rx.status().all_zero)
        {
            return Err("Start receiving radio audio before listening for WSPR.");
        }
        self.radio
            .receive_reading()
            .ok_or("Wait for a fresh idle receive dial readback.")
    }

    fn wspr_issue(&self, dial: u64) -> Result<ReceiveReading, &'static str> {
        let read = self.wspr_receiver()?;
        if !self.wspr_dial_supported(dial) {
            return Err("Select a supported WSPR dial in USB or data USB.");
        }
        if read.hz != dial {
            return Err("Wait for a fresh idle readback on the selected WSPR dial.");
        }
        Ok(read)
    }

    pub(crate) fn wspr_state(&self, now: f64, _local: bool) -> Value {
        if self.s.privacy_mode {
            return Value::Null;
        }
        self.wspr.as_ref().filter(|_| self.beacon.is_none()).map_or(Value::Null, |session| json!({
            "phase": session.phase(now), "upload": session.upload, "dialHz": session.dial, "start": session.start, "end": session.end,
            "periodStart": session.pending.unwrap_or(session.next), "periods": session.periods, "skipped": session.skipped,
        }))
    }

    pub(crate) fn web_wspr(&self, local: bool) -> Value {
        let visible = !self.s.privacy_mode;
        let identity = visible && local;
        let dial = self.radio.dial_hz();
        let reason = self.wspr_issue(dial).err().unwrap_or_default();
        let beacon_reason = identity.then(|| self.beacon_readiness().err()).flatten();
        let dial_reason = self.wspr_dial_readiness().err().unwrap_or_default();
        json!({
            "local": local, "simulated": simulate(),
            "beacon": self.beacon_state(), "beaconReady": identity && beacon_reason.is_none(),
            "beaconReason": beacon_reason, "powers": crate::beacon::POWERS,
            "call": identity.then_some(&self.s.my_call), "grid": identity.then_some(self.s.operating_grid()),
            "history": visible.then(|| self.wspr_history.snapshot()),
            "reports": identity.then(|| self.wspr_reports.snapshot()), "active": self.wspr_state(qso_common::now(), true),
            "ready": reason.is_empty(), "reason": reason, "dialHz": dial,
            "dialReady": dial_reason.is_empty(), "dialReason": dial_reason,
            "presets": PRESETS.iter().map(|(band, dial)| json!({
                "band": band, "dialHz": dial, "supported": self.wspr_dial_supported(*dial),
            })).collect::<Vec<_>>(),
            "rows": self.wspr_rows.iter().filter(|_| !self.s.privacy_mode).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn wspr_start(&mut self, value: Option<&str>) -> ActionResult {
        let Some(options) = value
            .filter(|v| v.trim_start().starts_with('{'))
            .and_then(|v| serde_json::from_str::<Options>(v).ok())
        else {
            return ActionResult::fail(
                "Supply a WSPR dial, a UTC schedule and the upload setting.",
            );
        };
        if options.upload && (simulate() || self.s.privacy_mode || options.call != self.s.my_call
            || options.grid != self.s.operating_grid() || wspr_history::call(&options.call).is_none()
            || wspr_history::grid(&options.grid).is_none())
        {
            return ActionResult::fail("WSPRnet requires a live station and the confirmed callsign and locator.");
        }
        let now = qso_common::now();
        let Some(first) = options.first_period(now) else {
            return ActionResult::fail(
                "Choose a future time range that can hold a complete UTC WSPR period.",
            );
        };
        let read = match self.wspr_issue(options.dial_hz) {
            Ok(read) => read,
            Err(reason) => return ActionResult::fail(reason),
        };
        if !simulate() && Radio::wsjtx_running() {
            return ActionResult::fail("Release the radio from WSJT-X before listening for WSPR.");
        }
        if !self.radio.begin_receive_only() {
            return ActionResult::fail("Wait for the radio to finish its pending work.");
        }
        // A completed read from another dial or connection cannot authorize the session.
        if !self
            .radio
            .receive_reading()
            .is_some_and(|current| current.hz == read.hz && current.generation == read.generation)
        {
            self.radio.end_receive_only();
            return ActionResult::fail("Wait for a fresh idle readback on the selected WSPR dial.");
        }
        if self.wspr_decoder.is_none() {
            let Ok(decoder) = Decoder::start(&self.rx) else {
                self.radio.end_receive_only();
                return ActionResult::fail("Could not start the WSPR decoder.");
            };
            self.wspr_decoder = Some(decoder);
        }
        self.wspr_version = self.wspr_version.wrapping_add(1);
        if !options.upload { self.wspr_reports.cancel_uploads(); }
        self.wspr = Some(WsprSession {
            id: self.wspr_version,
            dial: read.hz,
            generation: read.generation,
            start: first,
            end: options.end,
            upload: options.upload,
            previous: now,
            next: first,
            pending: None,
            periods: 0,
            skipped: 0,
        });
        self.wspr_rows.clear();
        self.reset_listening();
        self.log("WSPR listening armed on the current dial. Transmit controls locked.");
        ActionResult::ok()
    }

    /// A beacon owns the radio lease. Its receive periods use the same bounded
    /// decoder and history as monitoring, without a second CAT lock or uploads.
    pub(crate) fn wspr_between_frames(&mut self, read: ReceiveReading, start: i64, end: i64) -> std::io::Result<()> {
        if self.wspr_decoder.is_none() {
            self.wspr_decoder = Some(Decoder::start(&self.rx)?);
        }
        self.wspr_reports.cancel_uploads();
        self.wspr_version = self.wspr_version.wrapping_add(1);
        self.wspr_rows.clear();
        self.wspr = Some(WsprSession {
            id: self.wspr_version, dial: read.hz, generation: read.generation, start, end,
            upload: false, previous: qso_common::now(), next: start, pending: None, periods: 0, skipped: 0,
        });
        Ok(())
    }

    pub(crate) fn wspr_stop(&mut self) {
        self.wspr_reports.cancel_uploads();
        self.wspr_finish("WSPR listening stopped. Operating remains stopped.");
    }

    fn wspr_finish(&mut self, reason: &str) {
        if self.wspr.take().is_some() {
            self.wspr_version = self.wspr_version.wrapping_add(1);
            if self.beacon.is_some() {
                self.beacon_stop();
            } else {
                self.radio.end_receive_only();
            }
            self.reset_listening();
            self.log(reason);
        }
    }

    pub(crate) fn wspr_clear(&mut self) {
        self.wspr_reports.clear();
        self.wspr_stop();
        if !self.wspr_rows.is_empty() {
            self.wspr_rows.clear();
            self.wspr_version = self.wspr_version.wrapping_add(1);
        }
    }

    pub(crate) fn wspr_tick(&mut self, now: f64) {
        if self.wspr.as_ref().is_some_and(|session| {
            self.s.privacy_mode
                || (self.beacon.is_none() && self.receiver_busy())
                || (!simulate() && !matches!(self.rx.state(), RxState::Running(_)))
                || (self.beacon.is_none() && !self.radio.receive_reading().is_some_and(|read| {
                    read.hz == session.dial && read.generation == session.generation
                }))
        }) {
            self.wspr_finish("WSPR stopped because the receiver, dial or audio input changed.");
        }
        let outcome = match self.wspr_decoder.as_mut().map_or(Ok(None), Decoder::poll) {
            Ok(outcome) => outcome,
            Err(()) => {
                self.wspr_decoder = None;
                self.wspr_finish("The WSPR decoder stopped responding.");
                return;
            }
        };
        let Some(session) = self.wspr.as_mut() else {
            return;
        };
        if now < session.previous || now - session.previous > MAX_CLOCK_STEP {
            self.wspr_finish("WSPR stopped because the UTC clock jumped.");
            return;
        }
        if session
            .pending
            .is_some_and(|utc| now >= (utc + PERIOD) as f64 + DECODE_TIMEOUT)
        {
            self.wspr_finish(
                "WSPR stopped because the decoder did not finish the capture in time.",
            );
            return;
        }
        let mut changed = session.phase(session.previous) != session.phase(now);
        session.previous = now;
        if let Some(outcome) = outcome.filter(|outcome| {
            outcome.job.session == session.id && session.pending == Some(outcome.job.utc)
        }) {
            session.pending = None;
            if let Some(spots) = outcome.spots {
                session.periods += 1;
                let dial = session.dial;
                self.wspr_install(dial, outcome.job.utc, spots);
            } else {
                session.skipped += 1;
            }
            changed = true;
        }
        let (Some(session), Some(decoder)) = (&mut self.wspr, &mut self.wspr_decoder) else {
            return;
        };
        if session.slot_due(now, self.rx.newest_time()) {
            let utc = session.next;
            session.next += PERIOD;
            if self.beacon.as_ref().is_some_and(|beacon| beacon.reserves_period(utc)) {
                // Even an aborted transmission is never evidence of a quiet band.
            } else if decoder.busy || now >= (utc + PERIOD) as f64 + MAX_CLOCK_STEP {
                session.skipped += 1;
            } else if decoder
                .send(Job {
                    session: session.id,
                    utc,
                })
                .is_ok()
            {
                session.pending = Some(utc);
            } else {
                self.wspr_finish("The WSPR decoder could not accept a capture.");
                return;
            }
            changed = true;
        }
        if session.finished(now) {
            self.wspr_finish("The WSPR listening schedule ended.");
        } else if changed {
            self.wspr_version = self.wspr_version.wrapping_add(1);
        }
    }

    fn wspr_install(&mut self, dial: u64, utc: i64, spots: Vec<qso_ftx::wspr::Spot>) {
        let Some(band) = wspr_band(dial) else { return };
        for spot in spots {
            let observation = Spot {
                utc,
                band: band.to_owned(),
                dial_hz: dial,
                hz: dial as f64 + spot.hz,
                call: spot.call,
                grid: spot.grid,
                dbm: spot.dbm,
                snr: spot.snr,
                dt: spot.dt,
                drift: spot.drift,
            };
            self.wspr_history.record(observation.clone());
            if self.wspr.as_ref().is_some_and(|s| s.upload) && !self.s.privacy_mode && !simulate()
                && !qso_common::Calls::same(&self.s.my_call, &observation.call)
            {
                if let Err(reason) = self.wspr_reports.upload(&self.s.my_call, self.s.operating_grid(), observation.clone()) {
                    self.log(reason);
                }
            }
            self.wspr_rows.push_back(observation);
            if self.wspr_rows.len() > MAX_ROWS {
                self.wspr_rows.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_uses_full_even_minute_periods() {
        let mut options = Options {
            dial_hz: 14_095_600,
            start: 0,
            end: 0,
            upload: false,
            call: String::new(),
            grid: String::new(),
        };
        assert_eq!(options.first_period(239.9), Some(240));
        assert_eq!(options.first_period(240.0), Some(240));
        assert_eq!(options.first_period(240.1), Some(360));

        options.start = 361;
        options.end = 599;
        assert_eq!(options.first_period(239.9), None);
        options.end = 600;
        assert_eq!(options.first_period(239.9), Some(480));
        assert_eq!(options.first_period(362.0), None);

        options.start = i64::MAX;
        options.end = 0;
        assert_eq!(options.first_period(239.9), None);
    }
}

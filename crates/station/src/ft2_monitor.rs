//! FT2 shares the receiver, never the operating sequencer. Each listening session
//! owns its worker and result channel. Stopping drops both ends on the station
//! side, so a late result cannot enter a new session even on the same dial.
use crate::core::Inner;
use crate::files::simulate;
use crate::web::ActionResult;
use qso_audio::{RxAudio, RxState};
use qso_common::FtxMode;
use qso_ftx::{Ft2Decoder, Raw};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::Instant;

const MODE: FtxMode = FtxMode::Ft2;
const PERIOD: f64 = MODE.period();
const CAPTURE: f64 = MODE.decode_at();
const SAMPLES: usize = (CAPTURE * RxAudio::RATE) as usize;
const MAX_ROWS: usize = 200;

struct Input {
    slot: i64,
    audio: Vec<f32>,
}

struct Output {
    slot: i64,
    elapsed_ms: u128,
    decodes: Vec<Raw>,
}

pub(crate) struct Monitor {
    dial: u64,
    previous: f64,
    next: i64,
    pending: bool,
    send: SyncSender<Input>,
    results: Receiver<Output>,
    periods: usize,
    skipped: usize,
    last_ms: Option<u128>,
    pub(crate) rows: VecDeque<Value>,
}

impl Monitor {
    fn start(dial: u64, now: f64) -> std::io::Result<Self> {
        let (send, inputs) = mpsc::sync_channel::<Input>(1);
        let (worker, results) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("ft2-rx".into()).spawn(move || {
            let mut decoder = Ft2Decoder::new();
            for input in inputs {
                let start = Instant::now();
                let decodes = decoder.decode(&input.audio, 2);
                let output = Output { slot: input.slot, elapsed_ms: start.elapsed().as_millis(), decodes };
                if worker.send(output).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            dial, previous: now, next: (now / PERIOD).ceil() as i64, pending: false, send, results,
            periods: 0, skipped: 0, last_ms: None, rows: VecDeque::new(),
        })
    }

    fn poll(&mut self, now: f64, rx: &RxAudio) -> Result<bool, ()> {
        if now < self.previous || now - self.previous > PERIOD {
            return Err(());
        }
        self.previous = now;
        let mut changed = false;
        match self.results.try_recv() {
            Err(TryRecvError::Disconnected) => return Err(()),
            Err(TryRecvError::Empty) => {}
            Ok(result) => {
                self.pending = false;
                changed = true;
                self.install(result);
            }
        }
        let start = self.next as f64 * PERIOD;
        if now < start + CAPTURE || (now < start + CAPTURE + 0.25 && rx.newest_time() < start + CAPTURE) {
            return Ok(changed);
        }
        let slot = self.next;
        self.next += 1;
        if self.pending || now >= start + PERIOD {
            self.skipped += 1;
            return Ok(true);
        }
        let (audio, complete) = rx.period_samples(start, SAMPLES);
        if !complete {
            self.skipped += 1;
        } else {
            self.send.try_send(Input { slot, audio }).map_err(|_| ())?;
            self.pending = true;
        }
        Ok(true)
    }

    fn install(&mut self, result: Output) {
        self.periods += 1;
        self.last_ms = Some(result.elapsed_ms);
        let utc_ms = (MODE.start_of_slot(result.slot) * 1000.0) as i64 % 86_400_000;
        for d in result.decodes {
            self.rows.push_back(json!({
                "mode": "FT2", "source": "QSO Studio", "utcMs": utc_ms, "dialHz": self.dial,
                "snr": d.snr, "dt": d.dt, "freq": d.freq, "message": d.text, "lowConfidence": d.ap != 0,
            }));
            if self.rows.len() > MAX_ROWS {
                self.rows.pop_front();
            }
        }
    }
}

impl Inner {
    pub(crate) fn ft2_state(&self) -> Value {
        self.ft2.as_ref().map_or(Value::Null, |rx| json!({
            "dialHz": rx.dial, "periods": rx.periods, "skipped": rx.skipped, "lastMs": rx.last_ms,
            "simulated": simulate(), "period": PERIOD, "decodeAt": CAPTURE, "bandwidth": MODE.bandwidth(),
            "txStart": MODE.tx_start(), "txDuration": MODE.tx_duration(),
        }))
    }

    pub(crate) fn ft2_start(&mut self, value: Option<&str>) -> ActionResult {
        let dial = self.radio.dial_hz();
        if self.s.privacy_mode || self.ft2.is_some() || self.wspr_locked() || self.scout.locked() {
            return ActionResult::fail("Close the other receiver view and turn off Privacy mode first.");
        }
        if !self.radio_connected() || dial == 0 || value.and_then(|v| v.parse::<u64>().ok()) != Some(dial) {
            return ActionResult::fail("Connect the radio and check the current receive dial.");
        }
        if self.receiver_busy() || (!simulate() && qso_radio::Radio::wsjtx_running()) || (!simulate() && !matches!(self.rx.state(), RxState::Running(_))) {
            return ActionResult::fail("Stop operating, check receiver audio and release WSJT-X before listening for FT2.");
        }
        if !self.radio.begin_receive_only() {
            return ActionResult::fail("Wait for the radio to finish its pending work.");
        }
        let Ok(receiver) = Monitor::start(dial, qso_common::now()) else {
            self.radio.end_receive_only();
            return ActionResult::fail("Could not start the FT2 decoder.");
        };
        self.ft2 = Some(receiver);
        self.ft2_version = self.ft2_version.wrapping_add(1);
        self.reset_listening();
        self.log("Listening for FT2 on the current dial. Transmit controls locked.");
        ActionResult::ok()
    }

    pub(crate) fn ft2_stop(&mut self) {
        if self.ft2.take().is_some() {
            self.ft2_version = self.ft2_version.wrapping_add(1);
            self.radio.end_receive_only();
            self.reset_listening();
            self.log("FT2 listening stopped. Operating remains stopped.");
        }
    }

    pub(crate) fn ft2_tick(&mut self, now: f64) {
        if self.ft2.is_none() {
            return;
        }
        if self.s.privacy_mode || !self.radio_connected() || self.receiver_busy() {
            self.ft2_stop();
            return;
        }
        let Some(rx) = self.ft2.as_mut() else { return };
        if self.radio.dial_hz() != rx.dial {
            self.ft2_stop();
            return;
        }
        match rx.poll(now, &self.rx) {
            Err(()) => self.ft2_stop(),
            Ok(true) => self.ft2_version = self.ft2_version.wrapping_add(1),
            Ok(false) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qso_ftx::Ft2Encoder;
    use std::time::Duration;

    #[test]
    fn worker_decodes_a_real_channel_frame_and_stamps_the_capture_dial() {
        let mut receiver = Monitor::start(14_000_000, 86403.5).unwrap();
        assert_eq!(receiver.next, 23041);
        let (tones, text) = Ft2Encoder::tones("CQ K1ABC FN42").unwrap();
        let frame = Ft2Encoder::audio(&tones, 1030., RxAudio::RATE);
        let mut audio = vec![0.0; SAMPLES];
        let start = (Ft2Decoder::NOMINAL_START * RxAudio::RATE) as usize;
        audio[start..start + frame.len()].copy_from_slice(&frame);
        let rx = RxAudio::new();
        let slot_start = 86403.75;
        audio.resize(SAMPLES + 1200, 0.0);
        rx.inject(12_000, slot_start, &audio);
        assert!(!receiver.poll(slot_start + CAPTURE - 0.1, &rx).unwrap());
        assert!(receiver.poll(slot_start + CAPTURE + 0.1, &rx).unwrap());
        assert!(receiver.pending);
        let output = receiver.results.recv_timeout(Duration::from_secs(8)).unwrap();
        receiver.install(output);
        let row = receiver.rows.iter().find(|r| r["message"] == text).unwrap();
        assert_eq!(row["utcMs"], 3750);
        assert_eq!(row["dialHz"], 14_000_000);
        assert_eq!(row["mode"], "FT2");
    }
}

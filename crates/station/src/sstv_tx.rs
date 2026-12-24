//! Sending an SSTV picture: one supervised transmission, keyed like a WSPR beacon frame.
//!
//! The page composes the picture at the mode's exact size and sends it as a PNG. Sending it then
//! needs the operator's confirmation. The radio is tuned to the frequency's (USB) dial; for a
//! lower-sideband frequency the audio is mirrored, as the monitor hears it. PTT is keyed only
//! after a fresh readback of the dial, on the timing thread, and the station must confirm the dial
//! every tick or the radio unkeys by itself. The keying ceiling covers the longest mode.
//! If the monitor was listening, it stops for the transmission and resumes after it.

use crate::beacon::{self, Clock, Frame, Hardware, Kind, Samples, FAILED, FINISHED, KEYED, RELEASING};
use crate::core::Inner;
use crate::files::simulate;
use crate::sstv::Preset;
use crate::web::ActionResult;
use qso_audio::TxAudio;
use qso_radio::{PttMethod, Radio};
use qso_sstv::Mode;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the radio may take to reach the dial, over CAT.
const TUNE_LIMIT: Duration = Duration::from_secs(15);
/// From the moment everything is ready to PTT: the notice `beacon::arm` needs before keying. The PTT
/// lead, however long it is, comes on top.
const KEY_DELAY: f64 = beacon::KEY_NOTICE + 0.1;

/// A picture the page composed, waiting to be sent.
pub(crate) struct Outgoing {
    id: u64,
    mode: Mode,
    rgb: Arc<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    preset: String,
    mode: String,
    picture: u64,
}

enum Stage {
    /// Waiting for the radio's readback on the dial and the audio.
    Preparing { since: Instant },
    Armed(Frame),
}

pub(crate) struct Sending {
    preset: &'static Preset,
    mode: Mode,
    rgb: Arc<Vec<u8>>,
    audio: Option<Receiver<Option<Samples>>>,
    samples: Option<Samples>,
    sample_rate: f64,
    stage: Stage,
    /// The radio connection, lease and audio output the picture was armed for.
    hardware: Option<Hardware>,
    clock: Clock,
    heartbeat: Arc<AtomicU64>,
    /// The monitor was listening: resume it afterwards, returning in the end to this dial.
    resume: Option<u64>,
    started: f64,
}

impl Inner {
    pub(crate) fn sstv_sending(&self) -> bool {
        self.sstv_tx.is_some()
    }

    /// A picture from the page: the PNG must be exactly the mode's size.
    pub(crate) fn sstv_picture(&mut self, mode: Option<&str>, png: &[u8]) -> ActionResult {
        if self.s.privacy_mode {
            return ActionResult::fail("Turn off Privacy mode to send SSTV pictures.");
        }
        let Some(mode) = mode.and_then(Mode::from_slug) else {
            return ActionResult::fail("Choose an SSTV mode.");
        };
        let Some(rgb) = qso_sstv::read_png(png, mode.width(), mode.height()) else {
            return ActionResult::fail("The picture couldn't be read at this mode's size.");
        };
        self.sstv_picture_id = self.sstv_picture_id.wrapping_add(1);
        self.sstv_outgoing = Some(Outgoing { id: self.sstv_picture_id, mode, rgb: Arc::new(rgb) });
        ActionResult::ok_with(self.sstv_picture_id.to_string())
    }

    /// Why a picture can't be sent now.
    pub(crate) fn sstv_send_issue(&self) -> Option<&'static str> {
        if self.shutting_down {
            Some("QSO Studio is shutting down.")
        } else if self.s.privacy_mode {
            Some("Turn off Privacy mode to send SSTV pictures.")
        } else if self.sstv_tx.is_some() {
            Some("A picture is already being sent.")
        } else if self.wspr_locked() || self.beacon.is_some() || self.scout.locked() || self.super_hound.is_some() || self.js8.is_some() {
            Some("Stop WSPR, JS8, Band Scout or Super Hound before sending a picture.")
        } else if !self.radio_connected() {
            Some("Connect the radio to send pictures.")
        } else if self.receiver_busy() {
            Some("Stop operating and let any transmission or tuning finish first.")
        } else if !simulate() && Radio::wsjtx_running() {
            Some("Close WSJT-X first: both would control the radio.")
        } else if self.s.ptt_method == PttMethod::Vox {
            Some("Select CAT, RTS or DTR PTT to send pictures: VOX can't be stopped from here.")
        } else if self.s.my_call.trim().is_empty() {
            Some("Set your call sign in Settings before sending pictures.")
        } else if !simulate() && self.s.audio_out.trim().is_empty() {
            Some("Choose the radio's audio output in Settings › Audio.")
        } else {
            None
        }
    }

    pub(crate) fn sstv_send(&mut self, value: Option<&str>) -> ActionResult {
        let Some(request) = value.and_then(|v| serde_json::from_str::<Request>(v).ok()) else {
            return ActionResult::fail("Confirm the frequency, mode and picture to send.");
        };
        let Some(preset) = Preset::find(&request.preset) else {
            return ActionResult::fail("Choose an SSTV frequency.");
        };
        let Some(mode) = Mode::from_slug(&request.mode) else {
            return ActionResult::fail("Choose an SSTV mode.");
        };
        let Some(picture) = self.sstv_outgoing.as_ref().filter(|p| p.id == request.picture && p.mode == mode) else {
            return ActionResult::fail("The picture changed. Review it and send it again.");
        };
        let rgb = picture.rgb.clone();
        if let Some(reason) = self.sstv_send_issue() {
            return ActionResult::fail(reason);
        }
        // SSTV's tones are fixed by the standard: Highest Tx audio (where FT8 may move its audio)
        // doesn't apply. The page mentions it when it's set below them.
        if self.fx4cr_profile() && !qso_radio::rig::fx4cr::supports_tx(preset.dial()) {
            return ActionResult::fail("The FX-4CR can't transmit on that frequency.");
        }
        if let Some(err) = self.open_tx_audio() {
            return ActionResult::fail(err);
        }
        let sample_rate = self.tx.sample_rate();
        if !(8_000.0..=192_000.0).contains(&sample_rate) {
            return ActionResult::fail("Sending SSTV needs an audio output from 8 to 192 kHz.");
        }
        // The audio, off the station thread: the longest picture is several million samples.
        let (send, audio) = mpsc::sync_channel(1);
        let (lsb, gain) = (preset.lsb, self.gain());
        let job = {
            let rgb = rgb.clone();
            move || {
                let samples = qso_sstv::transmission(mode, &rgb, sample_rate, lsb, gain);
                let _ = send.send(Some(Arc::new(samples)));
            }
        };
        if std::thread::Builder::new().name("sstv-encode".into()).spawn(job).is_err() {
            return ActionResult::fail("Couldn't prepare the picture's audio.");
        }
        // The monitor gives the radio back for the transmission and listens again after it.
        let pending = self.sstv_resume.take().map(|r| r.from_hz);
        let resume = self.sstv_release().map(|(_, from_hz)| from_hz).or(pending);
        // Even if the dial reads right: this also selects data USB.
        self.radio.set_dial(preset.dial());
        let now = qso_common::now();
        self.sstv_tx = Some(Sending {
            preset,
            mode,
            rgb,
            audio: Some(audio),
            samples: None,
            sample_rate,
            stage: Stage::Preparing { since: Instant::now() },
            hardware: None,
            clock: Clock { utc: now, time: Instant::now() },
            heartbeat: Arc::new(AtomicU64::new(0)),
            resume,
            started: now,
        });
        self.sstv_version = self.sstv_version.wrapping_add(1);
        self.reset_listening();
        self.log(format!("SSTV: sending {} on {} ({}).", mode.name(), preset.label(), minutes(qso_sstv::seconds(mode))));
        ActionResult::ok()
    }

    /// Stops a transmission at once (Stop, Halt Tx and every interlock).
    pub(crate) fn sstv_send_cancel(&mut self, reason: &str) {
        let Some(sending) = self.sstv_tx.take() else { return };
        let moving = matches!(sending.stage, Stage::Preparing { .. });
        if let Stage::Armed(frame) = sending.stage {
            frame.cancel(&self.radio, &self.tx);
        }
        self.sstv_version = self.sstv_version.wrapping_add(1);
        // Interrupted: back to the dial before the monitor started, as stopping it would have.
        if let Some(from_hz) = sending.resume {
            self.return_dial(sending.preset.dial(), from_hz, moving);
        }
        self.log(reason);
    }

    fn sstv_send_failed(&mut self, reason: &str) {
        self.sstv_send_cancel(&format!("SSTV transmission stopped: {reason}"));
        self.notice = Some(format!("The SSTV transmission stopped. {reason}"));
    }

    pub(crate) fn sstv_send_tick(&mut self, now: f64) {
        let Some(sending) = self.sstv_tx.as_ref() else { return };
        let at = Instant::now();
        let interlock = if self.shutting_down {
            Some("QSO Studio is shutting down.")
        } else if self.s.privacy_mode {
            Some("Privacy mode was turned on.")
        } else if self.swr_alert.is_some() {
            Some("The SWR is too high.")
        } else if !self.radio_connected() {
            Some("The radio disconnected.")
        } else if !simulate() && Radio::wsjtx_running() {
            Some("WSJT-X started.")
        } else if !sending.clock.current(&sending.heartbeat, now, at) {
            Some("The computer's clock jumped or the station stopped responding.")
        } else {
            None
        };
        if let Some(reason) = interlock {
            self.sstv_send_failed(reason);
            return;
        }
        let (radio, tx, delay) = (self.radio.clone(), self.tx.clone(), self.s.tx_delay);
        let Some(sending) = self.sstv_tx.as_mut() else { return };
        sending.heartbeat.store(sending.clock.elapsed_ms(at), Ordering::Release);
        if let Some(audio) = &sending.audio {
            match audio.try_recv() {
                Ok(Some(samples)) => {
                    sending.samples = Some(samples);
                    sending.audio = None;
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    self.sstv_send_failed("The picture's audio couldn't be prepared.");
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let result = sending.step(now, &radio, &tx, delay);
        match result {
            Ok(false) => {}
            Ok(true) => self.sstv_sent(),
            Err(reason) => self.sstv_send_failed(reason),
        }
    }

    /// The picture went out whole.
    fn sstv_sent(&mut self) {
        let Some(sending) = self.sstv_tx.take() else { return };
        self.sstv_version = self.sstv_version.wrapping_add(1);
        crate::sstv::save_sent(&self.sstv_monitor, sending.mode, sending.rgb.clone(), sending.started as i64, sending.preset.hz);
        self.log(format!("SSTV: sent {} on {}.", sending.mode.name(), sending.preset.label()));
        if let Some(from_hz) = sending.resume {
            self.sstv_resume(sending.preset, from_hz);
        }
    }

    pub(crate) fn sstv_send_state(&self) -> Value {
        let Some(sending) = self.sstv_tx.as_ref() else { return Value::Null };
        let (phase, ends) = match &sending.stage {
            Stage::Preparing { .. } => ("preparing", None),
            Stage::Armed(frame) => (
                if frame.state.load(Ordering::Acquire) == KEYED { "transmitting" } else { "starting" },
                Some(frame.audio_end),
            ),
        };
        json!({
            "phase": phase, "mode": sending.mode.name(), "preset": sending.preset.id, "label": sending.preset.label(),
            "seconds": qso_sstv::seconds(sending.mode), "ends": ends, "started": sending.started,
        })
    }
}

impl Sending {
    /// Arms the picture once the radio reads back the dial and the audio is ready, then supervises
    /// it. True once it went out whole.
    fn step(&mut self, now: f64, radio: &Arc<Radio>, tx: &Arc<TxAudio>, delay: f64) -> Result<bool, &'static str> {
        let dial = self.preset.dial();
        let since = match &mut self.stage {
            Stage::Armed(frame) => return supervise(frame, self.hardware.as_ref(), dial, now, radio, tx),
            Stage::Preparing { since } => *since,
        };
        let reading = radio.receive_reading().filter(|r| r.hz == dial);
        match (reading, self.samples.clone()) {
            (Some(reading), Some(samples)) => {
                let hardware = Hardware {
                    generation: reading.generation,
                    radio_lease: radio.tx_generation(),
                    output_epoch: tx.epoch(),
                    sample_rate: self.sample_rate,
                };
                let play_at = now + beacon::lead(tx, delay) + KEY_DELAY;
                let frame = beacon::arm(Kind::Long, radio, tx, self.clock, &self.heartbeat, &hardware, dial, play_at, delay, samples)?;
                self.stage = Stage::Armed(frame);
                self.hardware = Some(hardware);
                Ok(false)
            }
            _ if since.elapsed() > TUNE_LIMIT => Err(if radio.dial_hz() != dial {
                "The radio didn't reach the SSTV dial. Check it and try again."
            } else {
                "The radio didn't confirm its dial in time."
            }),
            _ => Ok(false),
        }
    }
}

/// One tick of a keyed or armed picture or JS8 message, checked as a beacon frame is: true once
/// it's done.
pub(crate) fn supervise(
    frame: &mut Frame, hardware: Option<&Hardware>, dial: u64, now: f64, radio: &Arc<Radio>, tx: &Arc<TxAudio>,
) -> Result<bool, &'static str> {
    let Some(hardware) = hardware else { return Err("The transmission lost its radio.") };
    if !radio.is_connected() || radio.connection_generation() != hardware.generation || radio.tx_generation() != hardware.radio_lease
        || radio.dial_hz() != dial
    {
        return Err("The radio's connection or dial changed.");
    }
    if radio.busy_on_its_own() || radio.tuner_tuning() {
        return Err("The radio started transmitting by itself, or its tuner started.");
    }
    if !simulate() && (!tx.is_open() || tx.epoch() != hardware.output_epoch) {
        return Err("The transmit audio output changed or stopped.");
    }
    match frame.state.load(Ordering::Acquire) {
        FAILED => Err("PTT or the transmit audio couldn't start on time. Check the radio and its dial."),
        FINISHED if frame.started || simulate() => Ok(true),
        FINISHED => Err("The audio output didn't confirm the transmission's start."),
        KEYED => {
            if !radio.refresh_beacon_watchdog(dial) && !matches!(frame.state.load(Ordering::Acquire), RELEASING | FINISHED) {
                return Err("The transmitter stopped before the transmission ended.");
            }
            if !simulate() && !frame.started && now > frame.play_at {
                frame.started = tx.last_play().is_some_and(|play| play.requested == frame.play_at && play.skipped_samples == 0);
                if !frame.started && now > frame.play_at + 0.2 {
                    return Err("The transmit audio missed the transmission's start.");
                }
            }
            if !simulate() && frame.started && now + tx.latency() + 0.25 < frame.audio_end && !tx.is_playing() {
                return Err("The transmit audio stopped during the transmission.");
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
impl Inner {
    /// Tests: half a second of tone in place of the picture's audio.
    pub(crate) fn sstv_send_shorten(&mut self) {
        if let Some(sending) = self.sstv_tx.as_mut() {
            sending.audio = None;
            sending.samples = Some(Arc::new(vec![0.1; (0.5 * sending.sample_rate) as usize]));
        }
    }
}

fn minutes(seconds: f64) -> String {
    let s = seconds.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(minutes(36.9), "37 s");
        assert_eq!(minutes(qso_sstv::seconds(Mode::MartinM1)), "1 min 55 s");
        assert_eq!(minutes(qso_sstv::seconds(Mode::Pd290)), "4 min 50 s");
    }

    #[test]
    fn every_picture_fits_under_the_radio_keying_ceiling() {
        for &mode in Mode::all() {
            // The relay lead (up to 1 s) and release margin, with room to spare.
            assert!(qso_sstv::seconds(mode) + 2.0 < qso_radio::MAX_IMAGE_SECONDS, "{}", mode.name());
        }
    }
}

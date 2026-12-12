//! Optional SuperFox decoding of locally captured FT8 audio. Only complete,
//! even, idle receive periods qualify. Nothing here feeds the QSO sequencer.
use crate::core::Job;
use crate::files;
use crate::receive::Period;
use qso_common::FtxMode;
use qso_ftx::{sfrx::Sfrx, Raw};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::mpsc::{self, Sender, SyncSender};

struct Work {
    period: Period,
    generation: u64,
    samples: Vec<f32>,
}

pub(crate) struct AudioRx {
    input: SyncSender<Work>,
    done: mpsc::Receiver<()>,
    pub(crate) generation: u64,
    pub(crate) version: u64,
    pub(crate) failed: bool,
    pub(crate) rows: VecDeque<Value>,
}

impl AudioRx {
    pub(crate) fn from_env(jobs: Sender<Job>) -> Result<Option<Self>, &'static str> {
        let Some(exe) = std::env::var_os("QSOSTUDIO_SFRX") else {
            return Ok(None);
        };
        if files::simulate() {
            return Ok(None);
        }
        let decoder = Sfrx::new(Path::new(&exe), files::support_dir())
            .ok_or("QSOSTUDIO_SFRX requires the absolute path to a local sfrx executable.")?;
        let (input, work) = mpsc::sync_channel::<Work>(1);
        let (finished, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("sfrx".into())
            .spawn(move || {
                for Work {
                    period,
                    generation,
                    samples,
                } in work
                {
                    let at = period.receiver.mode.start_of_slot(period.slot);
                    let output = decoder.decode(&files::all_stamp(at), &samples);
                    let post = jobs.send(Box::new(move |me| {
                        let current = me.receive_identity();
                        if me.s.privacy_mode
                            || me.receiver_busy()
                            || me.scout.locked()
                            || me.ft2.is_some()
                            || current != period.receiver
                            || me.receive_epoch() != period.epoch
                            || !(0.0..=30.0).contains(&(qso_common::now() - at))
                        {
                            return;
                        }
                        if let Some(rx) = me.sfrx.as_mut().filter(|rx| rx.generation == generation)
                        {
                            rx.install(period, output);
                        }
                    }));
                    if post.is_err() {
                        break;
                    }
                }
                let _ = finished.send(());
            })
            .map_err(|_| "Could not start the SuperFox audio worker.")?;
        Ok(Some(Self {
            input,
            done,
            generation: 0,
            version: 0,
            failed: false,
            rows: VecDeque::new(),
        }))
    }

    // Wait outside the station lock so the decoder can remove its WAV on exit.
    pub(crate) fn shutdown(self) {
        drop(self.input);
        let _ = self.done.recv_timeout(std::time::Duration::from_secs(5));
    }

    pub(crate) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.rows.clear();
        self.failed = false;
        self.version = self.version.wrapping_add(1);
    }

    pub(crate) fn submit(&mut self, period: Period, samples: Vec<f32>) {
        if !eligible(&period) {
            return;
        }
        if self
            .input
            .try_send(Work {
                period,
                generation: self.generation,
                samples,
            })
            .is_err()
        {
            self.failed = true;
            self.version = self.version.wrapping_add(1);
        }
    }

    fn install(&mut self, period: Period, output: Option<Vec<Raw>>) {
        self.failed = output.is_none();
        self.version = self.version.wrapping_add(1);
        let utc_ms = period.slot.rem_euclid(5760) * 15_000;
        for row in output.into_iter().flatten() {
            self.rows.push_back(json!({
                "mode": "SuperFox", "source": "Local audio · WSJT-X sfrx", "utcMs": utc_ms, "dialHz": period.receiver.dial,
                "snr": row.snr, "dt": row.dt, "freq": row.freq, "message": row.text,
            }));
            if self.rows.len() > 120 {
                self.rows.pop_front();
            }
        }
    }
}

pub(crate) fn eligible(p: &Period) -> bool {
    p.receiver.mode == FtxMode::Ft8
        && p.slot % 2 == 0
        && p.receiver.connected
        && !p.receiver.following
        && p.receiver.dial > 0
        && p.excluded.is_none()
        && p.scout.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receive::Receiver;

    #[test]
    fn superfox_audio_requires_the_right_mode_slot_and_coverage() {
        let receiver = Receiver {
            mode: FtxMode::Ft8,
            dial: 14_090_000,
            connected: true,
            following: false,
        };
        let p = Period {
            receiver,
            slot: 2,
            epoch: 1,
            scout: None,
            excluded: None,
        };
        assert!(eligible(&p));
        assert!(!eligible(&Period { slot: 3, ..p }));
        assert!(!eligible(&Period {
            receiver: Receiver {
                mode: FtxMode::Ft4,
                ..receiver
            },
            ..p
        }));
        assert!(!eligible(&Period {
            receiver: Receiver {
                following: true,
                ..receiver
            },
            ..p
        }));
        assert!(!eligible(&Period {
            scout: Some((1, 2)),
            ..p
        }));
        assert!(!eligible(&Period {
            excluded: Some("Missing audio"),
            ..p
        }));
    }
}

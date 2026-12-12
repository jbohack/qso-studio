//! SuperFox decoding of complete even FT8 periods on the locally controlled radio.
//! Native frames alone carry typed messages suitable for sequencing. The optional
//! WSJT-X helper's untyped text is for display.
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
    sequence: u64,
    native: bool,
    samples: Vec<f32>,
}

pub(crate) struct AudioRx {
    input: SyncSender<Work>,
    done: mpsc::Receiver<()>,
    pub(crate) generation: u64,
    pub(crate) version: u64,
    pub(crate) failed: bool,
    pub(crate) fallback: bool,
    pub(crate) rows: VecDeque<Value>,
}

impl AudioRx {
    pub(crate) fn from_env(jobs: Sender<Job>) -> Result<Option<Self>, &'static str> {
        if files::simulate() {
            return Ok(None);
        }
        let exe = std::env::var_os("QSOSTUDIO_SFRX");
        let fallback = exe
            .as_ref()
            .and_then(|path| Sfrx::new(Path::new(path), files::support_dir()));
        let helper_available = fallback.is_some();
        let bad_fallback = exe.is_some() && !helper_available;
        let (input, work) = mpsc::sync_channel::<Work>(1);
        let (finished, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("sfrx".into())
            .spawn(move || {
                for Work {
                    period,
                    generation,
                    sequence,
                    native,
                    samples,
                } in work
                {
                    let at = period.receiver.mode.start_of_slot(period.slot);
                    let (rows, verification) = if native {
                        qso_ftx::superfox::decode_frame(&samples)
                    } else {
                        (Vec::new(), None)
                    };
                    // Give the native result priority. The helper can't distinguish free
                    // text from structured call/report records, so it never drives Tx.
                    let use_fallback = rows.is_empty() && fallback.is_some();
                    let output = if use_fallback {
                        fallback
                            .as_ref()
                            .and_then(|decoder| decoder.decode(&files::all_stamp(at), &samples))
                    } else {
                        Some(rows)
                    };
                    let post = jobs.send(Box::new(move |me| {
                        me.superfox_decoded(
                            period,
                            sequence,
                            generation,
                            native && !use_fallback,
                            output,
                            verification,
                        );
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
            failed: bad_fallback,
            fallback: helper_available,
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

    pub(crate) fn submit(
        &mut self,
        period: Period,
        sequence: u64,
        samples: Vec<f32>,
        native: bool,
    ) {
        if !eligible(&period) {
            return;
        }
        if self
            .input
            .try_send(Work {
                period,
                generation: self.generation,
                sequence,
                native,
                samples,
            })
            .is_err()
        {
            self.failed = true;
            self.version = self.version.wrapping_add(1);
        }
    }

    pub(crate) fn install(
        &mut self,
        period: Period,
        native: bool,
        rows: &[(Raw, Option<u64>)],
        failed: bool,
    ) {
        self.failed = failed;
        self.version = self.version.wrapping_add(1);
        let utc_ms = period.slot.rem_euclid(5760) * 15_000;
        let source = if native {
            "Local audio"
        } else {
            "Local audio · WSJT-X sfrx"
        };
        for (row, id) in rows {
            self.rows.push_back(json!({
                "mode": "SuperFox", "source": source, "utcMs": utc_ms, "dialHz": period.receiver.dial,
                "snr": row.snr, "dt": row.dt, "freq": row.freq, "message": row.text,
                "verified": false, "superHoundCandidate": id.map(|id| id.to_string()),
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

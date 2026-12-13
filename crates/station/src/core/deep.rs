//! A single bounded worker searches behind the normal FT8/FT4 pass.
//! The foreground owns sequencing. A late return can only supply read-only rows.
use super::*;
use qso_ftx::Raw;

// The reply channel is a rendezvous. The foreground drops the receiver
// only after posting the final batch, so a late batch can never overtake it.
pub(super) type External = Receiver<Option<Vec<Raw>>>;

#[derive(Clone, Copy)]
pub(super) enum Source {
    Native,
    Jt9,
}

impl Source {
    pub(super) fn displayable(self, row: &Raw) -> bool {
        // WSJT-X Decoder Notes, table 1: a1 assumes only the CQ prefix.
        // Native AP numbering differs. Never accept a contact-specific hint.
        row.ap == 0 || (matches!(self, Self::Jt9) && row.ap == 1 && row.text.starts_with("CQ "))
    }
}

pub(super) fn start_external(
    decoder: &Arc<Jt9Decoder>,
    jobs: &Sender<Job>,
    job: &DecodeJob,
) -> Option<External> {
    let decoder = Arc::clone(decoder);
    let jobs = jobs.clone();
    let samples = job.samples.clone();
    let ctx = job.ctx.clone();
    let (stamp, depth, deep) = (job.stamp, job.depth, job.deep);
    let (tx, rx) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("jt9-decode".into())
        .spawn(move || {
            let rows =
                decoder.try_decode_station(&samples, stamp.period.receiver.mode, depth, &ctx, deep);
            if let Err(mpsc::SendError(Some(rows))) = tx.send(rows) {
                if deep {
                    post_late(&jobs, stamp, Source::Jt9, rows);
                }
            }
        })
        .ok()?;
    Some(rx)
}

pub(super) fn external_ready(
    reply: &External,
    mode: FtxMode,
    elapsed: Duration,
) -> Option<Vec<Raw>> {
    let budget = Duration::from_secs_f64(Jt9Decoder::period_timeout(mode));
    // Even if Normal itself ran long, a reply after the cutoff is display-only.
    let left = budget.checked_sub(elapsed)?;
    reply.recv_timeout(left).ok().flatten()
}

fn post_late(jobs: &Sender<Job>, stamp: DecodeStamp, source: Source, rows: Vec<Raw>) {
    if !rows.is_empty() {
        let _ = jobs.send(Box::new(move |me| {
            me.late_decodes(stamp, source, rows, qso_common::now())
        }));
    }
}

pub(super) struct Request {
    stamp: DecodeStamp,
    samples: Vec<f32>,
    my_call: String,
    dx_call: String,
    dx_freq: Option<i32>,
    reply: SyncSender<Vec<Raw>>,
}

pub(super) fn start(worker: &SyncSender<Request>, job: &DecodeJob) -> Option<Receiver<Vec<Raw>>> {
    let (reply, result) = mpsc::sync_channel(0);
    worker
        .try_send(Request {
            stamp: job.stamp,
            samples: job.samples.clone(),
            my_call: job.me.clone(),
            dx_call: job.dx.clone(),
            dx_freq: job.dx_freq,
            reply,
        })
        .ok()?;
    Some(result)
}

fn consecutive(last: DecodeStamp, next: DecodeStamp) -> bool {
    let (a, b) = (last.period, next.period);
    a.receiver == b.receiver
        && a.epoch == b.epoch
        && a.slot.checked_add(1) == Some(b.slot)
        && last.sequence_epoch == next.sequence_epoch
}

pub(super) fn spawn(jobs: Sender<Job>) -> SyncSender<Request> {
    // A busy worker skips a slot to avoid queuing stale audio.
    let (tx, rx) = mpsc::sync_channel::<Request>(0);
    std::thread::Builder::new()
        .name("deep-decode".into())
        .spawn(move || {
            let mut decoders = HashMap::new();
            let mut last = None;
            for request in rx {
                let stamp = request.stamp;
                let mode = stamp.period.receiver.mode;
                let decoder = decoders
                    .entry(mode)
                    .or_insert_with(|| FtxDecoder::supplemental(mode));
                if !last.is_some_and(|p| consecutive(p, stamp)) {
                    decoder.clear_history();
                }
                last = Some(stamp);
                decoder.set_ap(&request.my_call, &request.dx_call, request.dx_freq);
                let rows = decoder.decode(&request.samples, 3);
                if let Err(mpsc::SendError(rows)) = request.reply.send(rows) {
                    post_late(&jobs, stamp, Source::Native, rows);
                }
            }
        })
        .expect("deep decode thread");
    tx
}

pub(super) fn ready(
    pending: &Receiver<Vec<Raw>>,
    mode: FtxMode,
    wait: bool,
    elapsed: Duration,
) -> Option<Vec<Raw>> {
    // Never extend the external decoder deadline or undo a live depth backoff.
    if !wait {
        return pending.try_recv().ok();
    }
    let budget = Duration::from_millis(if mode == FtxMode::Ft8 { 550 } else { 350 });
    pending.recv_timeout(budget.saturating_sub(elapsed)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_deadline_separates_final_and_late_replies() {
        let mode = FtxMode::Ft8;
        let (tx, rx) = mpsc::sync_channel(0);
        let sender = std::thread::spawn(move || tx.send(Some(Vec::new())));
        assert_eq!(external_ready(&rx, mode, Duration::ZERO), Some(Vec::new()));
        sender.join().unwrap().unwrap();

        let (tx, rx) = mpsc::sync_channel(0);
        let sender = std::thread::spawn(move || tx.send(Some(Vec::new())));
        assert!(external_ready(&rx, mode, Duration::from_secs(2)).is_none());
        drop(rx);
        assert!(matches!(
            sender.join().unwrap(),
            Err(mpsc::SendError(Some(_)))
        ));

        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(None).unwrap();
        assert!(external_ready(&rx, FtxMode::Ft4, Duration::ZERO).is_none());
    }

    #[test]
    fn worker_returns_a_fresh_decode_and_skips_requests_while_busy() {
        let mode = FtxMode::Ft8;
        let stamp = DecodeStamp {
            period: Period {
                receiver: ReceiveIdentity {
                    mode,
                    dial: 14_074_000,
                    connected: true,
                    following: false,
                },
                slot: 12,
                epoch: 1,
                scout: None,
                excluded: None,
            },
            sequence_epoch: 1,
        };
        let (tones, message) = FtxEncoder::tones("CQ KD0TST DM79", mode).unwrap();
        let audio = FtxEncoder::audio(&tones, mode, 3070.25, 12_000.0);
        let mut samples = vec![0.; (mode.decode_at() * 12_000.0) as usize];
        samples[6000..6000 + audio.len()].copy_from_slice(&audio);
        let job = DecodeJob {
            samples,
            stamp,
            depth: 3,
            deep: true,
            me: String::new(),
            dx: String::new(),
            dx_freq: None,
            ctx: Jt9Context::default(),
            use_jt9: false,
            sfrx_generation: None,
        };
        let (jobs, _posted) = mpsc::channel();
        let worker = spawn(jobs);
        let end = Instant::now() + Duration::from_secs(5);
        let pending = loop {
            if let Some(pending) = start(&worker, &job) {
                break pending;
            }
            assert!(Instant::now() < end, "worker did not start");
            std::thread::sleep(Duration::from_millis(5));
        };
        // A rendezvous reply keeps the worker busy until we consume it.
        assert!(start(&worker, &job).is_none());
        let rows = pending
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(rows
            .iter()
            .any(|row| row.text == message && row.freq.abs_diff(3070) <= 3));
    }

    #[test]
    fn stale_tracks_and_expired_replies_are_not_reused() {
        let receiver = ReceiveIdentity {
            mode: FtxMode::Ft8,
            dial: 14_074_000,
            connected: true,
            following: false,
        };
        let stamp = DecodeStamp {
            period: Period {
                receiver,
                slot: 12,
                epoch: 3,
                scout: None,
                excluded: None,
            },
            sequence_epoch: 10,
        };
        let mut next = stamp;
        next.period.slot += 1;
        assert!(consecutive(stamp, next));
        let mut changed = next;
        changed.period.receiver.dial += 1000;
        assert!(!consecutive(stamp, changed));
        changed = next;
        changed.period.epoch += 1;
        assert!(!consecutive(stamp, changed));
        changed = next;
        changed.sequence_epoch += 1;
        assert!(!consecutive(stamp, changed));
        next.period.slot += 1;
        assert!(!consecutive(stamp, next));

        let (tx, rx) = mpsc::sync_channel(0);
        assert!(ready(&rx, FtxMode::Ft8, false, Duration::ZERO).is_none());
        assert!(ready(&rx, FtxMode::Ft4, true, Duration::from_secs(1)).is_none());
        drop(rx);
        assert!(tx.send(Vec::new()).is_err());
    }
}

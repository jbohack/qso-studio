//! A single bounded worker searches behind the normal FT8/FT4 pass.
//! The foreground owns sequencing. A late return can only supply read-only rows.
use super::*;
use qso_ftx::Raw;

// The reply channel is a rendezvous. The foreground drops the receiver
// only after posting the final batch, so a late batch can never overtake it.
pub(super) type External = Receiver<Option<Vec<Raw>>>;

pub(super) enum Program {
    Wsjtx(Arc<Jt9Decoder>),
    Jtdx(Arc<qso_ftx::JtdxDecoder>),
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Native,
    Jt9,
}

impl Source {
    pub(super) fn displayable(self, row: &Raw) -> bool {
        // WSJT-X Decoder Notes, table 1: a1 assumes only the CQ prefix.
        // Native history uses no operator or current-contact hints.
        row.ap == 0
            || match self {
                Self::Native => row.ap == Raw::NATIVE_HISTORY,
                Self::Jt9 => row.ap == 1 && row.text.starts_with("CQ "),
            }
    }
}

// Split before merging with jt9, whose AP codes have different meanings.
pub(super) fn take_history(native: &mut Vec<Raw>) -> Vec<Raw> {
    native
        .extract_if(.., |row| row.ap == Raw::NATIVE_HISTORY)
        .collect()
}

pub(super) fn start_external(
    decoder: Program,
    jobs: &Sender<Job>,
    job: &DecodeJob,
) -> Option<External> {
    let jobs = jobs.clone();
    let samples = job.samples.clone();
    let ctx = job.ctx.clone();
    let (stamp, depth, deep) = (job.stamp, job.depth, job.deep);
    let (tx, rx) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("external-decode".into())
        .spawn(move || {
            let mode = stamp.period.receiver.mode;
            let rows = match decoder {
                Program::Wsjtx(ws) => ws.try_decode_station(&samples, mode, depth, &ctx, deep),
                Program::Jtdx(jtdx) => {
                    let timeout = if deep {
                        mode.period() - 1.0
                    } else {
                        Jt9Decoder::period_timeout(mode)
                    };
                    jtdx.try_decode(&samples, mode, depth, timeout)
                }
            };
            if let Err(mpsc::SendError(Some(rows))) = tx.send(rows) {
                if deep {
                    post_late(&jobs, stamp, Source::Jt9, rows);
                }
            }
        })
        .ok()?;
    Some(rx)
}

/// Explicit external selections deliver a single source. Reserve part of the
/// existing wait for a Normal fallback only when the process is slow. A valid
/// empty slot is a success. Keep the receiver alive until the final job is posted.
pub(super) fn standalone(
    reply: Option<&External>,
    mode: FtxMode,
    start: Instant,
    fallback: impl FnOnce() -> Vec<Raw>,
) -> (Vec<Raw>, bool) {
    let Some(rx) = reply else {
        return (fallback(), false);
    };
    let budget = Duration::from_secs_f64(Jt9Decoder::period_timeout(mode));
    let reserve = Duration::from_millis(if mode == FtxMode::Ft8 { 300 } else { 200 });
    if let Some(left) = budget.saturating_sub(reserve).checked_sub(start.elapsed()) {
        match rx.recv_timeout(left) {
            Ok(Some(rows)) => return (rows, true),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return (fallback(), false),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    let native = fallback();
    match external_ready(rx, mode, start.elapsed()) {
        Some(rows) => (rows, true),
        None => (native, false),
    }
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
    closing: bool,
    reply: SyncSender<Vec<Raw>>,
    passes: Option<SyncSender<(Instant, Vec<Raw>)>>,
}

pub(super) struct Pending {
    result: Receiver<Vec<Raw>>,
    passes: Option<Receiver<(Instant, Vec<Raw>)>>,
}

pub(super) fn start(
    worker: &SyncSender<Request>,
    job: &DecodeJob,
    native_wait: bool,
) -> Option<Pending> {
    let (reply, result) = mpsc::sync_channel(0);
    // At most four ordinary passes, two rescans and two overlap retries. A full channel
    // never stalls the worker or affects the complete result.
    let (passes, received) = native_wait.then(|| mpsc::sync_channel(8)).unzip();
    worker
        .try_send(Request {
            stamp: job.stamp,
            samples: job.samples.clone(),
            my_call: job.me.clone(),
            dx_call: job.dx.clone(),
            dx_freq: job.dx_freq,
            closing: job.closing,
            reply,
            passes,
        })
        .ok()?;
    Some(Pending {
        result,
        passes: received,
    })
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
                decoder.expect_closing(request.closing);
                let rows = match &request.passes {
                    Some(passes) => decoder.decode_deep(&request.samples, passes),
                    None => decoder.decode(&request.samples, 3),
                };
                if let Err(mpsc::SendError(rows)) = request.reply.send(rows) {
                    post_late(&jobs, stamp, Source::Native, rows);
                }
            }
        })
        .expect("deep decode thread");
    tx
}

/// How long after a period's audio the native decoder may wait for Deep. A reply still starts on
/// time, as with the slightly longer wait for jt9 ([Jt9Decoder::period_timeout]). Most computers
/// finish far sooner: the limit is for those with few or slow cores.
pub(super) fn native_budget(mode: FtxMode) -> Duration {
    Duration::from_millis(if mode == FtxMode::Ft8 { 1000 } else { 650 })
}

/// The depth for the next native period. The wait for Deep is bounded, so only a Normal pass that
/// overran it alone calls for less.
pub(super) fn native_depth(requested: i32, running: bool, last_ms: i64, mode: FtxMode) -> i32 {
    const OVERHEAD_MS: i64 = 50;
    let limit = native_budget(mode).as_millis() as i64 + OVERHEAD_MS;
    if running && last_ms > limit { requested.min(2) } else { requested }
}

pub(super) fn ready(pending: &Pending, mode: FtxMode, started: Instant) -> Option<Vec<Raw>> {
    // Never extend the external decoder's deadline or undo a live depth backoff.
    let Some(passes) = &pending.passes else {
        return pending.result.try_recv().ok();
    };
    let cutoff = started + native_budget(mode);
    if let Some(left) = cutoff.checked_duration_since(Instant::now()) {
        if let Ok(all) = pending.result.recv_timeout(left) {
            return Some(all);
        }
    }
    // Only finished, unaided rows can join a partial batch. Keep the final
    // rendezvous until the foreground posts the batch. The late delivery
    // path filters duplicates against those rows and checks receiver identity.
    let rows: Vec<_> = passes
        .try_iter()
        .take_while(|(at, _)| *at <= cutoff)
        .flat_map(|(_, rows)| rows)
        .filter(|r| r.ap == 0)
        .collect();
    (!rows.is_empty()).then_some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_accepts_empty_results_and_never_merges_fallback() {
        let mode = FtxMode::Ft8;
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(Some(vec![])).unwrap();
        let now = Instant::now();
        assert_eq!(
            standalone(Some(&rx), mode, now, || panic!("unnecessary fallback")),
            (vec![], true)
        );
        let fallback = || {
            vec![Raw {
                text: "CQ KD0TST DM79".into(),
                freq: 1200,
                dt: 0.0,
                snr: -15,
                ap: 0,
            }]
        };
        tx.send(None).unwrap();
        assert_eq!(
            standalone(Some(&rx), mode, now, fallback),
            (fallback(), false)
        );
        assert_eq!(standalone(None, mode, now, fallback), (fallback(), false));
        tx.send(Some(vec![])).unwrap();
        let expired = now - Duration::from_secs(2);
        assert_eq!(
            standalone(Some(&rx), mode, expired, fallback),
            (fallback(), false)
        );
        assert_eq!(rx.try_recv(), Ok(Some(vec![])));
    }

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
            closing: false,
            ctx: Jt9Context::default(),
            decoder: DecoderChoice::Native,
            sfrx_generation: None,
        };
        let (jobs, _posted) = mpsc::channel();
        let worker = spawn(jobs);
        let end = Instant::now() + Duration::from_secs(5);
        let pending = loop {
            if let Some(pending) = start(&worker, &job, true) {
                break pending;
            }
            assert!(Instant::now() < end, "worker did not start");
            std::thread::sleep(Duration::from_millis(5));
        };
        // A rendezvous reply keeps the worker busy until we consume it.
        assert!(start(&worker, &job, true).is_none());
        let rows = pending
            .result
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(rows
            .iter()
            .any(|row| row.text == message && row.freq.abs_diff(3070) <= 3));
        let first = pending.passes.unwrap().try_recv().unwrap().1;
        assert!(first.iter().all(|row| rows.contains(row)));
        assert!(first.iter().any(|row| row.text == message));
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
        let mut pending = Pending {
            result: rx,
            passes: None,
        };
        assert!(ready(&pending, FtxMode::Ft8, Instant::now()).is_none());
        pending.passes = Some(mpsc::sync_channel(1).1);
        assert!(ready(
            &pending,
            FtxMode::Ft4,
            Instant::now() - Duration::from_secs(2)
        )
        .is_none());
        drop(pending);
        assert!(tx.send(Vec::new()).is_err());
    }

    #[test]
    fn native_deep_backs_off_only_when_a_period_overran_its_wait() {
        for (mode, ms) in [(FtxMode::Ft8, 1000), (FtxMode::Ft4, 650)] {
            assert_eq!(native_budget(mode), Duration::from_millis(ms as u64));
            assert!(native_budget(mode).as_secs_f64() < Jt9Decoder::period_timeout(mode));
            assert_eq!(native_depth(3, true, ms + 5, mode), 3);
            assert_eq!(native_depth(3, true, ms + 100, mode), 2);
            assert_eq!(native_depth(3, false, ms + 100, mode), 3);
            assert_eq!(native_depth(1, true, ms + 100, mode), 1);
        }
    }

    #[test]
    fn partial_deep_uses_only_unaided_passes_completed_by_the_deadline() {
        for mode in [FtxMode::Ft8, FtxMode::Ft4] {
            let start = Instant::now() - Duration::from_secs(2);
            let cutoff = start + native_budget(mode);
            let (done, result) = mpsc::sync_channel(0);
            let (tx, passes) = mpsc::sync_channel(6);
            let pending = Pending {
                result,
                passes: Some(passes),
            };
            let row = |freq, ap| Raw {
                freq,
                ap,
                snr: -16,
                dt: 0.1,
                text: "CQ KD0TST DM79".into(),
            };
            tx.send((
                start,
                vec![row(1100, 0), row(1300, 1), row(1200, Raw::NATIVE_HISTORY)],
            ))
            .unwrap();
            tx.send((cutoff, vec![row(1400, 0), row(1500, 2)])).unwrap();
            tx.send((cutoff + Duration::from_millis(1), vec![row(1600, 0)]))
                .unwrap();
            assert_eq!(
                ready(&pending, mode, start),
                Some(vec![row(1100, 0), row(1400, 0)])
            );
            drop(pending);
            assert!(done.send(Vec::new()).is_err());
        }
    }
}

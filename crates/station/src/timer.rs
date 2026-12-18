//! PTT timing: work items run at a UTC time on their own thread, within about a millisecond, so a
//! busy station (a web request, a decode) can never make PTT late. Items can be cancelled until
//! they run. A job that panics is reported and the thread carries on, so the unkey scheduled
//! after it still runs.

use std::any::Any;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering as AtOrd};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

type Job = Box<dyn FnOnce() + Send>;
type PanicReport = Box<dyn Fn(String) + Send + Sync>;

/// A piece of work to run once at a set time, unless cancelled first.
pub struct WorkItem {
    cancelled: AtomicBool,
    job: Mutex<Option<Job>>,
}

impl WorkItem {
    pub fn new(f: impl FnOnce() + Send + 'static) -> Arc<WorkItem> {
        Arc::new(WorkItem { cancelled: AtomicBool::new(false), job: Mutex::new(Some(Box::new(f))) })
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, AtOrd::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(AtOrd::SeqCst)
    }
    /// Runs it now (once), unless cancelled.
    pub fn perform(&self) {
        if self.is_cancelled() {
            return;
        }
        let job = self.job.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(j) = job {
            j();
        }
    }
}

struct Entry {
    at: f64,
    seq: u64,
    item: Arc<WorkItem>,
}
impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        self.at == o.at && self.seq == o.seq
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    // Earliest first in a max-heap.
    fn cmp(&self, o: &Self) -> Ordering {
        o.at.partial_cmp(&self.at).unwrap_or(Ordering::Equal).then(o.seq.cmp(&self.seq))
    }
}

struct Queue {
    heap: Mutex<(BinaryHeap<Entry>, u64)>,
    wake: Condvar,
}

fn queue() -> &'static Arc<Queue> {
    static Q: OnceLock<Arc<Queue>> = OnceLock::new();
    Q.get_or_init(|| {
        fine_timer_resolution();
        let q = Arc::new(Queue { heap: Mutex::new((BinaryHeap::new(), 0)), wake: Condvar::new() });
        let q2 = q.clone();
        std::thread::Builder::new()
            .name("ptt-timing".into())
            .spawn(move || run(&q2))
            .expect("timing thread");
        q
    })
}

/// Runs `item` (unless cancelled by then) at `t` (Unix seconds) on the timing thread.
pub fn run_at(t: f64, item: Arc<WorkItem>) {
    let q = queue();
    let mut h = q.heap.lock().unwrap_or_else(|e| e.into_inner());
    h.1 += 1;
    let seq = h.1;
    h.0.push(Entry { at: t, seq, item });
    drop(h);
    q.wake.notify_one();
}

fn panic_report() -> &'static Mutex<Option<PanicReport>> {
    static REPORT: OnceLock<Mutex<Option<PanicReport>>> = OnceLock::new();
    REPORT.get_or_init(|| Mutex::new(None))
}

/// Who hears of a timing job that panicked (the station, which halts Tx and says why).
pub fn on_panic(f: impl Fn(String) + Send + Sync + 'static) {
    *panic_report().lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
}

fn panic_text(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".into())
}

/// Runs `f` on the timing thread as soon as it's free (after anything already due): PTT-off after
/// a PTT-on already in flight.
pub fn run_soon(f: impl FnOnce() + Send + 'static) {
    run_at(0.0, WorkItem::new(f));
}

fn run(q: &Queue) {
    let mut h = q.heap.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let now = qso_common::now();
        let next = h.0.peek().map(|e| e.at);
        match next {
            None => {
                h = q.wake.wait(h).unwrap();
            }
            Some(at) if at <= now => {
                let e = h.0.pop().unwrap();
                drop(h);
                // A panic must not end this thread: every later job (PTT off) runs here.
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| e.item.perform())) {
                    let text = panic_text(payload.as_ref());
                    // Error reporting must leave the timing thread running as well.
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        let _ = writeln!(io::stderr().lock(), "QSO Studio: PTT timing job failed: {text}");
                        if let Some(report) = &*panic_report().lock().unwrap_or_else(|e| e.into_inner()) {
                            report(text);
                        }
                    }));
                }
                h = q.heap.lock().unwrap_or_else(|e| e.into_inner());
            }
            Some(at) => {
                let wait = at - now;
                if wait > 0.003 {
                    // Sleep until just before, then spin the last bit: sleeps can overshoot.
                    let (g, _) = q.wake.wait_timeout(h, Duration::from_secs_f64(wait - 0.002)).unwrap();
                    h = g;
                } else {
                    drop(h);
                    std::thread::yield_now();
                    h = q.heap.lock().unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// Windows sleeps in 15.6 ms steps unless asked for 1 ms: PTT and the audio start would wander.
#[cfg(windows)]
fn fine_timer_resolution() {
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
}
#[cfg(not(windows))]
fn fine_timer_resolution() {}

/// Logs when PTT fires noticeably late (the system was busy).
pub fn log_timing(what: &str, target: f64) {
    let late = qso_common::now() - target;
    if late > 0.08 {
        eprintln!("QSO Studio: {what} {:.0} ms late", late * 1000.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn runs_in_order_on_time_and_honours_cancel() {
        // Never early. Late by under 10 ms on a real computer; a shared CI machine (GitHub's macOS
        // VMs especially) can hold a timer back tens of milliseconds, so there only gross delays fail.
        let slack = if std::env::var_os("CI").is_some() { 0.3 } else { 0.01 };
        let mut worst = 0.0f64;
        // A computer busy with other work (parallel builds) can hold any thread back now and then:
        // order, cancel and never-early must hold every time, the precision in one of a few runs.
        for _ in 0..3 {
            let (tx, rx) = mpsc::channel();
            let mk = |n: u32, tx: mpsc::Sender<(u32, f64)>| WorkItem::new(move || tx.send((n, qso_common::now())).unwrap());
            let a = mk(1, tx.clone());
            let b = mk(2, tx.clone());
            let c = mk(3, tx.clone());
            // Cancelled before it's due however long this thread is held back before the next line.
            c.cancel();
            let t0 = qso_common::now();
            run_at(t0 + 0.10, b.clone());
            run_at(t0 + 0.05, a.clone());
            run_at(t0 + 0.07, c.clone());
            let (n1, at1) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let (n2, at2) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!((n1, n2), (1, 2));
            let mut late = 0.0f64;
            for (at, want) in [(at1, t0 + 0.05), (at2, t0 + 0.10)] {
                assert!(at >= want - 0.002, "early by {:.3} s", want - at);
                late = late.max(at - want);
            }
            assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
            if late < slack {
                return;
            }
            worst = late;
        }
        panic!("late by {worst:.3} s in every run");
    }

    #[test]
    fn later_jobs_still_run_when_a_job_and_the_panic_reporter_panic() {
        let (report, reported) = mpsc::channel();
        let report = Mutex::new(report);
        on_panic(move |text| {
            if report.lock().unwrap().send(text).is_ok() {
                panic!("reporter failed after recording the error");
            }
        });
        let (tx, rx) = mpsc::channel();
        let t0 = qso_common::now();
        run_at(t0 + 0.02, WorkItem::new(|| panic!("key job failed")));
        run_at(t0 + 0.05, WorkItem::new(move || tx.send("unkeyed").unwrap()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok("unkeyed"));
        assert_eq!(reported.recv_timeout(Duration::from_secs(2)).unwrap(), "key job failed");
        *panic_report().lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

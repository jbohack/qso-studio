//! The radio against an in-memory FT-991A (mock.rs): connect, polling, dial, PTT, split, tuner,
//! meters, watchdog, lost contact. Never touches a real port.

use crate::mock::MockRadio;
use crate::{PttMethod, Radio, RadioOptions, State};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn restore_path() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("qso-radio-test-{}-{n}.txt", std::process::id()))
}

struct Rig {
    radio: Arc<Radio>,
    mock: MockRadio,
    problems: Arc<Mutex<Vec<String>>>,
    restore: PathBuf,
}

fn rig_with(setup: impl FnOnce(&MockRadio), ptt: PttMethod) -> Rig {
    let restore = restore_path();
    let _ = std::fs::remove_file(&restore);
    let radio = Arc::new(Radio::with_options(RadioOptions { restore_file: Some(restore.clone()), safety_handlers: false }));
    let problems = Arc::new(Mutex::new(Vec::new()));
    let p = problems.clone();
    radio.set_on_split_problem(Some(Arc::new(move |t: &str| p.lock().unwrap().push(t.to_string()))));
    radio.set_ptt_method(ptt, None);
    let mock = MockRadio::new();
    setup(&mock);
    radio.connect_link("/dev/cu.usbserial-TEST0", 38_400, mock.link());
    Rig { radio, mock, problems, restore }
}

fn rig() -> Rig {
    rig_with(|_| {}, PttMethod::Cat)
}

fn wait_for(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

/// Connected and the first poll has read the dial (so split can be used).
fn ready() -> Rig {
    let r = rig();
    wait_for("connected", 2.0, || r.radio.is_connected());
    wait_for("dial", 2.0, || r.radio.dial_hz() == 14_074_000 && r.radio.split_ready());
    r
}

fn index_of(cmds: &[String], c: &str) -> usize {
    cmds.iter().position(|x| x == c).unwrap_or_else(|| panic!("{c} not sent: {cmds:?}"))
}

#[test]
fn connects_and_polls() {
    let r = rig();
    let v0 = r.radio.version();
    wait_for("connected", 2.0, || r.radio.is_connected());
    assert_eq!(r.radio.state(), State::Connected("FT-991A".into()));
    assert_eq!(r.radio.rig_id(), "FT-991A");
    wait_for("first poll", 2.0, || r.radio.dial_hz() == 14_074_000);
    wait_for("power", 1.0, || r.radio.power_w() == Some(50));
    assert!(r.radio.version() > v0);
    let s = r.radio.status();
    assert!(s.connected);
    assert!(!s.transmitting);
    assert_eq!(s.po_meter, None);
    assert_eq!(s.swr, None);
    let cmds = r.mock.commands();
    assert_eq!(cmds[0], "ID;");
    assert!(cmds.contains(&"AC;".to_string()) && cmds.contains(&"TX;".to_string()), "{cmds:?}");
    // Not on the air: no meter queries.
    assert!(!cmds.iter().any(|c| c.starts_with("RM")), "{cmds:?}");
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!(json["state"]["kind"], "connected");
    assert_eq!(json["state"]["detail"], "FT-991A");
    assert_eq!(json["dial_hz"], 14_074_000);
}

#[test]
fn no_answer_fails() {
    let r = rig_with(|m| m.state().silent = true, PttMethod::Cat);
    wait_for("failed", 2.0, || matches!(r.radio.state(), State::Failed(_)));
    assert_eq!(r.radio.state(), State::Failed("No answer from the radio on cu.usbserial-TEST0 at 38400 baud".into()));
    assert!(!r.radio.split_ready());
}

#[test]
fn other_models() {
    let r = rig_with(|m| m.state().id = "ID0800;".into(), PttMethod::Cat);
    wait_for("connected", 2.0, || r.radio.is_connected());
    assert_eq!(r.radio.rig_id(), "FT-710");
}

#[test]
fn set_dial_moves_and_sets_data_usb() {
    let r = ready();
    r.mock.state().mode = "2".into();
    r.radio.set_dial(7_074_000);
    wait_for("dial", 2.0, || r.radio.dial_hz() == 7_074_000);
    let sets = r.mock.sets();
    assert!(index_of(&sets, "FA007074000;") < index_of(&sets, "MD0C;"));
    assert_eq!(r.mock.state().dial, 7_074_000);
    assert_eq!(r.mock.state().mode, "C");
}

#[test]
fn key_line_is_prompt_even_mid_poll() {
    let r = ready();
    r.mock.state().answer_delay = Duration::from_millis(350);
    r.mock.clear_log();
    // Wait until a poll is waiting for the radio's answer.
    wait_for("a poll", 3.0, || r.mock.commands().iter().any(|c| c == "FA;"));
    let t0 = Instant::now();
    r.radio.key_line(true, 16.0, 0);
    let took = t0.elapsed();
    let sent_at = r.mock.state().log.iter().find(|(_, c)| c == "TX1;").map(|(t, _)| *t).expect("TX1 sent");
    assert!(sent_at.duration_since(t0) < Duration::from_millis(30), "PTT waited {:?}", sent_at.duration_since(t0));
    assert!(took < Duration::from_millis(30), "key_line took {took:?}");
    assert!(r.mock.state().cat_tx);
    assert!(r.radio.transmitting());
    r.radio.key_line(false, 16.0, 0);
    assert!(!r.mock.state().cat_tx);
    assert!(!r.radio.transmitting());
}

#[test]
fn ptt_needs_a_connection_to_key() {
    let radio = Radio::with_options(RadioOptions { restore_file: None, safety_handlers: false });
    radio.ptt(true, 16.0, 0);
    assert!(!radio.transmitting());
    radio.ptt(false, 16.0, 0);
    assert!(!radio.transmitting());
    radio.auto_tune(); // not connected: nothing
    radio.set_dial(7_074_000);
    assert_eq!(radio.dial_hz(), 0);
}

#[test]
fn split_moves_dial_before_keying_and_back_after() {
    let r = ready();
    r.mock.clear_log();
    r.radio.key_line(true, 16.0, 1000);
    let sets = r.mock.sets();
    // The dial first, then PTT.
    assert!(index_of(&sets, "FA014075000;") < index_of(&sets, "TX1;"), "{sets:?}");
    assert_eq!(r.mock.state().dial, 14_075_000);
    // The crash-time restore is kept on disk.
    wait_for("restore saved", 1.0, || std::fs::read_to_string(&r.restore).ok().as_deref() == Some("14074000"));
    // Verified 0.08 s later; still keyed.
    std::thread::sleep(Duration::from_millis(300));
    assert!(r.mock.state().cat_tx);
    assert!(r.radio.transmitting());
    r.mock.clear_log();
    let t0 = Instant::now();
    r.radio.key_line(false, 16.0, 0);
    wait_for("dial back", 2.0, || r.mock.state().dial == 14_074_000);
    let log = r.mock.state().log.clone();
    let tx0 = log.iter().find(|(_, c)| c == "TX0;").unwrap().0;
    let fa = log.iter().find(|(_, c)| c == "FA014074000;").unwrap().0;
    // The FT-991 can miss a frequency change sent right after TX0: 0.1 s later.
    assert!(fa.duration_since(tx0) >= Duration::from_millis(90), "{:?}", fa.duration_since(tx0));
    assert!(tx0.duration_since(t0) < Duration::from_millis(30));
    wait_for("restore cleared", 2.0, || !r.restore.exists());
    assert!(r.radio.split_ready());
    // The dial the radio reports stays the receive dial throughout.
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(r.radio.dial_hz(), 14_074_000);
    assert!(r.problems.lock().unwrap().is_empty());
}

#[test]
fn split_skipped_without_a_known_dial() {
    let r = rig_with(|m| m.state().unknown.push("FA"), PttMethod::Cat);
    wait_for("connected", 2.0, || r.radio.is_connected());
    std::thread::sleep(Duration::from_millis(400));
    assert!(!r.radio.split_ready());
    r.radio.key_line(true, 16.0, 1500);
    assert!(!r.mock.state().cat_tx);
    assert!(!r.radio.transmitting());
    wait_for("problem", 1.0, || !r.problems.lock().unwrap().is_empty());
    assert_eq!(r.problems.lock().unwrap()[0], "Transmission skipped: the radio's dial couldn't be moved for split.");
    // Without split it keys.
    r.radio.key_line(true, 16.0, 0);
    assert!(r.mock.state().cat_tx);
    r.radio.key_line(false, 16.0, 0);
}

#[test]
fn split_move_not_followed_stops_the_transmission() {
    let r = ready();
    r.mock.state().ignore_fa = true;
    r.radio.key_line(true, 16.0, 1000);
    wait_for("unkeyed", 2.0, || !r.mock.state().cat_tx && !r.radio.transmitting());
    wait_for("problem", 1.0, || !r.problems.lock().unwrap().is_empty());
    assert_eq!(
        r.problems.lock().unwrap()[0],
        "The radio didn't move its dial for split, so that transmission was stopped. Split is off until the radio reconnects."
    );
    assert!(!r.radio.split_ready());
    // Sent twice (once more after the first check), then given up.
    let moves = r.mock.commands().iter().filter(|c| *c == "FA014075000;").count();
    assert_eq!(moves, 2);
}

#[test]
fn auto_tune_switches_the_tuner_on_first() {
    let r = ready();
    r.mock.clear_log();
    r.radio.auto_tune();
    wait_for("tuning", 3.0, || r.mock.state().tuner_tuning);
    let sets = r.mock.sets();
    assert!(index_of(&sets, "AC001;") < index_of(&sets, "AC002;"), "{sets:?}");
    // Polled faster now; the tuner is seen tuning and holds transmissions back.
    wait_for("tuner_tuning", 2.0, || r.radio.tuner_tuning());
    assert!(r.radio.busy_on_its_own());
    r.mock.state().tuner_tuning = false;
    wait_for("tuned", 2.0, || !r.radio.tuner_tuning());
    assert!(!r.radio.busy_on_its_own());
    assert!(r.problems.lock().unwrap().is_empty());
}

#[test]
fn auto_tune_rejected() {
    let r = ready();
    {
        let mut s = r.mock.state();
        s.tuner_on = true;
        s.reject_tune = true;
    }
    r.mock.clear_log();
    r.radio.auto_tune();
    wait_for("problem", 2.0, || !r.problems.lock().unwrap().is_empty());
    assert!(r.problems.lock().unwrap()[0].starts_with("The radio refused to start its antenna tuner."));
    assert!(!r.mock.sets().contains(&"AC001;".to_string()));
}

#[test]
fn transmitting_on_its_own_after_two_polls() {
    let r = ready();
    let v = r.radio.version();
    r.mock.state().own_tx = true;
    wait_for("own tx", 4.0, || r.radio.transmitting_on_its_own());
    assert!(r.radio.busy_on_its_own());
    assert!(r.radio.version() > v);
    // On the air: meters are read.
    wait_for("meters", 2.0, || r.radio.po_meter().is_some());
    r.mock.state().own_tx = false;
    wait_for("back", 3.0, || !r.radio.transmitting_on_its_own());
    assert!(!r.radio.busy_on_its_own());
}

#[test]
fn meters_and_peaks_while_transmitting() {
    let r = ready();
    r.radio.key_line(true, 16.0, 0);
    wait_for("meters", 2.5, || r.radio.po_meter().is_some());
    let s = r.radio.status();
    assert_eq!(s.po_meter, Some(80)); // 204 / 255
    assert_eq!(s.alc_meter, Some(20)); // 51 / 255
    assert_eq!(s.swr, Some(1.5)); // 1 + 32 / 64
    assert_eq!(s.tx_peaks.po, 80);
    assert_eq!(s.tx_peaks.alc, 20);
    assert_eq!(s.tx_peaks.swr, Some(1.5));
    assert!(s.tx_peaks.readings >= 1);
    r.radio.key_line(false, 16.0, 0);
    wait_for("meters cleared", 2.5, || r.radio.po_meter().is_none() && r.radio.swr().is_none());
    // Peaks stay for the report after the transmission; a new one starts afresh.
    assert_eq!(r.radio.tx_peaks().po, 80);
    r.radio.key_line(true, 16.0, 0);
    assert_eq!(r.radio.tx_peaks().readings, 0);
    r.radio.key_line(false, 16.0, 0);
}

#[test]
fn watchdog_unkeys() {
    let r = ready();
    r.radio.key_line(true, 0.3, 0);
    assert!(r.mock.state().cat_tx);
    wait_for("watchdog", 2.5, || !r.mock.state().cat_tx && !r.radio.transmitting());
}

#[test]
fn lost_contact() {
    let r = ready();
    r.radio.key_line(true, 30.0, 0);
    r.mock.state().silent = true;
    wait_for("lost", 15.0, || matches!(r.radio.state(), State::Failed(_)));
    assert_eq!(r.radio.state(), State::Failed("Lost contact with the radio".into()));
    assert!(!r.radio.transmitting());
    // Unkeyed in case it could still hear.
    assert_eq!(r.mock.commands().last().map(String::as_str), Some("TX0;"));
    assert!(!r.radio.split_ready());
}

#[test]
fn disconnect_unkeys_and_restores_split_now() {
    let r = ready();
    r.radio.key_line(true, 16.0, 1000);
    assert_eq!(r.mock.state().dial, 14_075_000);
    r.radio.disconnect();
    assert_eq!(r.radio.state(), State::Disconnected);
    assert!(!r.radio.transmitting());
    assert_eq!(r.radio.dial_hz(), 0);
    wait_for("closed", 2.0, || !r.radio.split_ready());
    wait_for("restored", 2.0, || r.mock.state().dial == 14_074_000);
    assert!(!r.mock.state().cat_tx);
    wait_for("restore cleared", 2.0, || !r.restore.exists());
    let n = r.mock.commands().len();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(r.mock.commands().len(), n, "still polling after disconnect");
}

#[test]
fn connect_then_disconnect_at_once_stays_disconnected() {
    let r = rig();
    r.radio.disconnect();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.radio.state(), State::Disconnected);
}

#[test]
fn restores_dial_left_moved_by_a_kill() {
    let restore = restore_path();
    std::fs::write(&restore, "14074000").unwrap();
    let radio = Radio::with_options(RadioOptions { restore_file: Some(restore.clone()), safety_handlers: false });
    let mock = MockRadio::new();
    mock.state().dial = 14_075_000;
    radio.connect_link("mock", 38_400, mock.link());
    wait_for("put back", 2.0, || mock.state().dial == 14_074_000);
    wait_for("cleared", 1.0, || !restore.exists());
    wait_for("dial learnt", 3.0, || radio.dial_hz() == 14_074_000);
}

#[test]
fn simulated_radio() {
    let radio = Radio::with_options(RadioOptions { restore_file: None, safety_handlers: false });
    radio.simulate(7_074_000);
    assert_eq!(radio.state(), State::Connected("Simulated radio".into()));
    assert!(radio.simulated());
    assert!(!radio.split_ready());
    radio.set_dial(14_074_000);
    assert_eq!(radio.dial_hz(), 14_074_000);
    radio.ptt(true, 16.0, 1000);
    assert!(radio.transmitting());
    radio.key_line(false, 16.0, 0);
    assert!(!radio.transmitting());
    radio.disconnect();
    assert_eq!(radio.state(), State::Disconnected);
    assert!(!radio.simulated());
}

#[test]
fn ptt_by_rts() {
    let r = rig_with(|_| {}, PttMethod::Rts);
    wait_for("connected", 2.0, || r.radio.is_connected());
    r.radio.key_line(true, 16.0, 0);
    assert!(r.mock.state().rts);
    assert!(!r.mock.state().cat_tx);
    r.radio.key_line(false, 16.0, 0);
    assert!(!r.mock.state().rts);
    assert!(!r.mock.commands().iter().any(|c| c.starts_with("TX1")));
}

#[test]
fn ptt_by_dtr() {
    let r = rig_with(|_| {}, PttMethod::Dtr);
    wait_for("connected", 2.0, || r.radio.is_connected());
    r.radio.key_line(true, 16.0, 0);
    assert!(r.mock.state().dtr && !r.mock.state().rts);
    r.radio.key_line(false, 16.0, 0);
    assert!(!r.mock.state().dtr);
}

#[test]
fn callbacks_run_outside_the_locks() {
    let r = rig();
    let calls = Arc::new(AtomicUsize::new(0));
    let weak = Arc::downgrade(&r.radio);
    let c = calls.clone();
    // A callback that reads the radio back would deadlock if called under a lock.
    r.radio.set_on_change(Some(Arc::new(move || {
        if let Some(radio) = weak.upgrade() {
            let _ = radio.status();
            let _ = radio.busy_on_its_own();
            let _ = radio.split_ready();
        }
        c.fetch_add(1, Ordering::SeqCst);
    })));
    wait_for("connected", 2.0, || r.radio.is_connected());
    wait_for("changes", 2.0, || calls.load(Ordering::SeqCst) > 0);
    let w = Arc::downgrade(&r.radio);
    r.radio.set_on_split_problem(Some(Arc::new(move |_t: &str| {
        if let Some(radio) = w.upgrade() {
            radio.key_line(false, 16.0, 0);
        }
    })));
    // Skipped (no dial yet or ever: FA reads still fine, so use split_failed path instead).
    wait_for("dial", 2.0, || r.radio.split_ready());
    r.mock.state().ignore_fa = true;
    r.radio.key_line(true, 16.0, 500);
    wait_for("stopped", 2.0, || !r.radio.transmitting());
}

#[test]
fn radio_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Radio>();
    check::<crate::RadioStatus>();
}

#[test]
fn dropping_the_radio_unkeys_and_stops() {
    let mock;
    {
        let r = ready();
        r.radio.key_line(true, 16.0, 1000);
        assert!(r.mock.state().cat_tx);
        mock = r.mock.clone();
        // The last Arc<Radio> goes here, even with a callback holding a Weak.
        let w = Arc::downgrade(&r.radio);
        r.radio.set_on_change(Some(Arc::new(move || {
            let _ = w.upgrade().map(|radio| radio.status());
        })));
    }
    assert!(!mock.state().cat_tx);
    assert_eq!(mock.state().dial, 14_074_000);
    let n = mock.commands().len();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(mock.commands().len(), n);
}

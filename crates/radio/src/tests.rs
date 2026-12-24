//! The radio against an in-memory FT-991A (mock.rs): connect, polling, dial, PTT, split, tuner,
//! meters, watchdog, lost contact. Never touches a real port.

use crate::mock::MockRadio;
use crate::{PttMethod, Radio, RadioOptions, RigConfig, RigKind, State};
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
fn receive_only_lease_observes_the_dial_without_writing_or_keying() {
    let r = ready();
    wait_for("an idle physical readback", 3.0, || r.radio.receive_reading().is_some());
    let start = r.radio.receive_reading().unwrap();
    let during = r.radio.scheduled_key(1.0, 0);
    let after = r.radio.scheduled_key(1.0, 0);
    assert!(r.radio.begin_receive_only());
    assert!(!r.radio.begin_receive_only());
    r.mock.clear_log();
    r.radio.set_dial(7_074_000);
    r.radio.auto_tune();
    r.radio.key_line(true, 1.0, 0);
    assert!(!during());
    assert!(!r.radio.scout_simulate_dial(start.generation, 7_074_000));
    r.mock.state().dial = 7_075_123;
    wait_for("operator's new dial", 3.0, || {
        r.radio.receive_reading().is_some_and(|reading| {
            reading.hz == 7_075_123 && reading.generation == start.generation && reading.at > start.at
        })
    });
    assert!(r.mock.sets().is_empty(), "{:?}", r.mock.sets());
    r.mock.state().own_tx = true;
    wait_for("idle readback withheld during external transmission", 3.0, || r.radio.receive_reading().is_none());
    let while_locked = r.radio.scheduled_key(1.0, 0);
    r.radio.end_receive_only();
    assert!(!after());
    assert!(!while_locked());
    assert!(!r.mock.state().cat_tx);
}

#[test]
fn band_scout_sets_the_dial_only_with_its_receive_only_lease() {
    let r = ready();
    wait_for("an idle physical readback", 3.0, || r.radio.receive_reading().is_some());
    let start = r.radio.receive_reading().unwrap();
    assert!(!r.radio.scout_set_dial(start.generation, 7_074_000), "not without the lease");
    assert!(r.radio.begin_receive_only());
    assert!(!r.radio.scout_set_dial(start.generation + 1, 7_074_000), "not for another connection");
    assert!(r.radio.scout_set_dial(start.generation, 7_074_000));
    // Confirmed only by an idle readback taken after the move.
    wait_for("the new dial read back", 3.0, || {
        r.radio.receive_reading().is_some_and(|reading| {
            reading.hz == 7_074_000 && reading.generation == start.generation && reading.at > start.at
        })
    });
    assert_eq!(r.mock.state().dial, 7_074_000);
    r.mock.state().own_tx = true;
    wait_for("the radio's own transmission seen", 3.0, || r.radio.transmitting_on_its_own());
    assert!(!r.radio.scout_set_dial(start.generation, 14_074_000), "not while the radio transmits by itself");
    r.radio.end_receive_only();
    assert!(!r.mock.state().cat_tx);
}

#[test]
fn beacon_requires_fresh_simplex_readback_and_unkeys_if_the_dial_moves() {
    let r = ready();
    let dial = r.radio.dial_hz();
    r.mock.clear_log();
    let ticket = r.radio.plan_beacon_key(dial, Duration::from_millis(650)).unwrap();
    let key = r.radio.scheduled_beacon_key(dial, 112.0, ticket);
    wait_for("beacon CAT preflight", 1.0, || r.mock.commands().iter().any(|c| c == "FA;"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(key());
    assert!(r.mock.state().cat_tx);
    assert!(r.radio.refresh_beacon_watchdog(dial));
    r.mock.state().dial = dial + 100;
    wait_for("unkey on a mismatched readback", 1.8, || !r.mock.state().cat_tx && !r.radio.transmitting());
    assert!(!r.radio.refresh_beacon_watchdog(dial));
    assert!(!r.mock.sets().iter().any(|c| c.starts_with("FA") || c.starts_with("MD")), "{:?}", r.mock.sets());
}

#[test]
fn an_image_key_is_supervised_like_a_beacon_and_bounded() {
    let r = ready();
    let dial = r.radio.dial_hz();
    r.mock.clear_log();
    let ticket = r.radio.plan_beacon_key(dial, Duration::from_millis(650)).unwrap();
    // Asked for longer than any picture: held to the ceiling.
    let key = r.radio.scheduled_image_key(dial, 10_000.0, ticket);
    wait_for("image CAT preflight", 1.0, || r.mock.commands().iter().any(|c| c == "FA;"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(key());
    assert!(r.mock.state().cat_tx);
    let deadline = r.radio.key_deadline().unwrap();
    let limit = deadline.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
    assert!(limit <= crate::MAX_IMAGE_SECONDS && limit > crate::MAX_IMAGE_SECONDS - 5.0, "{limit}");
    // Without the station's heartbeat it unkeys, as a beacon does.
    wait_for("image heartbeat watchdog", 3.5, || !r.mock.state().cat_tx && !r.radio.transmitting());
    assert!(!r.radio.refresh_beacon_watchdog(dial));
}

#[test]
fn cancelled_beacon_and_external_ptt_cannot_key() {
    let r = ready();
    let dial = r.radio.dial_hz();
    let ticket = r.radio.plan_beacon_key(dial, Duration::from_millis(650)).unwrap();
    let key = r.radio.scheduled_beacon_key(dial, 112.0, ticket);
    r.radio.cancel_check(Some(ticket));
    assert!(!key());

    r.mock.clear_log();
    r.mock.state().own_tx = true;
    let ticket = r.radio.plan_beacon_key(dial, Duration::from_millis(650)).unwrap();
    let key = r.radio.scheduled_beacon_key(dial, 112.0, ticket);
    wait_for("beacon querying external PTT", 1.0, || r.mock.commands().iter().any(|c| c == "TX;"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!key());
    assert!(!r.mock.state().cat_tx);
    assert!(!r.mock.sets().iter().any(|c| c == "TX1;"));
}

#[test]
fn beacon_watchdog_releases_ptt_when_the_station_stops_confirming_it() {
    let r = ready();
    let dial = r.radio.dial_hz();
    r.mock.clear_log();
    let ticket = r.radio.plan_beacon_key(dial, Duration::from_millis(650)).unwrap();
    let key = r.radio.scheduled_beacon_key(dial, 112.0, ticket);
    wait_for("beacon CAT preflight", 1.0, || r.mock.commands().iter().any(|c| c == "FA;"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(key());
    assert!(r.mock.state().cat_tx);
    wait_for("beacon heartbeat watchdog", 3.5, || !r.mock.state().cat_tx && !r.radio.transmitting());
    assert!(!r.radio.refresh_beacon_watchdog(dial));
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
fn split_dial_write_failure_does_not_key() {
    let r = ready();
    r.mock.state().fail_writes.push("FA014075000;");
    r.radio.key_line(true, 16.0, 1000);
    assert!(!r.radio.transmitting());
    assert!(!r.mock.commands().iter().any(|c| c == "TX1;"));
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
fn watchdog_unkeys_on_time_even_mid_poll() {
    let r = ready();
    // Each answer takes 0.38 s: a keyed poll (FA, AC, three meters) takes about 2 s.
    r.mock.state().answer_delay = Duration::from_millis(380);
    r.mock.clear_log();
    wait_for("a slow poll", 3.0, || r.mock.commands().iter().any(|c| c == "FA;"));
    let t0 = Instant::now();
    r.radio.key_line(true, 0.25, 0);
    wait_for("watchdog", 2.5, || !r.mock.state().cat_tx);
    let tx0 = r.mock.state().log.iter().find(|(_, c)| c == "TX0;").map(|(t, _)| *t).expect("TX0 sent");
    // At most one answer's wait late.
    let late = tx0.duration_since(t0);
    assert!(late >= Duration::from_millis(250) && late < Duration::from_millis(750), "unkeyed after {late:?}");
    wait_for("published", 1.0, || !r.radio.transmitting());
}

#[test]
fn watchdog_unkeys_between_polls() {
    let r = ready();
    let t0 = Instant::now();
    r.radio.key_line(true, 0.1, 0);
    wait_for("watchdog", 1.0, || !r.mock.state().cat_tx);
    assert!(t0.elapsed() < Duration::from_millis(300), "{:?}", t0.elapsed());
}

#[test]
fn a_failed_unkey_is_sent_again() {
    let r = ready();
    r.radio.key_line(true, 16.0, 0);
    r.mock.state().fail_writes.push("TX0;");
    r.radio.key_line(false, 0.0, 0);
    assert!(r.mock.state().cat_tx, "the unkey didn't go out");
    assert!(!r.radio.transmitting());
    std::thread::sleep(Duration::from_millis(1200));
    assert!(r.mock.state().cat_tx);
    r.mock.state().fail_writes.clear();
    wait_for("unkey sent again", 2.5, || !r.mock.state().cat_tx);
    // Once through, not again.
    r.mock.clear_log();
    std::thread::sleep(Duration::from_millis(1200));
    assert!(!r.mock.commands().iter().any(|c| c == "TX0;"), "{:?}", r.mock.commands());
}

#[test]
fn a_key_that_does_not_go_out_is_not_a_transmission() {
    let r = ready();
    r.mock.state().fail_writes.push("TX1;");
    r.radio.key_line(true, 16.0, 0);
    assert!(!r.radio.transmitting(), "published a transmission that never keyed");
    assert!(!r.mock.state().cat_tx);
    wait_for("the operator is told", 2.0, || !r.problems.lock().unwrap().is_empty());
    // An unkey went out in case a partly written command had keyed it, and nothing is owed
    // or held: the next key works.
    assert!(r.mock.commands().iter().any(|c| c == "TX0;"));
    r.mock.state().fail_writes.clear();
    r.radio.key_line(true, 16.0, 0);
    assert!(r.radio.transmitting() && r.mock.state().cat_tx);
    r.radio.key_line(false, 0.0, 0);
}

#[test]
fn a_nonsense_time_limit_cannot_panic_or_leave_the_key_unlimited() {
    let r = ready();
    r.radio.key_line(true, f64::NAN, 0);
    assert!(r.radio.transmitting());
    r.radio.key_line(false, 0.0, 0);
    r.radio.key_line(true, f64::INFINITY, 0);
    assert!(r.radio.transmitting());
    r.radio.key_line(false, 0.0, 0);
    r.radio.poll_faster(f64::NAN);
    assert!(r.radio.is_connected());
    assert!(!r.mock.state().cat_tx);
}

#[test]
fn a_key_left_by_the_last_link_is_unkeyed_on_connect() {
    // A lost link (or a killed QSO Studio) left CAT Tx on: "TX;" reads "TX1;".
    let r = rig_with(|m| m.state().cat_tx = true, PttMethod::Cat);
    wait_for("connected", 2.0, || r.radio.is_connected());
    wait_for("unkeyed", 1.0, || !r.mock.state().cat_tx);
    let cmds = r.mock.commands();
    assert!(index_of(&cmds, "ID;") < index_of(&cmds, "TX0;"), "{cmds:?}");
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!r.radio.transmitting_on_its_own());
    assert!(!r.radio.busy_on_its_own());
}

#[test]
fn reconnecting_unkeys_the_old_link_first() {
    let r = ready();
    r.radio.key_line(true, 16.0, 0);
    assert!(r.mock.state().cat_tx);
    let replacement = MockRadio::new();
    r.radio.connect_link("replacement", 38_400, replacement.link());
    wait_for("old link unkeyed", 2.0, || !r.mock.state().cat_tx);
    wait_for("replacement", 2.0, || r.radio.is_connected() && r.radio.split_ready());
    assert!(!r.radio.transmitting());
}

#[test]
fn a_line_left_keyed_is_dropped_on_connect() {
    let r = rig_with(|m| m.state().rts = true, PttMethod::Rts);
    wait_for("connected", 2.0, || r.radio.is_connected());
    wait_for("RTS low", 1.0, || !r.mock.state().rts);
    assert!(!r.mock.commands().iter().any(|c| c.starts_with("TX")), "{:?}", r.mock.commands());
}

#[test]
fn exact_frames_key_any_radio_after_a_dial_readback() {
    for shift in [0, 500] {
        let r = ready();
        let dial = r.radio.dial_hz();
        let ticket = r.radio.plan_exact_key(dial, shift, Duration::from_millis(150));
        assert!(ticket.is_some());
        if shift != 0 {
            wait_for("split readback", 1.0, || r.mock.state().dial == shifted(dial, shift));
        }
        std::thread::sleep(Duration::from_millis(60));
        let latest = qso_common::now() + 0.2;
        assert!(r.radio.scheduled_exact_key(1.0, shift, ticket, dial, latest)(), "shift {shift}");
        assert!(r.mock.state().cat_tx);
        r.radio.key_line(false, 0.0, 0);
        wait_for("dial back", 2.0, || r.mock.state().dial == dial);

        // No dial readback: no key.
        std::thread::sleep(Duration::from_millis(400));
        r.mock.state().unknown.push("FA");
        let ticket = r.radio.plan_exact_key(dial, shift, Duration::from_millis(150));
        assert!(ticket.is_some());
        std::thread::sleep(Duration::from_millis(60));
        assert!(!r.radio.scheduled_exact_key(1.0, shift, ticket, dial, qso_common::now() + 0.2)());
        assert!(!r.mock.state().cat_tx);
    }
}

fn shifted(hz: u64, shift: i64) -> u64 {
    (hz as i64 + shift) as u64
}

#[test]
fn lost_contact() {
    let r = ready();
    r.radio.key_line(true, 30.0, 0);
    r.mock.state().silent = true;
    wait_for("lost", 15.0, || matches!(r.radio.state(), State::Failed(_)));
    assert_eq!(r.radio.state(), State::Failed("Lost contact with the radio".into()));
    assert!(!r.radio.transmitting());
    // Failure is published before the CAT worker releases PTT and closes the port.
    wait_for("lost link closed", 2.0, || !r.radio.split_ready());
    // Unkeyed in case it could still hear.
    assert_eq!(r.mock.commands().last().map(String::as_str), Some("TX0;"));
    r.radio.key_line(true, 16.0, 0);
    assert!(!r.radio.transmitting(), "a late timer cannot key a failed link");
}

#[test]
fn late_timer_cannot_key_after_disconnect() {
    let r = ready();
    let closed = r.radio.disconnect_with_completion();
    closed.recv_timeout(Duration::from_secs(2)).unwrap();
    let before = r.mock.commands();
    r.radio.key_line(true, 16.0, 0);
    assert_eq!(r.mock.commands(), before);
    assert!(!r.radio.transmitting());
    assert_eq!(r.radio.state(), State::Disconnected);
}

#[test]
fn delayed_key_belongs_only_to_the_original_link() {
    let r = ready();
    let old = r.radio.scheduled_key(16.0, 1000);
    r.radio.disconnect_with_completion().recv_timeout(Duration::from_secs(2)).unwrap();
    let replacement = MockRadio::new();
    r.radio.connect_link("replacement", 38_400, replacement.link());
    wait_for("replacement", 2.0, || r.radio.is_connected() && r.radio.split_ready());
    assert!(!old());
    assert!(!r.radio.transmitting());
    assert!(!replacement.commands().iter().any(|c| c == "TX1;" || c.starts_with("FA0")));
    assert!(r.radio.scheduled_key(16.0, 0)());
    assert!(r.radio.transmitting());
    r.radio.key_line(false, 0.0, 0);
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
fn disconnect_restores_split_after_ptt_off() {
    let r = ready();
    r.radio.key_line(true, 16.0, 1000);
    assert_eq!(r.mock.state().dial, 14_075_000);

    // Station shutdown first halts Tx, then disconnects before the delayed restore.
    r.radio.key_line(false, 0.0, 0);
    let closed = r.radio.disconnect_with_completion();
    assert!(!r.radio.transmitting());
    closed.recv_timeout(Duration::from_secs(2)).expect("CAT disconnect completion");
    assert!(!r.radio.split_ready());
    assert!(!r.mock.state().cat_tx);
    assert_eq!(r.mock.state().dial, 14_074_000);
    wait_for("restore cleared", 2.0, || !r.restore.exists());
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
    let radio = Radio::new_simulated(7_074_000);
    assert_eq!(radio.state(), State::Connected("Simulated radio".into()));
    assert!(radio.simulated());
    assert!(!radio.split_ready());
    radio.set_dial(14_074_000);
    assert_eq!(radio.dial_hz(), 14_074_000);
    radio.ptt(true, 16.0, 1000);
    assert!(radio.transmitting());
    radio.disconnect();
    assert!(!radio.transmitting());
    assert_eq!(radio.state(), State::Disconnected);
    assert!(radio.simulated());
    radio.key_line(true, 16.0, 0);
    assert!(!radio.transmitting());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let cfg = RigConfig {
        kind: RigKind::Rigctld,
        address: listener.local_addr().unwrap().to_string(),
        ..RigConfig::default()
    };
    radio.connect(&cfg);
    assert_eq!(radio.state(), State::Connected("Simulated radio".into()));
    assert_eq!(radio.dial_hz(), 14_074_000);
    radio.ptt(true, 16.0, 0);
    assert!(radio.transmitting());
    radio.key_line(false, 0.0, 0);
    assert!(!radio.transmitting());
    drop(radio); // Join the worker before checking for any attempted transport connection.
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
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
    let r = ready();
    r.radio.key_line(true, 16.0, 1000);
    assert!(r.mock.state().cat_tx);
    drop(r.radio);
    assert!(!r.mock.state().cat_tx);
    assert_eq!(r.mock.state().dial, 14_074_000);
    let n = r.mock.commands().len();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(r.mock.commands().len(), n);
}

#[test]
fn dropping_the_last_radio_in_a_callback_unkeys_and_restores_split() {
    use std::sync::mpsc::channel;

    let r = ready();
    let weak = Arc::downgrade(&r.radio);
    let timeout = Duration::from_secs(2);
    let (held, acquired) = channel();
    r.radio.set_on_change(Some(Arc::new(move || {
        let Some(radio) = weak.upgrade() else { return };
        if !radio.transmitting() {
            return;
        }
        // Force the callback to own the last reference before running Radio::drop.
        let (release, resume) = channel();
        let (finished, done) = channel();
        held.send((release, done)).unwrap();
        resume.recv_timeout(timeout).unwrap();
        drop(radio);
        finished.send(()).unwrap();
    })));

    r.radio.key_line(true, 16.0, 1000);
    let (release, done) = acquired.recv_timeout(timeout).expect("callback to hold the radio");
    assert!(r.mock.state().cat_tx);
    assert_eq!(r.mock.state().dial, 14_075_000);
    drop(r.radio);
    release.send(()).unwrap();
    done.recv_timeout(timeout).expect("shutdown to finish on the events thread");
    assert!(!r.mock.state().cat_tx);
    assert_eq!(r.mock.state().dial, 14_074_000);
}

// MARK: Other protocols, end to end (connect, poll, dial, PTT, split, unkey)

mod protocols {
    use super::*;
    use crate::mock::ByteRadio;
    use crate::RigKind;
    use std::sync::atomic::AtomicBool;

    /// A radio's state as the protocol mocks keep it.
    #[derive(Default)]
    struct Sim {
        missed_ptt_replies: u32,
        dial: u64,
        tx: bool,
        data: bool,
    }

    fn radio() -> Arc<Radio> {
        let restore = restore_path();
        let _ = std::fs::remove_file(&restore);
        Arc::new(Radio::with_options(RadioOptions { restore_file: Some(restore), safety_handlers: false }))
    }

    /// An IC-7300 at 94 (stateful), heard through a CI-V jack (every frame echoed).
    fn ic7300(sim: Arc<Mutex<Sim>>) -> ByteRadio {
        ByteRadio::new(move |cmd| {
            let mut s = sim.lock().unwrap();
            let mut out = cmd.to_vec();
            let body = &cmd[4..cmd.len() - 1];
            let reply: Vec<u8> = match body {
                [0x19, 0x00] => vec![0x19, 0x00, 0x94],
                [0x03] => {
                    let mut v = vec![0x03];
                    v.extend(crate::rig::icom::freq_bcd(s.dial));
                    v
                }
                [0x05, f @ ..] => {
                    s.dial = crate::rig::icom::bcd_le(f);
                    vec![0xFB]
                }
                [0x1C, 0x00, on] => {
                    s.tx = *on == 1;
                    vec![0xFB]
                }
                [0x1C, 0x00] => vec![0x1C, 0x00, 0x00],
                [0x26, 0x00, 0x01, 0x01, _] => {
                    s.data = true;
                    vec![0xFB]
                }
                [0x14, 0x0A] => vec![0x14, 0x0A, 0x02, 0x55],
                [0x1C, 0x01] => vec![0x1C, 0x01, 0x00],
                [0x15, m] => vec![0x15, *m, 0x00, 0x00],
                _ => vec![0xFA],
            };
            out.extend([0xFE, 0xFE, 0xE0, 0x94]);
            out.extend(reply);
            out.push(0xFD);
            out
        })
    }

    fn connected(r: &Arc<Radio>, sim: &Arc<Mutex<Sim>>) {
        wait_for("connected", 3.0, || r.is_connected());
        wait_for("dial", 3.0, || r.dial_hz() == sim.lock().unwrap().dial && r.split_ready());
    }

    /// An IC-7300 that can miss a limited number of PTT-off frames or PTT queries.
    fn lossy_ic7300(sim: Arc<Mutex<Sim>>, lose: Arc<Mutex<u32>>) -> ByteRadio {
        ByteRadio::new(move |cmd| {
            let mut s = sim.lock().unwrap();
            let body = &cmd[4..cmd.len() - 1];
            let reply: Vec<u8> = match body {
                [0x19, 0x00] => vec![0x19, 0x00, 0x94],
                [0x03] => [vec![0x03], crate::rig::icom::freq_bcd(s.dial)].concat(),
                [0x05, f @ ..] => {
                    assert!(!s.tx, "split dial changed while still keyed");
                    s.dial = crate::rig::icom::bcd_le(f);
                    vec![0xFB]
                }
                [0x1C, 0x00, 0] if *lose.lock().unwrap() > 0 => {
                    *lose.lock().unwrap() -= 1;
                    return Vec::new(); // never heard
                }
                [0x1C, 0x00, on] => {
                    s.tx = *on == 1;
                    vec![0xFB]
                }
                [0x1C, 0x00] if s.missed_ptt_replies > 0 => {
                    s.missed_ptt_replies -= 1;
                    return Vec::new();
                }
                [0x1C, 0x00] => vec![0x1C, 0x00, s.tx as u8],
                [0x26, ..] => vec![0xFB],
                _ => vec![0xFA],
            };
            let mut out = cmd.to_vec();
            out.extend([0xFE, 0xFE, 0xE0, 0x94]);
            out.extend(reply);
            out.push(0xFD);
            out
        })
    }

    fn off_frames(rig: &ByteRadio) -> usize {
        rig.written().iter().filter(|w| w.len() == 8 && w[4..7] == [0x1C, 0x00, 0x00]).count()
    }

    #[test]
    fn icom_lost_unkey_is_sent_again() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let lose = Arc::new(Mutex::new(2));
        let rig = lossy_ic7300(sim.clone(), lose.clone());
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
        connected(&r, &sim);
        wait_for("settled", 3.0, || off_frames(&rig) >= 1);
        rig.clear_log();
        *lose.lock().unwrap() = 2;
        r.key_line(true, 16.0, 0);
        assert!(sim.lock().unwrap().tx);
        r.key_line(false, 0.0, 0);
        assert!(sim.lock().unwrap().tx, "the first off frame was lost");
        wait_for("sent again and confirmed", 2.0, || !sim.lock().unwrap().tx);
        assert_eq!(off_frames(&rig), 3, "one frame, two repeats at most");
    }

    #[test]
    fn icom_disconnect_confirms_unkey_before_closing() {
        for stop_first in [false, true] {
            let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
            let lose = Arc::new(Mutex::new(0));
            let rig = lossy_ic7300(sim.clone(), lose.clone());
            let r = radio();
            r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
            connected(&r, &sim);
            wait_for("settled", 3.0, || off_frames(&rig) >= 1);
            r.key_line(true, 16.0, 1000);
            assert!(sim.lock().unwrap().tx);
            assert_eq!(sim.lock().unwrap().dial, 14_075_000);
            *lose.lock().unwrap() = if stop_first { 2 } else { 1 };
            if stop_first {
                r.key_line(false, 0.0, 0);
            }
            r.disconnect_with_completion().recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(sim.lock().unwrap().dial, 14_074_000);
            assert!(!sim.lock().unwrap().tx, "disconnect left PTT on (stop_first={stop_first})");
        }
    }

    #[test]
    fn icom_missing_ptt_reply_does_not_abandon_unkey() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let lose = Arc::new(Mutex::new(0));
        let rig = lossy_ic7300(sim.clone(), lose.clone());
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
        connected(&r, &sim);
        wait_for("settled", 3.0, || off_frames(&rig) >= 1);
        r.key_line(true, 16.0, 0);
        sim.lock().unwrap().missed_ptt_replies = 1;
        *lose.lock().unwrap() = 1;
        r.key_line(false, 0.0, 0);
        assert!(sim.lock().unwrap().tx);
        wait_for("release after a lost readback", 3.0, || !sim.lock().unwrap().tx);
    }

    #[test]
    fn icom_still_keyed_after_the_repeats_is_reported() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let lose = Arc::new(Mutex::new(0));
        let rig = lossy_ic7300(sim.clone(), lose.clone());
        let r = radio();
        let problems = Arc::new(Mutex::new(Vec::<String>::new()));
        let p = problems.clone();
        r.set_on_split_problem(Some(Arc::new(move |t: &str| p.lock().unwrap().push(t.to_string()))));
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
        connected(&r, &sim);
        wait_for("settled", 3.0, || off_frames(&rig) >= 1);
        rig.clear_log();
        r.key_line(true, 16.0, 0);
        *lose.lock().unwrap() = 100;
        r.key_line(false, 0.0, 0);
        wait_for("the operator is told", 2.0, || !problems.lock().unwrap().is_empty());
        assert!(problems.lock().unwrap()[0].contains("still looks keyed"));
        assert_eq!(off_frames(&rig), 3, "the off frame and two repeats, no more");
        r.disconnect();
    }

    #[test]
    fn icom_keyed_by_the_mic_is_left_alone() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let rig = lossy_ic7300(sim.clone(), Arc::new(Mutex::new(0)));
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
        connected(&r, &sim);
        wait_for("settled", 3.0, || off_frames(&rig) >= 1);
        // Our own transmission, cleanly ended, then the operator keys the mic a moment later.
        r.key_line(true, 16.0, 0);
        r.key_line(false, 0.0, 0);
        std::thread::sleep(Duration::from_millis(400));
        rig.clear_log();
        sim.lock().unwrap().tx = true;
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(off_frames(&rig), 0, "an unkey was sent over the operator's mic PTT");
        assert!(sim.lock().unwrap().tx);
        r.disconnect();
    }

    #[test]
    fn icom_end_to_end() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let rig = ic7300(sim.clone());
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 19_200, rig.link());
        connected(&r, &sim);
        assert_eq!(r.rig_id(), "IC-7300");
        wait_for("power", 3.0, || r.power_w() == Some(100));

        r.set_dial(7_074_000);
        wait_for("moved", 3.0, || r.dial_hz() == 7_074_000);
        assert!(sim.lock().unwrap().data, "USB-D (data mode) set");

        // Split: the dial moves 1000 Hz up before keying, and back after.
        r.key_line(true, 16.0, 1000);
        {
            let s = sim.lock().unwrap();
            assert!(s.tx);
            assert_eq!(s.dial, 7_075_000);
        }
        r.key_line(false, 0.0, 0);
        assert!(!sim.lock().unwrap().tx);
        wait_for("dial back", 3.0, || sim.lock().unwrap().dial == 7_074_000);

        // The PTT frames, exactly.
        let w = rig.written();
        assert!(w.contains(&vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x01, 0xFD]));
        assert!(w.contains(&vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x00, 0xFD]));

        r.key_line(true, 16.0, 0);
        r.disconnect();
        wait_for("unkeyed by disconnect", 2.0, || !sim.lock().unwrap().tx);
    }

    /// An IC-7200 at 76: no 26 command, so mode (06) then DATA (1A 06). It answers 20 ms late,
    /// so the dial frame's OK is still on its way when 26 is asked.
    #[test]
    fn older_icom_gets_its_data_mode_after_a_dial_change() {
        use crate::rig::icom::{bcd_le, freq_bcd};
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let s = sim.clone();
        let rig = ByteRadio::new(move |cmd| {
            let mut s = s.lock().unwrap();
            let reply: Vec<u8> = match &cmd[4..cmd.len() - 1] {
                [0x03] => [vec![0x03], freq_bcd(s.dial)].concat(),
                [0x05, f @ ..] => {
                    s.dial = bcd_le(f);
                    vec![0xFB]
                }
                [0x1C, 0x00, on] => {
                    s.tx = *on == 1;
                    vec![0xFB]
                }
                [0x06, 0x01, 0x01] => vec![0xFB],
                [0x1A, 0x06, 0x01, 0x01] => {
                    s.data = true;
                    vec![0xFB]
                }
                _ => vec![0xFA],
            };
            [vec![0xFE, 0xFE, 0xE0, 0x76], reply, vec![0xFD]].concat()
        })
        .answering_after(Duration::from_millis(20));
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-IC", 9_600, rig.link());
        connected(&r, &sim);
        assert_eq!(r.rig_id(), "IC-7200");
        r.set_dial(7_074_000);
        wait_for("moved", 3.0, || r.dial_hz() == 7_074_000);
        wait_for("DATA on", 1.0, || sim.lock().unwrap().data);
        let bodies: Vec<Vec<u8>> = rig.written().iter().map(|c| c[4..c.len() - 1].to_vec()).collect();
        assert!(bodies.contains(&vec![0x06, 0x01, 0x01]));
    }

    /// A TS-590SG (stateful).
    fn ts590(sim: Arc<Mutex<Sim>>) -> ByteRadio {
        ByteRadio::new(move |cmd| {
            let mut s = sim.lock().unwrap();
            let c = String::from_utf8_lossy(cmd).into_owned();
            let reply = match c.as_str() {
                "ID;" => "ID023;".to_string(),
                "FA;" => format!("FA{:011};", s.dial),
                "PC;" => "PC100;".into(),
                "AC;" => "AC000;".into(),
                "IF;" => format!("IF{:011}     +000000000{}000000;", s.dial, s.tx as u8), // Tx/Rx at [28]
                "TX1;" => {
                    s.tx = true;
                    String::new()
                }
                "RX;" => {
                    s.tx = false;
                    String::new()
                }
                "DA1;" => {
                    s.data = true;
                    String::new()
                }
                c if c.starts_with("FA") => {
                    s.dial = c[2..c.len() - 1].parse().unwrap();
                    String::new()
                }
                "MD2;" => String::new(),
                _ => "?;".into(),
            };
            reply.into_bytes()
        })
    }

    /// Programs that pose as a Kenwood often don't answer AC (the tuner): the dial is still read,
    /// and a beacon can still be keyed.
    #[test]
    fn a_radio_that_never_answers_about_its_tuner_has_none() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let s2 = sim.clone();
        let rig = ByteRadio::new(move |cmd| {
            let mut s = s2.lock().unwrap();
            match String::from_utf8_lossy(cmd).as_ref() {
                "ID;" => "ID019;".to_string(),
                "FA;" => format!("FA{:011};", s.dial),
                "PC;" => "PC100;".into(),
                "IF;" => format!("IF{:011}     +000000000{}000000;", s.dial, s.tx as u8),
                "TX1;" | "TX;" | "TX0;" => {
                    s.tx = true;
                    String::new()
                }
                "RX;" => {
                    s.tx = false;
                    String::new()
                }
                _ => "?;".into(),
            }
            .into_bytes()
        });
        let r = radio();
        r.connect_link_as(RigKind::Auto, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        let end = Instant::now() + Duration::from_secs(12);
        while r.receive_reading().is_none() {
            assert!(Instant::now() < end, "no reading of the dial");
            std::thread::sleep(Duration::from_millis(20));
        }
        let ticket = r.plan_beacon_key(14_074_000, Duration::from_millis(900)).expect("a plan");
        std::thread::sleep(Duration::from_millis(600));
        let keyed = r.scheduled_beacon_key(14_074_000, 5.0, ticket)();
        r.ptt(false, 0.0, 0);
        assert!(keyed, "the check before keying passed");
        r.disconnect();
    }

    /// A radio that has a tuner and stops answering about it for a while is asked again.
    #[test]
    fn a_tuner_that_answers_again_is_believed() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let quiet = Arc::new(AtomicBool::new(false));
        let (s2, q2) = (sim.clone(), quiet.clone());
        let rig = ByteRadio::new(move |cmd| {
            let s = s2.lock().unwrap();
            match String::from_utf8_lossy(cmd).as_ref() {
                "ID;" => "ID023;".to_string(),
                "FA;" => format!("FA{:011};", s.dial),
                "PC;" => "PC100;".into(),
                "AC;" if !q2.load(Ordering::SeqCst) => "AC000;".into(),
                "IF;" => format!("IF{:011}     +000000000{}000000;", s.dial, s.tx as u8),
                _ => "?;".into(),
            }
            .into_bytes()
        });
        let r = radio();
        r.connect_link_as(RigKind::Auto, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        wait_for("a reading", 5.0, || r.receive_reading().is_some());
        quiet.store(true, Ordering::SeqCst);
        // Longer than the misses after which a radio with no tuner stops being asked.
        std::thread::sleep(Duration::from_secs(6));
        assert!(r.receive_reading().is_none(), "its tuner may be tuning");
        quiet.store(false, Ordering::SeqCst);
        wait_for("a reading again", 5.0, || r.receive_reading().is_some());
        r.disconnect();
    }

    #[test]
    fn kenwood_end_to_end() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let rig = ts590(sim.clone());
        let r = radio();
        r.connect_link_as(RigKind::Auto, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        assert_eq!(r.rig_id(), "TS-590SG");
        r.set_dial(21_074_000);
        wait_for("moved", 3.0, || r.dial_hz() == 21_074_000);
        assert!(sim.lock().unwrap().data);
        r.key_line(true, 16.0, 500);
        assert!(sim.lock().unwrap().tx);
        assert_eq!(sim.lock().unwrap().dial, 21_074_500);
        r.key_line(false, 0.0, 0);
        assert!(!sim.lock().unwrap().tx);
        wait_for("dial back", 3.0, || sim.lock().unwrap().dial == 21_074_000);
        let w: Vec<String> = rig.written().iter().map(|c| String::from_utf8_lossy(c).into_owned()).collect();
        assert!(w.contains(&"FA00021074500;".to_string()));
        assert!(index_of(&w, "FA00021074500;") < index_of(&w, "TX1;"), "dial moved before keying");
    }

    fn fx4cr(sim: Arc<Mutex<Sim>>, refuse_move: bool) -> ByteRadio {
        ByteRadio::new(move |cmd| {
            let mut s = sim.lock().unwrap();
            match cmd {
                b"ID;" => b"ID021;".to_vec(),
                b"FV;" => b"FV2.19;".to_vec(),
                b"FA;" => format!("FA{:011};", s.dial).into_bytes(),
                b"IF;" => format!("IF{:011}     +000000000{}20000000;", s.dial, u8::from(s.tx)).into_bytes(),
                b"FR;" => b"FR0;".to_vec(),
                b"FT;" => b"FT0;".to_vec(),
                b"DA;" => format!("DA{};", u8::from(s.data)).into_bytes(),
                b"MD2;" => vec![],
                b"DA1;" => { s.data = true; vec![] }
                b"TX1;" => { s.tx = true; cmd.to_vec() }
                b"RX;" => { s.tx = false; cmd.to_vec() }
                c if c.starts_with(b"FA") => {
                    if !refuse_move {
                        s.dial = std::str::from_utf8(&c[2..13]).unwrap().parse().unwrap();
                    }
                    vec![]
                }
                _ => panic!("unexpected command {cmd:?}"),
            }
        })
    }

    #[test]
    fn fx4cr_checks_before_key_and_restores_on_halt_or_disconnect() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_098_000, ..Sim::default() }));
        let rig = fx4cr(sim.clone(), false);
        let r = radio();
        r.connect_link_as(RigKind::Fx4cr, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        assert!(!sim.lock().unwrap().tx);
        assert!(!r.scheduled_key_with_check(1.0, 0, None)());
        r.set_dial(14_074_000);
        wait_for("DATA-U", 1.0, || r.dial_hz() == 14_074_000 && sim.lock().unwrap().data);
        for cancel in [true, false] {
            let ticket = r.plan_key(14_074_000, 500, Duration::from_millis(150));
            assert!(ticket.is_some());
            wait_for("verified move", 1.0, || sim.lock().unwrap().dial == 14_074_500);
            assert!(!sim.lock().unwrap().tx);
            if cancel {
                r.cancel_check(ticket);
                assert!(!r.scheduled_key_with_check(1.0, 500, ticket)());
                wait_for("cancel restored", 1.0, || sim.lock().unwrap().dial == 14_074_000);
            } else {
                std::thread::sleep(Duration::from_millis(20));
                assert!(r.scheduled_key_with_check(1.0, 500, ticket)());
                assert!(sim.lock().unwrap().tx);
                r.disconnect_with_completion().recv_timeout(Duration::from_secs(2)).unwrap();
                assert!(!sim.lock().unwrap().tx);
                assert_eq!(sim.lock().unwrap().dial, 14_074_000);
            }
        }
        let w = rig.written();
        assert_eq!(w.iter().filter(|c| *c == b"TX1;").count(), 1);
        assert!(!w.iter().any(|c| c.starts_with(b"AC")));
    }

    #[test]
    fn exact_frame_requires_current_readback_and_rejects_a_late_key() {
        let dial = 14_084_000;
        for (refuse_move, late) in [(true, false), (false, true), (false, false)] {
            let sim = Arc::new(Mutex::new(Sim { dial, data: true, tx: false, ..Sim::default() }));
            let rig = fx4cr(sim.clone(), refuse_move);
            let r = radio();
            r.connect_link_as(RigKind::Fx4cr, "COM7", 115_200, rig.link());
            connected(&r, &sim);
            let ticket = r.plan_exact_key(dial, 500, Duration::from_millis(150));
            assert!(ticket.is_some());
            if refuse_move {
                wait_for("split disabled after readback", 1.0, || !r.split_ready());
            } else {
                wait_for("split readback", 1.0, || sim.lock().unwrap().dial == dial + 500);
                std::thread::sleep(Duration::from_millis(20));
            }
            let latest = qso_common::now() + if late { -0.01 } else { 0.1 };
            assert_eq!(r.scheduled_exact_key(1.0, 500, ticket, dial, latest)(), !refuse_move && !late);
            assert_eq!(sim.lock().unwrap().tx, !refuse_move && !late);
            r.disconnect_with_completion().recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(!sim.lock().unwrap().tx);
            assert_eq!(sim.lock().unwrap().dial, dial);
            assert_eq!(rig.written().iter().filter(|c| *c == b"TX1;").count(), usize::from(!refuse_move && !late));
        }
    }

    #[test]
    fn fx4cr_receive_only_cancels_pending_dial_checks() {
        let dial = 14_074_000;
        let sim = Arc::new(Mutex::new(Sim { dial, data: true, tx: false, ..Sim::default() }));
        let rig = fx4cr(sim.clone(), false);
        let r = radio();
        r.connect_link_as(RigKind::Fx4cr, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        let pending = r.plan_key(dial, 500, Duration::from_millis(400));
        assert!(pending.is_some());
        let key = r.scheduled_key_with_check(1.0, 500, pending);
        assert!(r.begin_receive_only());
        assert!(r.plan_key(dial, 500, Duration::ZERO).is_none());
        // The pending check would normally move the dial 150 ms before key-up.
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(sim.lock().unwrap().dial, dial);
        r.end_receive_only();
        assert!(!key());
        assert!(!r.scheduled_key_with_check(1.0, 500, pending)());
        assert!(!rig.written().iter().any(|c| c == b"TX1;" || c == b"FA00014074500;"));
        assert!(!r.transmitting());
    }

    #[test]
    fn fx4cr_refused_split_and_stale_tickets_cannot_key() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, data: true, tx: false, ..Sim::default() }));
        let rig = fx4cr(sim.clone(), true);
        let r = radio();
        r.connect_link("COM7", 115_200, rig.link());
        connected(&r, &sim);
        let stale = r.plan_key(14_074_000, 0, Duration::from_secs(1));
        r.key_line(false, 0.0, 0);
        let ticket = r.plan_key(14_074_000, 500, Duration::from_millis(150));
        wait_for("split disabled", 1.0, || !r.split_ready());
        assert!(!r.scheduled_key_with_check(1.0, 500, ticket)());
        assert!(!r.scheduled_key_with_check(1.0, 0, stale)());
        assert!(!rig.written().iter().any(|c| c == b"TX1;"));
        assert!(!r.transmitting());
    }

    #[test]
    fn fx4cr_rejects_a_failed_band_change_and_pending_work_on_shutdown() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, data: true, tx: false, ..Sim::default() }));
        let rig = fx4cr(sim.clone(), true);
        let r = radio();
        r.connect_link_as(RigKind::Kenwood, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        assert!(r.is_fx4cr());
        let (send, recv) = std::sync::mpsc::channel();
        r.set_on_split_problem(Some(Arc::new(move |_| { let _ = send.send(()); })));
        r.set_dial(7_074_000);
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        // A later poll of the old dial must not turn a failed move into permission to key.
        let ticket = r.plan_key(14_074_000, 0, Duration::from_millis(150));
        std::thread::sleep(Duration::from_millis(150));
        assert!(!r.scheduled_key_with_check(1.0, 0, ticket)());
        r.set_dial(14_074_000);
        let pending = r.plan_key(14_074_000, 0, Duration::from_secs(1));
        let key = r.scheduled_key_with_check(1.0, 0, pending);
        r.disconnect_with_completion().recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!key());
        drop(r);
        assert!(!rig.written().iter().any(|c| c == b"TX1;"));
    }

    /// rigctld (stateful), answering with extended responses.
    fn rigctld(sim: Arc<Mutex<Sim>>) -> ByteRadio {
        ByteRadio::new(move |cmd| {
            let mut s = sim.lock().unwrap();
            let c = String::from_utf8_lossy(cmd).trim_end().trim_start_matches("+\\").to_string();
            let mut parts = c.split(' ');
            let name = parts.next().unwrap_or("").to_string();
            let arg = parts.next().unwrap_or("").to_string();
            let (body, code) = match name.as_str() {
                "get_freq" => (format!("Frequency: {}\n", s.dial), 0),
                "set_freq" => {
                    s.dial = arg.parse().unwrap();
                    (String::new(), 0)
                }
                "set_ptt" => {
                    s.tx = arg == "1";
                    (String::new(), 0)
                }
                "get_ptt" => (format!("PTT: {}\n", s.tx as u8), 0),
                "set_mode" => {
                    s.data = arg == "PKTUSB";
                    (String::new(), 0)
                }
                _ => (String::new(), -11),
            };
            format!("{name}: {arg}\n{body}RPRT {code}\n").into_bytes()
        })
    }

    #[test]
    fn hamlib_end_to_end() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let rig = rigctld(sim.clone());
        let r = radio();
        r.connect_link_as(RigKind::Rigctld, "rigctld", 0, rig.link());
        connected(&r, &sim);
        r.set_dial(14_080_000);
        wait_for("moved", 3.0, || r.dial_hz() == 14_080_000);
        assert!(sim.lock().unwrap().data);
        r.key_line(true, 16.0, -500);
        assert!(sim.lock().unwrap().tx);
        assert_eq!(sim.lock().unwrap().dial, 14_079_500);
        r.key_line(false, 0.0, 0);
        assert!(!sim.lock().unwrap().tx);
        wait_for("dial back", 3.0, || sim.lock().unwrap().dial == 14_080_000);
    }

    #[test]
    fn vox_never_sends_ptt() {
        let sim = Arc::new(Mutex::new(Sim { dial: 14_074_000, ..Sim::default() }));
        let rig = ts590(sim.clone());
        let r = radio();
        r.set_ptt_method(PttMethod::Vox, None);
        r.connect_link_as(RigKind::Kenwood, "COM7", 115_200, rig.link());
        connected(&r, &sim);
        r.key_line(true, 16.0, 500);
        assert!(r.transmitting());
        assert!(!sim.lock().unwrap().tx);
        assert_eq!(sim.lock().unwrap().dial, 14_074_500, "split still moves the dial");
        r.key_line(false, 0.0, 0);
        wait_for("dial back", 3.0, || sim.lock().unwrap().dial == 14_074_000);
        let w: Vec<String> = rig.written().iter().map(|c| String::from_utf8_lossy(c).into_owned()).collect();
        assert!(!w.iter().any(|c| c == "TX1;" || c == "TX;" || c == "RX;"), "{w:?}");
    }

    #[test]
    fn nothing_answers() {
        let rig = ByteRadio::new(|_| Vec::new());
        let r = radio();
        r.connect_link_as(RigKind::Icom, "/dev/cu.usbserial-X", 19_200, rig.link());
        wait_for("failed", 5.0, || matches!(r.state(), State::Failed(_)));
    }
}

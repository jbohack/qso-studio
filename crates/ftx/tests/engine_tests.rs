//! Simulation tests for QSOEngine.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use qso_ftx::{Decode, EngineContext, Event, FtxMode, OpMode, QSOEngine, QSORecord, TxKind};

#[test]
fn adaptive_keeps_the_saved_strategy_id() {
    assert_eq!(OpMode::from_id("auto"), Some(OpMode::Auto));
    assert_eq!(OpMode::Auto.id(), "auto");
    assert_eq!(OpMode::Auto.label(), "Adaptive");
}

fn d(slot: i64, msg: &str) -> Decode {
    ds(slot, msg, -10)
}
fn ds(slot: i64, msg: &str, snr: i32) -> Decode {
    Decode::new(slot, FtxMode::Ft8, snr, 0.1, 1200, msg, 7_074_000)
}
fn ctx() -> EngineContext {
    EngineContext::new("40m", 7_074_000, FtxMode::Ft8, 1500)
}
fn engine(m: OpMode) -> QSOEngine {
    let mut e = QSOEngine::new(qso_common::now());
    e.settings.my_call = "KD0TST".into();
    e.settings.my_grid = "DM79lv".into();
    e.settings.mode = m;
    e.settings.watchdog_minutes = 0;
    e.start(qso_common::now(), false);
    e
}
fn bare() -> QSOEngine {
    let mut e = QSOEngine::new(qso_common::now());
    e.settings.my_call = "KD0TST".into();
    e.settings.my_grid = "DM79lv".into();
    e
}
const T0: f64 = 1_800_000_000.0;
fn at(slot: i64) -> f64 {
    T0 + slot as f64 * 15.0
}
fn msg(e: &QSOEngine) -> Option<String> {
    e.plan().map(|p| p.message.clone())
}
fn logged(ev: &[Event]) -> Vec<QSORecord> {
    ev.iter()
        .filter_map(|x| {
            if let Event::Logged(r) = x {
                Some(r.clone())
            } else {
                None
            }
        })
        .collect()
}
fn gave_up(ev: &[Event], call: &str) -> bool {
    ev.contains(&Event::GaveUp(call.into()))
}

// 1. Hunt: full QSO answering a CQ.
#[test]
fn t01_hunt_full_qso() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(
        100,
        &[ds(100, "CQ K1ABC FN42", -12), ds(100, "CQ W9XYZ EN52", -3)],
        true,
        &c,
        at(100),
    );
    assert!(
        msg(&e).as_deref() == Some("W9XYZ KD0TST DM79") && e.plan().unwrap().slot == 101,
        "hunt picks the stronger CQ: {:?}",
        e.plan()
    );
    e.process(101, &[], false, &c, at(101));
    assert!(e.plan().is_none(), "listen while they transmit");
    e.process(102, &[ds(102, "KD0TST W9XYZ -08", -4)], true, &c, at(102));
    assert_eq!(
        msg(&e).as_deref(),
        Some("W9XYZ KD0TST R-04"),
        "roger report"
    );
    e.process(103, &[], false, &c, at(103));
    let ev = e.process(104, &[d(104, "KD0TST W9XYZ RR73")], true, &c, at(104));
    assert_eq!(msg(&e).as_deref(), Some("W9XYZ KD0TST 73"), "73");
    let l = logged(&ev);
    assert!(
        l.len() == 1
            && l[0].call == "W9XYZ"
            && l[0].sent == "-04"
            && l[0].rcvd == "-08"
            && l[0].grid == "EN52",
        "logged: {l:?}"
    );
    e.process(105, &[], false, &c, at(105));
    e.process(106, &[d(106, "CQ K1ABC FN42")], true, &c, at(106));
    assert!(
        e.target().map(|t| t.call.as_str()) == Some("K1ABC")
            && msg(&e).as_deref() == Some("K1ABC KD0TST DM79"),
        "next CQ after 73: {:?}",
        e.plan()
    );
}

// 2. Run: CQ, caller, report, RR73.
#[test]
fn t02_run() {
    let c = ctx();
    let mut e = engine(OpMode::Run);
    e.process(99, &[], true, &c, at(99));
    assert!(
        msg(&e).as_deref() == Some("CQ KD0TST DM79") && e.plan().unwrap().slot == 100,
        "CQ on even: {:?}",
        e.plan()
    );
    e.process(100, &[], false, &c, at(100));
    assert!(e.plan().is_none(), "odd slot: listen");
    e.process(
        101,
        &[
            ds(101, "KD0TST W1AW FN31", -7),
            ds(101, "KD0TST JA1XX PM95", -15),
        ],
        true,
        &c,
        at(101),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("W1AW KD0TST -07"),
        "report to best caller"
    );
    e.process(102, &[], false, &c, at(102));
    let ev = e.process(
        103,
        &[
            d(103, "KD0TST W1AW R-11"),
            ds(103, "KD0TST JA1XX PM95", -14),
        ],
        true,
        &c,
        at(103),
    );
    assert_eq!(msg(&e).as_deref(), Some("W1AW KD0TST RR73"), "RR73");
    assert!(
        logged(&ev)
            .iter()
            .any(|r| r.call == "W1AW" && r.rcvd == "-11" && r.sent == "-07"),
        "logged on RR73"
    );
    e.process(104, &[], false, &c, at(104));
    let ev = e.process(
        105,
        &[
            d(105, "KD0TST W1AW R-11"),
            ds(105, "KD0TST JA1XX PM95", -14),
        ],
        true,
        &c,
        at(105),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("W1AW KD0TST RR73"),
        "repeat RR73 when they repeat R-report"
    );
    assert!(logged(&ev).is_empty(), "no double log");
    e.process(106, &[], false, &c, at(106));
    e.process(
        107,
        &[d(107, "KD0TST W1AW 73"), ds(107, "KD0TST JA1XX PM95", -14)],
        true,
        &c,
        at(107),
    );
    assert_eq!(msg(&e).as_deref(), Some("JA1XX KD0TST -14"), "next caller");
}

// 3. Hunt: no reply, gives up after 2 calls (the default), then skips that station.
#[test]
fn t03_gives_up() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    let mut s = 200;
    e.process(s, &[d(s, "CQ K1ABC FN42")], true, &c, at(s));
    let mut calls = if e.plan().is_some() { 1 } else { 0 };
    for _ in 0..6 {
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
        let ev = e.process(s, &[d(s, "CQ K1ABC FN42")], true, &c, at(s));
        if msg(&e).as_deref() == Some("K1ABC KD0TST DM79") {
            calls += 1;
        }
        if gave_up(&ev, "K1ABC") {
            break;
        }
    }
    assert_eq!(calls, 2, "2 calls");
    assert!(
        e.target().is_none() && e.plan().is_none(),
        "skipped after giving up"
    );
}

// 4. Hunt: busy station. A station heard working someone else is left at once for another one
// (also while they sign off); if they answer us later anyway, that answer is taken. A station
// picked by hand is kept.
#[test]
fn t04_busy_station() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(300, &[d(300, "CQ K1ABC FN42")], true, &c, at(300));
    e.process(301, &[], false, &c, at(301));
    let ev = e.process(
        302,
        &[d(302, "N0XX K1ABC -05"), d(302, "CQ W2ZZ FN20")],
        true,
        &c,
        at(302),
    );
    assert!(
        gave_up(&ev, "K1ABC") && msg(&e).as_deref() == Some("W2ZZ KD0TST DM79"),
        "busy → move on at once: {:?}",
        e.plan()
    );
    e.process(303, &[], false, &c, at(303));
    e.process(304, &[d(304, "KD0TST K1ABC -11")], true, &c, at(304));
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST R-10"),
        "late answer from the busy station is taken"
    );

    let mut e2 = engine(OpMode::Hunt);
    e2.process(400, &[d(400, "CQ K1ABC FN42")], true, &c, at(400));
    e2.process(401, &[], false, &c, at(401));
    let ev2 = e2.process(
        402,
        &[d(402, "N0XX K1ABC RR73"), d(402, "CQ W2ZZ FN20")],
        true,
        &c,
        at(402),
    );
    assert!(
        gave_up(&ev2, "K1ABC") && msg(&e2).as_deref() == Some("W2ZZ KD0TST DM79"),
        "signing off with someone else → move on: {:?}",
        e2.plan()
    );
    // Not called again for 2 minutes even if they CQ.
    e2.process(403, &[], false, &c, at(403));
    e2.process(404, &[d(404, "CQ K1ABC FN42")], true, &c, at(404));
    assert_ne!(
        msg(&e2).as_deref(),
        Some("K1ABC KD0TST DM79"),
        "skipped for a while"
    );

    let mut e3 = engine(OpMode::Hunt);
    e3.call_manually(&d(500, "CQ K1ABC FN42"), &c, qso_common::now(), None);
    e3.process(501, &[], false, &c, at(501));
    let ev3 = e3.process(
        502,
        &[d(502, "N0XX K1ABC -05"), d(502, "CQ W2ZZ FN20")],
        true,
        &c,
        at(502),
    );
    assert!(
        !gave_up(&ev3, "K1ABC") && msg(&e3).as_deref() == Some("K1ABC KD0TST DM79"),
        "picked by hand → keep calling: {:?}",
        e3.plan()
    );
}

// 4b. A new country working someone else (a pileup) is kept: calling continues while they're
// busy, those periods aren't counted as tries, up to 8 busy periods.
#[test]
fn t04b_pileup() {
    let mut dxctx = ctx();
    dxctx.tier = Arc::new(|call, _| {
        if call == "VP2V/WE9G" || call == "FS4PZ" {
            3
        } else {
            0
        }
    });
    let mut e = engine(OpMode::Hunt);
    let mut s = 600;
    e.process(s, &[d(s, "CQ FS4PZ FK88")], true, &dxctx, at(s));
    assert_eq!(
        msg(&e).as_deref(),
        Some("FS4PZ KD0TST DM79"),
        "calls the new country"
    );
    let (mut gave, mut busy_periods) = (false, 0);
    for _ in 0..12 {
        s += 1;
        e.process(s, &[], false, &dxctx, at(s));
        s += 1;
        let ev = e.process(
            s,
            &[d(s, "N0XX FS4PZ -05"), d(s, "CQ W2ZZ FN20")],
            true,
            &dxctx,
            at(s),
        );
        busy_periods += 1;
        if gave_up(&ev, "FS4PZ") {
            gave = true;
            break;
        }
        assert_eq!(
            msg(&e).as_deref(),
            Some("FS4PZ KD0TST DM79"),
            "still calling the busy new country (period {busy_periods})"
        );
    }
    assert!(
        gave && busy_periods == 9 && msg(&e).as_deref() == Some("W2ZZ KD0TST DM79"),
        "new country busy too long → move on after 8, got {busy_periods}, plan {:?}",
        e.plan()
    );
}

// 5. Auto: quiet band → CQ cycles; a new country interrupts.
#[test]
fn t05_auto() {
    let mut e = engine(OpMode::Auto);
    let mut c2 = ctx();
    c2.tier = Arc::new(|call, _| if call == "VP8ABC" { 3 } else { 0 });
    let mut cq = 0;
    let mut planned: Vec<i64> = vec![];
    for s in 400..420 {
        let heard = e.plan().is_none();
        e.process(s, &[], heard, &c2, at(s));
        if e.plan().map(|p| p.kind) == Some(TxKind::Cq) {
            cq += 1;
            planned.push(e.plan().unwrap().slot);
        }
    }
    assert_eq!(cq, 6);
    assert_eq!(
        planned,
        vec![404, 406, 408, 414, 416, 418],
        "3 CQs, a hunting gap, 3 more"
    );
    let mut e2 = engine(OpMode::Auto);
    for s in 500..505 {
        e2.process(s, &[], true, &c2, at(s));
    }
    e2.process(505, &[d(505, "CQ W3AA FN10")], true, &c2, at(505));
    assert_ne!(
        msg(&e2).as_deref(),
        Some("W3AA KD0TST DM79"),
        "ordinary CQ doesn't interrupt CQ cycles"
    );
    e2.process(506, &[], true, &c2, at(506));
    e2.process(507, &[d(507, "CQ VP8ABC GD18")], true, &c2, at(507));
    assert_eq!(
        msg(&e2).as_deref(),
        Some("VP8ABC KD0TST DM79"),
        "new country interrupts"
    );
}

// 6. Skip worked, directed CQs, contests.
#[test]
fn t06_skip_worked_directed_contest() {
    let mut e = engine(OpMode::Hunt);
    let mut c2 = ctx();
    c2.worked_on_band = Arc::new(|c| c == "K1ABC");
    c2.directed_for_me = Arc::new(|w, _| w == "NA");
    e.process(
        600,
        &[
            ds(600, "CQ K1ABC FN42", 5),
            ds(600, "CQ TEST W4ZZ EM70", 4),
            ds(600, "CQ EU DL1AA JO50", 3),
            ds(600, "CQ NA W5BB EM12", -20),
        ],
        true,
        &c2,
        at(600),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("W5BB KD0TST DM79"),
        "only the CQ NA"
    );
}

// 7. Fox/hound style multi-answer, and message parsing.
#[test]
fn t07_parsing() {
    let p = QSOEngine::directed("CT2GQA RR73; KD0TST <CU8MD> -02");
    assert!(
        p.len() == 2 && p[1].to == "KD0TST" && p[1].from == "CU8MD" && p[1].report() == Some(-2),
        "multi-answer parse: {p:?}"
    );
    let q = QSOEngine::directed("KD0TST K1ABC R FN42");
    assert_eq!(
        q.first().and_then(|m| m.grid()).as_deref(),
        Some("FN42"),
        "roger + grid"
    );
    assert!(
        QSOEngine::directed("CQ K1ABC FN42").is_empty(),
        "CQ isn't directed"
    );
}

// 8. Watchdog.
#[test]
fn t08_watchdog() {
    let c = ctx();
    let mut e = engine(OpMode::Run);
    e.settings.watchdog_minutes = 5;
    e.start(at(700), false);
    let mut ev = vec![];
    for s in 700..730 {
        ev.extend(e.process(s, &[], s & 1 == 1, &c, at(s)));
    }
    assert!(
        ev.contains(&Event::Watchdog) && !e.running(),
        "watchdog stops"
    );
}

// 9. A new country preempts a call that hasn't been answered yet.
#[test]
fn t09_new_country_preempts() {
    let mut e = engine(OpMode::Hunt);
    let mut c2 = ctx();
    c2.tier = Arc::new(|call, _| if call == "HA7TM" { 3 } else { 0 });
    e.process(800, &[d(800, "CQ W5RBD EL16")], true, &c2, at(800));
    e.process(801, &[], false, &c2, at(801));
    let ev = e.process(
        802,
        &[d(802, "CQ W5RBD EL16"), ds(802, "CQ HA7TM JN97", -18)],
        true,
        &c2,
        at(802),
    );
    assert!(
        gave_up(&ev, "W5RBD") && msg(&e).as_deref() == Some("HA7TM KD0TST DM79"),
        "preempted: {:?}",
        e.plan()
    );
    // ...nor for a CQ the hunt itself would never answer: an AP CQ from a call not heard
    // unaided, or a station the operator skipped.
    let mut ghost = ds(1002, "CQ HA7TM JN97", -18);
    ghost.ap = 1;
    let mut e3 = engine(OpMode::Hunt);
    e3.process(1000, &[d(1000, "CQ W5RBD EL16")], true, &c2, at(1000));
    e3.process(1001, &[], false, &c2, at(1001));
    let ev = e3.process(1002, &[d(1002, "CQ W5RBD EL16"), ghost], true, &c2, at(1002));
    assert!(
        !gave_up(&ev, "W5RBD") && msg(&e3).as_deref() == Some("W5RBD KD0TST DM79"),
        "AP ghost preempted: {:?}",
        e3.plan()
    );
    let mut e4 = engine(OpMode::Hunt);
    e4.process(1100, &[d(1100, "CQ HA7TM JN97")], true, &c2, at(1100));
    assert_eq!(e4.skip(at(1100)), Some(Event::GaveUp("HA7TM".into())));
    e4.process(1101, &[], true, &c2, at(1101));
    e4.process(1102, &[d(1102, "CQ W5RBD EL16")], true, &c2, at(1102));
    e4.process(1103, &[], false, &c2, at(1103));
    let ev = e4.process(1104, &[d(1104, "CQ W5RBD EL16"), ds(1104, "CQ HA7TM JN97", -18)], true, &c2, at(1104));
    assert!(
        !gave_up(&ev, "W5RBD") && msg(&e4).as_deref() == Some("W5RBD KD0TST DM79"),
        "skipped station preempted: {:?}",
        e4.plan()
    );
    // ...but not once the QSO is under way.
    let mut e2 = engine(OpMode::Hunt);
    e2.process(900, &[d(900, "CQ W5RBD EL16")], true, &c2, at(900));
    e2.process(901, &[], false, &c2, at(901));
    e2.process(
        902,
        &[d(902, "KD0TST W5RBD -10"), d(902, "CQ HA7TM JN97")],
        true,
        &c2,
        at(902),
    );
    assert_eq!(
        msg(&e2).as_deref(),
        Some("W5RBD KD0TST R-10"),
        "QSO in progress continues"
    );
}

#[test]
fn weak_received_report_survives_logging() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(100, &[d(100, "CQ K1ABC FN42")], true, &c, at(100));
    e.process(101, &[], false, &c, at(101));
    e.process(102, &[d(102, "KD0TST K1ABC -42")], true, &c, at(102));
    assert_eq!(msg(&e).as_deref(), Some("K1ABC KD0TST R-10"));
    e.process(103, &[], false, &c, at(103));
    let ev = e.process(104, &[d(104, "KD0TST K1ABC RR73")], true, &c, at(104));
    assert_eq!(logged(&ev)[0].rcvd, "-42");
}

#[test]
fn own_cq_does_not_preempt_a_call() {
    let mut c = ctx();
    c.tier = Arc::new(|call, _| if call == "KD0TST" { 3 } else { 0 });
    let mut e = engine(OpMode::Hunt);
    e.process(800, &[d(800, "CQ K1ABC FN42")], true, &c, at(800));
    assert_eq!(msg(&e).as_deref(), Some("K1ABC KD0TST DM79"));
    e.process(801, &[], false, &c, at(801));

    let ev = e.process(
        802,
        &[d(802, "CQ K1ABC FN42"), d(802, "CQ KD0TST DM79")],
        true,
        &c,
        at(802),
    );

    assert!(!gave_up(&ev, "K1ABC"));
    assert_eq!(msg(&e).as_deref(), Some("K1ABC KD0TST DM79"));
}

// 10. No repeat QSOs the same day: in Run, a station already worked today that calls again isn't
// answered, but one finishing its QSO still gets RR73.
#[test]
fn t10_no_repeat_qsos() {
    let mut c3 = ctx();
    c3.worked_on_band = Arc::new(|c| c == "W1AW");
    let mut e = engine(OpMode::Run);
    e.process(999, &[], true, &c3, at(999));
    e.process(1000, &[], false, &c3, at(1000));
    let ev = e.process(
        1001,
        &[
            ds(1001, "KD0TST W1AW FN31", -2),
            ds(1001, "KD0TST JA1XX PM95", -15),
        ],
        true,
        &c3,
        at(1001),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("JA1XX KD0TST -15"),
        "worked-today caller skipped"
    );
    assert!(
        ev.iter()
            .any(|x| matches!(x, Event::Info(t) if t.contains("W1AW"))),
        "dupe noted"
    );
    // Worked today only through this QSO: their repeated R-report still gets RR73.
    let mut e2 = engine(OpMode::Run);
    let worked = Arc::new(Mutex::new(HashSet::<String>::new()));
    let mut c4 = ctx();
    let w = worked.clone();
    c4.worked_on_band = Arc::new(move |c| w.lock().unwrap().contains(c));
    e2.process(1099, &[], true, &c4, at(1099));
    e2.process(1100, &[], false, &c4, at(1100));
    e2.process(1101, &[d(1101, "KD0TST W1AW FN31")], true, &c4, at(1101));
    e2.process(1102, &[], false, &c4, at(1102));
    e2.process(1103, &[d(1103, "KD0TST W1AW R-11")], true, &c4, at(1103));
    worked.lock().unwrap().insert("W1AW".into());
    e2.process(1104, &[], false, &c4, at(1104));
    e2.process(1105, &[d(1105, "KD0TST W1AW R-11")], true, &c4, at(1105));
    assert_eq!(
        msg(&e2).as_deref(),
        Some("W1AW KD0TST RR73"),
        "finishing QSO still answered"
    );
}

// 11. Mid-QSO patience: once they've sent a report, our R-report is repeated twice as long as calls.
#[test]
fn t11_mid_qso_patience() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    let mut s = 1200;
    e.process(s, &[d(s, "CQ K1ABC FN42")], true, &c, at(s));
    s += 1;
    e.process(s, &[], false, &c, at(s));
    s += 1;
    e.process(s, &[d(s, "KD0TST K1ABC -12")], true, &c, at(s));
    let mut sent = if msg(&e).as_deref() == Some("K1ABC KD0TST R-10") {
        1
    } else {
        0
    };
    let mut gave = false;
    for _ in 0..12 {
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
        let ev = e.process(s, &[], true, &c, at(s));
        if msg(&e).as_deref() == Some("K1ABC KD0TST R-10") {
            sent += 1;
        }
        if gave_up(&ev, "K1ABC") {
            gave = true;
            break;
        }
    }
    assert!(
        sent == 4 && gave,
        "R-report sent 4 times (twice the 2 calls) before giving up, got {sent} (gave up: {gave})"
    );
}

// 12. A station we gave up on that then answers us is answered (the give-up only stops us calling).
#[test]
fn t12_answer_after_give_up() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    let mut s = 1000;
    e.process(s, &[d(s, "CQ K1ABC FN42")], true, &c, at(s));
    for _ in 0..6 {
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
        let ev = e.process(s, &[d(s, "CQ K1ABC FN42")], true, &c, at(s));
        if gave_up(&ev, "K1ABC") {
            break;
        }
    }
    assert!(e.target().is_none(), "gave up");
    s += 1;
    e.process(s, &[], false, &c, at(s));
    s += 1;
    e.process(s, &[d(s, "KD0TST K1ABC -11")], true, &c, at(s));
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST R-10"),
        "their late answer is answered"
    );
    // A station the operator skipped is ignored, replies included.
    e.skip(at(s));
    s += 1;
    e.process(s, &[], false, &c, at(s));
    s += 1;
    e.process(s, &[d(s, "KD0TST K1ABC -11")], true, &c, at(s));
    assert!(
        e.target().is_none(),
        "operator's skip is respected: {:?}",
        e.target()
    );
}

// 13. Run: they repeat their R-report after we went quiet (missed our RR73): RR73 again, not CQ.
#[test]
fn t13_rr73_again() {
    let c = ctx();
    let mut e = engine(OpMode::Run);
    e.process(1099, &[], true, &c, at(1099));
    e.process(1100, &[], false, &c, at(1100));
    e.process(
        1101,
        &[ds(1101, "KD0TST W1AW FN31", -7)],
        true,
        &c,
        at(1101),
    );
    e.process(1102, &[], false, &c, at(1102));
    e.process(1103, &[d(1103, "KD0TST W1AW R-11")], true, &c, at(1103));
    assert_eq!(msg(&e).as_deref(), Some("W1AW KD0TST RR73"), "RR73");
    e.process(1104, &[], false, &c, at(1104));
    e.process(1105, &[], true, &c, at(1105)); // silence: done
    e.process(1106, &[], false, &c, at(1106));
    let ev = e.process(1107, &[d(1107, "KD0TST W1AW R-11")], true, &c, at(1107));
    assert_eq!(
        msg(&e).as_deref(),
        Some("W1AW KD0TST RR73"),
        "RR73 again for a late repeat"
    );
    assert!(logged(&ev).is_empty(), "not logged twice");
}

// 14. A double-click while stopped is one QSO: after it, the engine stops (as WSJT-X).
#[test]
fn t14_one_shot() {
    let c = ctx();
    let mut e = bare();
    e.settings.mode = OpMode::Hunt;
    e.settings.watchdog_minutes = 0;
    let ev0 = e.call_manually(&d(1200, "CQ W9XYZ EN52"), &c, at(1200), None);
    assert!(
        ev0.contains(&Event::Started("W9XYZ".into())) && e.running() && e.is_one_shot(),
        "manual start"
    );
    e.process(1201, &[], false, &c, at(1201));
    e.process(
        1202,
        &[d(1202, "KD0TST W9XYZ -08"), ds(1202, "CQ JA1XX PM95", 5)],
        true,
        &c,
        at(1202),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("W9XYZ KD0TST R-10"),
        "R-report (a new country doesn't take over a manual QSO)"
    );
    e.process(1203, &[], false, &c, at(1203));
    e.process(
        1204,
        &[d(1204, "KD0TST W9XYZ RR73"), ds(1204, "CQ JA1XX PM95", 5)],
        true,
        &c,
        at(1204),
    );
    assert_eq!(msg(&e).as_deref(), Some("W9XYZ KD0TST 73"), "73");
    e.process(1205, &[], false, &c, at(1205));
    e.process(1206, &[ds(1206, "CQ JA1XX PM95", 5)], true, &c, at(1206));
    assert!(
        !e.running() && e.plan().is_none(),
        "stopped after the manual QSO, not calling JA1XX: {:?}",
        e.plan()
    );
    // Nothing to answer: no start.
    let mut e2 = bare();
    assert!(
        e2.call_manually(&d(1300, "KD0TST K1ABC 73"), &c, at(1300), None)
            .is_empty()
            && !e2.running(),
        "73 alone: nothing to send"
    );
    assert!(
        e2.call_manually(&d(1300, "W1AW KD0TST -05"), &c, at(1300), None)
            .is_empty()
            && !e2.running(),
        "never call ourselves"
    );
}

// 15. Double-clicking their R-report or RR73 finishes the QSO, as WSJT-X does.
#[test]
fn t15_double_click_finishes() {
    let c = ctx();
    let mut e = bare();
    let ev = e.call_manually(&d(1400, "KD0TST K1ABC R-09"), &c, at(1400), None);
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST RR73"),
        "R-report -> RR73"
    );
    assert!(
        logged(&ev)
            .iter()
            .any(|r| r.call == "K1ABC" && r.rcvd == "-09"),
        "logged: {ev:?}"
    );
    let mut e2 = bare();
    e2.call_manually(&d(1400, "KD0TST K1ABC RR73"), &c, at(1400), None);
    assert_eq!(msg(&e2).as_deref(), Some("K1ABC KD0TST 73"), "RR73 -> 73");
}

// 16. No 73 ping-pong: their 73 after ours ends it.
#[test]
fn t16_no_73_ping_pong() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(1500, &[d(1500, "CQ W9XYZ EN52")], true, &c, at(1500));
    e.process(1501, &[], false, &c, at(1501));
    e.process(1502, &[d(1502, "KD0TST W9XYZ -08")], true, &c, at(1502));
    e.process(1503, &[], false, &c, at(1503));
    e.process(1504, &[d(1504, "KD0TST W9XYZ RR73")], true, &c, at(1504));
    assert_eq!(msg(&e).as_deref(), Some("W9XYZ KD0TST 73"), "73");
    e.process(1505, &[], false, &c, at(1505));
    e.process(1506, &[d(1506, "KD0TST W9XYZ 73")], true, &c, at(1506));
    assert_ne!(msg(&e).as_deref(), Some("W9XYZ KD0TST 73"), "no second 73");
}

// 17. The watchdog counts time transmitting, not time listening.
#[test]
fn t17_watchdog_listening() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.settings.watchdog_minutes = 5;
    e.start(at(1600), false);
    let mut ev = vec![];
    for s in 1600..1650 {
        ev.extend(e.process(s, &[], s & 1 == 1, &c, at(s)));
    }
    assert!(
        !ev.contains(&Event::Watchdog) && e.running(),
        "listening only: no watchdog"
    );
}

// 18. Mid-QSO, a partner who went on to work someone else is let go after two periods.
#[test]
fn t18_partner_works_someone_else() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(1700, &[d(1700, "CQ W9XYZ EN52")], true, &c, at(1700));
    e.process(1701, &[], false, &c, at(1701));
    e.process(1702, &[d(1702, "KD0TST W9XYZ -08")], true, &c, at(1702));
    assert_eq!(msg(&e).as_deref(), Some("W9XYZ KD0TST R-10"), "R-report");
    let mut gave = false;
    for s in (1704..=1710).step_by(2) {
        e.process(s - 1, &[], false, &c, at(s - 1));
        let ev = e.process(s, &[d(s, "N0XX W9XYZ -05")], true, &c, at(s));
        if gave_up(&ev, "W9XYZ") {
            gave = true;
            assert_eq!(s, 1706, "after two periods");
            break;
        }
    }
    assert!(gave && e.target().is_none(), "let go");
}

// 20. Manual › Call CQ (a one-shot CQ): CQ until someone answers, work them, then stop.
#[test]
fn t20_one_shot_cq() {
    let c = ctx();
    let mut e = bare();
    e.settings.mode = OpMode::Run;
    e.settings.watchdog_minutes = 0;
    e.start(qso_common::now(), true);
    let mut s = 2001;
    let mut cqs = 0;
    for _ in 0..3 {
        // nobody answers: keeps calling CQ
        e.process(s, &[], true, &c, at(s));
        if e.plan().map(|p| p.kind) == Some(TxKind::Cq) {
            cqs += 1;
        }
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
    }
    assert!(
        cqs == 3 && e.running(),
        "one-shot CQ keeps calling until answered: {cqs} CQs, running {}",
        e.running()
    );
    e.process(s, &[d(s, "KD0TST K1ABC FN42")], true, &c, at(s));
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST -10"),
        "report to the caller"
    );
    s += 1;
    e.process(s, &[], false, &c, at(s));
    s += 1;
    let ev = e.process(s, &[d(s, "KD0TST K1ABC R-12")], true, &c, at(s));
    let was_logged = !logged(&ev).is_empty();
    assert!(
        was_logged && msg(&e).as_deref() == Some("K1ABC KD0TST RR73"),
        "RR73 and logged: {:?}",
        e.plan()
    );
    for _ in 0..2 {
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
        e.process(s, &[], true, &c, at(s));
    }
    assert!(
        !e.running() && e.plan().is_none(),
        "stopped after the one QSO (no more CQs): running {}, plan {:?}",
        e.running(),
        e.plan()
    );
}

// 21. Switching from automatic to manual: the QSO in progress is finished, then it stops; with
// none in progress it stops at once.
#[test]
fn t21_finish_then_stop() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(2100, &[d(2100, "CQ K1ABC FN42")], true, &c, at(2100));
    e.finish_then_stop("Stopped");
    assert!(
        e.running() && e.target().map(|t| t.call.as_str()) == Some("K1ABC"),
        "QSO in progress kept"
    );
    e.process(2101, &[], false, &c, at(2101));
    e.process(2102, &[d(2102, "KD0TST K1ABC -11")], true, &c, at(2102));
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST R-10"),
        "QSO continues"
    );
    e.process(2103, &[], false, &c, at(2103));
    e.process(
        2104,
        &[d(2104, "KD0TST K1ABC RR73"), d(2104, "CQ W2ZZ FN20")],
        true,
        &c,
        at(2104),
    );
    let mut s = 2104;
    for _ in 0..2 {
        s += 1;
        e.process(s, &[], false, &c, at(s));
        s += 1;
        e.process(s, &[d(s, "CQ W2ZZ FN20")], true, &c, at(s));
    }
    assert!(
        !e.running() && msg(&e).as_deref() != Some("W2ZZ KD0TST DM79"),
        "stopped after finishing, no new station: running {} plan {:?}",
        e.running(),
        e.plan()
    );

    let mut e2 = engine(OpMode::Auto);
    e2.finish_then_stop("Stopped");
    assert!(!e2.running(), "nothing in progress: stops at once");
}

// 22. Stations calling us come first. Hunt, idle, CQs heard: the station calling us is answered.
// Calling someone who hasn't answered and another station calls us: switch to them. Mid-QSO, a
// station calling us is worked as soon as the QSO is over (they keep calling).
#[test]
fn t22_callers_first() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(
        2200,
        &[
            ds(2200, "CQ W2ZZ FN20", 5),
            ds(2200, "KD0TST K1ABC FN42", -15),
        ],
        true,
        &c,
        at(2200),
    );
    assert_eq!(
        msg(&e).as_deref(),
        Some("K1ABC KD0TST -15"),
        "idle: answer the station calling us before a CQ"
    );

    let mut e2 = engine(OpMode::Hunt);
    e2.process(2300, &[d(2300, "CQ W2ZZ FN20")], true, &c, at(2300));
    e2.process(2301, &[], false, &c, at(2301));
    e2.process(
        2302,
        &[ds(2302, "KD0TST K1ABC FN42", -12)],
        true,
        &c,
        at(2302),
    );
    assert_eq!(
        msg(&e2).as_deref(),
        Some("K1ABC KD0TST -12"),
        "calling W2ZZ, K1ABC calls us: switch to K1ABC"
    );

    let mut e3 = engine(OpMode::Hunt);
    e3.process(2400, &[d(2400, "CQ W2ZZ FN20")], true, &c, at(2400));
    e3.process(2401, &[], false, &c, at(2401));
    e3.process(
        2402,
        &[d(2402, "KD0TST W2ZZ -09"), d(2402, "KD0TST K1ABC FN42")],
        true,
        &c,
        at(2402),
    );
    assert_eq!(
        msg(&e3).as_deref(),
        Some("W2ZZ KD0TST R-10"),
        "mid-QSO with W2ZZ: carry on"
    );
    e3.process(2403, &[], false, &c, at(2403));
    e3.process(
        2404,
        &[d(2404, "KD0TST W2ZZ RR73"), d(2404, "KD0TST K1ABC FN42")],
        true,
        &c,
        at(2404),
    );
    assert_eq!(msg(&e3).as_deref(), Some("W2ZZ KD0TST 73"), "73 to W2ZZ");
    e3.process(2405, &[], false, &c, at(2405));
    e3.process(2406, &[d(2406, "KD0TST K1ABC FN42")], true, &c, at(2406));
    assert_eq!(
        msg(&e3).as_deref(),
        Some("K1ABC KD0TST -10"),
        "then the station that kept calling us"
    );
}

// DX only: Hunt skips CQs from our own country, even strong ones, and answers DX; a station from
// our own country calling us is still answered.
#[test]
fn dx_only_hunts_only_dx() {
    let mut c = ctx();
    c.is_dx = Arc::new(|call: &str| !call.starts_with('K') && !call.starts_with('W'));
    let mut e = engine(OpMode::Hunt);
    e.settings.dx_only = true;
    e.process(100, &[ds(100, "CQ W9XYZ EN52", 5), ds(100, "CQ EA8TL IL18", -15)], true, &c, at(100));
    assert_eq!(msg(&e).as_deref(), Some("EA8TL KD0TST DM79"), "the DX, not the stronger home station");

    let mut e = engine(OpMode::Hunt);
    e.settings.dx_only = true;
    e.process(100, &[ds(100, "CQ W9XYZ EN52", 5)], true, &c, at(100));
    assert!(e.plan().is_none(), "no DX heard: nothing answered");
    e.process(102, &[ds(102, "KD0TST K1ABC FN42", -8)], true, &c, at(102));
    assert_eq!(msg(&e).as_deref(), Some("K1ABC KD0TST -08"), "a home station calling us is answered");

    let mut e = engine(OpMode::Hunt);
    e.process(100, &[ds(100, "CQ W9XYZ EN52", 5), ds(100, "CQ EA8TL IL18", -15)], true, &c, at(100));
    assert_eq!(msg(&e).as_deref(), Some("W9XYZ KD0TST DM79"), "off: as before");
}

// DX only calls "CQ DX" (unless a directed CQ is set); off, a plain CQ.
#[test]
fn dx_only_calls_cq_dx() {
    let mut e = bare();
    assert_eq!(e.cq_text(), "CQ KD0TST DM79");
    e.settings.dx_only = true;
    assert_eq!(e.cq_text(), "CQ DX KD0TST DM79");
    e.settings.cq_word = "POTA".into();
    assert_eq!(e.cq_text(), "CQ POTA KD0TST DM79", "a directed CQ of your own stays");
}

#[test]
fn cq_word_must_be_sendable() {
    use qso_ftx::engine::cq_word_ok;
    for ok in ["", "DX", "POTA", "NA", "290"] {
        assert!(cq_word_ok(ok), "{ok}");
    }
    for bad in ["ÄB", "A1", "SOTAX", "12", "1234", "dx"] {
        assert!(!cq_word_ok(bad), "{bad}");
    }
    // One FT8 can't send (a hand-edited settings file) is left out rather than failing every CQ.
    let mut e = bare();
    e.settings.cq_word = "A1".into();
    assert_eq!(e.cq_text(), "CQ KD0TST DM79");
    e.settings.dx_only = true;
    assert_eq!(e.cq_text(), "CQ DX KD0TST DM79");
}

#[test]
fn hunt_goal_ordering_preserves_new_countries_and_stable_ties() {
    for mode in FtxMode::ALL {
        for (first_tier, second_tier, second_snr, matching_call, expected) in [
            (0, 0, -3, None, "W9XYZ"),
            (0, 0, -3, Some("K1ABC"), "K1ABC"),
            (0, 1, -3, Some("K1ABC"), "K1ABC"),
            (0, 2, -3, Some("K1ABC"), "K1ABC"),
            (0, 3, -3, Some("K1ABC"), "W9XYZ"),
            (3, 3, -3, Some("K1ABC"), "K1ABC"),
            (0, 0, -17, None, "K1ABC"),
            (0, 0, -17, Some("VE3ABC"), "K1ABC"),
        ] {
            let mut c = EngineContext::new("40m", 7_074_000, mode, 1500);
            c.tier = Arc::new(move |call, _| if call == "K1ABC" { first_tier } else { second_tier });
            c.goal_match = matching_call.map(|wanted| {
                let matches: qso_ftx::engine::GoalMatchFn = Arc::new(move |decode, call, grid| {
                    assert_eq!(decode.mode, mode);
                    assert_eq!(decode.slot, 100);
                    call == wanted && grid == Some("FN42")
                });
                matches
            });
            let mut e = engine(OpMode::Hunt);
            let ev = e.process(
                100,
                &[
                    Decode::new(100, mode, -17, 0.1, 1200, "CQ K1ABC FN42", c.dial_hz),
                    Decode::new(100, mode, second_snr, 0.1, 1200, "CQ W9XYZ EN52", c.dial_hz),
                ],
                true,
                &c,
                T0 + mode.start_of_slot(100),
            );
            assert_eq!(e.plan().unwrap().call.as_deref(), Some(expected));
            assert_eq!(
                ev.contains(&Event::Info(format!("Goal match: calling {expected}"))),
                matching_call == Some(expected)
            );
        }
    }
}

#[test]
fn hunt_goal_lookup_only_sees_eligible_cqs_after_callers() {
    let mut c = ctx();
    c.worked_on_band = Arc::new(|call| call == "JA1ABC");
    c.is_dx = Arc::new(|call| call != "W9XYZ");
    c.directed_for_me = Arc::new(|word, _| word != "AF");
    c.goal_match = Some(Arc::new(|_, call, grid| {
        assert_eq!(call, "VE3ABC/P", "only the eligible CQ reaches the lookup");
        assert_eq!(grid, Some("FN03"));
        true
    }));
    let mut e = engine(OpMode::Hunt);
    e.settings.skip_worked = true;
    e.settings.dx_only = true;
    e.settings.min_snr = -20;
    e.process(
        100,
        &[
            d(98, "CQ EA8TL IL18"),
            d(100, "CQ KD0TST DM79"),
            ds(100, "CQ DL1ABC JN58", -21),
            d(100, "CQ TEST LU1ABC GF05"),
            d(100, "CQ AF VK2XYZ QF56"),
            d(100, "CQ W9XYZ EN52"),
            d(100, "CQ JA1ABC PM95"),
            d(100, "CQ VE3ABC/P FN03"),
        ],
        true,
        &c,
        at(100),
    );
    assert_eq!(e.plan().unwrap().call.as_deref(), Some("VE3ABC/P"));

    c.goal_match = Some(Arc::new(|_, _, _| panic!("caller takes precedence over any CQ")));
    let mut e = engine(OpMode::Hunt);
    e.process(
        100,
        &[d(100, "CQ VE3ABC FN03"), d(100, "KD0TST K1ABC FN42")],
        true,
        &c,
        at(100),
    );
    assert_eq!(e.plan().unwrap().call.as_deref(), Some("K1ABC"));
    assert_eq!(e.plan().unwrap().kind, TxKind::Report);
}

#[test]
fn auto_run_and_manual_do_not_consult_the_hunt_goal_lookup() {
    let mut c = ctx();
    c.goal_match = Some(Arc::new(|_, _, _| panic!("only automatic Hunt consults goals")));
    let cq = d(100, "CQ K1ABC FN42");
    let mut auto = engine(OpMode::Auto);
    auto.process(100, std::slice::from_ref(&cq), true, &c, at(100));
    assert_eq!(auto.plan().unwrap().call.as_deref(), Some("K1ABC"));

    let mut run = engine(OpMode::Run);
    let cq_odd = d(101, "CQ K1ABC FN42");
    run.process(101, &[cq_odd], true, &c, at(101));
    assert_eq!(run.plan().unwrap().kind, TxKind::Cq);

    let mut manual = bare();
    manual.call_manually(&cq, &c, at(100), None);
    assert_eq!(manual.plan().unwrap().call.as_deref(), Some("K1ABC"));
    assert!(manual.is_one_shot());
}

/// Works `call` (heard at -4) from its CQ in `slot` to the log.
fn work(e: &mut QSOEngine, c: &EngineContext, slot: i64, call: &str) -> Vec<QSORecord> {
    let at = |s| T0 + c.mode.start_of_slot(s);
    let heard = |s, msg: &str| Decode::new(s, c.mode, -4, 0.1, 1200, msg, c.dial_hz);
    e.process(slot, &[heard(slot, &format!("CQ {call}"))], true, c, at(slot));
    assert_eq!(e.target().map(|t| t.call.as_str()), Some(call), "calling {call}");
    e.process(slot + 1, &[], false, c, at(slot + 1));
    e.process(slot + 2, &[heard(slot + 2, &format!("KD0TST <{call}> -08"))], true, c, at(slot + 2));
    e.process(slot + 3, &[], false, c, at(slot + 3));
    let ev = e.process(slot + 4, &[heard(slot + 4, &format!("KD0TST <{call}> RR73"))], true, c, at(slot + 4));
    e.process(slot + 5, &[], false, c, at(slot + 5));
    logged(&ev)
}

// ARRL's W1AW is on the air from many states at once: each is a station of its own.
#[test]
fn w1aw_from_two_states_is_two_stations() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    for (slot, call) in [(100, "W1AW/7OR"), (106, "W1AW/4SC"), (112, "W1AW/KP4")] {
        let l = work(&mut e, &c, slot, call);
        assert_eq!(l.iter().map(|q| q.call.as_str()).collect::<Vec<_>>(), [call], "logged");
    }
}

#[test]
fn another_states_w1aw_does_not_answer_for_ours() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    e.process(100, &[d(100, "CQ W1AW/7OR")], true, &c, at(100));
    e.process(101, &[], false, &c, at(101));
    // South Carolina working someone else doesn't make Oregon busy.
    let ev = e.process(102, &[d(102, "K1ABC <W1AW/4SC> -05")], true, &c, at(102));
    assert!(!gave_up(&ev, "W1AW/7OR"));
    assert_eq!(e.target().map(|t| t.call.as_str()), Some("W1AW/7OR"));
    // Oregon itself doing so does.
    e.process(103, &[], false, &c, at(103));
    let ev = e.process(104, &[d(104, "K1ABC <W1AW/7OR> -05")], true, &c, at(104));
    assert!(gave_up(&ev, "W1AW/7OR"));
}

#[test]
fn two_unnumbered_states_are_logged_separately() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    for (slot, call) in [(100, "K1ABC/OR"), (106, "K1ABC/SC")] {
        assert_eq!(work(&mut e, &c, slot, call).len(), 1, "{call}");
    }
}

#[test]
fn a_newer_portable_contact_on_another_band_does_not_hide_a_duplicate() {
    let mut e = engine(OpMode::Hunt);
    // Twelve FT4 slots keep both contacts inside the three-minute duplicate window.
    let first = EngineContext::new("40m", 7_047_500, FtxMode::Ft4, 1500);
    let other = EngineContext::new("20m", 14_080_000, FtxMode::Ft4, 1500);
    assert_eq!(work(&mut e, &first, 100, "K1ABC/7").len(), 1);
    assert_eq!(work(&mut e, &other, 106, "K1ABC/4").len(), 1);
    assert!(work(&mut e, &first, 112, "K1ABC").is_empty());
}

#[test]
fn a_repeat_report_only_finishes_a_contact_on_its_band_and_mode() {
    for other in [
        EngineContext::new("20m", 14_074_000, FtxMode::Ft8, 1500),
        EngineContext::new("40m", 7_047_500, FtxMode::Ft4, 1500),
    ] {
        let mut e = engine(OpMode::Hunt);
        assert_eq!(work(&mut e, &ctx(), 100, "K1ABC/7").len(), 1);
        let repeat = Decode::new(106, other.mode, -4, 0.1, 1200, "KD0TST K1ABC R-08", other.dial_hz);
        let events = e.process(106, &[repeat], true, &other, at(106));
        assert!(logged(&events).is_empty());
        assert!(e.plan().is_none());
    }
}

#[test]
fn an_expired_exact_fox_entry_does_not_mask_a_fresh_match() {
    let c = ctx();
    for (old, new) in [("K1ABC", "K1ABC/7"), ("K1ABC/7", "K1ABC")] {
        let mut e = engine(OpMode::Hunt);
        for (slot, call) in [(100, old), (400, new)] {
            let fox = d(slot, &format!("KD0TST RR73; KD0TST/P <{call}> -08"));
            e.process(slot, &[fox], true, &c, at(slot));
        }
        assert!(e.is_fox(old, at(402)), "{old} after {new}");
    }
}

// Without its place a call can match several of them: the one heard last counts.
#[test]
fn a_call_without_its_place_is_the_station_heard_last() {
    let c = ctx();
    let mut e = engine(OpMode::Hunt);
    let fox = |slot, area| d(slot, &format!("DL1XYZ RR73; JA1XYZ <K1ABC/{area}> -08"));
    e.process(100, &(0..9).map(|area| fox(100, area)).collect::<Vec<_>>(), true, &c, at(100));
    e.process(400, &[fox(400, 9)], true, &c, at(400));
    // Over an hour later only the last is still a Fox.
    assert!(!e.is_fox("K1ABC/3", at(402)));
    assert!(e.is_fox("K1ABC/9", at(402)));
    assert!(e.is_fox("K1ABC", at(402)));
}

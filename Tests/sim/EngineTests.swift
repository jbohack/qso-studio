import Foundation
// Simulation tests for QSOEngine.
var failures = 0
func check(_ c: Bool, _ what: String, line: Int = #line) { if !c { failures += 1; print("FAIL line \(line): \(what)") } }
func d(_ slot: Int, _ msg: String, snr: Int = -10, freq: Int = 1200) -> Decode {
    Decode(slot: slot, mode: .ft8, snr: snr, dt: 0.1, freq: freq, message: msg, dialHz: 7_074_000)
}
var ctx = EngineContext(band: "40m", dialHz: 7_074_000, mode: .ft8, txFreq: 1500)
func engine(_ m: OpMode) -> QSOEngine {
    let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"; e.settings.mode = m; e.settings.watchdogMinutes = 0; e.start(); return e
}
let t0 = Date(timeIntervalSince1970: 1_800_000_000)
func at(_ slot: Int) -> Date { t0.addingTimeInterval(Double(slot) * 15) }

// 1. Hunt: full QSO answering a CQ.
do {
    let e = engine(.hunt)
    var ev = e.process(slot: 100, decodes: [d(100, "CQ K1ABC FN42", snr: -12), d(100, "CQ W9XYZ EN52", snr: -3)], heard: true, ctx: ctx, now: at(100))
    check(e.plan?.message == "W9XYZ KD0TST DM79" && e.plan?.slot == 101, "hunt picks the stronger CQ: \(String(describing: e.plan))")
    ev = e.process(slot: 101, decodes: [], heard: false, ctx: ctx, now: at(101))
    check(e.plan == nil, "listen while they transmit")
    ev = e.process(slot: 102, decodes: [d(102, "KD0TST W9XYZ -08", snr: -4)], heard: true, ctx: ctx, now: at(102))
    check(e.plan?.message == "W9XYZ KD0TST R-04", "roger report: \(String(describing: e.plan))")
    _ = e.process(slot: 103, decodes: [], heard: false, ctx: ctx, now: at(103))
    ev = e.process(slot: 104, decodes: [d(104, "KD0TST W9XYZ RR73")], heard: true, ctx: ctx, now: at(104))
    check(e.plan?.message == "W9XYZ KD0TST 73", "73: \(String(describing: e.plan))")
    let logged = ev.compactMap { if case .logged(let r) = $0 { return r } else { return nil } }
    check(logged.count == 1 && logged[0].call == "W9XYZ" && logged[0].sent == "-04" && logged[0].rcvd == "-08" && logged[0].grid == "EN52", "logged: \(logged)")
    _ = e.process(slot: 105, decodes: [], heard: false, ctx: ctx, now: at(105))
    ev = e.process(slot: 106, decodes: [d(106, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(106))
    check(e.target?.call == "K1ABC" && e.plan?.message == "K1ABC KD0TST DM79", "next CQ after 73: \(String(describing: e.plan))")
}

// 2. Run: CQ, caller, report, RR73.
do {
    let e = engine(.run)
    _ = e.process(slot: 99, decodes: [], heard: true, ctx: ctx, now: at(99))
    check(e.plan?.message == "CQ KD0TST DM79" && e.plan?.slot == 100, "CQ on even: \(String(describing: e.plan))")
    _ = e.process(slot: 100, decodes: [], heard: false, ctx: ctx, now: at(100))
    check(e.plan == nil, "odd slot: listen")
    _ = e.process(slot: 101, decodes: [d(101, "KD0TST W1AW FN31", snr: -7), d(101, "KD0TST JA1XX PM95", snr: -15)], heard: true, ctx: ctx, now: at(101))
    check(e.plan?.message == "W1AW KD0TST -07", "report to best caller: \(String(describing: e.plan))")
    _ = e.process(slot: 102, decodes: [], heard: false, ctx: ctx, now: at(102))
    var ev = e.process(slot: 103, decodes: [d(103, "KD0TST W1AW R-11"), d(103, "KD0TST JA1XX PM95", snr: -14)], heard: true, ctx: ctx, now: at(103))
    check(e.plan?.message == "W1AW KD0TST RR73", "RR73: \(String(describing: e.plan))")
    check(ev.contains { if case .logged(let r) = $0 { return r.call == "W1AW" && r.rcvd == "-11" && r.sent == "-07" } else { return false } }, "logged on RR73")
    _ = e.process(slot: 104, decodes: [], heard: false, ctx: ctx, now: at(104))
    ev = e.process(slot: 105, decodes: [d(105, "KD0TST W1AW R-11"), d(105, "KD0TST JA1XX PM95", snr: -14)], heard: true, ctx: ctx, now: at(105))
    check(e.plan?.message == "W1AW KD0TST RR73", "repeat RR73 when they repeat R-report: \(String(describing: e.plan))")
    check(!ev.contains { if case .logged = $0 { return true } else { return false } }, "no double log")
    _ = e.process(slot: 106, decodes: [], heard: false, ctx: ctx, now: at(106))
    _ = e.process(slot: 107, decodes: [d(107, "KD0TST W1AW 73"), d(107, "KD0TST JA1XX PM95", snr: -14)], heard: true, ctx: ctx, now: at(107))
    check(e.plan?.message == "JA1XX KD0TST -14", "next caller: \(String(describing: e.plan))")
}

// 3. Hunt: no reply, gives up after 2 calls (the default), then skips that station.
do {
    let e = engine(.hunt)
    var s = 200
    _ = e.process(slot: s, decodes: [d(s, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
    var calls = e.plan != nil ? 1 : 0
    for _ in 0..<6 {
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
        s += 1; let ev = e.process(slot: s, decodes: [d(s, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
        if e.plan?.message == "K1ABC KD0TST DM79" { calls += 1 }
        if ev.contains(.gaveUp("K1ABC")) { break }
    }
    check(calls == 2, "2 calls, got \(calls)")
    check(e.target == nil && e.plan == nil, "skipped after giving up")
}

// 4. Hunt: busy station. A station heard working someone else is left at once for another one
// (also while they sign off); if they answer us later anyway, that answer is taken. A station
// picked by hand is kept.
do {
    let e = engine(.hunt)
    _ = e.process(slot: 300, decodes: [d(300, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(300))
    _ = e.process(slot: 301, decodes: [], heard: false, ctx: ctx, now: at(301))
    let ev = e.process(slot: 302, decodes: [d(302, "N0XX K1ABC -05"), d(302, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(302))
    check(ev.contains(.gaveUp("K1ABC")) && e.plan?.message == "W2ZZ KD0TST DM79", "busy → move on at once: \(String(describing: e.plan))")
    _ = e.process(slot: 303, decodes: [], heard: false, ctx: ctx, now: at(303))
    _ = e.process(slot: 304, decodes: [d(304, "KD0TST K1ABC -11")], heard: true, ctx: ctx, now: at(304))
    check(e.plan?.message == "K1ABC KD0TST R-10", "late answer from the busy station is taken: \(String(describing: e.plan))")

    let e2 = engine(.hunt)
    _ = e2.process(slot: 400, decodes: [d(400, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(400))
    _ = e2.process(slot: 401, decodes: [], heard: false, ctx: ctx, now: at(401))
    let ev2 = e2.process(slot: 402, decodes: [d(402, "N0XX K1ABC RR73"), d(402, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(402))
    check(ev2.contains(.gaveUp("K1ABC")) && e2.plan?.message == "W2ZZ KD0TST DM79", "signing off with someone else → move on: \(String(describing: e2.plan))")
    // Not called again for 2 minutes even if they CQ.
    _ = e2.process(slot: 403, decodes: [], heard: false, ctx: ctx, now: at(403))
    _ = e2.process(slot: 404, decodes: [d(404, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(404))
    check(e2.plan?.message != "K1ABC KD0TST DM79", "skipped for a while: \(String(describing: e2.plan))")

    let e3 = engine(.hunt)
    _ = e3.callManually(d(500, "CQ K1ABC FN42"), ctx: ctx)
    _ = e3.process(slot: 501, decodes: [], heard: false, ctx: ctx, now: at(501))
    let ev3 = e3.process(slot: 502, decodes: [d(502, "N0XX K1ABC -05"), d(502, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(502))
    check(!ev3.contains(.gaveUp("K1ABC")) && e3.plan?.message == "K1ABC KD0TST DM79", "picked by hand → keep calling: \(String(describing: e3.plan))")
}

// 4b. A new country working someone else (a pileup) is kept: calling continues while they're
// busy, those periods aren't counted as tries, up to 8 busy periods.
do {
    var dxctx = ctx
    dxctx.tier = { call, _ in call == "VP2V/WE9G" || call == "FS4PZ" ? 3 : 0 }
    let e = engine(.hunt)
    var s = 600
    _ = e.process(slot: s, decodes: [d(s, "CQ FS4PZ FK88")], heard: true, ctx: dxctx, now: at(s))
    check(e.plan?.message == "FS4PZ KD0TST DM79", "calls the new country: \(String(describing: e.plan))")
    var gaveUp = false, busyPeriods = 0
    for _ in 0..<12 {
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: dxctx, now: at(s))
        s += 1; let ev = e.process(slot: s, decodes: [d(s, "N0XX FS4PZ -05"), d(s, "CQ W2ZZ FN20")], heard: true, ctx: dxctx, now: at(s))
        busyPeriods += 1
        if ev.contains(.gaveUp("FS4PZ")) { gaveUp = true; break }
        check(e.plan?.message == "FS4PZ KD0TST DM79", "still calling the busy new country (period \(busyPeriods)): \(String(describing: e.plan))")
    }
    check(gaveUp && busyPeriods == 9 && e.plan?.message == "W2ZZ KD0TST DM79", "new country busy too long → move on after 8, got \(busyPeriods), plan \(String(describing: e.plan))")
}

// 5. Auto: quiet band → CQ cycles; a new country interrupts.
do {
    let e = engine(.auto)
    var c2 = ctx
    c2.tier = { call, _ in call == "VP8ABC" ? 3 : 0 }
    var cq = 0
    var planned: [Int] = []
    for s in 400..<420 {
        _ = e.process(slot: s, decodes: [], heard: e.plan == nil, ctx: c2, now: at(s))
        if e.plan?.kind == .cq { cq += 1; planned.append(e.plan!.slot) }
    }
    check(planned == [404, 406, 408, 414, 416, 418], "3 CQs, a hunting gap, 3 more: \(planned)")
    let e2 = engine(.auto)
    for s in 500..<505 { _ = e2.process(slot: s, decodes: [], heard: true, ctx: c2, now: at(s)) }
    _ = e2.process(slot: 505, decodes: [d(505, "CQ W3AA FN10")], heard: true, ctx: c2, now: at(505))
    check(e2.plan?.message != "W3AA KD0TST DM79", "ordinary CQ doesn't interrupt CQ cycles")
    _ = e2.process(slot: 506, decodes: [], heard: true, ctx: c2, now: at(506))
    _ = e2.process(slot: 507, decodes: [d(507, "CQ VP8ABC GD18")], heard: true, ctx: c2, now: at(507))
    check(e2.plan?.message == "VP8ABC KD0TST DM79", "new country interrupts: \(String(describing: e2.plan))")
}

// 6. Skip worked, directed CQs, contests.
do {
    let e = engine(.hunt)
    var c2 = ctx
    c2.workedOnBand = { $0 == "K1ABC" }
    c2.directedForMe = { w, _ in w == "NA" }
    _ = e.process(slot: 600, decodes: [d(600, "CQ K1ABC FN42", snr: 5), d(600, "CQ TEST W4ZZ EM70", snr: 4),
                                       d(600, "CQ EU DL1AA JO50", snr: 3), d(600, "CQ NA W5BB EM12", snr: -20)], heard: true, ctx: c2, now: at(600))
    check(e.plan?.message == "W5BB KD0TST DM79", "only the CQ NA: \(String(describing: e.plan))")
}

// 7. Fox/hound style multi-answer, and message parsing.
do {
    let p = QSOEngine.directed("CT2GQA RR73; KD0TST <CU8MD> -02")
    check(p.count == 2 && p[1].to == "KD0TST" && p[1].from == "CU8MD" && p[1].report == -2, "multi-answer parse: \(p)")
    let q = QSOEngine.directed("KD0TST K1ABC R FN42")
    check(q.first?.grid == "FN42", "roger + grid")
    check(QSOEngine.directed("CQ K1ABC FN42").isEmpty, "CQ isn't directed")
}

// 8. Watchdog.
do {
    let e = engine(.run)
    e.settings.watchdogMinutes = 5
    e.start(now: at(700))
    var ev: [QSOEngine.Event] = []
    for s in 700..<730 { ev += e.process(slot: s, decodes: [], heard: s & 1 == 1, ctx: ctx, now: at(s)) }
    check(ev.contains(.watchdog) && !e.running, "watchdog stops")
}

// 9. A new country preempts a call that hasn't been answered yet.
do {
    let e = engine(.hunt)
    var c2 = ctx
    c2.tier = { call, _ in call == "HA7TM" ? 3 : 0 }
    _ = e.process(slot: 800, decodes: [d(800, "CQ W5RBD EL16")], heard: true, ctx: c2, now: at(800))
    _ = e.process(slot: 801, decodes: [], heard: false, ctx: c2, now: at(801))
    let ev = e.process(slot: 802, decodes: [d(802, "CQ W5RBD EL16"), d(802, "CQ HA7TM JN97", snr: -18)], heard: true, ctx: c2, now: at(802))
    check(ev.contains(.gaveUp("W5RBD")) && e.plan?.message == "HA7TM KD0TST DM79", "preempted: \(String(describing: e.plan))")
    // ...but not once the QSO is under way.
    let e2 = engine(.hunt)
    _ = e2.process(slot: 900, decodes: [d(900, "CQ W5RBD EL16")], heard: true, ctx: c2, now: at(900))
    _ = e2.process(slot: 901, decodes: [], heard: false, ctx: c2, now: at(901))
    _ = e2.process(slot: 902, decodes: [d(902, "KD0TST W5RBD -10"), d(902, "CQ HA7TM JN97")], heard: true, ctx: c2, now: at(902))
    check(e2.plan?.message == "W5RBD KD0TST R-10", "QSO in progress continues: \(String(describing: e2.plan))")
}

// 10. No repeat QSOs the same day: in Run, a station already worked today that calls again isn't
// answered, but one finishing its QSO still gets RR73.
do {
    var c3 = ctx
    c3.workedOnBand = { $0 == "W1AW" }
    let e = engine(.run)
    _ = e.process(slot: 999, decodes: [], heard: true, ctx: c3, now: at(999))
    _ = e.process(slot: 1000, decodes: [], heard: false, ctx: c3, now: at(1000))
    let ev = e.process(slot: 1001, decodes: [d(1001, "KD0TST W1AW FN31", snr: -2), d(1001, "KD0TST JA1XX PM95", snr: -15)], heard: true, ctx: c3, now: at(1001))
    check(e.plan?.message == "JA1XX KD0TST -15", "worked-today caller skipped: \(String(describing: e.plan))")
    check(ev.contains { if case .info(let t) = $0 { return t.contains("W1AW") } else { return false } }, "dupe noted")
    // Worked today only through this QSO: their repeated R-report still gets RR73.
    let e2 = engine(.run)
    var worked = Set<String>()
    var c4 = ctx
    c4.workedOnBand = { worked.contains($0) }
    _ = e2.process(slot: 1099, decodes: [], heard: true, ctx: c4, now: at(1099))
    _ = e2.process(slot: 1100, decodes: [], heard: false, ctx: c4, now: at(1100))
    _ = e2.process(slot: 1101, decodes: [d(1101, "KD0TST W1AW FN31")], heard: true, ctx: c4, now: at(1101))
    _ = e2.process(slot: 1102, decodes: [], heard: false, ctx: c4, now: at(1102))
    _ = e2.process(slot: 1103, decodes: [d(1103, "KD0TST W1AW R-11")], heard: true, ctx: c4, now: at(1103))
    worked.insert("W1AW")
    _ = e2.process(slot: 1104, decodes: [], heard: false, ctx: c4, now: at(1104))
    _ = e2.process(slot: 1105, decodes: [d(1105, "KD0TST W1AW R-11")], heard: true, ctx: c4, now: at(1105))
    check(e2.plan?.message == "W1AW KD0TST RR73", "finishing QSO still answered: \(String(describing: e2.plan))")
}

// 11. Mid-QSO patience: once they've sent a report, our R-report is repeated twice as long as calls.
do {
    let e = engine(.hunt)
    var s = 1200
    _ = e.process(slot: s, decodes: [d(s, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
    s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
    s += 1; _ = e.process(slot: s, decodes: [d(s, "KD0TST K1ABC -12")], heard: true, ctx: ctx, now: at(s))
    var sent = e.plan?.message == "K1ABC KD0TST R-10" ? 1 : 0
    var gaveUp = false
    for _ in 0..<12 {
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
        s += 1; let ev = e.process(slot: s, decodes: [], heard: true, ctx: ctx, now: at(s))
        if e.plan?.message == "K1ABC KD0TST R-10" { sent += 1 }
        if ev.contains(.gaveUp("K1ABC")) { gaveUp = true; break }
    }
    check(sent == 4 && gaveUp, "R-report sent 4 times (twice the 2 calls) before giving up, got \(sent) (gave up: \(gaveUp))")
}

// 12. A station we gave up on that then answers us is answered (the give-up only stops us calling).
do {
    let e = engine(.hunt)
    var s = 1000
    _ = e.process(slot: s, decodes: [d(s, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
    for _ in 0..<6 {
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
        s += 1; let ev = e.process(slot: s, decodes: [d(s, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
        if ev.contains(.gaveUp("K1ABC")) { break }
    }
    check(e.target == nil, "gave up")
    s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
    s += 1; _ = e.process(slot: s, decodes: [d(s, "KD0TST K1ABC -11")], heard: true, ctx: ctx, now: at(s))
    check(e.plan?.message == "K1ABC KD0TST R-10", "their late answer is answered: \(String(describing: e.plan))")
    // A station the operator skipped is ignored, replies included.
    _ = e.skip(now: at(s))
    s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s))
    s += 1; _ = e.process(slot: s, decodes: [d(s, "KD0TST K1ABC -11")], heard: true, ctx: ctx, now: at(s))
    check(e.target == nil, "operator's skip is respected: \(String(describing: e.target))")
}

// 13. Run: they repeat their R-report after we went quiet (missed our RR73): RR73 again, not CQ.
do {
    let e = engine(.run)
    _ = e.process(slot: 1099, decodes: [], heard: true, ctx: ctx, now: at(1099))
    _ = e.process(slot: 1100, decodes: [], heard: false, ctx: ctx, now: at(1100))
    _ = e.process(slot: 1101, decodes: [d(1101, "KD0TST W1AW FN31", snr: -7)], heard: true, ctx: ctx, now: at(1101))
    _ = e.process(slot: 1102, decodes: [], heard: false, ctx: ctx, now: at(1102))
    var ev = e.process(slot: 1103, decodes: [d(1103, "KD0TST W1AW R-11")], heard: true, ctx: ctx, now: at(1103))
    check(e.plan?.message == "W1AW KD0TST RR73", "RR73")
    _ = e.process(slot: 1104, decodes: [], heard: false, ctx: ctx, now: at(1104))
    _ = e.process(slot: 1105, decodes: [], heard: true, ctx: ctx, now: at(1105))        // silence: done
    _ = e.process(slot: 1106, decodes: [], heard: false, ctx: ctx, now: at(1106))
    ev = e.process(slot: 1107, decodes: [d(1107, "KD0TST W1AW R-11")], heard: true, ctx: ctx, now: at(1107))
    check(e.plan?.message == "W1AW KD0TST RR73", "RR73 again for a late repeat: \(String(describing: e.plan))")
    check(!ev.contains { if case .logged = $0 { return true } else { return false } }, "not logged twice")
}

// 14. A double-click while stopped is one QSO: after it, the engine stops (as WSJT-X).
do {
    let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"; e.settings.mode = .hunt; e.settings.watchdogMinutes = 0
    let ev0 = e.callManually(d(1200, "CQ W9XYZ EN52"), ctx: ctx, now: at(1200))
    check(ev0.contains(.started("W9XYZ")) && e.running && e.isOneShot, "manual start")
    _ = e.process(slot: 1201, decodes: [], heard: false, ctx: ctx, now: at(1201))
    _ = e.process(slot: 1202, decodes: [d(1202, "KD0TST W9XYZ -08"), d(1202, "CQ JA1XX PM95", snr: 5)], heard: true, ctx: ctx, now: at(1202))
    check(e.plan?.message == "W9XYZ KD0TST R-10", "R-report (a new country doesn't take over a manual QSO)")
    _ = e.process(slot: 1203, decodes: [], heard: false, ctx: ctx, now: at(1203))
    _ = e.process(slot: 1204, decodes: [d(1204, "KD0TST W9XYZ RR73"), d(1204, "CQ JA1XX PM95", snr: 5)], heard: true, ctx: ctx, now: at(1204))
    check(e.plan?.message == "W9XYZ KD0TST 73", "73")
    _ = e.process(slot: 1205, decodes: [], heard: false, ctx: ctx, now: at(1205))
    _ = e.process(slot: 1206, decodes: [d(1206, "CQ JA1XX PM95", snr: 5)], heard: true, ctx: ctx, now: at(1206))
    check(!e.running && e.plan == nil, "stopped after the manual QSO, not calling JA1XX: \(String(describing: e.plan))")
    // Nothing to answer: no start.
    let e2 = QSOEngine(); e2.settings.myCall = "KD0TST"; e2.settings.myGrid = "DM79lv"
    check(e2.callManually(d(1300, "KD0TST K1ABC 73"), ctx: ctx, now: at(1300)).isEmpty && !e2.running, "73 alone: nothing to send")
    check(e2.callManually(d(1300, "W1AW KD0TST -05"), ctx: ctx, now: at(1300)).isEmpty && !e2.running, "never call ourselves")
}

// 15. Double-clicking their R-report or RR73 finishes the QSO, as WSJT-X does.
do {
    let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"
    var ev = e.callManually(d(1400, "KD0TST K1ABC R-09"), ctx: ctx, now: at(1400))
    check(e.plan?.message == "K1ABC KD0TST RR73", "R-report -> RR73: \(String(describing: e.plan))")
    check(ev.contains { if case .logged(let r) = $0 { return r.call == "K1ABC" && r.rcvd == "-09" } else { return false } }, "logged: \(ev)")
    let e2 = QSOEngine(); e2.settings.myCall = "KD0TST"; e2.settings.myGrid = "DM79lv"
    ev = e2.callManually(d(1400, "KD0TST K1ABC RR73"), ctx: ctx, now: at(1400))
    check(e2.plan?.message == "K1ABC KD0TST 73", "RR73 -> 73: \(String(describing: e2.plan))")
}

// 16. No 73 ping-pong: their 73 after ours ends it.
do {
    let e = engine(.hunt)
    _ = e.process(slot: 1500, decodes: [d(1500, "CQ W9XYZ EN52")], heard: true, ctx: ctx, now: at(1500))
    _ = e.process(slot: 1501, decodes: [], heard: false, ctx: ctx, now: at(1501))
    _ = e.process(slot: 1502, decodes: [d(1502, "KD0TST W9XYZ -08")], heard: true, ctx: ctx, now: at(1502))
    _ = e.process(slot: 1503, decodes: [], heard: false, ctx: ctx, now: at(1503))
    _ = e.process(slot: 1504, decodes: [d(1504, "KD0TST W9XYZ RR73")], heard: true, ctx: ctx, now: at(1504))
    check(e.plan?.message == "W9XYZ KD0TST 73", "73")
    _ = e.process(slot: 1505, decodes: [], heard: false, ctx: ctx, now: at(1505))
    _ = e.process(slot: 1506, decodes: [d(1506, "KD0TST W9XYZ 73")], heard: true, ctx: ctx, now: at(1506))
    check(e.plan?.message != "W9XYZ KD0TST 73", "no second 73: \(String(describing: e.plan))")
}

// 17. The watchdog counts time transmitting, not time listening.
do {
    let e = engine(.hunt)
    e.settings.watchdogMinutes = 5
    e.start(now: at(1600))
    var ev: [QSOEngine.Event] = []
    for s in 1600..<1650 { ev += e.process(slot: s, decodes: [], heard: s & 1 == 1, ctx: ctx, now: at(s)) }
    check(!ev.contains(.watchdog) && e.running, "listening only: no watchdog")
}

// 18. Mid-QSO, a partner who went on to work someone else is let go after two periods.
do {
    let e = engine(.hunt)
    _ = e.process(slot: 1700, decodes: [d(1700, "CQ W9XYZ EN52")], heard: true, ctx: ctx, now: at(1700))
    _ = e.process(slot: 1701, decodes: [], heard: false, ctx: ctx, now: at(1701))
    _ = e.process(slot: 1702, decodes: [d(1702, "KD0TST W9XYZ -08")], heard: true, ctx: ctx, now: at(1702))
    check(e.plan?.message == "W9XYZ KD0TST R-10", "R-report")
    var gave = false
    for s in stride(from: 1704, through: 1710, by: 2) {
        _ = e.process(slot: s - 1, decodes: [], heard: false, ctx: ctx, now: at(s - 1))
        let ev = e.process(slot: s, decodes: [d(s, "N0XX W9XYZ -05")], heard: true, ctx: ctx, now: at(s))
        if ev.contains(.gaveUp("W9XYZ")) { gave = true; check(s == 1706, "after two periods, at \(s)"); break }
    }
    check(gave && e.target == nil, "let go")
}

// 20. Manual › Call CQ (a one-shot CQ): CQ until someone answers, work them, then stop.
do {
    let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"; e.settings.mode = .run; e.settings.watchdogMinutes = 0
    e.start(oneShot: true)
    var s = 2001
    var cqs = 0
    for _ in 0..<3 {                                     // nobody answers: keeps calling CQ
        _ = e.process(slot: s, decodes: [], heard: true, ctx: ctx, now: at(s))
        if e.plan?.kind == .cq { cqs += 1 }
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s)); s += 1
    }
    check(cqs == 3 && e.running, "one-shot CQ keeps calling until answered: \(cqs) CQs, running \(e.running)")
    var logged = false
    var ev = e.process(slot: s, decodes: [d(s, "KD0TST K1ABC FN42")], heard: true, ctx: ctx, now: at(s))
    check(e.plan?.message == "K1ABC KD0TST -10", "report to the caller: \(String(describing: e.plan))")
    s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s)); s += 1
    ev = e.process(slot: s, decodes: [d(s, "KD0TST K1ABC R-12")], heard: true, ctx: ctx, now: at(s))
    logged = ev.contains { if case .logged = $0 { return true } else { return false } }
    check(logged && e.plan?.message == "K1ABC KD0TST RR73", "RR73 and logged: \(String(describing: e.plan))")
    for _ in 0..<2 {
        s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s)); s += 1
        _ = e.process(slot: s, decodes: [], heard: true, ctx: ctx, now: at(s))
    }
    check(!e.running && e.plan == nil, "stopped after the one QSO (no more CQs): running \(e.running), plan \(String(describing: e.plan))")
}

// 21. Switching from automatic to manual: the QSO in progress is finished, then it stops; with
// none in progress it stops at once.
do {
    let e = engine(.hunt)
    _ = e.process(slot: 2100, decodes: [d(2100, "CQ K1ABC FN42")], heard: true, ctx: ctx, now: at(2100))
    e.finishThenStop()
    check(e.running && e.target?.call == "K1ABC", "QSO in progress kept")
    _ = e.process(slot: 2101, decodes: [], heard: false, ctx: ctx, now: at(2101))
    _ = e.process(slot: 2102, decodes: [d(2102, "KD0TST K1ABC -11")], heard: true, ctx: ctx, now: at(2102))
    check(e.plan?.message == "K1ABC KD0TST R-10", "QSO continues: \(String(describing: e.plan))")
    _ = e.process(slot: 2103, decodes: [], heard: false, ctx: ctx, now: at(2103))
    _ = e.process(slot: 2104, decodes: [d(2104, "KD0TST K1ABC RR73"), d(2104, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(2104))
    var s = 2104
    for _ in 0..<2 { s += 1; _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: at(s)); s += 1; _ = e.process(slot: s, decodes: [d(s, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(s)) }
    check(!e.running && e.plan?.message != "W2ZZ KD0TST DM79", "stopped after finishing, no new station: running \(e.running) plan \(String(describing: e.plan))")

    let e2 = engine(.auto)
    e2.finishThenStop()
    check(!e2.running, "nothing in progress: stops at once")
}

// 22. Stations calling us come first. Hunt, idle, CQs heard: the station calling us is answered.
// Calling someone who hasn't answered and another station calls us: switch to them. Mid-QSO, a
// station calling us is worked as soon as the QSO is over (they keep calling).
do {
    let e = engine(.hunt)
    _ = e.process(slot: 2200, decodes: [d(2200, "CQ W2ZZ FN20", snr: 5), d(2200, "KD0TST K1ABC FN42", snr: -15)], heard: true, ctx: ctx, now: at(2200))
    check(e.plan?.message == "K1ABC KD0TST -15", "idle: answer the station calling us before a CQ: \(String(describing: e.plan))")

    let e2 = engine(.hunt)
    _ = e2.process(slot: 2300, decodes: [d(2300, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(2300))
    _ = e2.process(slot: 2301, decodes: [], heard: false, ctx: ctx, now: at(2301))
    _ = e2.process(slot: 2302, decodes: [d(2302, "KD0TST K1ABC FN42", snr: -12)], heard: true, ctx: ctx, now: at(2302))
    check(e2.plan?.message == "K1ABC KD0TST -12", "calling W2ZZ, K1ABC calls us: switch to K1ABC: \(String(describing: e2.plan))")

    let e3 = engine(.hunt)
    _ = e3.process(slot: 2400, decodes: [d(2400, "CQ W2ZZ FN20")], heard: true, ctx: ctx, now: at(2400))
    _ = e3.process(slot: 2401, decodes: [], heard: false, ctx: ctx, now: at(2401))
    _ = e3.process(slot: 2402, decodes: [d(2402, "KD0TST W2ZZ -09"), d(2402, "KD0TST K1ABC FN42")], heard: true, ctx: ctx, now: at(2402))
    check(e3.plan?.message == "W2ZZ KD0TST R-10", "mid-QSO with W2ZZ: carry on: \(String(describing: e3.plan))")
    _ = e3.process(slot: 2403, decodes: [], heard: false, ctx: ctx, now: at(2403))
    _ = e3.process(slot: 2404, decodes: [d(2404, "KD0TST W2ZZ RR73"), d(2404, "KD0TST K1ABC FN42")], heard: true, ctx: ctx, now: at(2404))
    check(e3.plan?.message == "W2ZZ KD0TST 73", "73 to W2ZZ: \(String(describing: e3.plan))")
    _ = e3.process(slot: 2405, decodes: [], heard: false, ctx: ctx, now: at(2405))
    _ = e3.process(slot: 2406, decodes: [d(2406, "KD0TST K1ABC FN42")], heard: true, ctx: ctx, now: at(2406))
    check(e3.plan?.message == "K1ABC KD0TST -10", "then the station that kept calling us: \(String(describing: e3.plan))")
}

print(failures == 0 ? "ALL ENGINE TESTS PASSED" : "\(failures) FAILURES")
exit(failures == 0 ? 0 : 1)

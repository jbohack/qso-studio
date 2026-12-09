// Sequencing scenarios from the December 2026 review: false AP calls, pileups, give-ups and
// resumes, repeats after a finished QSO, late manual calls. Prints only failures.
import Foundation
var failures = 0
func check(_ c: Bool, _ what: String, line: Int = #line) { if !c { failures += 1; print("FAIL line \(line): \(what)") } }
func d(_ slot: Int, _ msg: String, snr: Int = -10, freq: Int = 1200) -> Decode {
    Decode(slot: slot, mode: .ft8, snr: snr, dt: 0.1, freq: freq, message: msg, dialHz: 7_074_000)
}
var ctx = EngineContext(band: "40m", dialHz: 7_074_000, mode: .ft8, txFreq: 1500)
func engine(_ m: OpMode, start: Bool = true) -> QSOEngine {
    let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"; e.settings.mode = m; e.settings.watchdogMinutes = 0; if start { e.start(now: at(0)) }; return e
}
let t0 = Date(timeIntervalSince1970: 1_800_000_000)
func at(_ slot: Int) -> Date { t0.addingTimeInterval(Double(slot) * 15) }
var trace = false
/// Runs one period: heard = not transmitting in it (we tx'd if the previous plan was for this slot).
@discardableResult
func p(_ e: QSOEngine, _ s: Int, _ msgs: [String] = [], heard: Bool? = nil, c: EngineContext = ctx, snr: Int = -10) -> [QSOEngine.Event] {
    let h = heard ?? !(e.plan?.slot == s)
    let ev = e.process(slot: s, decodes: h ? msgs.map { d(s, $0, snr: snr) } : [], heard: h, ctx: c, now: at(s))
    if trace {
        let evs = ev.map { x -> String in
            switch x { case .info(let s): return "info(\(s))"; case .logged(let r): return "LOGGED(\(r.call) sent \(r.sent) rcvd \(r.rcvd) grid \(r.grid))"
            case .started(let c): return "started(\(c))"; case .gaveUp(let c): return "gaveUp(\(c))"; case .watchdog: return "watchdog" } }
        print("  [\(s)\(s & 1 == 0 ? "e" : "o")] \(h ? "rx" : "TX") \(h ? msgs.description : "") -> plan \(e.plan.map { "\($0.slot): \($0.message)" } ?? "-")  \(evs.joined(separator: "; "))  phase=\(e.phase)")
    }
    return ev
}
func logs(_ ev: [QSOEngine.Event]) -> [QSORecord] { ev.compactMap { if case .logged(let r) = $0 { return r } else { return nil } } }

// MARK: T3
@discardableResult
func pa(_ e: QSOEngine, _ s: Int, _ ds: [Decode], c: EngineContext = ctx) -> [QSOEngine.Event] {
    let ev = e.process(slot: s, decodes: ds, heard: true, ctx: c, now: at(s))
    if trace { print("  [\(s)] rx \(ds.map { $0.message + ($0.ap > 0 ? " a\($0.ap)" : "") }) -> plan \(e.plan.map { "\($0.slot): \($0.message)" } ?? "-") \(ev)") }
    return ev
}
do { let e = engine(.hunt)
  p(e, 100, ["CQ K0DLX EN31"]); p(e, 101); p(e, 102, ["CQ K0DLX EN31"]); p(e, 103)
  var ghost = d(104, "KD0TST OG2VPW R FJ84", snr: -15); ghost.ap = 2
  pa(e, 104, [ghost, d(104, "CQ K0DLX EN31")])
  var n = e.plan?.message.hasPrefix("OG2VPW") == true ? 1 : 0
  for s in stride(from: 106, to: 116, by: 2) { p(e, s - 1); p(e, s, ["CQ K0DLX EN31"]); if e.plan?.message.hasPrefix("OG2VPW") == true { n += 1 } }
  check(n == 0, "an a2 AP decode from a never-heard call shouldn't start a QSO (sent \(n) reports to the ghost)")
}
do { let e = engine(.run)
  p(e, 99); p(e, 100)
  var ghost = d(101, "KD0TST PK2ROR NG12", snr: -22); ghost.ap = 2
  pa(e, 101, [ghost])
  check(e.plan?.kind == .cq, "Run: ghost answered instead of CQ: \(e.plan?.message ?? "-")")
}
do { let e = engine(.run)
  p(e, 99); p(e, 100); p(e, 101, ["KD0TST W1AW FN31", "KD0TST JA1XX PM95"]); p(e, 102)
  p(e, 103, ["KD0TST W1AW R-11", "KD0TST JA1XX PM95"]); p(e, 104)
  p(e, 105, ["KD0TST JA1XX PM95"]); p(e, 106)                 // A silent (we missed it): B picked
  p(e, 107, ["KD0TST JA1XX R-09"]); p(e, 108)                 // B logged, RR73
  p(e, 109, ["KD0TST W1AW R-11"])                              // A again (within 90 s of our RR73)
  check(e.plan?.message == "W1AW KD0TST RR73", "A gets RR73 again: \(e.plan?.message ?? "-")")
}
do { let e = engine(.hunt)
  p(e, 100, ["CQ KJ6LRN CM87"]); p(e, 101); p(e, 102, ["KD0TST KJ6LRN -18"]); p(e, 103)
  var wasted = 0
  for s in stride(from: 104, to: 112, by: 2) { p(e, s, ["CQ KJ6LRN CM87"]); if e.plan?.message.hasPrefix("KJ6LRN") == true { wasted += 1 }; p(e, s + 1) }
}
do { let e = engine(.run)
  p(e, 99); p(e, 100); p(e, 101, ["KD0TST W1AW FN31"])
  for s in stride(from: 102, to: 110, by: 2) { p(e, s); p(e, s + 1) }
  p(e, 110); p(e, 111, ["KD0TST W1AW FN31"])
}
do { let e = engine(.hunt)
  p(e, 100, ["CQ W9XYZ EN52"]); p(e, 101); p(e, 102, ["KD0TST W9XYZ -08"]); p(e, 103)
  let ev = p(e, 104, ["KD0TST W9XYZ 73"]); check(logs(ev).count == 1, "logged on their 73")
}
do { let e = engine(.hunt)
  p(e, 100, ["CQ W9XYZ EN52"]); p(e, 101); p(e, 102, ["CQ W9XYZ EN52"]); p(e, 103); p(e, 104, ["CQ W9XYZ EN52", "CQ K1ABC FN42"]); p(e, 105)
  let ev = p(e, 106, ["KD0TST W9XYZ -08"])
  check(e.plan?.message == "W9XYZ KD0TST R-10", "late answer taken: \(e.plan?.message ?? "-") \(ev)")
}

// MARK: T5
do { var c = ctx; c.tier = { call, _ in call == "YT5A" ? 3 : 0 }
  let e = engine(.hunt)
  let theirs = ["CQ YT5A KN03", "CQ YT5A KN03", "DL1LQZ YT5A -17", "KE9CPW YT5A -19", "KE9CPW YT5A -19", "KE9CPW YT5A -16", "KE9CPW YT5A -16", "CQ YT5A KN03", "CQ YT5A KN03"]
  var s = 100; var callsAfterCQ = 0; var seenFreeCQ = false
  for (i, m) in theirs.enumerated() {
    p(e, s, [m], c: c)
    if i == 7 { seenFreeCQ = true }
    if seenFreeCQ, e.plan?.message == "YT5A KD0TST DM79" { callsAfterCQ += 1 }
    p(e, s + 1, c: c); s += 2
  }
  check(callsAfterCQ >= 1, "at least one call once the DX is free and calling CQ again (got \(callsAfterCQ))")
}

// MARK: T6
do { var c = ctx; c.tier = { call, _ in call == "VP8DX" ? 3 : 0 }
  let e = engine(.hunt)
  p(e, 100, ["CQ VP8DX GD18"], c: c); p(e, 101, c: c)
  p(e, 102, ["N0AA RR73; W1BB <VP8DX> -05"], c: c); p(e, 103, c: c)
  p(e, 104, ["W1BB RR73; K2CC <VP8DX> -07"], c: c); p(e, 105, c: c)
  p(e, 106, ["K2CC RR73; KD0TST <VP8DX> -12"], c: c); p(e, 107, c: c)      // they answer us
  p(e, 108, ["K3DD <VP8DX> -09"], c: c)                                     // one period we don't hear our stream
  check(e.target?.call == "VP8DX" && e.plan?.message == "VP8DX KD0TST R-10", "keep sending R-report after one missed period: plan \(e.plan?.message ?? "-")")
}
do { let e = engine(.hunt)
  _ = e.callManually(d(200, "CQ K1ABC FN42"), ctx: ctx, now: at(200))
  p(e, 201)
  p(e, 202, ["N0AA K1ABC -05"]); p(e, 203); p(e, 204, ["N0AA K1ABC RR73"]); p(e, 205)
  p(e, 206, ["KD0TST K1ABC -12"]); p(e, 207)
  p(e, 208, ["W2XX K1ABC -03"])
  check(e.target?.call == "K1ABC", "manual: one period of them working someone else after answering us shouldn't end the QSO: target \(e.target?.call ?? "nil")")
}

// MARK: T7
do { let e = engine(.hunt)
  p(e, 100, ["CQ WY0V EN12"], snr: -5); p(e, 101)
  var s = 102
  for i in 0..<5 { p(e, s, ["KD0TST WY0V -16"], snr: i < 4 ? -14 : -1); p(e, s + 1); s += 2 }
  let ev = p(e, s, ["KD0TST WY0V RR73"])
  let r = logs(ev).first
  check(r?.grid == "EN12", "grid from their CQ kept: '\(r?.grid ?? "nil")'")
  check(r?.start == at(100), "start = first pick (\(at(100))), got \(String(describing: r?.start))")
}

// MARK: T8
func manualEngine(_ m: OpMode = .hunt) -> QSOEngine { let e = QSOEngine(); e.settings.myCall = "KD0TST"; e.settings.myGrid = "DM79lv"; e.settings.mode = m; e.settings.watchdogMinutes = 0; return e }
do { let e = manualEngine()
  let ev = e.callManually(d(200, "KD0TST K1ABC R-09"), ctx: ctx, now: at(201).addingTimeInterval(5), earliest: 202)
  check(e.plan?.slot == 203 && e.plan?.message == "K1ABC KD0TST RR73", "first plan for 203: \(e.plan.map { "\($0.slot) \($0.message)" } ?? "-")")
  check(logs(ev).count == 1, "logged once")
  p(e, 201, [], heard: true)
  check(e.running && e.plan?.slot == 203, "still held for 203 after 201: \(e.plan.map { "\($0.slot)" } ?? "-")")
  p(e, 202, [], heard: true)
  check(e.running && e.plan?.slot == 203 && e.plan?.message == "K1ABC KD0TST RR73", "RR73 planned for 203 after 202")
  p(e, 203, [], heard: false)
  p(e, 204, [], heard: true)
  check(!e.running, "done after RR73 went out and silence: running=\(e.running)")
}
do { let e = manualEngine()
  _ = e.callManually(d(300, "CQ K1ABC FN42"), ctx: ctx, now: at(301).addingTimeInterval(5), earliest: 302)
  var sent = e.plan?.slot == 303 ? 1 : 0
  p(e, 301, [], heard: true); p(e, 302, ["CQ K1ABC FN42"])
  for s in stride(from: 303, to: 318, by: 2) { p(e, s); p(e, s + 1, ["CQ K1ABC FN42"]); if e.plan != nil, e.plan!.slot > s + 1 { sent += 1 } }
  check(sent == 4, "calls sent: \(sent)")
}
do { let e = manualEngine()
  _ = e.callManually(d(400, "CQ K1ABC FN42"), ctx: ctx, now: at(401).addingTimeInterval(1), earliest: 401)
  check(e.plan?.slot == 401, "plan 401: \(e.plan.map { "\($0.slot)" } ?? "-")")
  p(e, 401); p(e, 402, ["KD0TST K1ABC -05"])
  check(e.plan?.message == "K1ABC KD0TST R-10" || e.plan?.message.hasPrefix("K1ABC KD0TST R") == true, "R-report next: \(e.plan?.message ?? "-")")
}

// MARK: T9 Hound: a Fox (multi-answer messages) is called, reports us in a multi-answer message,
// gets our R+report, and its RR73 logs the QSO with no 73 from us (as WSJT-X's Hound mode).
do { let e = manualEngine()
  p(e, 500, ["CQ KH1/KH7Z AH48", "W9XYZ RR73; K1ABC <KH1/KH7Z> -08"]); p(e, 501)
  check(e.isFox("KH1/KH7Z", now: at(501)), "multi-answer sender seen as a Fox")
  _ = e.callManually(d(502, "CQ KH1/KH7Z AH48"), ctx: ctx, now: at(502).addingTimeInterval(14), earliest: 503)
  check(e.plan?.message == "KH1/KH7Z KD0TST DM79" || e.plan?.kind == .grid, "calls the Fox: \(e.plan?.message ?? "-")")
  p(e, 503); p(e, 504, ["K1ABC RR73; KD0TST <KH1/KH7Z> -12"])
  check(e.plan?.kind == .rogerReport, "R+report to the Fox: \(e.plan?.message ?? "-")")
  // The Fox works others for two periods (didn't copy our R+report): we keep sending it.
  p(e, 505); p(e, 506, ["W2AA RR73; N0XX <KH1/KH7Z> -11"])
  check(e.plan?.kind == .rogerReport, "still R+report after a Fox period for others: \(e.plan?.message ?? "-")")
  p(e, 507); p(e, 508, ["N0XX RR73; W3BB <KH1/KH7Z> -07"])
  check(e.plan?.kind == .rogerReport, "still R+report after two Fox periods for others: \(e.plan?.message ?? "-")")
  p(e, 509); let ev = p(e, 510, ["KD0TST RR73; W2AA <KH1/KH7Z> -03"])
  check(logs(ev).count == 1, "logged on the Fox's RR73")
  check(e.plan == nil || e.plan?.kind != .seventyThree, "no 73 to a Fox: \(e.plan?.message ?? "-")")
}
// A Fox busy with others: keep calling (not 'moving on'), and stop after 5 minutes.
do { let e = engine(.hunt)
  p(e, 600, ["CQ KH1/KH7Z AH48", "W9XYZ RR73; K1ABC <KH1/KH7Z> -08"]); p(e, 601)
  var calls = 0
  for s in stride(from: 602, to: 640, by: 2) {
    p(e, s, ["A1AA RR73; B2BB <KH1/KH7Z> -05"]); if e.plan?.message.hasPrefix("KH1/KH7Z KD0TST") == true { calls += 1 }; p(e, s + 1)
  }
  check(calls >= 9 && calls <= 11, "kept calling the busy Fox about 5 minutes (10 calls in our periods): \(calls) calls")
  check(e.target == nil || !Calls.same(e.target!.call, "KH1/KH7Z"), "stopped after 5 minutes")
}

print(failures == 0 ? "ALL SEQUENCING TESTS PASSED" : "\(failures) FAILURES")

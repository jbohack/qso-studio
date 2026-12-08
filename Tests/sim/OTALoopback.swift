// Over-the-air loopback test of calling and decoding (dry: nothing reaches the radio). Build:
// swiftc -O -import-objc-header Sources/FTX/qs_engine.h -Xcc -I -Xcc Sources/FTX Sources/App/{FTX,Helpers,QSOEngine}.swift \
//   <this file copied as main.swift> <Sources/FTX objects> -o ota && ./ota   (needs WSJT-X's jt9)
import Foundation
// Over-the-air loopback: synthesized band audio (other stations + the DX + noise, at WSJT-X SNRs)
// goes through the app's decode path (jt9 + own decoder, JT9Decoder.merge) into QSOEngine. Each
// transmission QSO Studio plans is encoded as the app encodes it, mixed into the DX's noisy audio
// and decoded there by jt9 as the DX's WSJT-X would; the DX answers what it decoded.
setvbuf(stdout, nil, _IONBF, 0)
let ME = "KD0TST", MYGRID = "DM79lv"
let SR = 12_000.0
var rng = SystemRandomNumberGenerator()
func gauss() -> Float { let u = Double.random(in: 1e-12..<1, using: &rng), v = Double.random(in: 0..<1, using: &rng); return Float(sqrt(-2 * log(u)) * cos(2 * .pi * v)) }
let sigma: Float = 0.03

struct Sig { let msg: String; let freq: Int; let dt: Double; let snr: Double }
func synth(_ sigs: [Sig], mode: FTXMode) -> [Float] {
    var x = (0..<Int(mode.decodeAt * SR)).map { _ in sigma * gauss() }
    for s in sigs {
        guard let enc = FTXEncoder.tones(s.msg, mode: mode) else { print("   !! can't encode \(s.msg)"); continue }
        let a = FTXEncoder.audio(tones: enc.tones, mode: mode, baseHz: Double(s.freq), sampleRate: SR)
        // SNR in 2500 Hz: (A^2/2) / (sigma^2 * 2500/6000); synth amplitude is 1.
        let amp = Float(sqrt(2 * Double(sigma * sigma) * (2500.0 / 6000.0) * pow(10, s.snr / 10)))
        let off = Int((FTXMode.txStart + s.dt) * SR)
        for i in 0..<a.count where off + i >= 0 && off + i < x.count { x[off + i] += amp * a[i] }
    }
    return x
}

let jt9 = JT9Decoder()!
var ownDec: [FTXMode: FTXDecoder] = [.ft8: FTXDecoder(mode: .ft8), .ft4: FTXDecoder(mode: .ft4)]
var worstMs = 0
var times: [FTXMode: [Int]] = [:]

/// The app's period decode (Station.finishSlot), for QSO Studio's side.
func appDecode(_ x: [Float], mode: FTXMode, slot: Int, e: QSOEngine, txFreq: Int) -> [Decode] {
    var c = JT9Decoder.Context()
    c.myCall = ME; c.myGrid = MYGRID; c.dxCall = e.target?.call ?? ""; c.dxGrid = e.target?.grid ?? ""
    c.rxFreq = e.target?.freq ?? txFreq
    c.progress = { switch e.target?.step { case nil: return 0; case .calling?: return 1; case .report?: return 2
                   case .rogerReport?: return 3; case .rr73?: return 4; case .seventyThree?: return 5 } }()
    let t0 = Date()
    let j = jt9.decode(x, mode: mode, depth: 3, context: c, timeout: mode == .ft8 ? 1.1 : 0.75)
    let dec = ownDec[mode]!
    dec.setAP(myCall: ME, dxCall: c.dxCall, dxFreq: e.target?.freq)
    let own = dec.decode(x, depth: 2)
    let raw = j.map { JT9Decoder.merge(jt9: $0, own: own) } ?? own
    worstMs = max(worstMs, Int(Date().timeIntervalSince(t0) * 1000)); times[mode, default: []].append(Int(Date().timeIntervalSince(t0) * 1000))
    if j == nil { print("   !! jt9 failed or ran late: own decoder used") }
    return raw.map { Decode(slot: slot, mode: mode, snr: $0.snr, dt: $0.dt, freq: $0.freq, message: $0.text, dialHz: 14_074_000, ap: $0.ap) }
}

/// The DX: a WSJT-X operator. Decodes what it hears with jt9 (its own call and ours as context).
final class DX {
    let call: String, grid: String, freq: Int, dt: Double, snr: Double, parity: Int, caller: Bool
    var next: String?              // what it sends in its next period
    var logged = false, done = false
    var heardFromMe: [String] = []
    init(call: String, grid: String, freq: Int, dt: Double, snr: Double, parity: Int, caller: Bool) {
        self.call = call; self.grid = grid; self.freq = freq; self.dt = dt; self.snr = snr; self.parity = parity; self.caller = caller
        next = caller ? nil : (grid.isEmpty ? "CQ \(call)" : "CQ \(call) \(grid)")
    }
    func rpt(_ v: Int) -> String { String(format: "%+03d", max(-30, min(20, v))) }
    /// Our transmission arrives at the DX at `snrAtDX`.
    func hear(_ x: [Float], mode: FTXMode) {
        var c = JT9Decoder.Context(); c.myCall = call; c.myGrid = grid; c.dxCall = ME; c.dxGrid = "DM79"
        let d = jt9.decode(x, mode: mode, depth: 3, context: c, timeout: 5) ?? []
        for r in d {
            let t = r.text.split(separator: " ").map { String($0).replacingOccurrences(of: "<", with: "").replacingOccurrences(of: ">", with: "") }
            heardFromMe.append(r.text)
            if t.first == "CQ", t.count >= 2, t[1] == ME, caller, next == nil, !done { next = grid.isEmpty ? "\(ME) \(call)" : "\(ME) \(call) \(grid)" }
            guard t.count >= 2, t[0] == call, t[1] == ME else { continue }
            let p = t.count > 2 ? t[2] : ""
            if caller {
                if p.hasPrefix("-") || p.hasPrefix("+") { next = "\(ME) \(call) R\(rpt(r.snr))" }
                else if p == "RR73" || p == "RRR" { next = "\(ME) \(call) 73"; logged = true; done = true }
            } else {
                if Locator.isGrid(p) || t.count == 2 { next = "\(ME) \(call) \(rpt(r.snr))" }       // a call: report
                else if p.hasPrefix("R-") || p.hasPrefix("R+") { next = "\(ME) \(call) RR73"; logged = true }
                else if p == "73" { done = true; next = grid.isEmpty ? "CQ \(call)" : "CQ \(call) \(grid)" }
            }
        }
    }
    /// What it sends in slot s (nil: nothing).
    func send(_ s: Int) -> String? {
        guard s & 1 == parity, let m = next else { return nil }
        if caller && done { next = nil }   // its 73 goes once
        return m
    }
}

/// Other stations on the band: QSOs and CQs at -20..+10 dB, away from the DX and our Tx.
/// (Busy with each other: no CQs, so the DX is the only station QSO Studio may answer.)
let others = ["K1BCD FN42", "W8XYZ EN52", "N0AB EM48", "VE3ABC FN03", "EA7TL IM87", "JA2XX PM84", "G3ABC IO91",
              "K5TR EM10", "W6OP CM87", "DL2BBB JO62", "KH6LC BL01", "PY2XX GG66", "ZL1AB RF72", "VK2DX QF56"]
func background(_ s: Int, mode: FTXMode, avoid: [Int]) -> [Sig] {
    var out: [Sig] = []
    var f = 300
    for (i, o) in others.enumerated() {
        f += Int.random(in: 120...190)
        if avoid.contains(where: { abs($0 - f) < 120 }) { f += 150 }
        guard f < 2900 else { break }
        let p = o.split(separator: " ")
        let peer = others[(i + 3) % others.count].split(separator: " ")[0]
        let msg = [ "\(peer) \(p[0]) RR73", "\(peer) \(p[0]) \(p[1])", "\(peer) \(p[0]) -\(String(format: "%02d", i + 3))",
                    "\(peer) \(p[0]) R-\(String(format: "%02d", i + 5))", "\(peer) \(p[0]) RR73" ][(s + i) % 5]
        out.append(Sig(msg: msg, freq: f, dt: Double.random(in: -0.3...0.6), snr: Double.random(in: -20...8)))
    }
    return out
}

struct Result { let name: String; var ok: Bool; var periods: Int; var notes: [String] }
var results: [Result] = []

func scenario(_ name: String, mode: FTXMode, op: OpMode, dx: DX, snrAtDX: Double, manual: Bool = false, maxPeriods: Int = 14) {
    print("\n=== \(name)")
    let e = QSOEngine()
    e.settings.myCall = ME; e.settings.myGrid = MYGRID; e.settings.mode = op; e.settings.watchdogMinutes = 0
    let txFreq = 1500
    let ctx = EngineContext(band: "20m", dialHz: 14_074_000, mode: mode, txFreq: txFreq)
    if !manual { e.start(now: Date()) }
    let slot0 = mode.slot(at: Date().timeIntervalSince1970) + 2
    var logged: QSORecord?, wrongOnAir = 0, bgSent = 0, bgDecoded = 0, txs: [String] = []
    var periods = 0
    for s in slot0..<(slot0 + maxPeriods) {
        periods += 1
        let now = Date(timeIntervalSince1970: mode.start(ofSlot: s) + mode.decodeAt)
        if let p = e.plan, p.slot == s {
            guard let enc = FTXEncoder.tones(p.message, mode: mode) else { print("   !! can't encode our \(p.message)"); wrongOnAir += 1; break }
            txs.append(enc.normalized)
            let x = synth([Sig(msg: p.message, freq: txFreq, dt: 0, snr: snrAtDX)], mode: mode)
            let before = dx.heardFromMe.count
            dx.hear(x, mode: mode)
            let heard = dx.heardFromMe.dropFirst(before)
            let bare = { (m: String) in m.replacingOccurrences(of: "<", with: "").replacingOccurrences(of: ">", with: "") }
            let okAir = heard.contains { bare($0) == bare(enc.normalized) }
            if !okAir { wrongOnAir += 1 }
            print("   \(s % 100) TX  \(enc.normalized.padding(toLength: 24, withPad: " ", startingAt: 0)) DX decoded: \(heard.isEmpty ? "nothing" : heard.joined(separator: " | "))\(okAir ? "" : "  <-- MISMATCH")")
            _ = e.process(slot: s, decodes: [], heard: false, ctx: ctx, now: now)
            continue
        }
        let dxMsg = dx.send(s)
        let bg = background(s, mode: mode, avoid: [dx.freq, txFreq])
        var sigs = bg
        if let m = dxMsg { sigs.append(Sig(msg: m, freq: dx.freq, dt: dx.dt, snr: dx.snr)) }
        let x = synth(sigs, mode: mode)
        let decodes = appDecode(x, mode: mode, slot: s, e: e, txFreq: txFreq)
        bgSent += bg.filter { $0.snr >= -15 }.count
        bgDecoded += bg.filter { b in b.snr >= -15 && decodes.contains { abs($0.freq - b.freq) <= 4 } }.count
        let dxDec = decodes.first { abs($0.freq - dx.freq) <= 6 }
        print("   \(s % 100) RX  DX sent: \((dxMsg ?? "-").padding(toLength: 24, withPad: " ", startingAt: 0)) we decoded: \(dxDec.map { "\($0.message) (\($0.snr) dB, DT \(String(format: "%.1f", $0.dt))\($0.ap > 0 ? ", a\($0.ap)" : ""))" } ?? "nothing")   [\(decodes.count) decodes]")
        if manual && !e.running {
            if let d = dxDec, d.message.hasPrefix("CQ") {
                let ev = e.callManually(d, ctx: ctx, now: now)
                print("   double-click \"\(d.message)\" -> \(ev)")
            }
            continue
        }
        let ev = e.process(slot: s, decodes: decodes, heard: true, ctx: ctx, now: now)
        for v in ev { if case .logged(let r) = v { logged = r; print("   LOGGED \(r.call) sent \(r.sent) rcvd \(r.rcvd) grid \(r.grid)") } }
        if logged != nil && dx.logged && (dx.done || !e.running || e.target?.call != dx.call) { break }
    }
    var notes: [String] = []
    if let r = logged { notes.append("we logged \(r.call) \(r.sent)/\(r.rcvd)") } else { notes.append("we did NOT log") }
    notes.append(dx.logged ? "DX logged us" : "DX did NOT log us")
    if wrongOnAir > 0 { notes.append("\(wrongOnAir) Tx not decoded as sent") }
    if manual { notes.append(e.running ? "still running after QSO" : "stopped after QSO (one-shot)") }
    notes.append("other stations ≥ -15 dB decoded \(bgDecoded)/\(bgSent)")
    let ok = logged?.call == dx.call && dx.logged && wrongOnAir == 0 && (!manual || !e.running || e.target == nil)
    results.append(Result(name: name, ok: ok, periods: periods, notes: notes))
}

scenario("FT8 Hunt: answer a CQ (-12 dB, busy band)", mode: .ft8, op: .hunt,
         dx: DX(call: "W9XYZ", grid: "EN52", freq: 1840, dt: 0.3, snr: -12, parity: 0, caller: false), snrAtDX: -10)
scenario("FT8 Hunt: weak DX (-20 dB, needs AP)", mode: .ft8, op: .hunt,
         dx: DX(call: "JA1XX", grid: "PM95", freq: 900, dt: -0.2, snr: -20, parity: 0, caller: false), snrAtDX: -16)
scenario("FT8 Run: CQ, a station answers (-15 dB)", mode: .ft8, op: .run,
         dx: DX(call: "EA8TL", grid: "IL18", freq: 1320, dt: 0.1, snr: -15, parity: 1, caller: true), snrAtDX: -12)
scenario("FT8 manual: double-click a CQ while stopped", mode: .ft8, op: .hunt,
         dx: DX(call: "VE3QRP", grid: "FN03", freq: 2210, dt: 0.0, snr: -8, parity: 0, caller: false), snrAtDX: -8, manual: true)
scenario("FT4 Hunt: W1AW/4 (compound call, slow clock DT +0.8)", mode: .ft4, op: .hunt,
         dx: DX(call: "W1AW/4", grid: "", freq: 1726, dt: 0.8, snr: 5, parity: 0, caller: false), snrAtDX: -5, maxPeriods: 18)
scenario("FT4 Hunt: weak DX (-14 dB)", mode: .ft4, op: .hunt,
         dx: DX(call: "G4ABC", grid: "IO91", freq: 1100, dt: 0.1, snr: -14, parity: 1, caller: false), snrAtDX: -12, maxPeriods: 18)
scenario("FT4 Run: CQ, a station answers (-10 dB)", mode: .ft4, op: .run,
         dx: DX(call: "DL1AAA", grid: "JO62", freq: 2050, dt: 0.2, snr: -10, parity: 1, caller: true), snrAtDX: -10, maxPeriods: 18)

print("\n================ SUMMARY")
for r in results { print("\(r.ok ? "PASS" : "FAIL")  \(r.name): \(r.periods) periods; " + r.notes.joined(separator: "; ")) }
for (m, t) in times { print(m.rawValue, t); let v = t.sorted(); print("\(m.rawValue) decode ms: median \(v[v.count/2]), worst \(v.last!), over limit \(v.filter { $0 > (m == .ft8 ? 1100 : 750) }.count)/\(v.count)") }
print("worst decode time per period: \(worstMs) ms (deadline: FT8 ~1.1 s, FT4 ~0.75 s)")

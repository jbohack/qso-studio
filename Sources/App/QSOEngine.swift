import Foundation

/// How QSO Studio operates (the same choices as QSO Pilot).
enum OpMode: String, CaseIterable, Identifiable, Codable {
    case run, hunt, auto
    var id: String { rawValue }
    var label: String {
        switch self { case .run: "Run"; case .hunt: "Hunt"; case .auto: "Auto" }
    }
    var detail: String {
        switch self {
        case .run: "Call CQ and work whoever answers."
        case .hunt: "Answer other stations' CQs, new countries first, then the best signal."
        case .auto: "Hunts first. When there's nothing worth answering for a while, calls CQ for a few cycles, then goes back to answering. New countries are always answered."
        }
    }
}

/// The standard FT8/FT4 messages (WSJT-X's Tx1-Tx6).
enum TxKind: Int, Codable {
    case grid = 1, report, rogerReport, rr73, seventyThree, cq
    var label: String { "Tx\(rawValue)" }
}

/// One transmission: `slot` is the period it goes out in.
struct TxPlan: Equatable {
    let slot: Int
    let message: String
    let kind: TxKind
    let call: String?          // who it's for (nil for CQ)
}

/// A finished QSO, ready to log.
struct QSORecord: Equatable {
    let call: String
    let grid: String
    let sent: String
    let rcvd: String
    let start: Date
    let end: Date
    let band: String
    let mode: FTXMode
    let dialHz: UInt64
    let txFreq: Int
}

/// What the station knows that the sequencer needs (the log, country lookups and settings).
struct EngineContext {
    var band: String = ""
    var dialHz: UInt64 = 0
    var mode: FTXMode = .ft8
    var txFreq: Int = 1500
    /// Worked on this band (and digital mode) before.
    var workedOnBand: (String) -> Bool = { _ in false }
    /// Hunting priority: 3 new country, 2 new country on this band, 1 new grid on this band, 0 other.
    var tier: (_ call: String, _ grid: String?) -> Int = { _, _ in 0 }
    /// Whether a directed CQ ("CQ DX", "CQ EU", "CQ POTA"...) is for us.
    var directedForMe: (_ word: String, _ caller: String) -> Bool = { _, _ in false }
}

struct EngineSettings: Equatable {
    var myCall = ""
    var myGrid = ""
    var mode: OpMode = .hunt
    var cqParity = 0                 // 0: even (first), 1: odd
    var cqWord = ""                  // "" or a directed CQ word, e.g. "DX", "POTA"
    var maxCalls = 2                 // Tx1 calls / repeats before giving up (FT8): a 3rd call rarely gets an answer
    var maxCallsFT4 = 2
    var skipWorked = true            // no repeat QSOs: skip stations already worked on this band today (UTC)
    var autoQuietSlots = 4           // Auto: periods with nothing to answer before calling CQ
    var autoCQCycles = 3             // Auto: CQs before going back to hunting
    var minSNR = -24                 // don't answer CQs weaker than this
    var watchdogMinutes = 20         // stop after this long transmitting with no replies (0: off)

    var grid4: String { String(myGrid.prefix(4)) }
    func limit(_ m: FTXMode) -> Int { m == .ft4 ? maxCallsFT4 : maxCalls }
}

/// The QSO sequencer: decides, once a period, what (if anything) to transmit in the next one.
/// Pure logic (no clock, audio or radio), so it can be tested by feeding it decodes.
final class QSOEngine {
    enum Step: String { case calling, report, rogerReport, rr73, seventyThree }

    struct Target: Equatable {
        var call: String
        var grid: String
        var parity: Int             // the period parity they transmit on
        var freq: Int
        var snr: Int
        var sent = ""               // report we sent ("-07")
        var rcvd = ""               // report they sent us
        var start: Date
        var step: Step
        var tries = 0               // transmissions of the current message
        var busy = 0                // periods they spent answering someone else while we called
        var manual = false          // picked by the operator (a double-click): the automation leaves it alone
        var holdUntil = 0           // a manual call too late for its first period: the period it goes out in
        var freed = false           // a busy station we kept calling is free again: one more call was granted
        var answeredCQ: Bool        // we answered their CQ (vs. they answered ours)
    }

    enum Event: Equatable {
        case info(String)
        case logged(QSORecord)
        case started(String)
        case gaveUp(String)
        case watchdog
    }

    var settings = EngineSettings()
    private(set) var running = false
    private(set) var target: Target?
    private(set) var plan: TxPlan?
    private(set) var phase = "Stopped"
    private(set) var cqLeft = 0                       // Auto: CQ cycles still to call
    private(set) var lastQSO: QSORecord?

    private var quietSlots = 0
    /// Stations the automation won't pick (call) for a while: it gave up on them, or just logged
    /// them. Their replies to us are still answered.
    private var skipUntil: [String: Date] = [:]
    /// Stations the operator skipped: ignored completely for a while, replies included.
    private var ignoreUntil: [String: Date] = [:]
    /// Started by a double-click while stopped: one QSO, then stop (as in WSJT-X).
    private var oneShot = false
    /// A one-shot run has had a QSO going (a one-shot CQ stops only once one is over).
    private var oneShotHadTarget = false
    /// Stop as soon as no QSO is in progress (switching from automatic to manual).
    private var stopWhenIdle = false
    private var lastPlanAt = Date.distantPast
    private var busyCount: [String: Int] = [:]
    private var lastFinished: (call: String, at: Date, record: QSORecord)?
    private var lastReplyAt = Date()
    private var callers: [(decode: Decode, msg: Directed, seen: Int)] = []
    private var dupeNoted: [String: Date] = [:]
    private var rr73Repeats = 0
    /// When each call was last decoded without a-priori help: an AP decode "MYCALL X …" from a
    /// call never heard that way is usually false (the decoder assumed our call).
    private var heardAt: [String: Date] = [:]
    /// Stations heard sending several answers in one message ("A RR73; B <C> -05"): an FT8
    /// DXpedition Fox (or MSHV multi-stream). Worked as WSJT-X's Hound mode does.
    private var foxes: [String: Date] = [:]
    func isFox(_ call: String, now: Date = Date()) -> Bool { foxes[Calls.base(call)].map { now.timeIntervalSince($0) < 3600 } ?? false }
    /// QSOs finished in the last 3 minutes, by base call: repeats get RR73 again, never a 2nd log.
    private var recent: [String: (at: Date, record: QSORecord)] = [:]
    /// Mid-QSO give-ups: their repeats within 5 minutes resume the same QSO (grid, start, report
    /// kept), for one more round; after a second give-up they're left alone for 5 minutes.
    private var abandoned: [String: (t: Target, at: Date, rounds: Int)] = [:]

    /// A message addressed to someone: "TO FROM payload".
    struct Directed: Equatable {
        let to: String
        let from: String
        let payload: String        // grid, report, R-report, RR73, RRR, 73 or ""
        var grid: String? { Locator.isGrid(payload) ? payload : nil }
        var report: Int? { Report.parse(payload).flatMap { $0.roger ? nil : $0.value } }
        var rogerReport: Int? { Report.parse(payload).flatMap { $0.roger ? $0.value : nil } }
        var isSignoff: Bool { ["RR73", "RRR", "73"].contains(payload) }
    }

    /// Splits a decoded message into directed parts (two for "A RR73; B <C> -05").
    static func directed(_ message: String) -> [Directed] {
        let t = Calls.tokens(message)
        guard t.first != "CQ", t.first != "QRZ", t.first != "DE" else { return [] }
        if let semi = t.firstIndex(where: { $0.hasSuffix(";") }), semi == 1, t.count >= 5 {
            // Fox/Hound and MSHV multi-answer: "A RR73; B <C> -05" -> C sends RR73 to A and -05 to B.
            let fox = Calls.clean(t[3])
            return [Directed(to: Calls.clean(t[0]), from: fox, payload: "RR73"),
                    Directed(to: Calls.clean(t[2]), from: fox, payload: t.count > 4 ? t[4] : "")]
        }
        guard t.count >= 2, Calls.isCallsign(Calls.clean(t[0])), Calls.isCallsign(Calls.clean(t[1])) else { return [] }
        var payload = t.count >= 3 ? t[2] : ""
        if payload == "R", t.count >= 4 { payload = t[3] }             // "A B R FN42": roger + grid
        return [Directed(to: Calls.clean(t[0]), from: Calls.clean(t[1]), payload: payload)]
    }

    // MARK: Control

    func start(now: Date = Date(), oneShot: Bool = false) {
        running = true
        self.oneShot = oneShot
        oneShotHadTarget = false
        stopWhenIdle = false
        lastReplyAt = now
        quietSlots = 0
        cqLeft = settings.mode == .run ? Int.max : 0
        phase = "Starting at the next period"
    }

    /// Stops automation. The current transmission (if any) is the station's to halt.
    func stop(_ why: String = "Stopped") {
        running = false
        oneShot = false
        oneShotHadTarget = false
        stopWhenIdle = false
        target = nil
        plan = nil
        callers = []
        skipUntil = [:]                 // the automation's give-ups; the operator's skips stay
        busyCount = [:]
        phase = why
    }

    /// Whether the current run is a single QSO started by hand.
    var isOneShot: Bool { running && oneShot }

    /// Lets the QSO in progress finish, then stops (nothing in progress: stops now).
    func finishThenStop(_ why: String = "Stopped") {
        guard running else { return }
        if target == nil { stop(why) } else { stopWhenIdle = true; oneShot = true }
    }

    func setMode(_ m: OpMode) {
        settings.mode = m
        cqLeft = m == .run ? Int.max : 0
        quietSlots = 0
    }

    /// Abandons the current QSO (and skips that station for 10 minutes).
    func skip(now: Date = Date()) -> Event? {
        guard let t = target else { return nil }
        ignoreUntil[t.call] = now.addingTimeInterval(10 * 60)
        target = nil
        plan = nil
        return .gaveUp(t.call)
    }

    /// Starts a QSO by hand (a double-click on a decode), like WSJT-X. Returns no `.started`
    /// event when there's nothing to answer in that message. Started while stopped, it's one QSO:
    /// the engine stops when it's over.
    /// `earliest`: the first period a transmission can still start in (a double-click late in a
    /// period misses the next one); the call goes out in the first one of the right parity.
    func callManually(_ d: Decode, ctx: EngineContext, now: Date = Date(), earliest: Int? = nil) -> [Event] {
        var events: [Event] = []
        let me = settings.myCall
        var t: Target?
        if let cq = CQInfo.parse(d.message), !Calls.same(Calls.clean(cq.call), me) {
            t = Target(call: Calls.clean(cq.call), grid: cq.grid ?? "", parity: d.parity, freq: d.freq, snr: d.snr,
                       start: now, step: .calling, answeredCQ: true)
        } else if let m = Self.directed(d.message).first(where: { Calls.same($0.to, me) }), !Calls.same(m.from, me) {
            t = reply(to: m, decode: d, now: now) ?? finishing(m, decode: d, ctx: ctx, now: now, events: &events)
        } else if let m = Self.directed(d.message).first, Calls.isCallsign(m.from), !m.from.hasPrefix("<"),
                  !Calls.same(m.from, me) {
            t = Target(call: m.from, grid: m.grid ?? "", parity: d.parity, freq: d.freq, snr: d.snr,
                       start: now, step: .calling, answeredCQ: true)
        }
        guard var t else { return events }
        // Transmit in the next period of the opposite parity (a later one if that's too late).
        var next = d.slot + 1
        if let e = earliest, e > next { next += (e - next) + ((e - next) & 1) }
        t.manual = true
        t.holdUntil = next
        target = t
        skipUntil[t.call] = nil
        ignoreUntil[t.call] = nil
        events.append(.started(t.call))
        plan = message(for: t).map { TxPlan(slot: next, message: $0, kind: kind(for: t.step), call: t.call) }
        if plan != nil { lastPlanAt = now }
        target?.tries = 1
        lastReplyAt = now
        if !running { start(now: now, oneShot: true) }
        phase = describe(ctx: ctx)
        return events
    }

    /// A double-click on their R-report, RR73 or RRR: finish the QSO as WSJT-X does (RR73 or 73),
    /// logging it, with what we know of it (the QSO in progress, or the one just finished).
    private func finishing(_ m: Directed, decode d: Decode, ctx: EngineContext, now: Date, events: inout [Event]) -> Target? {
        let known: Target? = target.flatMap { Calls.same($0.call, m.from) ? $0 : nil }
            ?? lastFinished.flatMap { l in
                Calls.same(l.call, m.from)
                    ? Target(call: l.call, grid: l.record.grid, parity: d.parity, freq: d.freq, snr: d.snr, sent: l.record.sent,
                             rcvd: l.record.rcvd, start: l.record.start, step: .rr73, answeredCQ: false)
                    : nil
            }
        var t = known ?? Target(call: m.from, grid: m.grid ?? "", parity: d.parity, freq: d.freq, snr: d.snr,
                                start: now, step: .calling, answeredCQ: true)
        t.parity = d.parity
        t.freq = d.freq
        if t.sent.isEmpty { t.sent = Report.format(d.snr) }
        if let r = m.rogerReport {
            t.rcvd = Report.format(r)
            t.step = .rr73
        } else if m.payload == "RR73" || m.payload == "RRR" {
            t.step = .seventyThree
        } else {
            return nil                                         // 73: nothing to send
        }
        if let rec = logRecord(t, ctx: ctx, now: now) { events.append(.logged(rec)) }
        return t
    }

    // MARK: Each period

    /// Called after period `slot` is over (decoded, or transmitted in). Sets `plan` for `slot + 1`.
    /// `heard` is false when we couldn't listen in that period (we were transmitting, or no audio).
    func process(slot: Int, decodes: [Decode], heard: Bool, ctx: EngineContext, now: Date = Date()) -> [Event] {
        var events: [Event] = []
        let me = settings.myCall
        let next = slot + 1
        plan = nil
        for d in decodes where d.ap == 0 {
            if let cq = CQInfo.parse(d.message) { heardAt[Calls.base(cq.call)] = now }
            let parts = Self.directed(d.message)
            for m in parts { heardAt[Calls.base(m.from)] = now }
            if parts.count == 2 { foxes[Calls.base(parts[0].from)] = now }
        }
        if foxes.count > 200 { foxes = foxes.filter { now.timeIntervalSince($0.value) < 3600 } }
        if heardAt.count > 2000 { heardAt = heardAt.filter { now.timeIntervalSince($0.value) < 1800 } }
        guard running, !me.isEmpty else { phase = running ? "Set your callsign in Settings" : phase; return [] }
        skipUntil = skipUntil.filter { $0.value > now }
        if target != nil { oneShotHadTarget = true }
        ignoreUntil = ignoreUntil.filter { $0.value > now }
        // Notes older than 10 minutes count as none: drop them, or a days-long run keeps them all.
        if dupeNoted.count > 100 { dupeNoted = dupeNoted.filter { now.timeIntervalSince($0.value) <= 600 } }

        // A manual call made too late for its first period: nothing is decided until it's gone out
        // (silence before then isn't an answer missed). The plan is the deferred transmission.
        if let t = target, t.holdUntil >= next, let text = message(for: t) {
            plan = TxPlan(slot: t.holdUntil, message: text, kind: kind(for: t.step), call: t.call)
            phase = describe(ctx: ctx)
            return events
        }

        // Everything addressed to us this period.
        var toMe: [(Decode, Directed)] = []
        for d in decodes {
            for m in Self.directed(d.message) where Calls.same(m.to, me) && !Calls.same(m.from, me) && ignoreUntil[m.from] == nil {
                // An AP decode from a station we're not working, not heard unaided lately: likely false.
                if d.ap != 0, !Calls.same(m.from, target?.call ?? ""),
                   heardAt[Calls.base(m.from)].map({ now.timeIntervalSince($0) > 1800 }) ?? true { continue }
                toMe.append((d, m))
                FTXEncoder.remember(m.from)
            }
        }
        if !toMe.isEmpty { lastReplyAt = now }

        // 1. The QSO in progress.
        if var t = target, heard, slot & 1 == t.parity {
            let mine = toMe.first { Calls.same($0.1.from, t.call) }
            let busyBefore = t.busy
            if let (d, m) = mine {
                t.snr = d.snr
                t.freq = d.freq
                if let g = m.grid { t.grid = g }
                advance(&t, with: m, ctx: ctx, now: now, events: &events)
            } else if t.step == .calling, isFox(t.call, now: now) {
                // A Fox works several Hounds at once, so it always looks busy: keep calling, as
                // WSJT-X's Hound mode does, for up to 5 minutes (its Hound watchdog). Those periods
                // don't count as tries.
                if now.timeIntervalSince(t.start) > 300 {
                    events.append(.info("No answer from \(t.call) (Fox) in 5 minutes; stopped calling"))
                    events.append(.gaveUp(t.call))
                    target = nil
                    return finishPeriod(slot: slot, heard: heard, toMe: toMe, decodes: decodes, ctx: ctx, now: now, events: events)
                }
                t.tries = max(0, t.tries - 1)
                target = t
            } else if t.step == .calling, t.manual || (ctx.tier(t.call, t.grid.isEmpty ? nil : t.grid) >= 3 && t.busy < Self.maxBusyNewCountry),
                      decodes.contains(where: { d in
                Self.directed(d.message).contains { Calls.same($0.from, t.call) && !Calls.same($0.to, me) }
            }) {
                // A station you picked by hand, or a new country, is working someone else: keep
                // calling (they pick their next caller from those still calling). Those periods
                // don't count as tries. A new country busy for too long is left like any other.
                t.busy += 1
                t.tries = max(0, t.tries - 1)
                target = t
                if t.busy == 1 {
                    events.append(.info("\(t.call) is working someone else; still calling (\(t.manual ? "you picked them" : "new country"))"))
                }
            } else if t.step == .calling, decodes.contains(where: { d in
                Self.directed(d.message).contains { Calls.same($0.from, t.call) && !Calls.same($0.to, me) }
            }) {
                // They're working someone else: don't wait for them, go after another station now.
                // Left alone for 2 minutes (10 if it keeps happening); a later answer is still taken.
                let n = (busyCount[t.call] ?? 0) + 1
                busyCount[t.call] = n
                skipUntil[t.call] = now.addingTimeInterval(n > 1 ? 10 * 60 : 2 * 60)
                events.append(.info("\(t.call) is working someone else, moving on"))
                events.append(.gaveUp(t.call))
                target = nil
                return finishPeriod(slot: slot, heard: heard, toMe: toMe, decodes: decodes, ctx: ctx, now: now, events: events)
            } else if t.step == .report || t.step == .rogerReport, !isFox(t.call, now: now), decodes.contains(where: { d in
                Self.directed(d.message).contains { Calls.same($0.from, t.call) && !Calls.same($0.to, me) && !$0.isSignoff }
            }) {
                // Mid-QSO they went on to work someone else: after a second time, let them go.
                t.busy += 1
                if t.busy >= 2 {
                    events.append(.info("\(t.call) went on to work someone else; QSO not completed"))
                    events.append(.gaveUp(t.call))
                    target = nil
                    return finishPeriod(slot: slot, heard: heard, toMe: toMe, decodes: decodes, ctx: ctx, now: now, events: events)
                }
                target = t
            } else if t.step == .rr73 {
                // RR73 sent and logged; silence means they have it.
                target = nil
                return finishPeriod(slot: slot, heard: heard, toMe: toMe, decodes: decodes, ctx: ctx, now: now, events: events)
            }
            // A station we kept calling while it worked others is free again (calling CQ, say):
            // at least one more call before giving up, or we'd quit just as our chance comes.
            if target != nil, mine == nil, t.step == .calling, busyBefore > 0, t.busy == busyBefore, !t.freed {
                t.freed = true
                t.tries = min(t.tries, limit(for: t, ctx.mode) - 1)
            }
            if target != nil { target = t }
            if let tt = target, tt.step == .seventyThree, tt.tries >= 1, mine == nil {
                target = nil                                                 // 73 sent: done
            }
        }

        // Still waiting for a first answer and a new country calls CQ: go for that instead.
        if let t = target, t.step == .calling, !t.manual, heard, settings.mode != .run, ctx.tier(t.call, t.grid.isEmpty ? nil : t.grid) < 3,
           let dx = decodes.compactMap({ d -> (Decode, CQInfo)? in
               guard d.slot == slot, let cq = CQInfo.parse(d.message), !Calls.same(cq.call, t.call),
                     skipUntil[Calls.clean(cq.call)] == nil, d.snr >= settings.minSNR,
                     ctx.tier(Calls.clean(cq.call), cq.grid) >= 3 else { return nil }
               if let w = cq.directed, CQInfo.contestWords.contains(w) || !ctx.directedForMe(w, Calls.clean(cq.call)) { return nil }
               return (d, cq)
           }).max(by: { $0.0.snr < $1.0.snr }) {
            skipUntil[t.call] = now.addingTimeInterval(2 * 60)
            events.append(.info("New country \(Calls.clean(dx.1.call)) is calling CQ: leaving \(t.call) for it"))
            events.append(.gaveUp(t.call))
            target = nil
        }

        // Too many tries without progress. Once they've answered, the QSO is worth twice the
        // patience (WSJT-X never gives up on its own): repeats often get through.
        if let t = target, next & 1 != t.parity, t.tries >= limit(for: t, ctx.mode) {
            if t.step == .report || t.step == .rogerReport {
                let k = Calls.base(t.call)
                let prev = abandoned[k].flatMap { now.timeIntervalSince($0.at) < 300 ? $0.rounds : nil } ?? 0
                abandoned[k] = (t, now, prev + 1)
                if abandoned.count > 50 { abandoned = abandoned.filter { now.timeIntervalSince($0.value.at) < 300 } }
            }
            if t.step != .rr73 && t.step != .seventyThree {
                events.append(.info("No reply from \(t.call) after \(t.tries) tries"))
                events.append(.gaveUp(t.call))
                skipUntil[t.call] = now.addingTimeInterval(10 * 60)
            }
            target = nil
        }

        return finishPeriod(slot: slot, heard: heard, toMe: toMe, decodes: decodes, ctx: ctx, now: now, events: events)
    }

    /// Picks the next transmission once the QSO in progress (if any) has been handled.
    private func finishPeriod(slot: Int, heard: Bool, toMe: [(Decode, Directed)], decodes: [Decode], ctx: EngineContext,
                              now: Date, events: [Event]) -> [Event] {
        var events = events
        let next = slot + 1
        let nextParity = next & 1

        // Callers (answering our CQ, or calling us out of the blue), kept for two of their periods.
        callers = callers.filter { slot - $0.seen <= 2 && !Calls.same($0.msg.from, target?.call ?? "") }
        for (d, m) in toMe where !Calls.same(m.from, target?.call ?? "") {
            callers.removeAll { Calls.same($0.msg.from, m.from) }
            callers.append((d, m, slot))
        }
        // Someone is answering us while we're still calling a station that hasn't: take the
        // station that answered (unless the operator picked the one we're calling). Only one we'd
        // answer: a sign-off or a repeat caller already worked would drop them for nothing.
        if let t = target, t.step == .calling, !t.manual, settings.mode != .run,
           let c = callers.first(where: { c in
               guard c.seen == slot, let r = reply(to: c.msg, decode: c.decode, now: now) else { return false }
               if abandoned[Calls.base(r.call)].map({ now.timeIntervalSince($0.at) < 300 }) == true, r.step != .rr73 { return false }   // not over a fresh pick
               return r.step == .rr73 || !(settings.skipWorked && ctx.workedOnBand(r.call))
           }) {
            events.append(.info("\(c.msg.from) is answering you: leaving \(t.call) for them"))
            events.append(.gaveUp(t.call))
            target = nil
        }

        // Watchdog: transmitting for a long time and nobody answers. Time spent only listening
        // (nothing sent for two periods) doesn't count.
        if now.timeIntervalSince(lastPlanAt) > 2.5 * ctx.mode.period { lastReplyAt = now }
        if settings.watchdogMinutes > 0, now.timeIntervalSince(lastReplyAt) > Double(settings.watchdogMinutes) * 60 {
            stop("Stopped: no replies for \(settings.watchdogMinutes) minutes (Tx watchdog)")
            events.append(.watchdog)
            return events
        }

        if target != nil { oneShotHadTarget = true }
        // A one-shot QSO ends when its station is done; a one-shot CQ (Run) once a caller's QSO is.
        if target == nil && (stopWhenIdle || (oneShot && (settings.mode != .run || oneShotHadTarget))) {
            stop(lastQSO.map { Calls.same($0.call, lastFinished?.call ?? "") && now.timeIntervalSince(lastFinished?.at ?? .distantPast) < 120 } == true
                 ? "Done: \(lastFinished?.call ?? "") logged" : "Stopped")
            return events
        }
        if target == nil {
            pickNext(slot: slot, heard: heard, decodes: decodes, ctx: ctx, now: now, events: &events)
        }

        if var t = target {
            if nextParity != t.parity, let text = message(for: t) {
                plan = TxPlan(slot: next, message: text, kind: kind(for: t.step), call: t.call)
                lastPlanAt = now
                t.tries += 1
                target = t
            }
        } else if wantsCQ, nextParity == settings.cqParity {
            plan = TxPlan(slot: next, message: cqText, kind: .cq, call: nil)
            lastPlanAt = now
            if settings.mode == .auto { cqLeft -= 1 }
        }
        phase = describe(ctx: ctx, decodes: decodes)
        return events
    }

    /// Periods to keep calling a new country that's working someone else (a pileup).
    static let maxBusyNewCountry = 8

    /// Transmissions of one message before giving up: calls, or (mid-QSO) twice as many.
    func limit(for t: Target, _ mode: FTXMode) -> Int {
        (t.step == .calling && !t.manual) ? settings.limit(mode) : 2 * settings.limit(mode)
    }

    private var wantsCQ: Bool { settings.mode == .run || (settings.mode == .auto && cqLeft > 0) }

    var cqText: String {
        let w = settings.cqWord.trimmingCharacters(in: .whitespaces).uppercased()
        return (["CQ"] + (w.isEmpty ? [] : [w]) + [settings.myCall, settings.grid4]).joined(separator: " ")
    }

    private func pickNext(slot: Int, heard: Bool, decodes: [Decode], ctx: EngineContext, now: Date, events: inout [Event]) {
        // Callers first (including a station repeating its R-report after we finished: RR73 again): the best of those answering us (new countries, then signal).
        let ranked = callers.compactMap { c -> (Target, Int)? in
            guard (slot - c.seen) % 2 == 0, let t = reply(to: c.msg, decode: c.decode, now: now) else { return nil }
            // Already worked on this band today: don't start a repeat QSO (finishing one is fine).
            if settings.skipWorked, t.step != .rr73, ctx.workedOnBand(t.call) {
                if dupeNoted[t.call].map({ now.timeIntervalSince($0) > 600 }) ?? true {
                    dupeNoted[t.call] = now
                    events.append(.info("\(t.call) is calling again, but was already worked on this band today: not answering"))
                }
                return nil
            }
            return (t, ctx.tier(t.call, t.grid.isEmpty ? nil : t.grid) * 100 + c.decode.snr)
        }.sorted { $0.1 > $1.1 }
        if let (t, _) = ranked.first {
            callers.removeAll { Calls.same($0.msg.from, t.call) }
            target = t
            events.append(.started(t.call))
            if t.step == .rr73, let rec = logRecord(t, ctx: ctx, now: now) {
                events.append(.logged(rec))
            }
            return
        }

        // Hunting: answer the best CQ heard this period.
        guard settings.mode != .run else { return }
        let cqs = decodes.compactMap { d -> (Decode, CQInfo, Int)? in
            guard d.slot == slot, let cq = CQInfo.parse(d.message) else { return nil }
            let call = Calls.clean(cq.call)
            guard !Calls.same(call, settings.myCall), skipUntil[call] == nil, ignoreUntil[call] == nil,
                  d.snr >= settings.minSNR else { return nil }
            if let w = cq.directed {
                guard !CQInfo.contestWords.contains(w), ctx.directedForMe(w, call) else { return nil }
            }
            let tier = ctx.tier(call, cq.grid)
            if settings.skipWorked && ctx.workedOnBand(call) { return nil }
            return (d, cq, tier)
        }.sorted { ($0.2 * 100 + $0.0.snr) > ($1.2 * 100 + $1.0.snr) }

        if settings.mode == .auto {
            if cqs.isEmpty {
                if cqLeft <= 0 && heard { quietSlots += 1 }
                if cqLeft <= 0, quietSlots >= settings.autoQuietSlots {
                    cqLeft = settings.autoCQCycles
                    quietSlots = 0
                    events.append(.info("Nothing new to answer, calling CQ for \(settings.autoCQCycles) cycles"))
                }
                return
            }
            // While calling CQ, only a new country interrupts.
            if cqLeft > 0, cqs[0].2 < 2 { return }
            quietSlots = 0
        }
        guard let (d, cq, tier) = cqs.first else { return }
        target = Target(call: Calls.clean(cq.call), grid: cq.grid ?? "", parity: d.parity, freq: d.freq, snr: d.snr,
                        start: now, step: .calling, answeredCQ: true)
        if settings.mode == .auto { cqLeft = 0 }
        events.append(.started(target!.call))
        if tier >= 2 { events.append(.info("New country: calling \(target!.call)")) }
    }

    /// A first answer to someone calling us.
    private func reply(to m: Directed, decode d: Decode, now: Date) -> Target? {
        var t = Target(call: m.from, grid: m.grid ?? "", parity: d.parity, freq: d.freq, snr: d.snr,
                       start: now, step: .report, answeredCQ: false)
        t.sent = Report.format(d.snr)
        if m.grid != nil || m.payload.isEmpty {
            t.step = .report                                   // they sent their grid: send a report (Tx2)
        } else if let r = m.report {
            t.rcvd = Report.format(r)
            t.step = .rogerReport                              // they sent a report: R + ours (Tx3)
        } else if let r = m.rogerReport, let last = recent[Calls.base(m.from)].map({ (call: $0.record.call, at: $0.at, record: $0.record) }),
                  now.timeIntervalSince(last.at) < 180 {
            t = Target(call: m.from, grid: last.record.grid, parity: d.parity, freq: d.freq, snr: d.snr,
                       sent: last.record.sent, rcvd: Report.format(r), start: last.record.start, step: .rr73,
                       answeredCQ: false)
        } else {
            return nil                                         // sign-offs and R-reports from nowhere
        }
        if let a = abandoned[Calls.base(m.from)], now.timeIntervalSince(a.at) < 300, t.step != .rr73 {   // same QSO, resumed
            if a.rounds >= 2 { return nil }                    // given up on twice: let them go
            if t.grid.isEmpty { t.grid = a.t.grid }
            t.start = a.t.start
            if !a.t.sent.isEmpty { t.sent = a.t.sent }
        }
        return t
    }

    /// Their next message in the QSO.
    private func advance(_ t: inout Target, with m: Directed, ctx: EngineContext, now: Date, events: inout [Event]) {
        let before = t.step
        switch t.step {
        case .calling:
            if let r = m.report {
                t.rcvd = Report.format(r); t.sent = Report.format(t.snr); t.step = .rogerReport
            } else if let r = m.rogerReport {
                // They skipped ahead (they have a report from us from earlier).
                t.rcvd = Report.format(r); if t.sent.isEmpty { t.sent = Report.format(t.snr) }; t.step = .rr73
            } else if m.grid != nil || m.payload.isEmpty {
                t.sent = Report.format(t.snr); t.step = .report
            } else if m.isSignoff, !t.rcvd.isEmpty {
                t.step = .seventyThree
            }
        case .report:
            if let r = m.rogerReport { t.rcvd = Report.format(r); t.step = .rr73 }
            else if let r = m.report { t.rcvd = Report.format(r); t.step = .rogerReport }
            else if m.isSignoff, !t.rcvd.isEmpty { t.step = .seventyThree }
        case .rogerReport:
            if m.payload == "RR73" || m.payload == "RRR" || m.payload == "73" { t.step = .seventyThree }
            else if let r = m.rogerReport { t.rcvd = Report.format(r); t.step = .rr73 }
        case .rr73:
            if m.rogerReport != nil, rr73Repeats < 2 { rr73Repeats += 1; t.tries = 0 }   // didn't copy RR73: once more
            else if m.isSignoff { target = nil; t.tries = Int.max; return }
        case .seventyThree:
            // They didn't copy our RR73 and sent RRR again: our 73 once more. Their 73/RR73: done.
            if m.payload != "RRR" { target = nil; t.tries = Int.max; return }
        }
        if t.step != before {
            t.tries = 0
            t.busy = 0                                   // busy periods while calling don't count against the QSO
            if t.step == .rr73 { rr73Repeats = 0 }
            // Log when we send RR73 (we have their roger), or when they sign off after our roger.
            if t.step == .rr73 || (t.step == .seventyThree && before != .rr73) {
                if let rec = logRecord(t, ctx: ctx, now: now) { events.append(.logged(rec)) }
            }
            if t.step == .seventyThree && ((m.payload == "73" && before != .rogerReport) || isFox(t.call, now: now)) {
                // They sent 73 after our RR73: nothing more to send. A Fox's RR73 ends it too: a
                // Hound sends no 73 (as in WSJT-X).
                target = nil; t.tries = Int.max
            }
        }
    }

    private func logRecord(_ t: Target, ctx: EngineContext, now: Date) -> QSORecord? {
        if let l = recent[Calls.base(t.call)], l.record.band == ctx.band, l.record.mode == ctx.mode,
           now.timeIntervalSince(l.at) < 180 { return nil }                                       // already logged
        let rec = QSORecord(call: t.call, grid: t.grid, sent: t.sent, rcvd: t.rcvd, start: t.start, end: now,
                            band: ctx.band, mode: ctx.mode, dialHz: ctx.dialHz, txFreq: ctx.txFreq)
        lastFinished = (t.call, now, rec)
        recent = recent.filter { now.timeIntervalSince($0.value.at) < 180 }
        recent[Calls.base(t.call)] = (now, rec)
        lastQSO = rec
        skipUntil[t.call] = now.addingTimeInterval(10 * 60)
        return rec
    }

    func message(for t: Target) -> String? {
        let me = settings.myCall
        switch t.step {
        case .calling: return "\(t.call) \(me) \(settings.grid4)"
        case .report: return "\(t.call) \(me) \(t.sent)"
        case .rogerReport: return "\(t.call) \(me) R\(t.sent)"
        case .rr73: return "\(t.call) \(me) RR73"
        case .seventyThree: return "\(t.call) \(me) 73"
        }
    }

    private func kind(for s: Step) -> TxKind {
        switch s {
        case .calling: .grid; case .report: .report; case .rogerReport: .rogerReport
        case .rr73: .rr73; case .seventyThree: .seventyThree
        }
    }

    private func describe(ctx: EngineContext, decodes: [Decode] = []) -> String {
        guard running else { return phase }
        if let t = target {
            let n = "\(min(t.tries, limit(for: t, ctx.mode)))/\(limit(for: t, ctx.mode))"
            switch t.step {
            case .calling: return "Calling \(t.call) (\(n))"
            case .report: return "Sending \(t.call) a report (\(n))"
            case .rogerReport: return "Sending \(t.call) R\(t.sent) (\(n))"
            case .rr73: return "Sending \(t.call) RR73: logged"
            case .seventyThree: return "Sending \(t.call) 73: logged"
            }
        }
        if plan?.kind == .cq {
            return settings.mode == .auto ? "Calling CQ (\(max(0, cqLeft)) more)" : "Calling CQ"
        }
        if wantsCQ { return "Calling CQ" }
        let cqs = decodes.filter { CQInfo.parse($0.message) != nil }.count
        return cqs == 0 ? "Listening for CQs" : "Listening for CQs: \(cqs) heard, none new to answer"
    }
}

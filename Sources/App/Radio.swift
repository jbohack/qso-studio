import Foundation
import AppKit

/// The last open CAT port, so a crash or a kill can still unkey the radio.
private var catFD: Int32 = -1

/// "TX0;" in a fixed buffer: a signal handler mustn't allocate (the crash may be inside malloc).
private var unkeyBytes: (UInt8, UInt8, UInt8, UInt8) = (0x54, 0x58, 0x30, 0x3B)

/// "FA<receive dial>;" while the dial is moved for split, so a crash mid-transmission can still
/// put the dial back (set before the move, under the radio's lock).
private var restoreBytes: (UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8, UInt8) = (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
private var restoreArmed: Int32 = 0

private func writeUnkey() {
    guard catFD >= 0 else { return }
    _ = withUnsafePointer(to: &unkeyBytes) { write(catFD, $0, 4) }
    if restoreArmed != 0 {
        tcdrain(catFD)
        var pause = timespec(tv_sec: 0, tv_nsec: 100_000_000)   // the FT-991 wants a moment after TX0
        nanosleep(&pause, nil)
        _ = withUnsafePointer(to: &restoreBytes) { write(catFD, $0, 12) }
    }
    tcdrain(catFD)
}

private func unkeyAndExit(_ sig: Int32) {
    writeUnkey()
    signal(sig, SIG_DFL)
    raise(sig)
}

/// Yaesu FT-991 / FT-991A (and most newer Yaesu rigs: FT-710, FTdx10, FTdx101) over CAT.
/// Never connects by itself: the port is opened only when you press Connect, and not while
/// WSJT-X is running (it owns the radio then).
final class Radio: ObservableObject {
    enum State: Equatable {
        case disconnected, connected(String), failed(String)
        var isConnected: Bool { if case .connected = self { true } else { false } }
    }

    @Published private(set) var state: State = .disconnected
    @Published private(set) var dialHz: UInt64 = 0
    @Published private(set) var transmitting = false
    @Published private(set) var powerW: Int?
    @Published private(set) var swr: Double?
    /// The radio's power-output and ALC meters while transmitting, 0-100 % of the meter scale.
    @Published private(set) var poMeter: Int?
    @Published private(set) var alcMeter: Int?
    /// The highest readings during the current (or last) transmission.
    struct TxPeaks { var po = 0, alc = 0; var swr: Double?; var readings = 0 }
    private(set) var txPeaks = TxPeaks()
    /// The radio's antenna tuner is tuning (CAT "AC" answers P3 = 2).
    @Published private(set) var tunerTuning = false
    /// The radio is transmitting without QSO Studio keying it ("TX" answers 2): its tuner tuning,
    /// MOX, or the mic's PTT.
    @Published private(set) var transmittingOnItsOwn = false
    @Published private(set) var rigID = ""

    private let queue = DispatchQueue(label: "qsostudio.cat", qos: .userInteractive)
    /// Test mode: no serial port at all; "PTT" only flips `transmitting`.
    private(set) var simulated = false
    private var fd: Int32 = -1
    private var poll: DispatchSourceTimer?
    private var pollFast = false                    // on the CAT queue: polling every 0.25 s
    private var fastUntil = Date.distantPast        // on the CAT queue
    /// Guards serial writes and the PTT line state, which any thread may touch.
    private let io = NSLock()
    private var lineKeyed = false                   // guarded by io
    private var lineDeadline: Date?                 // guarded by io
    private var unkeyedAt = Date.distantPast        // guarded by io
    private var tunerSince: Date?                   // guarded by io: when the tuner was first seen tuning
    private var ownTx = false                       // guarded by io
    /// Split operation, "Fake It" as in WSJT-X (Settings › Radio › Split operation): while
    /// transmitting, the dial is moved by `splitShift` Hz (a multiple of 500) so the Tx audio stays
    /// between 1500 and 2000 Hz, and moved back for receiving. All guarded by io.
    private var splitShift = 0
    private var rxDial: UInt64 = 0                  // the receive dial to come back to
    private var shiftGen = 0                        // bumped on every move: a poll's FA read across one is dropped
    private var movedAt = Date.distantPast          // the radio may answer FA with the old dial just after a move
    private var restorePending = false              // moved back but not yet read back: don't learn the dial
    private var splitFailed = false                 // the radio didn't follow a move: no split until reconnected
    /// Told (on the main thread) when the radio didn't follow a split dial move, or refused to tune.
    var onSplitProblem: ((String) -> Void)?
    private static let restoreKey = "splitRestoreDialHz"   // survives a kill mid-transmission

    /// The receive dial is known and the radio follows split moves, so a transmission can use split.
    var splitReady: Bool {
        io.lock(); defer { io.unlock() }
        return !simulated && fd >= 0 && rxDial > 0 && !splitFailed
    }

    private static func faCommand(_ hz: UInt64) -> String { String(format: "FA%09llu;", hz) }

    /// Arms (or clears) the crash-time restore of the receive dial. The caller holds `io`.
    private func armRestore(_ hz: UInt64?) {
        if let hz {
            let b = Array(Self.faCommand(hz).utf8)
            withUnsafeMutableBytes(of: &restoreBytes) { for i in 0..<min(12, b.count) { $0[i] = b[i] } }
            restoreArmed = 1
            UserDefaults.standard.set(Int64(hz), forKey: Self.restoreKey)
        } else {
            restoreArmed = 0
            UserDefaults.standard.removeObject(forKey: Self.restoreKey)
        }
    }

    /// Unkeys and, if the dial was moved for split, moves it back: right away when the port is
    /// about to close, otherwise 0.1 s later (the FT-991 can miss a frequency change sent right
    /// after TX0) and read back. The caller holds `io`.
    private func unkeyLocked(immediate: Bool = false) {
        _ = sendLocked("TX0;")
        guard splitShift != 0 else { return }
        splitShift = 0; shiftGen += 1; movedAt = Date()
        if immediate {
            if rxDial > 0 { usleep(100_000); _ = sendLocked(Self.faCommand(rxDial)) }
            armRestore(nil)
            return
        }
        restorePending = true
        queue.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.restoreDial(attempt: 1) }
    }

    /// Puts the dial back to the receive dial and checks it took (on the CAT queue).
    private func restoreDial(attempt: Int) {
        io.lock()
        guard fd >= 0, !lineKeyed, splitShift == 0, rxDial > 0 else { restorePending = false; io.unlock(); return }
        let want = rxDial
        _ = sendLocked(Self.faCommand(want)); shiftGen += 1; movedAt = Date()
        io.unlock()
        let got = command("FA;").flatMap { Self.number($0, "FA") }
        io.lock()
        let stillIdle = !lineKeyed && splitShift == 0
        if got == want || !stillIdle {
            if got == want { armRestore(nil) }
            restorePending = false
            io.unlock()
            return
        }
        io.unlock()
        if attempt < 3 {
            queue.asyncAfter(deadline: .now() + 0.2) { [weak self] in self?.restoreDial(attempt: attempt + 1) }
        } else {
            io.lock(); restorePending = false; splitFailed = true; io.unlock()
            let msg = String(format: "The radio didn't go back to %.3f MHz after transmitting (split): check its dial. Split is off until the radio reconnects.", Double(want) / 1e6)
            DispatchQueue.main.async { [weak self] in self?.onSplitProblem?(msg) }
        }
    }

    /// Checks a split move before keying took; once more if not, then gives up on this
    /// transmission (on the CAT queue).
    private func verifyMove(_ shift: Int, attempt: Int) {
        io.lock()
        guard fd >= 0, lineKeyed, splitShift == shift, rxDial > 0 else { io.unlock(); return }
        let want = UInt64(Int64(rxDial) + Int64(shift))
        io.unlock()
        let got = command("FA;").flatMap { Self.number($0, "FA") }
        guard got != want else { return }
        io.lock()
        guard lineKeyed, splitShift == shift else { io.unlock(); return }
        if attempt < 2 {
            _ = sendLocked(Self.faCommand(want)); shiftGen += 1; movedAt = Date()
            io.unlock()
            queue.asyncAfter(deadline: .now() + 0.08) { [weak self] in self?.verifyMove(shift, attempt: attempt + 1) }
            return
        }
        // Off frequency: don't let the signal go out there.
        lineKeyed = false; lineDeadline = nil; unkeyedAt = Date()
        splitFailed = true
        unkeyLocked()
        io.unlock()
        DispatchQueue.main.async { [weak self] in
            self?.transmitting = false
            self?.onSplitProblem?("The radio didn't move its dial for split, so that transmission was stopped. Split is off until the radio reconnects.")
        }
    }

    /// True while the radio is busy transmitting by itself (its tuner, say): QSO Studio mustn't key
    /// over it. A tuner that still reads "tuning" after 30 s no longer holds transmissions back.
    var busyOnItsOwn: Bool {
        io.lock(); defer { io.unlock() }
        return ownTx || (tunerSince.map { Date().timeIntervalSince($0) < 30 } ?? false)
    }
    private static var handlersInstalled = false
    /// Bumped by every connect and disconnect (main thread): a connect that finishes after a
    /// disconnect, or after a newer connect, mustn't mark the radio connected.
    private var generation = 0

    static func ports() -> [String] {
        let dev = (try? FileManager.default.contentsOfDirectory(atPath: "/dev")) ?? []
        return dev.filter { $0.hasPrefix("cu.") && !$0.contains("Bluetooth") && !$0.contains("debug-console") }
            .map { "/dev/" + $0 }.sorted()
    }

    /// Main thread. Scanning every running app's name and path took ~10% of the main thread (it's
    /// asked every 3 s): scanned once, then kept up to date as apps launch and quit.
    static var wsjtxRunning: Bool { WSJTXWatch.shared.running }

    private final class WSJTXWatch {
        static let shared = WSJTXWatch()
        private(set) var running = WSJTXWatch.scan()
        private var observers: [NSObjectProtocol] = []

        init() {
            let nc = NSWorkspace.shared.notificationCenter
            observers = [NSWorkspace.didLaunchApplicationNotification, NSWorkspace.didTerminateApplicationNotification].map { name in
                nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] n in
                    guard let app = n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication,
                          Self.isWSJTX(app) else { return }
                    // Two copies can run: on a quit, count what's left (not the one quitting).
                    self?.running = name == NSWorkspace.didLaunchApplicationNotification
                        || NSWorkspace.shared.runningApplications.contains { $0 != app && Self.isWSJTX($0) }
                }
            }
        }

        static func isWSJTX(_ a: NSRunningApplication) -> Bool {
            a.bundleIdentifier == "org.k1jt.wsjtx" || (a.localizedName ?? "").lowercased() == "wsjtx"
                || a.executableURL?.lastPathComponent == "wsjtx"
        }
        static func scan() -> Bool { NSWorkspace.shared.runningApplications.contains(where: isWSJTX) }
    }

    // MARK: Connect

    /// For dry runs (QSOSTUDIO_SIMULATE=1): behaves as connected, never touches a port.
    func simulate(dialHz: UInt64) {
        simulated = true
        self.dialHz = dialHz
        rigID = "Simulated radio"
        state = .connected(rigID)
    }

    func connect(port: String, baud: Int) {
        guard !Self.wsjtxRunning else {
            state = .failed("WSJT-X is running and owns the radio. Quit WSJT-X first.")
            return
        }
        Self.installSafetyHandlers()
        generation += 1
        let gen = generation
        queue.async { [weak self] in
            guard let self else { return }
            let result = self.open(port: port, baud: baud)
            let id = result == nil ? self.command("ID;") : nil
            DispatchQueue.main.async {
                guard gen == self.generation else { return }    // superseded: its port is closed (or reused) by then
                if let err = result {
                    self.state = .failed(err)
                } else if id == nil {
                    self.queue.async { self.closePort() }
                    self.state = .failed("No answer from the radio on \(URL(fileURLWithPath: port).lastPathComponent) at \(baud) baud")
                } else {
                    self.rigID = Self.model(id ?? "")
                    self.state = .connected(self.rigID)
                    self.startPolling()
                }
            }
        }
    }

    func disconnect() {
        if simulated { simulated = false; state = .disconnected; return }
        generation += 1
        poll?.cancel(); poll = nil
        tunerTuning = false; transmittingOnItsOwn = false
        io.lock(); ownTx = false; tunerSince = nil; io.unlock()
        queue.async { [weak self] in
            guard let self else { return }
            if self.fd >= 0 { self.io.lock(); self.unkeyLocked(immediate: true); self.io.unlock() }
            self.closePort()
        }
        state = .disconnected
        transmitting = false
        dialHz = 0
    }

    // MARK: Commands

    func setDial(_ hz: UInt64) {
        guard state.isConnected else { return }
        if simulated { dialHz = hz; return }
        queue.async { [weak self] in
            guard let self else { return }
            // Mid-transmission with the dial moved for split: keep the move, come back to `hz`.
            self.io.lock()
            self.rxDial = hz; self.shiftGen += 1; self.movedAt = Date()
            let moved = self.splitShift
            _ = self.sendLocked(String(format: "FA%09llu;", UInt64(Int64(hz) + Int64(moved))))
            self.io.unlock()
            _ = self.send("MD0C;")                        // DATA-USB
            let dial = self.command("FA;").flatMap { Self.number($0, "FA") }.map { UInt64(max(0, Int64($0) - Int64(moved))) }
            DispatchQueue.main.async { [weak self] in if let dial, dial != self?.dialHz { self?.dialHz = dial } }
        }
    }

    /// Keys or unkeys the transmitter. `maxSeconds` is a hard limit: the radio is unkeyed then
    /// even if nothing else does it.
    func ptt(_ on: Bool, maxSeconds: Double = 16, splitShift: Int = 0) {
        guard state.isConnected || !on else { return }
        keyLine(on, maxSeconds: maxSeconds, splitShift: splitShift)
    }

    /// Keys or unkeys right now, from any thread. The command goes straight to the radio rather
    /// than waiting behind polling (a poll can wait up to 0.4 s for an answer), so the transmitter
    /// is keyed when the audio starts, as WSJT-X does.
    /// With `splitShift` (split, Fake It), the dial is moved by that many Hz before keying, as
    /// WSJT-X does, and back after unkeying.
    func keyLine(_ on: Bool, maxSeconds: Double = 16, splitShift shift: Int = 0) {
        // State and command together under one lock, so two threads keying and unkeying at once
        // can't leave the radio keyed with no watchdog deadline.
        io.lock()
        if on, !simulated, shift != 0, rxDial == 0 || splitFailed {
            // The audio was made for a moved dial that can't be moved now: sending it unmoved
            // would put the signal up to 1.5 kHz off. Don't key.
            io.unlock()
            DispatchQueue.main.async { [weak self] in
                self?.onSplitProblem?("Transmission skipped: the radio's dial couldn't be moved for split.")
            }
            return
        }
        let wasKeyed = lineKeyed
        lineKeyed = on
        lineDeadline = on ? Date().addingTimeInterval(maxSeconds) : nil
        if !on { unkeyedAt = Date() }
        if !simulated {
            if on {
                // The dial first, then PTT: the radio never transmits while its frequency changes.
                let move = shift != splitShift
                if move {
                    if wasKeyed { _ = sendLocked("TX0;"); usleep(100_000) }
                    _ = sendLocked(Self.faCommand(UInt64(Int64(rxDial) + Int64(shift))))
                    splitShift = shift; shiftGen += 1; movedAt = Date()
                    restorePending = false
                }
                _ = sendLocked("TX1;")
                if move {
                    if shift != 0 { armRestore(rxDial) } else { armRestore(nil) }
                    queue.asyncAfter(deadline: .now() + 0.08) { [weak self] in self?.verifyMove(shift, attempt: 1) }
                }
            } else {
                unkeyLocked()
            }
        }
        io.unlock()
        let update = { [weak self] in
            guard let self else { return }
            if on && !self.transmitting { self.txPeaks = TxPeaks() }
            if self.transmitting != on { self.transmitting = on }    // unkeyed several times per Tx: publish once
        }
        if Thread.isMainThread { update() } else { DispatchQueue.main.async(execute: update) }
    }

    /// Starts the radio's automatic antenna tuner (it transmits briefly to tune).
    func autoTune() {
        guard state.isConnected, !simulated else { return }
        queue.async { [weak self] in
            guard let self else { return }
            // "AC00x;": x = 0 tuner off, 1 on. The FT-991A ignores "start tuning" with its tuner
            // switched off, so switch it on first (that's what pressing Antenna Tuner asks for).
            if let r = self.command("AC;"), r.hasPrefix("AC"), r.count >= 6, Array(r)[4] == "0" {
                _ = self.send("AC001;")
                usleep(300_000)
            }
            let accepted = self.sendChecked("AC002;")
            self.pollFaster(for: 10)
            if !accepted {
                DispatchQueue.main.async { [weak self] in
                    self?.onSplitProblem?("The radio refused to start its antenna tuner. Check its screen (on 2 m and 70 cm the FT-991A has no tuner).")
                }
            }
        }
    }

    /// Sends a command that normally has no answer; false if the radio answers "?;" (rejected).
    private func sendChecked(_ cmd: String) -> Bool {
        guard fd >= 0 else { return false }
        tcflush(fd, TCIFLUSH)
        guard send(cmd) else { return false }
        var out = [UInt8](), buf = [UInt8](repeating: 0, count: 16)
        let deadline = Date().addingTimeInterval(0.25)
        while Date() < deadline {
            let n = read(fd, &buf, buf.count)
            if n > 0 { out += buf[0..<n]; if out.last == UInt8(ascii: ";") { break } }
            else if n < 0 && errno != EINTR && errno != EAGAIN { break }
        }
        return String(decoding: out, as: UTF8.self) != "?;"
    }

    /// Polls every 0.25 s for a while (an antenna tuner retuning from memory can be done in
    /// under a second), then back to once a second.
    func pollFaster(for seconds: Double) {
        queue.async { [weak self] in
            guard let self else { return }
            self.fastUntil = max(self.fastUntil, Date().addingTimeInterval(seconds))
            if !self.pollFast { self.pollFast = true; self.poll?.schedule(deadline: .now() + 0.1, repeating: 0.25) }
        }
    }

    // MARK: Polling

    private func startPolling() {
        poll?.cancel()                              // never two pollers (and two watchdogs)
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.2, repeating: 1.0)
        var n = 0
        var acMisses = 0, txMisses = 0, ownStreak = 0      // models that don't answer AC or TX stop being asked
        t.setEventHandler { [weak self] in
            guard let self, self.fd >= 0 else { return }
            n += 1
            // PTT watchdog.
            self.io.lock()
            let expired = self.lineDeadline.map { Date() > $0 } ?? false
            if expired { self.lineKeyed = false; self.lineDeadline = nil; self.unkeyLocked() }
            let gen0 = self.shiftGen
            let keyed = self.lineKeyed
            let settled = Date().timeIntervalSince(self.unkeyedAt) > 1.5   // our own Tx has fully ended
            self.io.unlock()
            if expired { DispatchQueue.main.async { if self.transmitting { self.transmitting = false } } }
            let fa = self.command("FA;").flatMap { Self.number($0, "FA") }
            // The receive dial: FA less any split move, and only if no move happened during the read.
            self.io.lock()
            let sameMove = self.shiftGen == gen0 && Date().timeIntervalSince(self.movedAt) > 0.6 && !self.restorePending
            let moved = self.splitShift
            var dial = sameMove ? fa.map { UInt64(max(0, Int64($0) - Int64(moved))) } : nil
            if n == 1, let f = fa, !keyed, moved == 0,
               let saved = (UserDefaults.standard.object(forKey: Self.restoreKey) as? NSNumber)?.uint64Value {
                // Quit or killed mid-transmission with the dial moved for split: put it back
                // (only if it's within a split move of where it was).
                if f != saved, abs(Int64(f) - Int64(saved)) <= 1500 {
                    _ = self.sendLocked(Self.faCommand(saved)); self.shiftGen += 1; self.movedAt = Date()
                    dial = nil
                }
                self.armRestore(nil)
            }
            if let dial, moved == 0 { self.rxDial = dial }
            self.io.unlock()
            // The antenna tuner: "AC00x;", x = 0 off, 1 on, 2 tuning. A miss counts only when FA
            // was answered: a radio that's off (or busy) for a few polls mustn't lose these for good.
            var tunerNow = false
            if acMisses < 3 {
                if let r = self.command("AC;"), r.hasPrefix("AC"), r.count >= 6 {
                    acMisses = 0
                    tunerNow = Array(r)[4] == "2"
                } else if fa != nil { acMisses += 1 }
            }
            // Transmitting by itself: "TX2;" (radio Tx on, CAT Tx off). Asked only when QSO Studio
            // hasn't keyed it lately, and believed on two polls in a row (or with the tuner tuning).
            if !keyed && settled && txMisses < 3 {
                if let r = self.command("TX;"), r.hasPrefix("TX") {
                    txMisses = 0
                    ownStreak = r == "TX2;" ? ownStreak + 1 : 0
                } else if fa != nil { txMisses += 1 }
            } else { ownStreak = 0 }
            let ownNow = ownStreak >= 2 || (ownStreak >= 1 && tunerNow)
            self.io.lock()
            self.ownTx = ownNow
            if tunerNow { if self.tunerSince == nil { self.tunerSince = Date() } } else { self.tunerSince = nil }
            self.io.unlock()
            let onAir = keyed || tunerNow || ownNow
            if tunerNow || ownNow { self.fastUntil = max(self.fastUntil, Date().addingTimeInterval(2)) }
            if self.pollFast, Date() > self.fastUntil {
                self.pollFast = false
                self.poll?.schedule(deadline: .now() + 1, repeating: 1.0)
            }
            var pc: Int?
            var swr: Double?
            if n % 5 == 1 { pc = self.command("PC;").flatMap { Self.number($0, "PC") }.map { Int($0) } }
            var po: Int?, alc: Int?
            if onAir, let rm = self.command("RM6;").flatMap({ Self.number($0, "RM6") }) {
                // RM6 meter 0-255: 0 = 1.0, ~ 128 = 3.0 (FT-991 scale, approximate).
                swr = 1 + Double(rm) / 64
            }
            if onAir {
                // RM5 power out, RM4 ALC: 0-255 meter readings.
                po = self.command("RM5;").flatMap { Self.number($0, "RM5") }.map { Int($0) * 100 / 255 }
                alc = self.command("RM4;").flatMap { Self.number($0, "RM4") }.map { Int($0) * 100 / 255 }
            }
            if fa == nil && n > 3 {
                // Several polls with no answer: the radio was turned off or unplugged.
                if self.command("ID;") == nil {
                    DispatchQueue.main.async { self.lost() }
                    return
                }
            }
            DispatchQueue.main.async {
                if let dial, dial != self.dialHz { self.dialHz = dial }
                // Only what changed: each @Published set redraws every view, even to the same value.
                if let pc, pc != self.powerW { self.powerW = pc }
                if tunerNow != self.tunerTuning { self.tunerTuning = tunerNow }
                if ownNow != self.transmittingOnItsOwn { self.transmittingOnItsOwn = ownNow }
                let newSWR = swr ?? (!self.transmitting && !onAir ? nil : self.swr)
                if newSWR != self.swr { self.swr = newSWR }
                if (onAir ? po : nil) != self.poMeter { self.poMeter = onAir ? po : nil }
                if (onAir ? alc : nil) != self.alcMeter { self.alcMeter = onAir ? alc : nil }
                if keyed, po != nil || alc != nil {
                    self.txPeaks.po = max(self.txPeaks.po, po ?? 0)
                    self.txPeaks.alc = max(self.txPeaks.alc, alc ?? 0)
                    if let swr { self.txPeaks.swr = max(self.txPeaks.swr ?? 0, swr) }
                    self.txPeaks.readings += 1
                }
            }
        }
        poll = t
        t.resume()
    }

    private func lost() {
        poll?.cancel(); poll = nil
        tunerTuning = false; transmittingOnItsOwn = false
        io.lock(); ownTx = false; tunerSince = nil; io.unlock()
        // Unkey first, in case it can still hear us (a CAT hiccup mid-transmission).
        queue.async { self.io.lock(); self.unkeyLocked(immediate: true); self.io.unlock(); self.closePort() }
        state = .failed("Lost contact with the radio")
        transmitting = false
    }

    // MARK: Serial port (CAT queue only)

    private func open(port: String, baud: Int) -> String? {
        closePort()
        let f = Darwin.open(port, O_RDWR | O_NOCTTY | O_NONBLOCK)
        guard f >= 0 else { return "Couldn't open \(port): \(String(cString: strerror(errno)))" }
        if ioctl(f, TIOCEXCL) != 0 { Darwin.close(f); return "\(port) is in use by another app" }
        _ = fcntl(f, F_SETFL, 0)
        var t = termios()
        tcgetattr(f, &t)
        cfmakeraw(&t)
        cfsetspeed(&t, speed_t(baud))
        t.c_cflag |= tcflag_t(CS8 | CLOCAL | CREAD | CSTOPB)
        t.c_cflag &= ~tcflag_t(PARENB | CRTSCTS)
        // VMIN 0, VTIME 1: reads return after 0.1 s without data.
        withUnsafeMutableBytes(of: &t.c_cc) { cc in
            cc[Int(VMIN)] = 0
            cc[Int(VTIME)] = 1
        }
        guard tcsetattr(f, TCSANOW, &t) == 0 else { Darwin.close(f); return "Couldn't configure \(port)" }
        tcflush(f, TCIOFLUSH)
        fd = f
        catFD = f
        return nil
    }

    private func closePort() {
        io.lock()
        defer { io.unlock() }
        if fd >= 0 { Darwin.close(fd) }
        fd = -1
        catFD = -1
        rxDial = 0; splitShift = 0; shiftGen += 1      // learnt again on the next connect
        restorePending = false; splitFailed = false; restoreArmed = 0
    }

    @discardableResult
    private func send(_ s: String) -> Bool {
        io.lock()
        defer { io.unlock() }
        return sendLocked(s)
    }

    /// Writes a command; the caller holds `io`.
    private func sendLocked(_ s: String) -> Bool {
        guard fd >= 0 else { return false }
        let b = Array(s.utf8)
        return b.withUnsafeBufferPointer { write(fd, $0.baseAddress, $0.count) } == b.count
    }

    /// Sends a query and reads the answer up to ";" (nil after ~0.4 s of silence or "?;").
    private func command(_ q: String) -> String? {
        guard fd >= 0 else { return nil }
        tcflush(fd, TCIFLUSH)
        guard send(q) else { return nil }
        var out = [UInt8]()
        var buf = [UInt8](repeating: 0, count: 64)
        let deadline = Date().addingTimeInterval(0.4)
        while Date() < deadline {
            let n = read(fd, &buf, buf.count)
            if n > 0 {
                out += buf[0..<n]
                if out.last == UInt8(ascii: ";") { break }
            } else if n < 0 && errno != EINTR && errno != EAGAIN {
                break                                   // port gone (unplugged): don't spin for 0.4 s
            }
        }
        let s = String(decoding: out, as: UTF8.self)
        guard s.hasSuffix(";"), s != "?;" else { return nil }
        return s
    }

    private static func number(_ reply: String, _ prefix: String) -> UInt64? {
        guard reply.hasPrefix(prefix) else { return nil }
        return UInt64(reply.dropFirst(prefix.count).dropLast())
    }

    private static func model(_ id: String) -> String {
        switch id {
        // IDs as in Hamlib's newcat.c.
        case "ID0570;": "FT-991"
        case "ID0670;": "FT-991A"
        case "ID0135;", "ID0650;": "FT-891"
        case "ID0800;": "FT-710"
        case "ID0761;": "FTdx10"
        case "ID0681;": "FTdx101D"
        case "ID0682;": "FTdx101MP"
        case "ID0462;": "FTdx3000"
        case "ID0362;": "FTdx5000"
        case "ID0583;": "FTdx1200"
        case "ID0310;": "FT-950"
        case "ID0241;": "FT-450"
        case "ID0244;": "FT-450D"
        default: "Yaesu \(id.dropFirst(2).dropLast())"
        }
    }

    private static func installSafetyHandlers() {
        guard !handlersInstalled else { return }
        handlersInstalled = true
        // SIGTRAP: Swift runtime traps (force-unwrap of nil, bad index, overflow) on Apple silicon.
        for s in [SIGTERM, SIGINT, SIGHUP, SIGQUIT, SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGTRAP, SIGFPE, SIGSYS] {
            signal(s, unkeyAndExit)
        }
        atexit { writeUnkey() }
    }
}

import Foundation

/// FT8 / FT4 timing and the engine (Sources/FTX, built on ft8_lib).
enum FTXMode: String, CaseIterable, Identifiable, Codable {
    case ft8 = "FT8", ft4 = "FT4"
    var id: String { rawValue }

    /// T/R period, seconds.
    var period: Double { self == .ft8 ? 15 : 7.5 }
    var proto: Int32 { self == .ft8 ? Int32(QS_FT8) : Int32(QS_FT4) }
    /// The transmission itself (79 symbols of 0.16 s, or 105 of 0.048 s).
    var txDuration: Double { self == .ft8 ? 12.64 : 5.04 }
    /// Transmissions start this far into the period (DT 0).
    static let txStart = 0.5
    /// When the period's audio is decoded, seconds into it: late enough for signals with DT up to
    /// about +1 s, early enough to answer in the next period.
    var decodeAt: Double { self == .ft8 ? 13.9 : 6.6 }
    /// Occupied bandwidth of one signal, Hz.
    var bandwidth: Int { self == .ft8 ? 50 : 90 }

    /// Index of the period containing `t` (seconds since 1970). Its parity is WSJT-X's even/odd
    /// (a UTC day holds an even number of periods).
    func slot(at t: TimeInterval) -> Int { Int((t / period).rounded(.down)) }
    func start(ofSlot s: Int) -> TimeInterval { Double(s) * period }
}

/// One decoded message.
struct Decode: Identifiable, Hashable {
    let id = UUID()
    let slot: Int
    let mode: FTXMode
    let snr: Int
    let dt: Double
    let freq: Int
    let message: String
    let dialHz: UInt64
    /// 0, or how it was decoded with a-priori help (WSJT-X's a1 CQ, a2 your call, a3 your QSO).
    var ap: Int = 0

    var parity: Int { slot & 1 }
    var time: Date { Date(timeIntervalSince1970: mode.start(ofSlot: slot)) }
    var tokens: [String] { Calls.tokens(message) }
    var band: String { Bands.name(dialHz) }

    /// "HHMMSS" UTC, as WSJT-X shows it.
    var utc: String {
        let t = Int(mode.start(ofSlot: slot).rounded()) % 86_400
        return String(format: "%02d%02d%02d", t / 3600, t / 60 % 60, t % 60)
    }

    static func == (a: Decode, b: Decode) -> Bool { a.id == b.id }
    func hash(into h: inout Hasher) { h.combine(id) }
}

/// Decodes periods of 12 kHz audio. Not thread-safe: use one per queue.
final class FTXDecoder {
    let mode: FTXMode
    private let ptr: OpaquePointer

    init(mode: FTXMode) {
        self.mode = mode
        ptr = qs_decoder_new(mode.proto, 100, 3100)
    }

    deinit { qs_decoder_free(ptr) }

    struct Raw { let text: String; let freq: Int; let dt: Double; let snr: Int; let ap: Int }

    /// A-priori decoding, as WSJT-X does: replies to `myCall` (and weak CQs) decode a couple of dB
    /// weaker; with `dxCall`, so do that station's messages to you near `dxFreq`.
    func setAP(myCall: String, dxCall: String, dxFreq: Int?) {
        qs_set_ap(ptr, myCall.uppercased(), dxCall.uppercased(), Float(dxFreq ?? -1))
    }

    /// `samples`: 12000 Hz audio from the start of the period. Depth 1-3.
    func decode(_ samples: [Float], depth: Int = 2) -> [Raw] {
        var out = [qs_decode_t](repeating: qs_decode_t(), count: 200)
        let n = samples.withUnsafeBufferPointer { sp in
            out.withUnsafeMutableBufferPointer { op in
                qs_decode(ptr, sp.baseAddress, Int32(sp.count), Int32(depth), op.baseAddress, Int32(op.count))
            }
        }
        return (0..<Int(n)).map { i in
            var r = out[i]
            let text = withUnsafePointer(to: &r.text) {
                $0.withMemoryRebound(to: CChar.self, capacity: Int(QS_MAX_TEXT)) { String(cString: $0) }
            }
            return Raw(text: text.trimmingCharacters(in: .whitespaces), freq: Int(r.freq_hz.rounded()),
                       dt: Double(r.dt), snr: Int(r.snr), ap: Int(r.ap))
        }
    }
}

enum FTXEncoder {
    /// Channel tones for a message, and the message as it will be received (nil if it can't be sent).
    static func tones(_ text: String, mode: FTXMode) -> (tones: [UInt8], normalized: String)? {
        var tones = [UInt8](repeating: 0, count: Int(QS_FT4_TONES))
        var norm = [CChar](repeating: 0, count: Int(QS_MAX_TEXT))
        let n = qs_encode(mode.proto, text.uppercased(), &tones, &norm)
        guard n > 0 else { return nil }
        return (Array(tones.prefix(Int(n))), String(cString: norm))
    }

    /// The transmit audio, amplitude 1 (scale it for the output level).
    static func audio(tones: [UInt8], mode: FTXMode, baseHz: Double, sampleRate: Double) -> [Float] {
        // Sized as qs_synth counts (whole samples per symbol, rounded): FT4 at 44.1 kHz has 2116.8,
        // rounded up to 2117, and a buffer of the exact length was too short (no audio at all).
        let max = tones.count * (Int((sampleRate * (mode == .ft8 ? 0.16 : 0.048)).rounded()) + 1) + 16
        var out = [Float](repeating: 0, count: max)
        let n = qs_synth(mode.proto, tones, Int32(tones.count), Float(baseHz), Int32(sampleRate.rounded()), &out, Int32(max))
        return Array(out.prefix(Int(n)))
    }

    /// Lets hashed calls (<K1ABC>) be resolved and sent.
    static func remember(_ call: String) { qs_remember_call(call.uppercased()) }
}

/// WSJT-X's own decoder: the `jt9` program (bundled in the app, or WSJT-X's), run on each period
/// as WSJT-X's "Decode" does with a saved file. Its decodes are WSJT-X's decodes, AP included.
final class JT9Decoder {
    /// The jt9 to use: the one inside QSO Studio, else WSJT-X's. nil: not available.
    static let executable: URL? = {
        let fm = FileManager.default
        let inApp = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/jt9")
        if fm.isExecutableFile(atPath: inApp.path) { return inApp }
        let wsjtx = URL(fileURLWithPath: "/Applications/wsjtx.app/Contents/MacOS/jt9")
        return fm.isExecutableFile(atPath: wsjtx.path) ? wsjtx : nil
    }()

    private let dir: URL

    init?() {
        guard Self.executable != nil else { return nil }
        // A folder per process (jt9 writes its files there), so two copies never share one;
        // those of processes that are gone are removed.
        let fm = FileManager.default
        let root = fm.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("QSO Studio/jt9", isDirectory: true)
        for name in (try? fm.contentsOfDirectory(atPath: root.path)) ?? [] {
            if let pid = Int32(name), pid != getpid(), kill(pid, 0) != 0, errno == ESRCH {
                try? fm.removeItem(at: root.appendingPathComponent(name))
            }
        }
        dir = root.appendingPathComponent("\(getpid())", isDirectory: true)
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    /// What WSJT-X tells jt9 about the QSO in progress, for its AP decoding.
    struct Context {
        var myCall = "", myGrid = "", dxCall = "", dxGrid = ""
        var rxFreq = 1500
        /// WSJT-X's QSO progress: 0 calling CQ, 1 replying, 2 report, 3 R-report, 4 RR73, 5 73.
        var progress = 0
    }

    /// Decodes one period (12 kHz from its start). nil if jt9 failed or ran out of time.
    func decode(_ samples: [Float], mode: FTXMode, depth: Int, context c: Context, timeout: Double) -> [FTXDecoder.Raw]? {
        guard let exe = Self.executable else { return nil }
        let wav = dir.appendingPathComponent("000000.wav")
        let full = Int(mode.period * 12_000)
        guard Self.writeWAV(samples, padTo: full, to: wav) else { return nil }
        var args = [mode == .ft8 ? "-8" : "-5", "-d", "\(max(1, min(3, depth)))", "-q",
                    "-L", "100", "-H", "3100", "-f", "\(c.rxFreq)",
                    "-a", dir.path, "-t", dir.path]
        if Calls.isCallsign(c.myCall) { args += ["-c", c.myCall.uppercased()] }
        if c.myGrid.count >= 4 { args += ["-G", String(c.myGrid.prefix(4)).uppercased()] }
        if !c.dxCall.isEmpty { args += ["-x", c.dxCall.uppercased()] }
        if c.dxGrid.count >= 4 { args += ["-g", String(c.dxGrid.prefix(4)).uppercased()] }
        args += ["-Q", "\(c.progress)", wav.lastPathComponent]

        let p = Process()
        p.executableURL = exe
        p.arguments = args
        p.currentDirectoryURL = dir
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        let exited = DispatchSemaphore(value: 0)
        p.terminationHandler = { _ in exited.signal() }
        // The reader starts only once jt9 has: if it can't launch, the pipe's write end stays open
        // here and a reader would block for good (a thread lost every period).
        do { try p.run() } catch { return nil }
        var data = Data()
        let readDone = DispatchSemaphore(value: 0)
        DispatchQueue(label: "jt9.read").async { data = out.fileHandleForReading.readDataToEndOfFile(); readDone.signal() }
        if exited.wait(timeout: .now() + timeout) == .timedOut {
            p.terminate()
            // One that ignores SIGTERM mustn't run on beside the next (same folder, same files).
            if exited.wait(timeout: .now() + 0.2) == .timedOut, p.isRunning { kill(p.processIdentifier, SIGKILL) }
            return nil
        }
        guard readDone.wait(timeout: .now() + 0.5) == .success, p.terminationStatus == 0,
              let text = String(data: data, encoding: .utf8) else { return nil }
        return text.split(separator: "\n").compactMap { Self.parse(String($0)) }
    }

    /// "000000 -12  0.1 1234 ~  CQ K1ABC FN42                          a1"
    static func parse(_ line: String) -> FTXDecoder.Raw? {
        let f = line.split(separator: " ", omittingEmptySubsequences: true)
        guard f.count >= 6, f[0].count == 6, Int(f[0]) != nil, let snr = Int(f[1]), let dt = Double(f[2]),
              let freq = Int(f[3]), ["~", "+", ":", "#", "@", "&", "`"].contains(String(f[4])) else { return nil }
        // The message, then WSJT-X's flags after a wide gap: "?" (doubtful) and aN (AP type).
        guard let markRange = line.range(of: " \(f[4]) ") else { return nil }
        let rest = line[markRange.upperBound...]
        let parts = rest.components(separatedBy: "   ").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        guard let msg = parts.first, !msg.isEmpty else { return nil }
        var ap = 0
        for flag in parts.dropFirst().joined(separator: " ").split(separator: " ") where flag.hasPrefix("a") {
            ap = Int(flag.dropFirst()) ?? ap
        }
        return FTXDecoder.Raw(text: msg, freq: freq, dt: dt, snr: snr, ap: ap)
    }

    static func writeWAV(_ s: [Float], padTo n: Int, to url: URL) -> Bool {
        let count = max(n, s.count)
        var d = Data(capacity: 44 + count * 2)
        func u32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        d.append(contentsOf: Array("RIFF".utf8)); u32(UInt32(36 + count * 2)); d.append(contentsOf: Array("WAVEfmt ".utf8))
        u32(16); u16(1); u16(1); u32(12_000); u32(24_000); u16(2); u16(16)
        d.append(contentsOf: Array("data".utf8)); u32(UInt32(count * 2))
        var pcm = [Int16](repeating: 0, count: count)
        for i in 0..<s.count { pcm[i] = Int16(max(-32767, min(32767, s[i] * 32767))) }
        pcm.withUnsafeBufferPointer { d.append(UnsafeBufferPointer(start: UnsafeRawPointer($0.baseAddress!).assumingMemoryBound(to: UInt8.self), count: count * 2)) }
        do { try d.write(to: url, options: .atomic); return true } catch { return false }
    }

    /// jt9 shows hashed calls it hasn't heard in full as <...>; QSO Studio's own decoder (run on
    /// the same audio, remembering calls across periods) often knows them. Same message, same
    /// frequency: take its text.
    /// One period's decodes: everything WSJT-X (jt9) decoded, hashed calls named from QSO Studio's
    /// own decoder, plus what only QSO Studio's found (some weak FT4 signals). Calls jt9 heard in
    /// full are remembered, so later hashed references to them resolve.
    static func merge(jt9 j: [FTXDecoder.Raw], own: [FTXDecoder.Raw]) -> [FTXDecoder.Raw] {
        let named = resolveHashes(j, with: own)
        let key = { (r: FTXDecoder.Raw) in Calls.tokens(r.text).filter { !$0.hasPrefix("<") } }
        let extra = own.filter { o in !named.contains { abs($0.freq - o.freq) <= 20 && key($0) == key(o) } }
        for r in j { for t in Calls.tokens(r.text) where !t.hasPrefix("<") && Calls.isCallsign(t) { FTXEncoder.remember(t) } }
        return named + extra
    }

    static func resolveHashes(_ jt9: [FTXDecoder.Raw], with own: [FTXDecoder.Raw]) -> [FTXDecoder.Raw] {
        jt9.map { r in
            guard r.text.contains("<...>") else { return r }
            let rest = Calls.tokens(r.text).filter { !$0.hasPrefix("<") }
            guard let m = own.first(where: { o in
                abs(o.freq - r.freq) <= 10 && !o.text.contains("<...>")
                    && Calls.tokens(o.text).filter { !$0.hasPrefix("<") } == rest
            }) else { return r }
            return FTXDecoder.Raw(text: m.text, freq: r.freq, dt: r.dt, snr: r.snr, ap: r.ap)
        }
    }
}

import Foundation

// MARK: - Bands

enum Bands {
    struct Band: Identifiable, Hashable {
        var id: String { name }
        let name: String
        let range: ClosedRange<Double>          // MHz
        let ft8: UInt64                         // standard dial frequencies, Hz
        let ft4: UInt64?
    }

    static let all: [Band] = [
        Band(name: "160m", range: 1.8...2.0, ft8: 1_840_000, ft4: nil),
        Band(name: "80m", range: 3.5...4.0, ft8: 3_573_000, ft4: 3_575_000),
        Band(name: "60m", range: 5.06...5.45, ft8: 5_357_000, ft4: nil),    // ADIF's 60m: every country's channels
        Band(name: "40m", range: 7.0...7.3, ft8: 7_074_000, ft4: 7_047_500),
        Band(name: "30m", range: 10.1...10.15, ft8: 10_136_000, ft4: 10_140_000),
        Band(name: "20m", range: 14.0...14.35, ft8: 14_074_000, ft4: 14_080_000),
        Band(name: "17m", range: 18.068...18.168, ft8: 18_100_000, ft4: 18_104_000),
        Band(name: "15m", range: 21.0...21.45, ft8: 21_074_000, ft4: 21_140_000),
        Band(name: "12m", range: 24.89...24.99, ft8: 24_915_000, ft4: 24_919_000),
        Band(name: "10m", range: 28.0...29.7, ft8: 28_074_000, ft4: 28_180_000),
        Band(name: "6m", range: 50.0...54.0, ft8: 50_313_000, ft4: 50_318_000),
        Band(name: "2m", range: 144.0...148.0, ft8: 144_174_000, ft4: 144_170_000),
    ]

    static func band(_ hz: UInt64) -> Band? {
        let mhz = Double(hz) / 1e6
        return all.first { $0.range.contains(mhz) }
    }

    static func name(_ hz: UInt64) -> String {
        guard hz > 0 else { return "" }
        let mhz = Double(hz) / 1e6
        return band(hz)?.name ?? otherBands.first { $0.1.contains(mhz) }?.0 ?? String(format: "%.3f MHz", mhz)
    }

    /// ADIF's other bands (not operated from the app, but the radio can be on them): a QSO there
    /// is logged with a valid ADIF band, not "70.154 MHz", which LoTW would refuse.
    private static let otherBands: [(String, ClosedRange<Double>)] = [
        ("2190m", 0.1357...0.1378), ("630m", 0.472...0.479), ("560m", 0.501...0.504), ("8m", 40...45),
        ("5m", 54.000001...69.9), ("4m", 70...71), ("1.25m", 222...225), ("70cm", 420...450),
        ("33cm", 902...928), ("23cm", 1240...1300),
    ]

    static func dial(_ band: String, mode: FTXMode) -> UInt64? {
        guard let b = all.first(where: { $0.name == band }) else { return nil }
        return mode == .ft4 ? b.ft4 : b.ft8
    }
}

// MARK: - Calls and messages

enum Calls {
    static let brackets = CharacterSet(charactersIn: "<>")

    /// The call sign filter as typed: upper case, letters, digits and "/" only.
    static func filterKey(_ typed: String) -> String {
        String(typed.uppercased().unicodeScalars.filter { CharacterSet.alphanumerics.contains($0) && $0.isASCII || $0 == "/" })
    }
    /// A station matches the filter when any part of its call, or of a call in its message,
    /// contains it (K1, VK, /P). Grids and reports in the message don't count.
    static func matches(_ key: String, call: String, message: String = "") -> Bool {
        if key.isEmpty || call.uppercased().contains(key) { return true }
        return message.uppercased().split(separator: " ").contains { t in
            t.count >= 3 && t.contains(key) && t.contains(where: \.isNumber) && t.contains(where: \.isLetter)
                && !isGrid(t) && !t.hasPrefix("+") && !t.hasPrefix("-") && !t.hasPrefix("R+") && !t.hasPrefix("R-") && t != "RR73"
        }
    }
    private static func isGrid(_ t: Substring) -> Bool {
        let c = Array(t.utf8)
        return c.count == 4 && (65...82).contains(c[0]) && (65...82).contains(c[1]) && (48...57).contains(c[2]) && (48...57).contains(c[3])
    }

    // These run many times per UI tick, so the common case (already clean ASCII) skips the copies.
    static func clean(_ s: String) -> String {
        if s.utf8.allSatisfy({ $0 < 0x80 && $0 != 0x3C && $0 != 0x3E && !(0x61...0x7A).contains($0) }) { return s }
        return s.uppercased().trimmingCharacters(in: brackets)
    }

    /// Base callsign (drops /P, VE3/ etc.): the longest "/"-separated part.
    static func base(_ s: String) -> String { baseOfClean(clean(s)) }

    private static func baseOfClean(_ c: String) -> String {
        guard c.utf8.contains(0x2F) else { return c }
        return c.split(separator: "/").map(String.init).max { $0.count < $1.count } ?? c
    }

    static func same(_ a: String, _ b: String) -> Bool {
        let x = clean(a), y = clean(b)
        guard !x.isEmpty, !y.isEmpty else { return false }
        if x == y { return true }
        guard x.utf8.contains(0x2F) || y.utf8.contains(0x2F) else { return false }
        return baseOfClean(x) == baseOfClean(y)
    }

    static func isCallsign(_ s: String) -> Bool {
        let u = s.utf8
        guard (3...12).contains(u.count) else { return false }
        var digit = false, letter = false
        for b in u {
            switch b {
            case 0x30...0x39: digit = true
            case 0x41...0x5A: letter = true
            case 0x2F: break
            default: return false                   // only A-Z, 0-9 and "/"
            }
        }
        return digit && letter && s != "RR73" && !Locator.isGrid(s)
    }

    static func tokens(_ message: String) -> [String] {
        message.uppercased().split(separator: " ").map(String.init)
    }
}

enum Locator {
    /// A 4- or 6-character Maidenhead locator (either case); "RR73" is a sign-off, not a grid.
    static func isGrid(_ s: String) -> Bool {
        let a = Array(s.utf8)
        guard a.count == 4 || a.count == 6 else { return false }
        func letter(_ b: UInt8, _ last: UInt8) -> Bool { (0x41...last).contains(b & 0xDF) }   // & 0xDF: uppercase
        guard letter(a[0], 0x52), letter(a[1], 0x52), (0x30...0x39).contains(a[2]), (0x30...0x39).contains(a[3]),
              !(a.count == 4 && a[0] & 0xDF == 0x52 && a[1] & 0xDF == 0x52 && a[2] == 0x37 && a[3] == 0x33) else { return false }
        return a.count == 4 || (letter(a[4], 0x58) && letter(a[5], 0x58))
    }
}

/// A signal report: "-07", "+05", or "R-07" (acknowledging ours).
enum Report {
    static func parse(_ w: String) -> (value: Int, roger: Bool)? {
        var s = Substring(w.uppercased())
        let roger = s.hasPrefix("R") && s.count >= 3
        if roger { s = s.dropFirst() }
        guard let first = s.first, first == "+" || first == "-", s.count >= 2, s.count <= 3,
              let v = Int(s) else { return nil }
        return (v, roger)
    }

    static func format(_ snr: Int) -> String {
        let v = max(-30, min(49, snr))
        return String(format: "%@%02d", v < 0 ? "-" : "+", abs(v))
    }
}

struct CQInfo {
    let call: String
    let directed: String?       // "DX", "POTA", "NA", "TEST"...
    let grid: String?

    /// Contest CQs need a contest exchange; never answered automatically.
    static let contestWords: Set<String> = ["TEST", "WW", "FD", "RU", "BU", "FT", "PDC", "ARRL", "WPX"]

    static func parse(_ message: String) -> CQInfo? {
        let t = Calls.tokens(message)
        guard t.first == "CQ", t.count >= 2 else { return nil }
        var i = 1
        var dir: String?
        if t.count >= 3, isModifier(t[1]), !Calls.isCallsign(t[1]) { dir = t[1]; i = 2 }
        let raw = t[i]
        guard !raw.hasPrefix("<"), Calls.isCallsign(raw) else { return nil }   // skip hashed calls
        let grid = t.count > i + 1 && Locator.isGrid(t[i + 1]) ? t[i + 1] : nil
        return CQInfo(call: raw, directed: dir, grid: grid)
    }

    private static func isModifier(_ s: String) -> Bool {
        (s.count <= 4 && s.allSatisfy(\.isLetter)) || (s.count == 3 && s.allSatisfy(\.isNumber))
    }
}

// MARK: - ADIF

enum ADIF {
    /// WSJT-X's log, read for what's been worked (and written to as well, if chosen).
    static var wsjtxLog: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/WSJT-X/wsjtx_log.adi")
    }

    static func record(_ fields: [(String, String)]) -> String {
        fields.filter { !$0.1.isEmpty }.map { "<\($0.0):\($0.1.utf8.count)>\($0.1)" }.joined(separator: " ") + " <eor>\n"
    }

    /// Appends one record (creating the file with a header if needed).
    @discardableResult
    static func append(_ fields: [(String, String)], to url: URL) -> Bool {
        let fm = FileManager.default
        if !fm.fileExists(atPath: url.path) {
            try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            let header = "QSO Studio log\n<adif_ver:5>3.1.4 <programid:10>QSO Studio <eoh>\n"
            guard fm.createFile(atPath: url.path, contents: Data(header.utf8)) else { return false }
        }
        guard let h = try? FileHandle(forUpdating: url) else { return false }
        defer { try? h.close() }
        do {
            let end = try h.seekToEnd()
            if end > 0 {                                       // start on a new line
                try h.seek(toOffset: end - 1)
                let last = try h.read(upToCount: 1)
                try h.seekToEnd()
                if last != Data("\n".utf8) { try h.write(contentsOf: Data("\n".utf8)) }
            }
            try h.write(contentsOf: Data(record(fields).utf8))
            return true
        } catch {
            return false
        }
    }

    /// Every record, as lowercased field name -> value.
    static func records(_ url: URL) -> [[String: String]] {
        guard let data = try? Data(contentsOf: url) else { return [] }
        let b = [UInt8](data)
        var out: [[String: String]] = []
        var rec: [String: String] = [:]
        var i = 0
        let lt = UInt8(ascii: "<"), gt = UInt8(ascii: ">"), colon = UInt8(ascii: ":")
        while i < b.count {
            guard b[i] == lt, let close = b[i...].firstIndex(of: gt) else { i += 1; continue }
            let tag = b[(i + 1)..<close]
            let parts = tag.split(separator: colon, omittingEmptySubsequences: false)
            let name = String(decoding: parts.first ?? [], as: UTF8.self).lowercased()
            var next = close + 1
            if parts.count >= 2, let len = Int(String(decoding: parts[1], as: UTF8.self)), len >= 0 {
                let end = min(next + len, b.count)
                rec[name] = String(decoding: b[next..<end], as: UTF8.self)
                next = end
            } else if name == "eor" {
                if !rec.isEmpty { out.append(rec) }
                rec = [:]
            } else if name == "eoh" {
                rec = [:]
            }
            i = next
        }
        return out
    }
}

// MARK: - WSJT-X settings (imported once, read-only)

/// Reads WSJT-X.ini, so QSO Studio starts with the same station, radio and audio settings.
struct WSJTXSettings {
    var call = "", grid = "", serialPort = "", baud = 38_400, rig = ""
    var audioIn = "", audioOut = "", inRight = false, outAttenuation = 0.0, txDelay = 0.2
    var txFirst = true, dialHz: UInt64 = 0, txFreq = 1500, mode = "FT8", pttCAT = true

    static func load() -> WSJTXSettings? {
        let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Preferences/WSJT-X.ini")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return nil }
        var s = WSJTXSettings()
        var section = ""
        for raw in text.split(whereSeparator: \.isNewline) {
            let line = String(raw)
            if line.hasPrefix("[") { section = line; continue }
            guard ["[Configuration]", "[Common]", "[MainWindow]"].contains(section),
                  let eq = line.firstIndex(of: "=") else { continue }
            let k = String(line[..<eq])
            var v = String(line[line.index(after: eq)...])
            // Qt quotes values with commas or leading/trailing spaces ("USB Audio CODEC ").
            if v.count >= 2, v.hasPrefix("\""), v.hasSuffix("\"") { v = String(v.dropFirst().dropLast()) }
            switch k {
            case "MyCall": s.call = v.uppercased()
            case "MyGrid": s.grid = v.uppercased()
            case "CATSerialPort": s.serialPort = v
            case "CATSerialRate": s.baud = Int(v) ?? 38_400
            case "Rig": s.rig = v
            case "SoundInName": s.audioIn = v
            case "SoundOutName": s.audioOut = v
            case "AudioInputChannel": s.inRight = v == "Right"
            case "OutAttenuation": s.outAttenuation = Double(v) ?? 0
            case "TxDelay": s.txDelay = Double(v) ?? 0.2
            case "TxFirst": s.txFirst = v == "true"
            case "DialFreq": s.dialHz = UInt64(v) ?? 0
            case "TxFreq": s.txFreq = Int(v) ?? 1500
            case "Mode": s.mode = v
            case "PTTMethod": s.pttCAT = v.contains("PTT_method_CAT")
            default: break
            }
        }
        return s.call.isEmpty ? nil : s
    }
}

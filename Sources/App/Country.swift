import Foundation

/// Callsign -> DXCC entity and continent, from the cty.dat file WSJT-X ships
/// (Big CTY format: an entity line, then its prefixes, `=CALL` for exact calls).
struct Entity: Equatable {
    let name: String
    let continent: String        // NA, SA, EU, AF, AS, OC, AN
}

/// Loaded once, then read-only, except the lookup cache (locked): used from the main thread and
/// from the log loader's background queue.
final class CountryFile {
    static let shared = CountryFile()

    private var exact: [String: Entity] = [:]
    /// Each entity's location in cty.dat (latitude, longitude east), by name.
    private var centers: [String: (lat: Double, lon: Double)] = [:]
    private var prefixes: [String: Entity] = [:]
    private var maxPrefix = 0
    private(set) var loadedFrom: String?
    private var cache: [String: Entity?] = [:]          // call -> entity: the roster asks every tick
    private let lock = NSLock()

    private init() {
        for path in Self.candidates where FileManager.default.fileExists(atPath: path) {
            if let text = try? String(contentsOfFile: path, encoding: .isoLatin1), load(text) {
                loadedFrom = path
                break
            }
        }
    }

    /// Where a station probably is when only its country is known: the country's location, for
    /// countries small enough that it means something (not the US, Russia, Brazil and the like).
    func approximateLocation(forCall call: String) -> (lat: Double, lon: Double)? {
        guard let e = entity(forCall: call), !Self.tooBig.contains(e.name) else { return nil }
        return centers[e.name]
    }

    private static let tooBig: Set<String> = [
        "United States", "Canada", "Alaska", "European Russia", "Asiatic Russia", "Brazil", "Australia",
        "China", "Argentina", "Kazakhstan", "India", "Mexico", "Indonesia", "Chile", "Greenland",
        "Antarctica", "South Africa", "Peru", "Colombia", "Bolivia", "Venezuela", "Algeria",
        "Saudi Arabia", "Iran", "Mongolia", "Libya", "Egypt", "Sudan", "Dem. Rep. of the Congo",
        "Japan", "Norway", "Sweden", "Ukraine", "Asiatic Turkey", "Philippines", "Niger", "Mali", "Chad",
        "Angola", "Ethiopia", "Mauritania", "Namibia", "Tanzania", "Nigeria", "Pakistan", "Afghanistan",
        "Myanmar", "Thailand", "Zambia", "Somalia", "Madagascar", "Kenya", "Botswana", "Mozambique",
        "Turkmenistan", "Uzbekistan", "Papua New Guinea", "New Zealand", "Finland", "Vietnam",
    ]

    private static var candidates: [String] {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return [
            "\(home)/Library/Application Support/QSO Studio/cty.dat",       // a newer copy, if you drop one in
            Bundle.main.path(forResource: "cty", ofType: "dat") ?? "",         // shipped with the app
            "\(home)/Library/Application Support/WSJT-X/cty.dat",
            "/Applications/wsjtx.app/Contents/Resources/wsjtx/cty.dat",
            "\(home)/Applications/wsjtx.app/Contents/Resources/wsjtx/cty.dat",
        ]
    }

    @discardableResult
    func load(_ text: String) -> Bool {
        lock.withLock { cache = [:] }
        var current: (name: String, cont: String)?
        var waeOnly = false
        var waePrefix = ""
        var waeExact: [(call: String, prefix: String)] = []   // exact calls listed under a WAE-only entity
        var pending = ""
        for raw in text.split(whereSeparator: \.isNewline) {
            let line = String(raw)
            if !line.hasPrefix(" ") && !line.hasPrefix("\t") {
                let f = line.split(separator: ":", omittingEmptySubsequences: false)
                    .map { $0.trimmingCharacters(in: .whitespaces) }
                guard f.count >= 8 else { continue }
                current = (f[0], f[3])
                if let lat = Double(f[4]), let lonW = Double(f[5]) { centers[f[0]] = (lat, -lonW) }   // cty.dat: + is west
                // A "*" on the primary prefix marks a WAE-only entity (Sicily, Shetland, European
                // Turkey…), not a DXCC one. Like WSJT-X (by default), skip them: their calls then
                // fall through to the DXCC entity (Italy, Scotland, Asiatic Turkey).
                waeOnly = f[7].hasPrefix("*")
                waePrefix = waeOnly ? String(f[7].dropFirst().prefix { $0 != "/" }).uppercased() : ""
                if !waeOnly, !f[7].isEmpty { add(f[7], Entity(name: f[0], continent: f[3])) }
                pending = ""
                continue
            }
            guard let cur = current else { continue }
            pending += line.trimmingCharacters(in: .whitespaces)
            let done = pending.hasSuffix(";")
            for item in pending.trimmingCharacters(in: CharacterSet(charactersIn: ";")).split(separator: ",") {
                if item.isEmpty { continue }
                if !waeOnly { parse(String(item), cur) }
                // Its exact calls are listed because their prefix misleads (IT9ABC/N, MM/OK1ABC):
                // keep them, as the DXCC entity of the WAE prefix (IT9: Italy), found below.
                else if item.hasPrefix("="), let k = Self.key(String(item.dropFirst())) { waeExact.append((k, waePrefix)) }
            }
            pending = ""
            if done { current = nil }
        }
        // Not over a DXCC entity's own listing of the call (4U1VIC: Austria lists it too).
        for w in waeExact where exact[w.call] == nil {
            let p = w.prefix
            if let n = stride(from: min(maxPrefix, p.count), through: 1, by: -1).first(where: { prefixes[String(p.prefix($0))] != nil }) {
                exact[w.call] = prefixes[String(p.prefix(n))]
            }
        }
        return !prefixes.isEmpty
    }

    /// The call or prefix in a cty.dat item, without its overrides ("(14)", "[28]", "{EU}", …).
    private static func key(_ item: String) -> String? {
        let s = item.trimmingCharacters(in: .whitespaces)
        let k = String(s[..<(s.firstIndex(where: { "([{<~".contains($0) }) ?? s.endIndex)]).uppercased()
        return k.isEmpty ? nil : k
    }

    private func parse(_ item: String, _ cur: (name: String, cont: String)) {
        var s = item.trimmingCharacters(in: .whitespaces)
        let isExact = s.hasPrefix("=")
        if isExact { s.removeFirst() }
        var cont = cur.cont
        if let o = s.firstIndex(of: "{"), let c = s[o...].firstIndex(of: "}") {
            cont = String(s[s.index(after: o)..<c])
        }
        let end = s.firstIndex(where: { "([{<~".contains($0) }) ?? s.endIndex
        let key = String(s[..<end]).uppercased()
        guard !key.isEmpty else { return }
        let e = Entity(name: cur.name, continent: cont)
        if isExact { exact[key] = e } else { add(key, e) }
    }

    private func add(_ prefix: String, _ e: Entity) {
        prefixes[prefix] = e
        maxPrefix = max(maxPrefix, prefix.count)
    }

    /// True if `word` is itself a listed prefix (e.g. "JA", "VK", "W"), and that prefix's entity.
    func entity(forPrefix word: String) -> Entity? { prefixes[word.uppercased()] }

    private static let ignored: Set<String> = ["P", "M", "QRP", "R", "A", "LH", "B"]

    /// The entity of a callsign, handling portable forms (K1ABC/P, VP2E/K1ABC, K1ABC/KH6).
    func entity(forCall raw: String) -> Entity? {
        if let hit = lock.withLock({ cache[raw] }) { return hit }
        let e = lookUp(Calls.clean(raw))
        lock.withLock {
            if cache.count > 20_000 { cache = [:] }             // a long session's worth; then start over
            cache[raw] = e
        }
        return e
    }

    private func lookUp(_ call: String) -> Entity? {
        if let e = exact[call] { return e }
        let parts = call.split(separator: "/").map(String.init)
        if parts.contains("MM") || parts.contains("AM") { return nil }           // maritime / aeronautical
        let kept = parts.filter { !Self.ignored.contains($0) && !($0.count == 1 && $0.first!.isNumber) }
        var base: String
        if kept.count >= 2 {
            base = kept.min(by: { $0.count < $1.count })!                        // the prefix part
            if let e = prefixes[base] { return e }
        } else {
            base = kept.first ?? call
        }
        if let e = exact[base] { return e }
        var n = min(base.count, maxPrefix)
        while n > 0 {
            let p = String(base.prefix(n))
            n -= 1
            // KG4 + two letters is Guantanamo Bay; any other KG4 call is a US one (cty.dat can't say so).
            if p == "KG4", base.count > 3, base.count != 5 { continue }
            if let e = prefixes[p] { return e }
        }
        return nil
    }
}

extension CQInfo {
    /// Activators anyone may call.
    static let activityWords: Set<String> = ["POTA", "SOTA", "WWFF", "IOTA", "BOTA", "LOTA", "GMA", "WCA", "COTA"]
    static let continents: Set<String> = ["NA", "SA", "EU", "AF", "AS", "OC", "AN"]
    /// US state / Canadian province codes: "CQ VA" could mean Virginia or Canada (VA prefix),
    /// and we don't know the operator's state, so these are never answered.
    static let regionWords: Set<String> = [
        "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "DC", "FL", "GA", "HI", "ID", "IL", "IN", "IA", "KS",
        "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM", "NY", "NC",
        "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA", "WV", "WI", "WY",
        "BC", "AB", "SK", "MB", "ON", "QC", "NB", "NS", "PE", "NL", "YT", "NT", "NU",
    ]

    /// Whether a directed CQ ("CQ <word> CALL") is meant for us.
    static func isFor(me: String, word: String, caller: String, cty: CountryFile = .shared) -> Bool {
        let w = word.uppercased()
        if contestWords.contains(w) { return false }
        if activityWords.contains(w) { return true }
        if regionWords.contains(w) { return false }
        guard let mine = cty.entity(forCall: me) else { return false }
        if continents.contains(w) { return mine.continent == w }
        if w == "DX" {
            // DX: another continent. (Same-continent "DX" is ambiguous, so it's skipped.)
            guard let theirs = cty.entity(forCall: caller) else { return false }
            return theirs.continent != mine.continent
        }
        if w == "USA" || w == "US" { return mine.name == "United States" }
        if let target = cty.entity(forPrefix: w) { return target == mine }    // CQ JA, CQ VK, CQ W...
        return false
    }
}

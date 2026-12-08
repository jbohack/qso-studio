import Foundation

/// One logged QSO, with its country and distance worked out.
struct LogEntry: Identifiable {
    let id = UUID()
    let call: String
    let date: Date               // UTC start time
    let band: String
    let mode: String
    let grid: String
    let sent: String
    let rcvd: String
    let entity: Entity?
    let km: Double?

    init?(_ r: [String: String], cty: CountryFile) {
        guard let call = r["call"]?.uppercased(), !call.isEmpty,
              let d = r["qso_date"], d.count == 8 else { return nil }
        let t = (r["time_on"] ?? "000000").padding(toLength: 6, withPad: "0", startingAt: 0)
        var c = DateComponents()
        c.timeZone = TimeZone(identifier: "UTC")
        c.year = Int(d.prefix(4)); c.month = Int(d.dropFirst(4).prefix(2)); c.day = Int(d.suffix(2))
        c.hour = Int(t.prefix(2)); c.minute = Int(t.dropFirst(2).prefix(2)); c.second = Int(t.suffix(2))
        guard let date = Calendar.utc.date(from: c) else { return nil }
        self.call = call
        self.date = date
        self.band = (r["band"] ?? "").lowercased()
        self.mode = (r["mode"] ?? "").uppercased()
        self.grid = (r["gridsquare"] ?? "").uppercased()
        self.sent = r["rst_sent"] ?? ""
        self.rcvd = r["rst_rcvd"] ?? ""
        self.entity = cty.entity(forCall: call)
        if let a = Maidenhead.coordinate(r["my_gridsquare"] ?? ""), let b = Maidenhead.coordinate(grid) {
            km = Maidenhead.distanceKm(a, b)
        } else {
            km = nil
        }
    }
}

struct Count: Identifiable {
    var id: String { label }
    let label: String
    let count: Int
}

struct DayCount: Identifiable {
    var id: Date { day }
    let day: Date
    let count: Int
}

/// Totals and breakdowns of the whole log.
struct LogStats {
    var entries: [LogEntry] = []              // newest first
    var total = 0
    var today = 0
    var last7 = 0
    var entities = 0
    var continents: [Count] = []
    var grids = 0
    var best: LogEntry?
    var perDay: [DayCount] = []               // up to 30 UTC days, oldest first, zeros included
    var byBand: [Count] = []
    var byHour: [Count] = []                  // "00"..."23" UTC
    var topCountries: [Count] = []

    static let continentNames = ["NA": "North America", "SA": "South America", "EU": "Europe",
                                 "AF": "Africa", "AS": "Asia", "OC": "Oceania", "AN": "Antarctica"]

    static func load(urls: [URL], now: Date = Date()) -> LogStats {
        let cty = CountryFile.shared
        let entries = LogEntry.merge(urls.flatMap { ADIF.records($0) }.compactMap { LogEntry($0, cty: cty) })
        return LogStats(entries: entries, now: now)
    }

    init() {}

    init(entries raw: [LogEntry], now: Date) {
        let cal = Calendar.utc
        entries = raw.sorted { $0.date > $1.date }
        total = entries.count
        let today0 = cal.startOfDay(for: now)
        today = entries.filter { $0.date >= today0 }.count
        let week0 = cal.date(byAdding: .day, value: -6, to: today0)!
        last7 = entries.filter { $0.date >= week0 }.count

        entities = Set(entries.compactMap { $0.entity?.name }).count
        grids = Set(entries.map { String($0.grid.prefix(4)) }.filter { $0.count == 4 }).count
        best = entries.filter { $0.km != nil }.max { $0.km! < $1.km! }

        let byCont = Dictionary(grouping: entries.compactMap { $0.entity?.continent }, by: { $0 })
        continents = byCont.map { Count(label: Self.continentNames[$0.key] ?? $0.key, count: $0.value.count) }
            .sorted { $0.count > $1.count }

        var days: [DayCount] = []
        let byDay = Dictionary(grouping: entries, by: { cal.startOfDay(for: $0.date) })
        // From the first QSO, at least a week and at most 30 days.
        let first = entries.last.map { cal.startOfDay(for: $0.date) } ?? today0
        let span = min(30, max(7, (cal.dateComponents([.day], from: first, to: today0).day ?? 0) + 1))
        for back in (0..<span).reversed() {
            let d = cal.date(byAdding: .day, value: -back, to: today0)!
            days.append(DayCount(day: d, count: byDay[d]?.count ?? 0))
        }
        perDay = days

        let bands = Dictionary(grouping: entries.map(\.band).filter { !$0.isEmpty }, by: { $0 })
        let order = Bands.all.map(\.name)
        byBand = bands.map { Count(label: $0.key, count: $0.value.count) }
            .sorted { (order.firstIndex(of: $0.label) ?? 99) < (order.firstIndex(of: $1.label) ?? 99) }

        let hours = Dictionary(grouping: entries, by: { cal.component(.hour, from: $0.date) })
        byHour = (0..<24).map { Count(label: String(format: "%02d", $0), count: hours[$0]?.count ?? 0) }

        let countries = Dictionary(grouping: entries.compactMap { $0.entity?.name }, by: { $0 })
        topCountries = countries.map { Count(label: $0.key, count: $0.value.count) }
            .sorted { $0.count != $1.count ? $0.count > $1.count : $0.label < $1.label }
            .prefix(8).map { $0 }
    }
}

enum Maidenhead {
    /// Center of a 4- or 6-character Maidenhead locator, in degrees.
    static func coordinate(_ raw: String) -> (lat: Double, lon: Double)? {
        let g = Array(raw.uppercased())
        guard g.count >= 4,
              let f0 = g[0].asciiValue, let f1 = g[1].asciiValue,
              (65...82).contains(f0), (65...82).contains(f1),
              let s0 = g[2].wholeNumberValue, let s1 = g[3].wholeNumberValue else { return nil }
        var lon = Double(f0 - 65) * 20 - 180 + Double(s0) * 2
        var lat = Double(f1 - 65) * 10 - 90 + Double(s1)
        if g.count >= 6, let a = g[4].asciiValue, let b = g[5].asciiValue,
           (65...88).contains(a), (65...88).contains(b) {
            lon += Double(a - 65) * (5.0 / 60) + 2.5 / 60
            lat += Double(b - 65) * (2.5 / 60) + 1.25 / 60
        } else {
            lon += 1
            lat += 0.5
        }
        return (lat, lon)
    }

    static func distanceKm(_ a: (lat: Double, lon: Double), _ b: (lat: Double, lon: Double)) -> Double {
        let r = 6371.0, rad = Double.pi / 180
        let dLat = (b.lat - a.lat) * rad, dLon = (b.lon - a.lon) * rad
        let h = sin(dLat / 2) * sin(dLat / 2) + cos(a.lat * rad) * cos(b.lat * rad) * sin(dLon / 2) * sin(dLon / 2)
        return 2 * r * asin(min(1, sqrt(h)))
    }
}

extension Calendar {
    static let utc: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "UTC")!
        return c
    }()
}

extension LogEntry {
    /// Combines logs (QSO Studio's own and WSJT-X's), dropping the same QSO logged twice.
    static func merge(_ all: [LogEntry]) -> [LogEntry] {
        var seen = Set<String>()
        return all.filter { e in
            let key = "\(e.call)|\(e.band)|\(Int(e.date.timeIntervalSince1970 / 120))"
            return seen.insert(key).inserted
        }
    }
}

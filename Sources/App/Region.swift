import CoreLocation
import Foundation

/// The state, province or region a grid square is in (a US state, a Canadian province, a German
/// Land, a Japanese prefecture…), from macOS's reverse geocoder. A 4-character grid is about
/// 70 × 100 miles and often crosses a border, so five points across it are looked up: when they
/// disagree, both regions are shown ("Maryland / Pennsylvania"). Each grid is looked up once and
/// remembered on disk. Main thread only.
final class RegionLookup {
    struct Sample: Codable { let country: String; let area: String }

    var onChange: (() -> Void)?
    private let file: URL
    private var cache: [String: [Sample]] = [:]
    private var answers: [String: String?] = [:]      // "grid|country" -> region: views ask on every redraw
    private var queue: [String] = []                  // grids waiting, first one next
    private var points: [(grid: String, coord: CLLocationCoordinate2D)] = []
    private var collected: [Sample] = []
    private var busy = false
    private let geocoder = CLGeocoder()
    private static let english = Locale(identifier: "en_US")

    init(dir: URL) {
        file = dir.appendingPathComponent("regions.json")
        if let d = try? Data(contentsOf: file), let c = try? JSONDecoder().decode([String: [Sample]].self, from: d) { cache = c }
    }

    /// "Maryland", "Ontario", "Bavaria", "Maryland / Pennsylvania"; nil until it's known (it's
    /// then looked up; `urgent` puts it first in line). Only regions in `country` (the call's
    /// cty.dat country) count, so a grid on a border doesn't give a US call a Canadian province.
    func region(grid: String, country: String, urgent: Bool = false) -> String? {
        let g = grid.uppercased()
        guard Geo.isGrid(g) else { return nil }
        guard let samples = cache[g] else { request(g, urgent: urgent); return nil }
        let key = g + "|" + country
        if let known = answers[key] { return known }
        let inCountry = samples.filter { Self.sameCountry($0.country, country) }
        let pool = inCountry.isEmpty ? samples : inCountry
        var counts: [String: Int] = [:]
        for s in pool where !s.area.isEmpty && s.area.lowercased() != country.lowercased() {
            counts[Self.fullName(s.area, country: s.country), default: 0] += 1
        }
        let ranked = counts.sorted { $0.value != $1.value ? $0.value > $1.value : $0.key < $1.key }.map(\.key)
        let answer = ranked.isEmpty ? nil : ranked.prefix(2).joined(separator: " / ")
        answers[key] = answer
        return answer
    }

    private func request(_ g: String, urgent: Bool) {
        if let i = queue.firstIndex(of: g) {
            if urgent && i > 0 { queue.remove(at: i); queue.insert(g, at: 0) }
        } else if !points.contains(where: { $0.grid == g }) {
            if urgent { queue.insert(g, at: 0) } else { queue.append(g) }
            if queue.count > 200 { queue.removeLast(queue.count - 200) }
        }
        next()
    }

    /// One geocoder request at a time, spaced out (Apple limits how fast an app may ask).
    private func next(after delay: Double = 0) {
        guard !busy else { return }
        if points.isEmpty {
            guard !queue.isEmpty, let c = Geo.coordinate(grid: queue[0]) else { if !queue.isEmpty { queue.removeFirst(); next() }; return }
            let g = queue.removeFirst()
            collected = []
            // The center, and for a 4-character grid (2° × 1°) the centers of its four quarters.
            points = [(g, c)]
            if g.count == 4 {
                for (dy, dx) in [(-0.25, -0.5), (-0.25, 0.5), (0.25, -0.5), (0.25, 0.5)] {
                    points.append((g, CLLocationCoordinate2D(latitude: c.latitude + dy, longitude: c.longitude + dx)))
                }
            }
        }
        busy = true
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in self?.lookUp() }
    }

    private func lookUp() {
        guard let p = points.first else { busy = false; return }
        let loc = CLLocation(latitude: p.coord.latitude, longitude: p.coord.longitude)
        geocoder.reverseGeocodeLocation(loc, preferredLocale: Self.english) { [weak self] marks, error in
            DispatchQueue.main.async {
                guard let self else { return }
                self.busy = false
                if let e = error as? CLError, e.code == .network {
                    // Offline or asked too often: try this point again in a minute.
                    self.next(after: 60)
                    return
                }
                self.points.removeFirst()
                if let m = marks?.first {           // nothing (open sea, say) is just no sample
                    self.collected.append(Sample(country: m.country ?? "", area: m.administrativeArea ?? ""))
                }
                if self.points.isEmpty {
                    self.cache[p.grid] = self.collected; self.answers = [:]
                    self.save()
                    self.onChange?()
                }
                self.next(after: 1.3)
            }
        }
    }

    private static let saver = DispatchQueue(label: "regions.save", qos: .utility)

    /// Off the main thread: the whole cache is rewritten after every grid. Serial, so writes land in order.
    private func save() {
        let snapshot = cache, file = file
        Self.saver.async {
            if let d = try? JSONEncoder().encode(snapshot) { try? d.write(to: file, options: .atomic) }
        }
    }

    /// cty.dat's country names against the geocoder's ("Fed. Rep. of Germany" and "Germany",
    /// "European Russia" and "Russia"; England, Scotland… are in the "United Kingdom").
    private static func sameCountry(_ geo: String, _ cty: String) -> Bool {
        let a = geo.lowercased(), b = cty.lowercased()
        guard !a.isEmpty, !b.isEmpty else { return false }
        if a == b || a.contains(b) || b.contains(a) { return true }
        if a == "united kingdom" { return ["england", "scotland", "wales", "northern ireland"].contains(b) }
        if a == "russia" { return b.hasSuffix("russia") }
        return false
    }

    /// The geocoder gives US states and Canadian provinces as abbreviations ("MD", "ON").
    private static func fullName(_ area: String, country: String) -> String {
        switch country {
        case "United States": return usStates[area] ?? area
        case "Canada": return provinces[area] ?? area
        default: return area
        }
    }

    private static let usStates: [String: String] = [
        "AL": "Alabama", "AK": "Alaska", "AZ": "Arizona", "AR": "Arkansas", "CA": "California", "CO": "Colorado",
        "CT": "Connecticut", "DE": "Delaware", "DC": "District of Columbia", "FL": "Florida", "GA": "Georgia",
        "HI": "Hawaii", "ID": "Idaho", "IL": "Illinois", "IN": "Indiana", "IA": "Iowa", "KS": "Kansas",
        "KY": "Kentucky", "LA": "Louisiana", "ME": "Maine", "MD": "Maryland", "MA": "Massachusetts",
        "MI": "Michigan", "MN": "Minnesota", "MS": "Mississippi", "MO": "Missouri", "MT": "Montana",
        "NE": "Nebraska", "NV": "Nevada", "NH": "New Hampshire", "NJ": "New Jersey", "NM": "New Mexico",
        "NY": "New York", "NC": "North Carolina", "ND": "North Dakota", "OH": "Ohio", "OK": "Oklahoma",
        "OR": "Oregon", "PA": "Pennsylvania", "RI": "Rhode Island", "SC": "South Carolina", "SD": "South Dakota",
        "TN": "Tennessee", "TX": "Texas", "UT": "Utah", "VT": "Vermont", "VA": "Virginia", "WA": "Washington",
        "WV": "West Virginia", "WI": "Wisconsin", "WY": "Wyoming", "PR": "Puerto Rico",
    ]

    private static let provinces: [String: String] = [
        "AB": "Alberta", "BC": "British Columbia", "MB": "Manitoba", "NB": "New Brunswick",
        "NL": "Newfoundland and Labrador", "NS": "Nova Scotia", "NT": "Northwest Territories", "NU": "Nunavut",
        "ON": "Ontario", "PE": "Prince Edward Island", "QC": "Quebec", "SK": "Saskatchewan", "YT": "Yukon",
    ]
}

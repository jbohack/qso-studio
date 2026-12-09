import SwiftUI
import Charts
import CoreLocation

// MARK: - Data

/// Space weather from two public feeds (no account, nothing about you is sent):
/// - N0NBH / HamQSL: current indices and band-condition estimates,
/// - NOAA SWPC: planetary K index (7 days), 10.7 cm solar flux, GOES X-ray flux (24 h).
@MainActor
final class SpaceWeather: ObservableObject {
    struct Current {
        var updated = ""
        var sfi: Int?
        var sunspots: Int?
        var a: Int?
        var k: Int?
        var xray = ""
        var solarWind: Double?
        var bz: Double?
        var geomag = ""
        var noise = ""
        var aurora: Int?
        var bands: [String: (day: String, night: String)] = [:]   // "30m-20m" -> ("Good", "Fair")
    }
    struct KpPoint: Identifiable { let id: Date; let kp: Double }
    struct FluxPoint: Identifiable { let id: Date; let flux: Double; let mean: Double? }
    struct XrayPoint: Identifiable { let id: Date; let flux: Double }

    @Published private(set) var current = Current()
    @Published private(set) var kp: [KpPoint] = []
    @Published private(set) var flux: [FluxPoint] = []
    @Published private(set) var xray: [XrayPoint] = []
    @Published private(set) var lastFetch: Date?
    @Published private(set) var loading = false
    @Published private(set) var error: String?

    private var timer: Timer?
    static let bandGroups = ["80m-40m", "30m-20m", "17m-15m", "12m-10m"]

    /// Starts fetching (now, then every 15 minutes). Safe to call more than once.
    func start() {
        guard timer == nil else { return }
        refresh()
        let t = Timer(timeInterval: 15 * 60, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.refresh() }
        }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func refresh() {
        guard !loading else { return }
        loading = true
        Task {
            var problems: [String] = []
            do { current = try await Self.fetchHamQSL() } catch { problems.append("hamqsl.com") }
            do { kp = try await Self.fetchKp() } catch { problems.append("NOAA K index") }
            do { flux = try await Self.fetchFlux() } catch { problems.append("NOAA solar flux") }
            do { xray = try await Self.fetchXray() } catch { problems.append("NOAA X-ray") }
            error = problems.isEmpty ? nil : "Couldn't reach " + problems.joined(separator: ", ") + ". Showing what loaded."
            lastFetch = Date()
            loading = false
        }
    }

    private static func get(_ url: String) async throws -> Data {
        var req = URLRequest(url: URL(string: url)!, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        req.setValue("QSOPilot", forHTTPHeaderField: "User-Agent")
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard (resp as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
        return data
    }

    private static func fetchHamQSL() async throws -> Current {
        let data = try await get("https://www.hamqsl.com/solarxml.php")
        let p = HamQSLParser()
        let xml = XMLParser(data: data)
        xml.delegate = p
        guard xml.parse(), p.values["solarflux"] != nil else { throw URLError(.cannotParseResponse) }
        func int(_ k: String) -> Int? { Int(p.values[k]?.trimmingCharacters(in: .whitespaces) ?? "") }
        func dbl(_ k: String) -> Double? { Double(p.values[k]?.trimmingCharacters(in: .whitespaces) ?? "") }
        func str(_ k: String) -> String { p.values[k]?.trimmingCharacters(in: .whitespaces) ?? "" }
        var c = Current()
        c.updated = str("updated")
        c.sfi = int("solarflux"); c.sunspots = int("sunspots"); c.a = int("aindex"); c.k = int("kindex")
        c.xray = str("xray"); c.solarWind = dbl("solarwind"); c.bz = dbl("magneticfield")
        c.geomag = str("geomagfield").capitalized; c.noise = str("signalnoise"); c.aurora = int("aurora")
        for (name, times) in p.bands { c.bands[name] = (times["day"] ?? "", times["night"] ?? "") }
        return c
    }

    private static let isoNoZ: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC")
        f.dateFormat = "yyyy-MM-dd'T'HH:mm:ss"
        return f
    }()
    private static func date(_ s: String) -> Date? { isoNoZ.date(from: String(s.prefix(19))) }

    private static func fetchKp() async throws -> [KpPoint] {
        struct Row: Decodable { let time_tag: String; let Kp: Double }
        let rows = try JSONDecoder().decode([Row].self, from: try await get(
            "https://services.swpc.noaa.gov/products/noaa-planetary-k-index.json"))
        return rows.compactMap { r in date(r.time_tag).map { KpPoint(id: $0, kp: r.Kp) } }
    }

    private static func fetchFlux() async throws -> [FluxPoint] {
        struct Row: Decodable { let time_tag: String; let flux: Double?; let ninety_day_mean: Double?; let reporting_schedule: String? }
        let rows = try JSONDecoder().decode([Row].self, from: try await get(
            "https://services.swpc.noaa.gov/json/f107_cm_flux.json"))
        // One reading a day: the noon (official) one.
        var byDay: [Date: FluxPoint] = [:]
        for r in rows where r.reporting_schedule == "Noon" {
            guard let d = date(r.time_tag), let f = r.flux else { continue }
            let day = Calendar.utc.startOfDay(for: d)
            byDay[day] = FluxPoint(id: day, flux: f, mean: r.ninety_day_mean)
        }
        return byDay.values.sorted { $0.id < $1.id }
    }

    private static func fetchXray() async throws -> [XrayPoint] {
        struct Row: Decodable { let time_tag: String; let flux: Double?; let energy: String }
        let rows = try JSONDecoder().decode([Row].self, from: try await get(
            "https://services.swpc.noaa.gov/json/goes/primary/xrays-1-day.json"))
        // The long channel (0.1–0.8 nm) is the one flare classes are measured on. Every 5th minute.
        let pts = rows.filter { $0.energy == "0.1-0.8nm" }.compactMap { r -> XrayPoint? in
            guard let d = date(r.time_tag), let f = r.flux, f > 0 else { return nil }
            return XrayPoint(id: d, flux: f)
        }
        return pts.enumerated().filter { $0.offset % 5 == 0 }.map(\.element)
    }
}

private final class HamQSLParser: NSObject, XMLParserDelegate {
    var values: [String: String] = [:]
    var bands: [String: [String: String]] = [:]
    private var element = ""
    private var attrs: [String: String] = [:]
    private var text = ""

    func parser(_ p: XMLParser, didStartElement name: String, namespaceURI: String?, qualifiedName: String?,
                attributes: [String: String] = [:]) {
        element = name; attrs = attributes; text = ""
    }
    func parser(_ p: XMLParser, foundCharacters s: String) { text += s }
    func parser(_ p: XMLParser, didEndElement name: String, namespaceURI: String?, qualifiedName: String?) {
        let v = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if name == "band", let b = attrs["name"], let t = attrs["time"] {
            bands[b, default: [:]][t] = v
        } else if values[name] == nil {
            values[name] = v
        }
        text = ""
    }
}

// MARK: - Status colours (fixed; always shown with an icon and a word)

enum Status {
    case good, warning, serious, critical
    var color: Color {
        switch self {
        case .good: Color(red: 0x0A / 255, green: 0xAC / 255, blue: 0x23 / 255)
        case .warning: Color(red: 0xFB / 255, green: 0xB3 / 255, blue: 0x15 / 255)
        case .serious: Color(red: 0xF1 / 255, green: 0x8A / 255, blue: 0x59 / 255)
        case .critical: Color(red: 0xDC / 255, green: 0x3C / 255, blue: 0x3D / 255)
        }
    }
    var symbol: String {
        switch self {
        case .good: "checkmark.circle.fill"; case .warning: "exclamationmark.circle.fill"
        case .serious: "exclamationmark.triangle.fill"; case .critical: "xmark.octagon.fill"
        }
    }

    static func band(_ s: String) -> Status {
        switch s.lowercased() { case "good": .good; case "fair": .warning; default: .critical }
    }
    static func kp(_ k: Double) -> Status { k < 4 ? .good : k < 5 ? .warning : k < 7 ? .serious : .critical }
    static func kpWord(_ k: Double) -> String {
        k < 3 ? "Quiet" : k < 4 ? "Unsettled" : k < 5 ? "Active" : k < 6 ? "Minor storm" : k < 7 ? "Moderate storm" : "Severe storm"
    }
}

/// Status chip: icon + word + colour.
struct StatusChip: View {
    let status: Status
    let text: String
    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: status.symbol)
            Text(text)
        }
        .font(.caption.weight(.semibold))
        .foregroundStyle(status.color)
        .padding(.horizontal, 7).padding(.vertical, 3)
        .background(status.color.opacity(0.14), in: Capsule())
    }
}

// MARK: - Page

struct PropagationPage: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var space: SpaceWeather

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if let e = space.error {
                    Label(e, systemImage: "wifi.exclamationmark").font(.callout).foregroundStyle(.secondary)
                }
                summary
                tiles
                HStack(alignment: .top, spacing: 12) {
                    bandConditions
                    SpaceChart(kind: .kp)
                }
                HStack(alignment: .top, spacing: 12) {
                    SpaceChart(kind: .flux)
                    SpaceChart(kind: .xray)
                }
                Text("Sources: N0NBH (hamqsl.com) for indices and band conditions, NOAA SWPC for the charts. "
                     + "Band conditions are N0NBH's estimates from the indices, not measurements. Refreshes every 15 minutes.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            .padding(20)
            .frame(maxWidth: 1200)
            .frame(maxWidth: .infinity)
        }
        .onAppear { space.start() }
        .toolbar {
            ToolbarItem {
                Button { space.refresh() } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                    .labelStyle(.titleAndIcon)
                    .disabled(space.loading)
                    .help(space.lastFetch.map { "Last fetched " + $0.formatted(date: .omitted, time: .shortened) } ?? "")
            }
        }
    }

    // A plain-language read of the numbers.
    private var summary: some View {
        let cur = space.current
        let (status, headline, detail) = Self.assess(cur)
        return Card {
            HStack(alignment: .top, spacing: 14) {
                ZStack {
                    RoundedRectangle(cornerRadius: 12, style: .continuous).fill(status.color.gradient)
                    Image(systemName: "sun.max.fill").font(.system(size: 26, weight: .semibold)).foregroundStyle(.white)
                }
                .frame(width: 56, height: 56)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(headline).font(.title2.weight(.semibold))
                        if space.loading { ProgressView().controlSize(.small) }
                    }
                    Text(detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    Text(qthLine).font(.callout).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if !cur.updated.isEmpty {
                    Text("Updated \(cur.updated)").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }

    private var qthLine: String {
        var parts: [String] = []
        if let home = c.homeCoordinate {
            parts.append(SunMath.isDay(at: home) ? "Daytime at your station" : "Night at your station")
        }
        if let band = Optional(c.band), let g = Self.group(for: band),
           let cond = space.current.bands[g] {
            let now = c.homeCoordinate.map { SunMath.isDay(at: $0) } ?? true
            parts.append("\(band) is \((now ? cond.day : cond.night).lowercased()) right now")
        }
        return parts.joined(separator: " · ")
    }

    static func assess(_ c: SpaceWeather.Current) -> (Status, String, String) {
        guard let sfi = c.sfi, let k = c.k else { return (.warning, "Loading conditions…", "Fetching the latest space weather.") }
        let kStatus = Status.kp(Double(k))
        let sfiText: String = switch sfi {
        case ..<70: "Very low solar flux: the higher bands (17–10 m) are mostly closed; 40–20 m are your best bet."
        case 70..<90: "Low solar flux: 20 m and below work best; 15–10 m open only briefly."
        case 90..<120: "Moderate solar flux: 20–15 m should be good in daylight; 10 m opens at times."
        case 120..<150: "Good solar flux: 20–10 m should be open in daylight."
        default: "High solar flux: excellent for 15–10 m, with long daylight openings."
        }
        let kText: String = switch k {
        case ..<3: "The geomagnetic field is quiet, so noise is low and paths are stable."
        case 3: "The geomagnetic field is unsettled; polar paths may be weaker."
        case 4: "The geomagnetic field is active: expect fading, especially on polar paths."
        default: "A geomagnetic storm is under way: expect poor, noisy conditions, especially at high latitudes."
        }
        let status: Status = kStatus != .good ? kStatus : (sfi < 70 ? .warning : .good)
        let headline: String = switch status {
        case .good: sfi >= 120 ? "Good conditions" : "Fair to good conditions"
        case .warning: "Fair conditions"
        case .serious: "Disturbed conditions"
        case .critical: "Poor conditions"
        }
        return (status, headline, sfiText + " " + kText)
    }

    static func group(for band: String) -> String? {
        switch band {
        case "80m", "60m", "40m": "80m-40m"
        case "30m", "20m": "30m-20m"
        case "17m", "15m": "17m-15m"
        case "12m", "10m": "12m-10m"
        default: nil
        }
    }

    private var tiles: some View {
        let cur = space.current
        return VStack(spacing: 12) {
            HStack(spacing: 12) {
                StatTile(title: "Solar flux", value: cur.sfi.map(String.init) ?? "—", detail: "SFI, 10.7 cm", symbol: "sun.max")
                StatTile(title: "Sunspots", value: cur.sunspots.map(String.init) ?? "—", detail: "sunspot number", symbol: "circle.dotted")
                StatTile(title: "K index", value: cur.k.map(String.init) ?? "—",
                         detail: cur.k.map { Status.kpWord(Double($0)) } ?? " ", symbol: "waveform.path")
                StatTile(title: "A index", value: cur.a.map(String.init) ?? "—", detail: "daily, geomagnetic", symbol: "chart.line.flattrend.xyaxis")
                StatTile(title: "X-ray", value: cur.xray.isEmpty ? "—" : cur.xray, detail: "flare class", symbol: "bolt")
            }
            HStack(spacing: 12) {
                StatTile(title: "Solar wind", value: cur.solarWind.map { String(format: "%.0f", $0) } ?? "—", detail: "km/s", symbol: "wind")
                StatTile(title: "Bz", value: cur.bz.map { String(format: "%+.1f", $0) } ?? "—",
                         detail: (cur.bz ?? 0) < -5 ? "nT, southward: storms likelier" : "nT", symbol: "arrow.up.arrow.down")
                StatTile(title: "Geomagnetic field", value: cur.geomag.isEmpty ? "—" : cur.geomag, detail: " ", symbol: "globe")
                StatTile(title: "Noise", value: cur.noise.isEmpty ? "—" : cur.noise, detail: "expected S-meter noise", symbol: "speaker.wave.2")
                StatTile(title: "Aurora", value: cur.aurora.map(String.init) ?? "—", detail: "activity, 0–10", symbol: "sparkles")
            }
        }
    }

    private var bandConditions: some View {
        let band = c.band
        let mine = Self.group(for: band)
        let isDay = c.homeCoordinate.map { SunMath.isDay(at: $0) }
        return Card(title: "Band conditions") {
            Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 10) {
                GridRow {
                    Text("Bands").foregroundStyle(.secondary)
                    Label("Day", systemImage: "sun.max").foregroundStyle(isDay == true ? .primary : .secondary)
                    Label("Night", systemImage: "moon").foregroundStyle(isDay == false ? .primary : .secondary)
                }
                .font(.caption.weight(.semibold))
                Divider().gridCellUnsizedAxes(.horizontal)
                ForEach(SpaceWeather.bandGroups, id: \.self) { g in
                    GridRow {
                        HStack(spacing: 6) {
                            Text(g.replacingOccurrences(of: "-", with: "–")).fontWeight(g == mine ? .semibold : .regular)
                            if g == mine {
                                Text("You").font(.caption2.weight(.bold))
                                    .padding(.horizontal, 5).padding(.vertical, 1)
                                    .background(Color.accentColor.opacity(0.25), in: Capsule())
                            }
                        }
                        cell(space.current.bands[g]?.day, now: isDay == true)
                        cell(space.current.bands[g]?.night, now: isDay == false)
                    }
                }
            }
            Text("Highlighted: now at your station" + (mine == nil ? "" : ", and the band you're on") + ".")
                .font(.caption).foregroundStyle(.secondary)
        }
        .frame(width: 400)
    }

    @ViewBuilder private func cell(_ s: String?, now: Bool) -> some View {
        if let s, !s.isEmpty {
            StatusChip(status: Status.band(s), text: s)
                .overlay(Capsule().strokeBorder(now ? Color.primary.opacity(0.5) : .clear, lineWidth: 1))
        } else {
            Text("—").foregroundStyle(.secondary)
        }
    }
}

/// The three charts, in a view of their own that watches only the space weather: in the page they
/// were rebuilt each time the Station changed (several times a second while operating).
private struct SpaceChart: View {
    enum Kind { case kp, flux, xray }
    let kind: Kind
    @EnvironmentObject var space: SpaceWeather

    var body: some View {
        switch kind {
        case .kp: kpChart
        case .flux: fluxChart
        case .xray: xrayChart
        }
    }

    private var kpChart: some View {
        Card(title: "Planetary K index", trailing: AnyView(Text("last 7 days, every 3 hours").font(.caption).foregroundStyle(.secondary))) {
            Chart {
                RuleMark(y: .value("Storm", 5))
                    .foregroundStyle(Status.serious.color.opacity(0.6))
                    .lineStyle(StrokeStyle(lineWidth: 1, dash: [4, 3]))
                    .annotation(position: .top, alignment: .leading, spacing: 2) {
                        Text("Storm (K5)").font(.caption2).foregroundStyle(.secondary)
                    }
                ForEach(space.kp) { p in
                    BarMark(x: .value("Time", p.id, unit: .hour), y: .value("Kp", p.kp), width: .ratio(0.8))
                        .foregroundStyle(Status.kp(p.kp).color)
                        .cornerRadius(2)
                }
            }
            .chartYScale(domain: 0...9)
            .chartYAxis {
                AxisMarks(position: .leading, values: [0, 3, 5, 7, 9]) { _ in
                    AxisGridLine().foregroundStyle(Color.secondary.opacity(0.15))
                    AxisValueLabel()
                }
            }
            .chartXAxis {
                AxisMarks(values: .stride(by: .day)) { _ in
                    AxisGridLine().foregroundStyle(Color.secondary.opacity(0.1))
                    AxisValueLabel(format: .dateTime.weekday(.abbreviated))
                }
            }
            .frame(height: 190)
            HStack(spacing: 10) {
                StatusChip(status: .good, text: "Quiet–unsettled (0–3)")
                StatusChip(status: .warning, text: "Active (4)")
                StatusChip(status: .serious, text: "Storm (5–6)")
                StatusChip(status: .critical, text: "Severe (7+)")
            }
        }
    }

    private var fluxChart: some View {
        let pts = space.flux.suffix(60)
        return Card(title: "Solar flux", trailing: AnyView(Text("daily, last 60 days").font(.caption).foregroundStyle(.secondary))) {
            Chart {
                ForEach(Array(pts)) { p in
                    LineMark(x: .value("Day", p.id, unit: .day), y: .value("SFI", p.flux), series: .value("Series", "SFI"))
                        .foregroundStyle(Color.accentColor)
                        .lineStyle(StrokeStyle(lineWidth: 2))
                        .interpolationMethod(.monotone)
                }
                ForEach(Array(pts).filter { $0.mean != nil }) { p in
                    LineMark(x: .value("Day", p.id, unit: .day), y: .value("SFI", p.mean!), series: .value("Series", "90-day mean"))
                        .foregroundStyle(Color.secondary)
                        .lineStyle(StrokeStyle(lineWidth: 1.5, dash: [4, 3]))
                }
                if let last = pts.last {
                    PointMark(x: .value("Day", last.id, unit: .day), y: .value("SFI", last.flux))
                        .foregroundStyle(Color.accentColor)
                        .symbolSize(50)
                        .annotation(position: .top, alignment: .trailing) {
                            Text("\(Int(last.flux))").font(.caption.weight(.semibold)).monospacedDigit()
                        }
                }
            }
            .chartYScale(domain: .automatic(includesZero: false))
            .chartYAxis {
                AxisMarks(position: .leading) { _ in
                    AxisGridLine().foregroundStyle(Color.secondary.opacity(0.15))
                    AxisValueLabel()
                }
            }
            .frame(height: 190)
            HStack(spacing: 14) {
                HStack(spacing: 5) { Capsule().fill(Color.accentColor).frame(width: 14, height: 3); Text("Solar flux") }
                HStack(spacing: 5) { Capsule().fill(Color.secondary).frame(width: 14, height: 2); Text("90-day mean") }
            }
            .font(.caption).foregroundStyle(.secondary)
        }
    }

    private var xrayChart: some View {
        Card(title: "X-ray flux", trailing: AnyView(Text("last 24 hours, GOES").font(.caption).foregroundStyle(.secondary))) {
            Chart {
                ForEach(space.xray) { p in
                    LineMark(x: .value("Time", p.id), y: .value("W/m²", p.flux))
                        .foregroundStyle(Color.accentColor)
                        .lineStyle(StrokeStyle(lineWidth: 1.5))
                }
                RuleMark(y: .value("M", 1e-5))
                    .foregroundStyle(Status.serious.color.opacity(0.6))
                    .lineStyle(StrokeStyle(lineWidth: 1, dash: [4, 3]))
                    .annotation(position: .top, alignment: .leading, spacing: 2) {
                        Text("M flare: HF fadeouts on the daylight side").font(.caption2).foregroundStyle(.secondary)
                    }
            }
            .chartYScale(domain: 1e-8...1e-3, type: .log)
            .chartYAxis {
                AxisMarks(position: .leading, values: [1e-8, 1e-7, 1e-6, 1e-5, 1e-4]) { v in
                    AxisGridLine().foregroundStyle(Color.secondary.opacity(0.15))
                    AxisValueLabel {
                        if let f = v.as(Double.self) {
                            Text(f < 5e-8 ? "A" : f < 5e-7 ? "B" : f < 5e-6 ? "C" : f < 5e-5 ? "M" : "X")
                        }
                    }
                }
            }
            .chartXAxis {
                AxisMarks(values: .stride(by: .hour, count: 6)) { _ in
                    AxisGridLine().foregroundStyle(Color.secondary.opacity(0.1))
                    AxisValueLabel(format: .dateTime.hour())
                }
            }
            .frame(height: 190)
            Text("Flare class by peak X-ray brightness: each letter is 10× the one before.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }
}

// MARK: - Sun position

enum SunMath {
    /// Whether the sun is above the horizon at a place right now (NOAA's simplified formulas).
    static func isDay(at c: CLLocationCoordinate2D, date: Date = Date()) -> Bool { elevation(at: c, date: date) > -0.833 }

    static func elevation(at c: CLLocationCoordinate2D, date: Date) -> Double {
        let r = Double.pi / 180
        let jd = date.timeIntervalSince1970 / 86_400 + 2_440_587.5
        let n = jd - 2_451_545.0
        let L = (280.460 + 0.9856474 * n).truncatingRemainder(dividingBy: 360)
        let g = (357.528 + 0.9856003 * n).truncatingRemainder(dividingBy: 360) * r
        let lambda = (L + 1.915 * sin(g) + 0.020 * sin(2 * g)) * r
        let eps = (23.439 - 0.0000004 * n) * r
        let dec = asin(sin(eps) * sin(lambda))
        let ra = atan2(cos(eps) * sin(lambda), cos(lambda))
        let gmst = (280.46061837 + 360.98564736629 * n).truncatingRemainder(dividingBy: 360) * r
        let ha = gmst + c.longitude * r - ra
        let lat = c.latitude * r
        return asin(sin(lat) * sin(dec) + cos(lat) * cos(dec) * cos(ha)) / r
    }
}

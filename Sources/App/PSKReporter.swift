import SwiftUI
import MapKit
import CoreLocation

// MARK: - Data

/// Who hears you: reception reports of your call from PSK Reporter (pskreporter.info), uploaded
/// there by WSJT-X, JTDX, skimmers and the like. The query sends only your call sign.
/// PSK Reporter asks for no more than one query every five minutes, and only when someone will
/// look at the answer: so it's asked while you've transmitted in the last hour, or while the page
/// is open on the Mac or a phone. After the first answer (the last 6 hours), each query asks only
/// for what's new, and the reports are kept for 24 hours.
@MainActor
final class PSKReporter: ObservableObject {
    struct Spot: Identifiable {
        let id: String
        let receiver: String
        let grid: String
        let band: String
        let mode: String
        let snr: Int?
        let time: Date
        let country: String
        let region: String
        let continent: String
        let coordinate: CLLocationCoordinate2D?
        let km: Double?
        let bearing: Double?
    }

    @Published private(set) var spots: [Spot] = []          // newest first
    @Published private(set) var lastFetch: Date?
    @Published private(set) var loading = false
    @Published private(set) var error: String?

    static let interval: TimeInterval = 300
    static let keep: TimeInterval = 24 * 3600
    private static let firstWindow = 6 * 3600

    /// Your call and grid, and whether you've transmitted in the last hour (set by Station).
    var context: () -> (call: String, grid: String, active: Bool) = { ("", "", false) }
    private var forCall = ""
    private var lastAttempt = Date.distantPast
    private var lastSuccess: Date?
    private var viewedAt = Date.distantPast
    private var timer: Timer?

    /// The earliest the next query may go.
    var nextFetch: Date { lastAttempt.addingTimeInterval(Self.interval) }

    func start() {
        guard timer == nil else { return }
        let t = Timer(timeInterval: 20, repeats: true) { [weak self] _ in Task { @MainActor in self?.tick() } }
        RunLoop.main.add(t, forMode: .common)
        timer = t
        tick()
    }

    /// A page showing the reports is open: keep them fresh for the next 10 minutes.
    func viewed() {
        viewedAt = Date()
        tick()
    }

    private func tick() {
        let ctx = context()
        let call = ctx.call.uppercased()
        guard !call.isEmpty, !loading else { return }
        if call != forCall {
            spots = []; lastSuccess = nil; lastFetch = nil; error = nil; forCall = call
        }
        guard Date() >= nextFetch, ctx.active || Date().timeIntervalSince(viewedAt) < 600 else { return }
        fetch(call: call, grid: ctx.grid)
    }

    private enum Failure: Error { case status(Int), parse }

    private func fetch(call: String, grid: String) {
        loading = true
        lastAttempt = Date()
        // What's new since the last answer, with 10 minutes' overlap (receivers upload late).
        let window = lastSuccess.map { min(Self.firstWindow, Int(Date().timeIntervalSince($0)) + 600) } ?? Self.firstWindow
        var u = URLComponents(string: "https://retrieve.pskreporter.info/query")!
        u.queryItems = [.init(name: "senderCallsign", value: call), .init(name: "flowStartSeconds", value: "-\(window)"),
                        .init(name: "rronly", value: "1"), .init(name: "noactive", value: "1")]
        let home = Geo.coordinate(grid: grid)
        Task {
            defer { loading = false }
            do {
                var req = URLRequest(url: u.url!, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 45)
                req.setValue("QSOStudio", forHTTPHeaderField: "User-Agent")
                let (data, resp) = try await URLSession.shared.data(for: req)
                let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
                guard code == 200 else { throw Failure.status(code) }
                let new = try Self.parse(data, home: home)
                guard call == forCall else { return }           // the call changed meanwhile
                merge(new)
                lastSuccess = Date(); lastFetch = Date(); error = nil
            } catch Failure.status(let c) where c == 429 || c == 503 {
                error = "PSK Reporter is busy: trying again in 5 minutes"
            } catch {
                self.error = "Couldn't reach PSK Reporter: trying again in 5 minutes"
            }
        }
    }

    private func merge(_ new: [Spot]) {
        let cutoff = Date().addingTimeInterval(-Self.keep)
        var byID = Dictionary(spots.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        for s in new { byID[s.id] = s }
        spots = byID.values.filter { $0.time > cutoff }.sorted { $0.time > $1.time }
    }

    private final class Parser: NSObject, XMLParserDelegate {
        var reports: [[String: String]] = []
        func parser(_ parser: XMLParser, didStartElement name: String, namespaceURI: String?,
                    qualifiedName: String?, attributes: [String: String]) {
            if name == "receptionReport" { reports.append(attributes) }
        }
    }

    private static func parse(_ data: Data, home: CLLocationCoordinate2D?) throws -> [Spot] {
        let p = Parser()
        let x = XMLParser(data: data)
        x.delegate = p
        guard x.parse() else { throw Failure.parse }
        return p.reports.compactMap { a in
            guard let rx = a["receiverCallsign"]?.uppercased(), !rx.isEmpty,
                  let t = a["flowStartSeconds"].flatMap(Double.init) else { return nil }
            let hz = a["frequency"].flatMap(UInt64.init) ?? 0
            let grid = String((a["receiverLocator"] ?? "").prefix(6))
            let at = Geo.isGrid(grid) ? Geo.place(call: rx, grid: grid) : nil
            let ent = CountryFile.shared.entity(forCall: rx)
            return Spot(id: "\(rx)|\(Int(t))|\(hz)", receiver: rx, grid: grid,
                        band: hz > 0 ? Bands.name(hz) : "", mode: a["mode"] ?? "",
                        snr: a["sNR"].flatMap(Int.init), time: Date(timeIntervalSince1970: t),
                        country: a["receiverDXCC"].flatMap { $0.isEmpty ? nil : $0 } ?? ent?.name ?? "",
                        region: a["receiverRegion"] ?? "", continent: ent?.continent ?? "", coordinate: at,
                        km: home.flatMap { h in at.map { Geo.distanceKm(h, $0) } },
                        bearing: home.flatMap { h in at.map { Geo.bearing(h, $0) } })
        }
    }
}

// MARK: - What the reports say

struct PSKSummary {
    struct Pair: Identifiable {
        var id: String { call }
        let call: String
        let theyHearMe: Int
        let iHearThem: Int
    }
    var status: Status = .warning
    var headline = ""
    var detail = ""
    var spots = 0
    var latest: [PSKReporter.Spot] = []          // one per receiver: its latest report, newest first
    var countries = 0
    var farthest: PSKReporter.Spot?
    var medianSNR: Int?
    var bestSNR: Int?
    var byBand: [Count] = []                     // receivers per band (every band)
    var byContinent: [Count] = []
    var pairs: [Pair] = []                       // stations that hear you and that you hear
    var meanDiff: Double?                        // their SNR of you minus yours of them
    var compareText = ""
}

extension Station {
    static let pskWindows: [(TimeInterval, String)] = [(900, "15 min"), (3600, "1 hr"), (6 * 3600, "6 hr"), (24 * 3600, "24 hr")]

    /// When you last keyed the radio for a transmission (not Tune).
    var transmittedLately: Bool { lastTxAt.map { Date().timeIntervalSince($0) < 3600 } ?? false }

    @MainActor func pskSummary(window: TimeInterval, allBands: Bool) -> PSKSummary {
        var s = PSKSummary()
        let now = Date()
        let inWindow = psk.spots.filter { now.timeIntervalSince($0.time) <= window }
        let shown = allBands ? inWindow : inWindow.filter { $0.band == band }
        s.spots = shown.count
        var seen = Set<String>()
        s.latest = shown.filter { seen.insert($0.receiver).inserted }             // spots are newest first
        s.countries = Set(s.latest.map(\.country).filter { !$0.isEmpty }).count
        s.farthest = s.latest.filter { $0.km != nil }.max { $0.km! < $1.km! }
        let snrs = shown.compactMap(\.snr).sorted()
        s.medianSNR = snrs.isEmpty ? nil : snrs[snrs.count / 2]
        s.bestSNR = snrs.last

        // Receivers per band, from every band (the band filter shows one of them).
        var perBand: [String: Set<String>] = [:]
        for x in inWindow { perBand[x.band, default: []].insert(x.receiver) }
        let order = Bands.all.map(\.name)
        s.byBand = perBand.map { Count(label: $0.key, count: $0.value.count) }
            .sorted { (order.firstIndex(of: $0.label) ?? 99) < (order.firstIndex(of: $1.label) ?? 99) }
        var perCont: [String: Int] = [:]
        for x in s.latest where !x.continent.isEmpty { perCont[x.continent, default: 0] += 1 }
        s.byContinent = perCont.map { Count(label: LogStats.continentNames[$0.key] ?? $0.key, count: $0.value) }
            .sorted { $0.count > $1.count }

        // Both ways: stations that report you and that you decoded, on the same band, in the window.
        var mine: [String: [Int]] = [:]
        for r in rows where r.kind != .mine && !r.call.isEmpty {
            guard let snr = r.snr, now.timeIntervalSince1970 - Double(r.slot) * r.mode.period <= window,
                  allBands || r.band == band else { continue }
            mine[Calls.clean(r.call) + "|" + r.band, default: []].append(snr)
        }
        var theirs: [String: [Int]] = [:]
        for x in shown { if let snr = x.snr { theirs[Calls.clean(x.receiver) + "|" + x.band, default: []].append(snr) } }
        func median(_ a: [Int]) -> Int { let b = a.sorted(); return b[b.count / 2] }
        s.pairs = theirs.compactMap { key, t in
            guard let m = mine[key] else { return nil }
            return PSKSummary.Pair(call: String(key.split(separator: "|")[0]), theyHearMe: median(t), iHearThem: median(m))
        }.sorted { $0.call < $1.call }
        if !s.pairs.isEmpty {
            let d = s.pairs.map { Double($0.theyHearMe - $0.iHearThem) }
            s.meanDiff = d.reduce(0, +) / Double(d.count)
        }
        s.compareText = Self.compareText(s.meanDiff, count: s.pairs.count)

        // The headline: are you getting out right now?
        let recent = shown.filter { now.timeIntervalSince($0.time) <= 900 }
        let recentRx = Set(recent.map(\.receiver)).count
        let where_ = allBands ? "" : " on \(band)"
        if myCall.isEmpty {
            (s.status, s.headline, s.detail) = (.warning, "Set your call sign", "PSK Reporter is searched for your call.")
        } else if psk.lastFetch == nil {
            (s.status, s.headline, s.detail) = (.warning, psk.loading ? "Asking PSK Reporter…" : "Not checked yet",
                psk.error ?? "It's checked while you transmit, and while this page is open.")
        } else if recentRx > 0 {
            s.status = .good
            s.headline = "Heard by \(recentRx) station\(recentRx == 1 ? "" : "s") in the last 15 min" + where_
            let far = recent.filter { $0.km != nil }.max { $0.km! < $1.km! }
            s.detail = [far.map { "Farthest \(LogPage.distance($0.km!)): \($0.receiver), \($0.country)" },
                        s.medianSNR.map { "median \($0) dB" }].compactMap { $0 }.joined(separator: " · ")
        } else if let last = s.latest.first {
            s.status = transmittedLately ? .serious : .warning
            s.headline = "No reports in the last 15 min" + where_
            s.detail = "Last heard \(Self.ago(last.time)) by \(last.receiver) (\(last.country))."
                + (transmittedLately ? " Reports usually show within 5–10 minutes of a transmission." : " You haven't transmitted lately.")
        } else {
            s.status = transmittedLately ? .serious : .warning
            s.headline = "No reports" + where_ + " in the last " + (Self.pskWindows.first { $0.0 == window }?.1 ?? "while")
            s.detail = transmittedLately
                ? "Receivers upload every few minutes: give it 10 minutes after you start. Still nothing? Check the power output, SWR and Tx audio."
                : "You haven't transmitted lately."
        }
        return s
    }

    static func compareText(_ diff: Double?, count: Int) -> String {
        guard let d = diff else {
            return "None of the stations that report you were decoded here in this time, so there's nothing to compare yet."
        }
        let n = Int(abs(d).rounded())
        let base = count < 3 ? "Only \(count) station\(count == 1 ? "" : "s") to compare so far. " : ""
        if d >= 3 { return base + "They hear you about \(n) dB better than you hear them: you're getting out well." }
        if d > -3 { return base + "About even: they hear you about as well as you hear them." }
        return base + "They hear you about \(n) dB weaker than you hear them. Normal when they run more power or bigger antennas; "
            + "if it's large everywhere, check your power output, SWR and Tx audio."
    }

    static func ago(_ d: Date) -> String {
        let m = Int(Date().timeIntervalSince(d) / 60)
        return m < 1 ? "just now" : m < 60 ? "\(m) min ago" : "\(m / 60) hr \(m % 60) min ago"
    }
}

// MARK: - Page

struct PSKReporterPage: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var psk: PSKReporter
    @AppStorage("pskWindow") private var window: Double = 3600
    @AppStorage("pskAllBands") private var allBands = false
    @AppStorage("pskSort") private var sort = Sort.latest

    enum Sort: String, CaseIterable { case latest = "Latest", farthest = "Farthest", strongest = "Strongest" }

    var body: some View {
        let s = c.pskSummary(window: window, allBands: allBands)
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                summary(s)
                tiles(s)
                HStack(alignment: .top, spacing: 12) {
                    Card(title: "Who hears you") { PSKMap(home: c.homeCoordinate, homeLabel: c.shownCall, spots: s.latest).equatable().frame(height: 380) }
                        .frame(maxWidth: .infinity)
                    VStack(spacing: 12) {
                        Card(title: "Receivers by band") { bars(s.byBand) }
                        Card(title: "By continent") { bars(s.byContinent) }
                    }
                    .frame(width: 340)
                }
                compare(s)
                receivers(s)
                Text("From PSK Reporter (pskreporter.info), reported by stations running WSJT-X, JTDX and skimmers. "
                     + "Receivers upload every few minutes, so reports lag 5–10 minutes. Checked every 5 minutes while you "
                     + "transmit or this page is open; only your call sign is sent.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            .padding(20)
            .frame(maxWidth: 1200)
            .frame(maxWidth: .infinity)
        }
        .onAppear { psk.viewed() }
        .toolbar {
            ToolbarItemGroup {
                Picker("Time", selection: $window) {
                    ForEach(Station.pskWindows, id: \.0) { Text($0.1).tag($0.0) }
                }
                .pickerStyle(.segmented).help("How far back")
                Picker("Bands", selection: $allBands) {
                    Text(c.band).tag(false)
                    Text("All bands").tag(true)
                }
                .pickerStyle(.segmented)
            }
        }
    }

    private func summary(_ s: PSKSummary) -> some View {
        Card {
            HStack(alignment: .top, spacing: 14) {
                ZStack {
                    RoundedRectangle(cornerRadius: 12, style: .continuous).fill(s.status.color.gradient)
                    Image(systemName: "antenna.radiowaves.left.and.right").font(.system(size: 24, weight: .semibold)).foregroundStyle(.white)
                }
                .frame(width: 56, height: 56)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(s.headline).font(.title2.weight(.semibold))
                        if psk.loading { ProgressView().controlSize(.small) }
                    }
                    Text(s.detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    if let e = psk.error, psk.lastFetch != nil {
                        Label(e, systemImage: "wifi.exclamationmark").font(.callout).foregroundStyle(.secondary)
                    }
                }
                Spacer(minLength: 0)
                if let f = psk.lastFetch {
                    Text("Updated \(f.formatted(date: .omitted, time: .shortened))").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }

    private func tiles(_ s: PSKSummary) -> some View {
        HStack(spacing: 12) {
            StatTile(title: "Receivers", value: "\(s.latest.count)", detail: "stations that decoded you", symbol: "person.2.wave.2")
            StatTile(title: "Countries", value: "\(s.countries)", detail: s.byContinent.prefix(3).map(\.label).joined(separator: ", "), symbol: "globe")
            StatTile(title: "Farthest", value: s.farthest?.km.map(LogPage.distance) ?? "—",
                     detail: s.farthest.map { "\($0.receiver) · \($0.country)" }, symbol: "location.north.line")
            StatTile(title: "Median SNR", value: s.medianSNR.map { "\($0) dB" } ?? "—",
                     detail: s.bestSNR.map { "best \($0) dB" }, symbol: "waveform")
            StatTile(title: "Last report", value: s.latest.first.map { Station.ago($0.time) } ?? "—",
                     detail: s.latest.first.map { $0.receiver }, symbol: "clock")
        }
    }

    private func compare(_ s: PSKSummary) -> some View {
        Card(title: "Both ways: them hearing you vs. you hearing them") {
            VStack(alignment: .leading, spacing: 10) {
                Text(s.compareText).fixedSize(horizontal: false, vertical: true)
                if !s.pairs.isEmpty {
                    let top = s.pairs.sorted { abs($0.theyHearMe - $0.iHearThem) > abs($1.theyHearMe - $1.iHearThem) }.prefix(12)
                    Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 4) {
                        GridRow {
                            Text("Station"); Text("They hear you"); Text("You hear them"); Text("Difference")
                        }
                        .font(.caption).foregroundStyle(.secondary)
                        ForEach(Array(top)) { p in
                            GridRow {
                                Text(p.call).fontWeight(.semibold)
                                Text("\(p.theyHearMe) dB").monospacedDigit()
                                Text("\(p.iHearThem) dB").monospacedDigit()
                                Text(String(format: "%+d dB", p.theyHearMe - p.iHearThem)).monospacedDigit()
                                    .foregroundStyle(p.theyHearMe - p.iHearThem <= -6 ? Status.serious.color : .secondary)
                            }
                        }
                    }
                }
            }
        }
    }

    private func receivers(_ s: PSKSummary) -> some View {
        let list: [PSKReporter.Spot] = switch sort {
        case .latest: s.latest
        case .farthest: s.latest.sorted { ($0.km ?? -1) > ($1.km ?? -1) }
        case .strongest: s.latest.sorted { ($0.snr ?? -99) > ($1.snr ?? -99) }
        }
        return Card(title: "Receivers (\(s.latest.count))", trailing: AnyView(
            Picker("Sort", selection: $sort) { ForEach(Sort.allCases, id: \.self) { Text($0.rawValue).tag($0) } }
                .pickerStyle(.segmented).labelsHidden().frame(width: 260))) {
            if list.isEmpty {
                Text("No one has reported you in this time.").foregroundStyle(.secondary)
            } else {
                Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 5) {
                    GridRow {
                        Text("Call"); Text("Where"); Text("Distance"); Text("Band"); Text("SNR"); Text("Heard")
                    }
                    .font(.caption).foregroundStyle(.secondary)
                    ForEach(list.prefix(200)) { x in
                        GridRow {
                            Text(x.receiver).fontWeight(.semibold)
                            Text([x.country, x.region].filter { !$0.isEmpty }.joined(separator: " · ")).lineLimit(1).foregroundStyle(.secondary)
                            Text(x.km.map { LogPage.distance($0) + (x.bearing.map { " " + Geo.compass($0) } ?? "") } ?? "—").monospacedDigit()
                            Text(x.band)
                            Text(x.snr.map { "\($0) dB" } ?? "—").monospacedDigit().foregroundStyle(PSKMap.color(x.snr))
                            Text(Station.ago(x.time)).foregroundStyle(.secondary)
                        }
                    }
                }
            }
        }
    }

    private func bars(_ data: [Count]) -> some View {
        let top = Double(data.map(\.count).max() ?? 1)
        return VStack(alignment: .leading, spacing: 8) {
            if data.isEmpty { Text("—").foregroundStyle(.secondary) }
            ForEach(data) { d in
                HStack(spacing: 10) {
                    Text(d.label).font(.callout).lineLimit(1).frame(width: 110, alignment: .leading)
                    GeometryReader { g in
                        RoundedRectangle(cornerRadius: 3, style: .continuous).fill(Color.accentColor)
                            .frame(width: max(3, g.size.width * Double(d.count) / top))
                            .frame(maxHeight: .infinity, alignment: .center)
                    }
                    .frame(height: 12)
                    Text("\(d.count)").font(.callout).foregroundStyle(.secondary).monospacedDigit().frame(width: 36, alignment: .trailing)
                }
            }
        }
    }
}

/// The receivers on a map, coloured by how well they hear you. Redrawn only when they change.
struct PSKMap: View, Equatable {
    let home: CLLocationCoordinate2D?
    let homeLabel: String
    let spots: [PSKReporter.Spot]

    static func == (a: Self, b: Self) -> Bool {
        a.homeLabel == b.homeLabel && a.home?.latitude == b.home?.latitude && a.home?.longitude == b.home?.longitude
            && a.spots.map(\.id) == b.spots.map(\.id)
    }

    static func color(_ snr: Int?) -> Color {
        guard let s = snr else { return .secondary }
        return s >= -10 ? Status.good.color : s >= -17 ? Status.warning.color : Status.serious.color
    }

    var body: some View {
        Map(initialPosition: .region(MKCoordinateRegion(center: home ?? CLLocationCoordinate2D(latitude: 39, longitude: -95),
                                                        span: MKCoordinateSpan(latitudeDelta: 70, longitudeDelta: 120)))) {
            ForEach(spots.filter { $0.coordinate != nil }) { s in
                Annotation("", coordinate: s.coordinate!, anchor: .center) {
                    Circle().fill(Self.color(s.snr)).overlay(Circle().strokeBorder(.white.opacity(0.8), lineWidth: 1))
                        .frame(width: 10, height: 10)
                        .help("\(s.receiver) · \(s.country) · \(s.snr.map { "\($0) dB" } ?? "") · \(s.band)")
                }
            }
            if let home {
                Annotation(homeLabel, coordinate: home, anchor: .center) {
                    Image(systemName: "house.fill").font(.system(size: 12, weight: .bold)).foregroundStyle(.white)
                        .padding(5).background(Color.accentColor, in: Circle())
                }
            }
        }
        .mapStyle(.standard(elevation: .flat, emphasis: .muted))
        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(alignment: .bottomLeading) {
            HStack(spacing: 10) {
                ForEach([("≥ −10 dB", -5), ("−11 to −17", -14), ("≤ −18", -20)], id: \.0) { l in
                    HStack(spacing: 4) { Circle().fill(Self.color(l.1)).frame(width: 8, height: 8); Text(l.0) }
                }
            }
            .font(.caption).padding(6).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 6)).padding(8)
        }
    }
}

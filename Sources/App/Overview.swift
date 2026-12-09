import SwiftUI
import MapKit

// MARK: - Map of who's on (the Dashboard's map)
//
// A clean map of who's on and who you've worked today. It only labels what matters (the station
// you're working, stations calling you, new countries); everything else is a dot you can hover.

/// A QSO from today's log, placed on the map.
struct ContactPin: Identifiable {
    var id: String { call + "|" + band }
    let call: String
    let band: String
    let time: Date
    let country: String
    let sent: String
    let rcvd: String
    let km: Double?
    let bearing: Double?
    let coordinate: CLLocationCoordinate2D
}

// MARK: Map

struct OverviewMap: View {
    @EnvironmentObject var c: Station
    /// The card on the map naming the station you're working (off where the page shows it anyway).
    var showPathCard = true

    var body: some View {
        OverviewMapLayer(c: c, key: OverviewMapLayer.Key(c))
            .equatable()
            .overlay(alignment: .topLeading) { if showPathCard { PathCard().padding(10) } }
            // Clear of the Maps logo in the corner (it must stay visible).
            .overlay(alignment: .bottomLeading) { legend.padding(.horizontal, 10).padding(.bottom, 30) }
            .onChange(of: c.overviewPosition.positionedByUser) { _, byUser in
                if byUser && c.overviewAutoZoom { c.overviewAutoZoom = false }    // you moved it: leave it there
            }
            .onAppear { c.frameOverview(force: true) }
    }

    static let hhmm: DateFormatter = {
        let f = DateFormatter(); f.timeZone = TimeZone(identifier: "UTC"); f.dateFormat = "HH:mm"; return f
    }()

    /// A small square on the map (about 40 km a side), for a contact drawn as a shape.
    static func square(at c: CLLocationCoordinate2D) -> [CLLocationCoordinate2D] {
        let h = 0.18, w = h / max(0.2, cos(c.latitude * .pi / 180))
        return [.init(latitude: c.latitude + h, longitude: c.longitude - w), .init(latitude: c.latitude + h, longitude: c.longitude + w),
                .init(latitude: c.latitude - h, longitude: c.longitude + w), .init(latitude: c.latitude - h, longitude: c.longitude - w)]
    }

    /// One polygon over the whole world (no seams), traced in 10° steps so it can't wrap the wrong way.
    static let shade: [CLLocationCoordinate2D] = {
        let top = stride(from: -180.0, through: 180, by: 10).map { CLLocationCoordinate2D(latitude: 85, longitude: $0) }
        let bottom = stride(from: 180.0, through: -180, by: -10).map { CLLocationCoordinate2D(latitude: -85, longitude: $0) }
        return top + bottom
    }()

    /// One row when it fits; two on a narrow map (it was cut off at the window's smallest size).
    private var legend: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) { controls; keys }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(.regularMaterial, in: Capsule())
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 12) { controls }
                HStack(spacing: 10) { keys }
            }
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .font(.caption)
    }

    @ViewBuilder private var controls: some View {
        Picker("Map", selection: $c.mapClean) {
            Text("Clean").tag(true)
            Text("Detailed").tag(false)
        }
        .pickerStyle(.segmented).labelsHidden().fixedSize().controlSize(.small)
        .help("Clean: dimmed satellite imagery, no labels. Detailed: the standard map.")
        Toggle(isOn: $c.mapShowQSOs) {
            HStack(spacing: 4) {
                Capsule().fill(Hue.other).frame(width: 12, height: 2.5)
                Text("QSOs")
            }
        }
        .toggleStyle(.checkbox)
        .help("Lines between other stations working each other")
    }

    @ViewBuilder private var keys: some View {
        key(Circle().fill(Hue.callingMe), "Calling you")
        key(Circle().fill(Hue.cq), "CQ")
        key(Circle().fill(Hue.other), "In a QSO")
        key(RoundedRectangle(cornerRadius: 2).fill(Color.white.opacity(0.9))
                .overlay(RoundedRectangle(cornerRadius: 2).strokeBorder(.black.opacity(0.5), lineWidth: 0.5)), "Worked today")
    }

    private func key<S: View>(_ shape: S, _ text: String) -> some View {
        HStack(spacing: 4) { shape.frame(width: 8, height: 8); Text(text) }
    }
}

/// The map itself. SwiftUI's Map rebuilds every pin (an AppKit view each, laid out again) each
/// time its body runs, and the Station changes several times a second: redrawn on every change,
/// a busy band kept the main thread fully busy and the app froze. So it's redrawn only when
/// what it shows changes.
private struct OverviewMapLayer: View, Equatable {
    let c: Station
    let key: Key

    /// Everything the map shows comes from these.
    struct Key: Equatable {
        /// What's drawn for each station heard (not when it was last heard or its signal: the
        /// roster changes every period, and redrawing 100+ map annotations costs ~100 ms or more).
        let roster: [String]
        let target: String
        let targetAt: [Double]
        let myCall: String
        let myGrid: String
        let logCount: Int
        let utcDay: Int
        let clean: Bool
        let showQSOs: Bool
        let privacy: Bool
        let position: MapCameraPosition

        init(_ c: Station) {
            roster = c.roster.map { "\($0.call)|\($0.grid)|\($0.kind)|\($0.workedBand)|\($0.tag ?? "")" }
            target = c.qsoCall
            targetAt = c.targetCoordinate.map { [$0.latitude, $0.longitude] } ?? []
            myCall = c.myCall
            myGrid = c.myGrid
            logCount = c.stats.entries.count
            utcDay = Int(Date().timeIntervalSince1970 / 86_400)
            clean = c.mapClean
            showQSOs = c.mapShowQSOs
            privacy = c.privacyMode
            position = c.overviewPosition
        }
    }

    static func == (a: Self, b: Self) -> Bool { a.key == b.key }

    var body: some View {
        let home = c.homeCoordinate
        let heard = c.roster.filter { !$0.grid.isEmpty }
        let target = c.qsoCall
        let pins = c.todaysContacts
        let heardCalls = Set(heard.map(\.call))
        let others = c.mapShowQSOs ? c.otherQSOs : []
        Map(position: Binding(get: { c.overviewPosition }, set: { c.overviewPosition = $0 })) {
            // Clean style: no labels or borders, the imagery dimmed so the stations stand out.
            if c.mapClean {
                MapPolygon(coordinates: OverviewMap.shade)
                    .foregroundStyle(Color.black.opacity(0.42))
            }
            // Other stations working each other: a thin line between them, and a ring for the
            // partner when it isn't heard here (a dashed ring: placed by its country, not its grid).
            if c.mapShowQSOs {
                ForEach(others) { q in
                    MapPolyline(coordinates: Geo.arc(q.aAt, q.bAt, bow: 0.12, steps: 40))
                        .stroke(Hue.other.opacity(0.55), style: StrokeStyle(lineWidth: 1.3, lineCap: .round))
                }
                ForEach(others.filter { !heardCalls.contains($0.b) && !Calls.same($0.b, target) }) { q in
                    Annotation(q.b, coordinate: q.bAt, anchor: .center) {
                        Circle()
                            .strokeBorder(Hue.other.opacity(0.9), style: StrokeStyle(lineWidth: 1.5, dash: q.bExact ? [] : [2, 2]))
                            .frame(width: 8, height: 8)
                            .help("\(q.b) · working \(q.a)" + (q.bExact ? "" : " · placed by country (grid not heard)")
                                  + "\n\(c.redact(q.message))")
                    }
                    .annotationTitles(.hidden)
                }
            }
            if let home {
                // Stations calling you: a dashed line to you.
                ForEach(heard.filter { $0.kind == .toMe && !Calls.same($0.call, target) }) { s in
                    if let p = Geo.place(call: s.call, grid: s.grid) {
                        MapPolyline(coordinates: Geo.arc(p, home))
                            .stroke(Hue.callingMe.opacity(0.85), style: StrokeStyle(lineWidth: 1.6, lineCap: .round, dash: [5, 4]))
                    }
                }
                // The station you're working: a glowing arc.
                if let dx = c.targetCoordinate {
                    MapPolyline(coordinates: Geo.arc(home, dx))
                        .stroke(Color.accentColor.opacity(0.22), style: StrokeStyle(lineWidth: 9, lineCap: .round))
                    MapPolyline(coordinates: Geo.arc(home, dx))
                        .stroke(Color.accentColor, style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
                }
            }
            // Today's contacts (not on the air right now): small white squares. Each map annotation
            // is a view MapKit lays out on every update, so only the newest 30 are (with details
            // on hover); older ones are drawn as shapes, and the count stays flat through the day.
            let shown = pins.filter { !heardCalls.contains($0.call) && !Calls.same($0.call, target) }
            let recent = shown.sorted { $0.time > $1.time }
            ForEach(recent.dropFirst(30)) { p in
                MapPolygon(coordinates: OverviewMap.square(at: p.coordinate))
                    .foregroundStyle(Color.white.opacity(0.85))
                    .stroke(.black.opacity(0.5), lineWidth: 0.5)
            }
            ForEach(recent.prefix(30)) { p in
                Annotation(p.call, coordinate: p.coordinate, anchor: .center) {
                    RoundedRectangle(cornerRadius: 2)
                        .fill(Color.white.opacity(0.9))
                        .overlay(RoundedRectangle(cornerRadius: 2).strokeBorder(.black.opacity(0.5), lineWidth: 0.5))
                        .frame(width: 7, height: 7)
                        .help(pinHelp(p))
                }
                .annotationTitles(.hidden)
            }
            // On the air now.
            ForEach(heard) { s in
                if let p = Geo.place(call: s.call, grid: s.grid) {
                    Annotation(s.call, coordinate: p, anchor: .center) {
                        HeardDot(s: s, isTarget: Calls.same(s.call, target), message: c.redact(s.message))
                            // The newest decode, not the one when the map was last redrawn.
                            .onTapGesture(count: 2) { c.call(c.roster.first { $0.call == s.call }?.decode ?? s.decode) }
                    }
                    .annotationTitles(.hidden)
                }
            }
            // The station you're working, if it isn't in the roster (e.g. heard a while ago).
            if let dx = c.targetCoordinate, !heardCalls.contains(target) {
                Annotation(target, coordinate: dx, anchor: .center) {
                    MapLabel(text: target, color: .accentColor, bold: true)
                }
                .annotationTitles(.hidden)
            }
            if let home {
                Annotation("Me", coordinate: home, anchor: .center) {
                    Image(systemName: "house.fill")
                        .font(.system(size: 10, weight: .bold)).foregroundStyle(.white)
                        .padding(5).background(Color.accentColor, in: Circle())
                        .overlay(Circle().strokeBorder(.white.opacity(0.9), lineWidth: 1.5))
                        .help(c.shownCall)
                }
                .annotationTitles(.hidden)
            }
        }
        .mapStyle(c.mapClean ? .imagery(elevation: .flat)
                  : .standard(elevation: .flat, emphasis: .muted, pointsOfInterest: .excludingAll, showsTraffic: false))
        .mapControls {
            MapZoomStepper()
            MapScaleView()
        }
    }

    private func pinHelp(_ p: ContactPin) -> String {
        var bits = ["\(p.call) · worked \(OverviewMap.hhmm.string(from: p.time)) UTC on \(p.band)"]
        if !p.country.isEmpty { bits.append(p.country) }
        if let km = p.km { bits.append(LogPage.distance(km) + (p.bearing.map { " \(Geo.compass($0))" } ?? "")) }
        bits.append("sent \(p.sent), rcvd \(p.rcvd)")
        return bits.joined(separator: " · ")
    }
}

/// A station on the air. Only the important ones get a name next to the dot.
struct HeardDot: View {
    let s: RosterEntry
    let isTarget: Bool
    let message: String         // redacted in privacy mode

    var body: some View {
        let color = isTarget ? Color.accentColor : Hue.of(s.kind)
        let labelled = isTarget || s.kind == .toMe || s.newCountry || s.newCountryBand
        HStack(spacing: 4) {
            Circle()
                .fill(s.workedBand ? Color.clear : color)
                .overlay(Circle().strokeBorder(color, lineWidth: 2))
                .overlay(Circle().strokeBorder(.white.opacity(0.9), lineWidth: s.tag != nil ? 1.2 : 0).padding(-2.5))
                .frame(width: isTarget ? 12 : 9, height: isTarget ? 12 : 9)
            if labelled {
                MapLabel(text: s.call, color: color, bold: isTarget)
            }
        }
        // Keep the dot itself on the station's spot, with the label hanging off to the right.
        .offset(x: labelled ? labelWidth / 2 : 0)
        .help("\(s.call)\(s.country.isEmpty ? "" : " · \(s.country)") · \(s.snr) dB"
              + (s.km.map { " · \(LogPage.distance($0))" } ?? "") + (s.tag.map { " · \($0)" } ?? "")
              + (s.workedBand ? " · worked today" : "") + "\n\(message)")
    }

    private var labelWidth: CGFloat { CGFloat(s.call.count) * 6.6 + 14 }
}

struct MapLabel: View {
    let text: String
    let color: Color
    var bold = false

    var body: some View {
        Text(text)
            .font(.system(size: 10, weight: bold ? .bold : .semibold, design: .rounded))
            .foregroundStyle(.white)
            .padding(.horizontal, 5).padding(.vertical, 1.5)
            .background(color.opacity(0.9), in: Capsule())
            .fixedSize()
    }
}

/// Home -> the station you're working: who, where, how far, and the reports.
struct PathCard: View {
    @EnvironmentObject var c: Station

    var body: some View {
        if let t = c.engine.target {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Image(systemName: c.transmitting ? "dot.radiowaves.up.forward" : "arrow.left.arrow.right")
                        .foregroundStyle(c.transmitting ? .red : Color.accentColor)
                    Text(t.call).font(.headline)
                    if let country = CountryFile.shared.entity(forCall: t.call)?.name {
                        Text(country).foregroundStyle(.secondary)
                    }
                }
                if let line = c.targetPathLine { Text(line).font(.callout).foregroundStyle(.secondary).monospacedDigit() }
                HStack(spacing: 10) {
                    Label(t.sent.isEmpty ? "—" : t.sent, systemImage: "arrow.up.right").help("Report sent")
                    Label(t.rcvd.isEmpty ? "—" : t.rcvd, systemImage: "arrow.down.left").help("Report received")
                    Text(c.stepText(t.step)).foregroundStyle(.secondary)
                }
                .font(.callout.monospacedDigit())
            }
            .padding(10)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }
}

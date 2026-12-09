import SwiftUI
import MapKit

// MARK: - Call Roster (GridTracker-style)

struct RosterPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        let list = filtered
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Picker("Show", selection: $c.rosterFilter) {
                    Text("Everyone").tag("all")
                    Text("CQ Only").tag("cq")
                    Text("Needed").tag("new")
                }
                .pickerStyle(.segmented).labelsHidden().frame(width: 280)
                CallFilterField()
                Text("Heard in the last \(c.rosterMinutes) min on \(c.band) \(c.mode.rawValue)")
                    .font(.callout).foregroundStyle(.secondary)
                Spacer()
                Text("\(list.count) station\(list.count == 1 ? "" : "s")").foregroundStyle(.secondary)
            }
            .padding(.horizontal, 16).padding(.vertical, 10)
            Divider()
            Table(list) {
                TableColumn("Call") { e in
                    HStack(spacing: 6) {
                        RoundedRectangle(cornerRadius: 1.5).fill(Hue.of(e.kind)).frame(width: 3, height: 14)
                        Text(e.call).fontWeight(.semibold)
                            .foregroundStyle(e.workedBand ? .secondary : .primary)
                    }
                    .contentShape(Rectangle())
                    .onTapGesture(count: 2) { c.call(e.decode) }
                }
                .width(min: 80, ideal: 100)
                TableColumn("Needed") { e in
                    if let t = e.tag {
                        Text(t).font(.caption.weight(.bold)).foregroundStyle(.white)
                            .padding(.horizontal, 6).padding(.vertical, 1)
                            .background(e.newCountry ? Color.pink : e.newCountryBand ? Color.purple : Color.teal, in: Capsule())
                    } else if e.workedBand {
                        Text("Worked today").font(.caption).foregroundStyle(.secondary)
                    } else if !e.workedAny {
                        Text("New Call").font(.caption).foregroundStyle(.secondary)
                    }
                }
                .width(min: 80, ideal: 110)
                TableColumn("Country") { e in
                    Text(e.country.isEmpty ? "—" : [e.country, c.region(of: e.call)].compactMap { $0 }.joined(separator: " · ")).lineLimit(1)
                }
                    .width(min: 90, ideal: 140)
                TableColumn("Grid") { e in Text(e.grid) }
                    .width(min: 40, ideal: 50)
                TableColumn("Distance") { e in Text(e.km.map(LogPage.distance) ?? "—").monospacedDigit() }
                    .width(min: 60, ideal: 75)
                TableColumn("Heading") { e in Text(e.bearing.map { "\(Int($0.rounded()))° \(Geo.compass($0))" } ?? "—").monospacedDigit() }
                    .width(min: 60, ideal: 75)
                TableColumn("dB") { e in Text(String(format: "%+d", e.snr)).monospacedDigit() }
                    .width(min: 34, ideal: 40)
                TableColumn("Hz") { e in Text(verbatim: String(e.freq)).monospacedDigit().foregroundStyle(.secondary)
                        .help("Last heard \(e.lastHeard.formatted(date: .omitted, time: .standard))") }
                    .width(min: 40, ideal: 46)
                TableColumn("LoTW") { e in
                    if e.lotw { Image(systemName: "checkmark.seal.fill").foregroundStyle(.green).help("Uploads to LoTW") }
                }
                .width(min: 34, ideal: 40)
                TableColumn("Last message") { e in
                    Text(c.redact(e.message)).font(.system(.callout, design: .monospaced)).lineLimit(1)
                        .contentShape(Rectangle())
                        .onTapGesture(count: 2) { c.call(e.decode) }
                }
                .width(min: 160, ideal: 240)
            }
            .overlay {
                if list.isEmpty {
                    ContentUnavailableView(c.rows.isEmpty ? "Nobody Heard Yet" : "Nobody to Show",
                                           systemImage: "person.3.sequence",
                                           description: Text("Stations appear here as they're decoded. New countries, new countries on this band and new grids are flagged. Double-click a station to call it."))
                }
            }
        }
    }

    private var filtered: [RosterEntry] {
        let shown = c.callFilterKey.isEmpty ? c.roster : c.roster.filter { c.shows($0.call, message: $0.message) }
        switch c.rosterFilter {
        case "cq": return shown.filter { $0.kind == .cq || $0.kind == .toMe }
        case "new": return shown.filter { $0.tag != nil }
        default: return shown
        }
    }
}

// MARK: - Map

/// Who's on the air (roster stations), your QSO in progress, and the grids you've worked.
struct MapPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        MapPageLayer(c: c, key: MapPageLayer.Key(c))
            .equatable()
            .overlay(alignment: .topLeading) { legend.padding(12) }
    }

    private var legend: some View {
        VStack(alignment: .leading, spacing: 6) {
            Picker("Grids", selection: $c.mapAllBands) {
                Text("Grids on \(c.band)").tag(false)
                Text("All bands").tag(true)
            }
            .pickerStyle(.segmented).labelsHidden().fixedSize()
            HStack(spacing: 12) {
                key(Hue.callingMe, "Calling you")
                key(Hue.cq, "CQ")
                key(Hue.other, "In a QSO")
            }
            Text("Hollow: worked on \(c.band). Ringed: needed. Shaded squares: grids worked.")
                .font(.caption).foregroundStyle(.secondary)
        }
        .font(.caption)
        .padding(10)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
    }

    private func key(_ color: Color, _ text: String) -> some View {
        HStack(spacing: 4) { Circle().fill(color).frame(width: 9, height: 9); Text(text) }
    }

    /// The corners of a 4-character Maidenhead square.
    static func square(_ g: String) -> [CLLocationCoordinate2D]? {
        guard let c = Maidenhead.coordinate(String(g.prefix(4))) else { return nil }
        let lat0 = c.lat - 0.5, lon0 = c.lon - 1
        return [CLLocationCoordinate2D(latitude: lat0, longitude: lon0), CLLocationCoordinate2D(latitude: lat0 + 1, longitude: lon0),
                CLLocationCoordinate2D(latitude: lat0 + 1, longitude: lon0 + 2), CLLocationCoordinate2D(latitude: lat0, longitude: lon0 + 2)]
    }
}

/// The map itself, redrawn only when what it shows changes (see OverviewMapLayer).
private struct MapPageLayer: View, Equatable {
    let c: Station
    let key: Key

    struct Key: Equatable {
        let roster: [String]        // what's drawn per station (not lastHeard/SNR: those change every period)
        let target: String
        let myCall: String
        let myGrid: String
        let band: String
        let allBands: Bool
        let logCount: Int
        let privacy: Bool

        init(_ c: Station) {
            roster = c.roster.map { "\($0.call)|\($0.grid)|\($0.kind)|\($0.workedBand)|\($0.tag ?? "")" }
            target = c.qsoCall
            myCall = c.myCall
            myGrid = c.myGrid
            band = c.band
            allBands = c.mapAllBands
            logCount = c.stats.entries.count
            privacy = c.privacyMode
        }
    }

    static func == (a: Self, b: Self) -> Bool { a.key == b.key }

    var body: some View {
        let home = c.homeCoordinate
        let grids = c.workedGrids(band: c.mapAllBands ? nil : c.band)
        let target = c.roster.first { Calls.same($0.call, c.qsoCall) }
        Map(initialPosition: .region(MKCoordinateRegion(center: home ?? CLLocationCoordinate2D(latitude: 39, longitude: -95),
                                                        span: MKCoordinateSpan(latitudeDelta: 70, longitudeDelta: 120)))) {
            ForEach(grids, id: \.self) { g in
                if let p = MapPage.square(g) {
                    MapPolygon(coordinates: p)
                        .foregroundStyle(Color.accentColor.opacity(0.22))
                        .stroke(Color.accentColor.opacity(0.5), lineWidth: 0.5)
                }
            }
            if let home, let t = target, let tc = Geo.coordinate(grid: t.grid) {
                MapPolyline(coordinates: Geo.arc(home, tc))
                    .stroke(Hue.callingMe, style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
            }
            ForEach(c.roster.filter { !$0.grid.isEmpty }) { s in
                if let p = Geo.place(call: s.call, grid: s.grid) {
                    Annotation(s.call, coordinate: p, anchor: .center) {
                        Circle()
                            .fill(s.workedBand ? Color.clear : Hue.of(s.kind))
                            .overlay(Circle().strokeBorder(Hue.of(s.kind), lineWidth: 2))
                            .overlay(Circle().strokeBorder(.white.opacity(0.8), lineWidth: s.tag != nil ? 1.5 : 0).padding(-3))
                            .frame(width: 12, height: 12)
                            .onTapGesture(count: 2) { c.call(c.roster.first { $0.call == s.call }?.decode ?? s.decode) }
                            .help("\(s.call) · \(s.country) · \(s.snr) dB\(s.tag.map { " · \($0)" } ?? "")")
                    }
                }
            }
            if let home {
                Annotation(c.shownCall, coordinate: home, anchor: .center) {
                    Image(systemName: "house.fill")
                        .font(.system(size: 12, weight: .bold)).foregroundStyle(.white)
                        .padding(5).background(Color.accentColor, in: Circle())
                }
            }
        }
        .mapStyle(.standard(elevation: .flat, emphasis: .muted))
    }
}

// MARK: - Settings

/// The serial ports, audio devices and TQSL setup the Settings pickers offer. Looking them up
/// (AVFoundation, CoreAudio, files) is slow, and the page redraws several times a second while
/// operating, so they're read when the page opens and every few seconds after, not in its body.
final class SettingsDevices: ObservableObject {
    static let shared = SettingsDevices()
    static let tick = Timer.publish(every: 3, on: .main, in: .common).autoconnect()

    struct Location: Equatable { let name: String; let call: String }
    @Published private(set) var ports: [String] = []
    @Published private(set) var inputs: [String] = []
    @Published private(set) var outputs: [String] = []
    @Published private(set) var locations: [Location] = []
    @Published private(set) var tqsl: String?

    private init() { refresh() }     // filled before the page first draws: no "(not connected)" flash

    func refresh() {
        // Only what changed: each set redraws the page.
        func set<T: Equatable>(_ k: ReferenceWritableKeyPath<SettingsDevices, T>, _ v: T) { if self[keyPath: k] != v { self[keyPath: k] = v } }
        set(\.ports, Radio.ports())
        set(\.inputs, AudioDevices.inputs())
        set(\.outputs, AudioDevices.outputs().map(\.name))
        set(\.locations, LoTW.stationLocations().map { Location(name: $0.name, call: $0.call) })
        set(\.tqsl, LoTW.findTQSL())
    }
}

struct SettingsPage: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio
    @ObservedObject private var dev = SettingsDevices.shared

    var body: some View {
        Form {
            Section("Station") {
                TextField("Callsign", text: Binding(get: { c.myCall }, set: { c.myCall = $0.uppercased() }))
                TextField("Grid", text: Binding(get: { c.myGrid }, set: { c.myGrid = $0.uppercased() }))
                HStack {
                    Text("Start from WSJT-X's settings (station, radio, audio, Tx frequency).").font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Button("Import from WSJT-X") { c.importWSJTX() }
                }
            }

            Section {
                Picker("Serial port", selection: $c.serialPort) {
                    if !dev.ports.contains(c.serialPort) { Text(c.serialPort.isEmpty ? "None" : "\(c.serialPort) (not connected)").tag(c.serialPort) }
                    ForEach(dev.ports, id: \.self) { Text($0).tag($0) }
                }
                .disabled(radio.state.isConnected)
                Picker("Baud rate", selection: $c.baud) {
                    ForEach([4800, 9600, 19_200, 38_400], id: \.self) { Text(verbatim: String($0)).tag($0) }
                }
                .disabled(radio.state.isConnected)
                Toggle("Connect at launch, and when WSJT-X quits", isOn: $c.connectAtLaunch)
                HStack {
                    switch radio.state {
                    case .connected(let rig):
                        Label("\(rig) connected · \(String(format: "%.3f MHz", Double(radio.dialHz) / 1e6))", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    case .failed(let why):
                        Label(why, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
                    case .disconnected:
                        Text(c.wsjtxRunning ? "WSJT-X is running and owns the radio. Quit it and QSO Studio connects."
                             : "Not connected.")
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if radio.state.isConnected {
                        Button("Disconnect") { c.disconnectRadio() }
                    } else {
                        Button("Connect") { c.connectRadio() }
                            .buttonStyle(.borderedProminent)
                            .disabled(c.serialPort.isEmpty || c.wsjtxRunning)
                    }
                }
            } header: {
                Text("Radio (Yaesu CAT)")
            } footer: {
                Text("FT-991/991A, FT-891, FT-710, FTdx10, FTdx101. Connecting only reads the radio; nothing is sent on the air until you press Start. PTT is by CAT, the mode is set to DATA-USB, and the radio is unkeyed if anything goes wrong (a transmission over its time, Halt Tx, quitting, or a crash).")
                    .font(.caption).foregroundStyle(.secondary)
            }

            Section("Audio") {
                Picker("Input (from radio)", selection: $c.audioIn) {
                    if !dev.inputs.contains(c.audioIn) { Text(c.audioIn.isEmpty ? "None" : "\(c.audioIn) (not connected)").tag(c.audioIn) }
                    ForEach(dev.inputs, id: \.self) { Text($0).tag($0) }
                }
                Picker("Channel", selection: $c.inRight) {
                    Text("Left / Mono").tag(false)
                    Text("Right").tag(true)
                }
                .pickerStyle(.segmented)
                Picker("Output (to radio)", selection: $c.audioOut) {
                    if !dev.outputs.contains(c.audioOut) { Text(c.audioOut.isEmpty ? "None" : "\(c.audioOut) (not connected)").tag(c.audioOut) }
                    ForEach(dev.outputs, id: \.self) { Text($0).tag($0) }
                }
                LabeledContent("Tx level") {
                    HStack {
                        Slider(value: $c.attenuation, in: 0...30, step: 0.5)
                        Text(c.attenuation == 0 ? "Full" : String(format: "−%.1f dB", c.attenuation)).monospacedDigit().frame(width: 64, alignment: .trailing)
                    }
                }
                LabeledContent("PTT to audio delay") {
                    Stepper(String(format: "%.1f s", c.txDelay), value: $c.txDelay, in: 0...0.5, step: 0.1)
                }
            }

            Section {
                Picker("Call CQ on", selection: $c.txFirst) {
                    Text("Even periods (first)").tag(true)
                    Text("Odd periods (second)").tag(false)
                }
                TextField("Directed CQ (optional)", text: $c.cqWord, prompt: Text("e.g. DX, NA, POTA"))
                Stepper("FT8: give up after \(c.maxCalls) unanswered calls", value: $c.maxCalls, in: 1...20)
                Stepper("FT4: give up after \(c.maxCallsFT4) unanswered calls", value: $c.maxCallsFT4, in: 1...30)
                Toggle("No repeat QSOs: skip stations already worked on this band today (UTC)", isOn: $c.skipWorked)
                Toggle("Split operation (Fake It, as in WSJT-X): Tx audio always 1500–2000 Hz", isOn: $c.splitFakeIt)
                    .help("The radio's dial moves in 500 Hz steps while transmitting, so the audio stays where the passband is flat "
                          + "and its harmonics fall outside it, wherever the Tx frequency is. WSJT-X recommends it.")
                Toggle("Move off busy Tx frequencies automatically (before a CQ or a call)", isOn: $c.autoClearFreq)
                Stepper("Highest Tx audio (without split): \(c.txMaxHz) Hz", value: $c.txMaxHz, in: 1000...3000, step: 100)
                    .disabled(c.splitFakeIt)
                    .help("Without split, moving off a busy frequency stays at or below this. Lower it if the radio loses power on "
                          + "high audio (QSO Studio says so in Activity when it sees that).")
                Stepper(c.watchdogMinutes == 0 ? "Tx watchdog: off" : "Tx watchdog: stop after \(c.watchdogMinutes) min with no replies",
                        value: $c.watchdogMinutes, in: 0...60, step: 5)
                Picker("Decoding", selection: $c.depth) {
                    Text("Fast").tag(1)
                    Text("Normal").tag(2)
                    Text("Deep").tag(3)
                }
                .pickerStyle(.segmented)
                LabeledContent("Decoder") {
                    Text(c.decoderInUse.isEmpty ? (JT9Decoder.executable != nil ? "WSJT-X (jt9)" : "QSO Studio") : c.decoderInUse)
                        .foregroundStyle(.secondary)
                }
                .help("WSJT-X's own decoder (jt9, inside QSO Studio) decodes each period, so you see what WSJT-X would. QSO Studio's decoder runs alongside: it names hashed calls (<...>) and adds the few weak signals jt9 misses.")
            } header: {
                Text("Operating")
            } footer: {
                Text("Hunting answers new countries first, then new countries on this band, new grids, and then the strongest signal. Contest CQs, and directed CQs that aren't for you, are never answered.")
                    .font(.caption).foregroundStyle(.secondary)
            }

            Section("Log") {
                LabeledContent("QSO Studio's log") {
                    Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([Station.logURL]) }
                }
                Toggle("Also add QSOs to WSJT-X's log (wsjtx_log.adi), if WSJT-X is installed", isOn: $c.writeWSJTXLog)
                HStack {
                    Toggle("Play a sound when a QSO is logged", isOn: $c.soundOnLog)
                    Spacer()
                    Picker("Sound", selection: Binding(get: { c.logSound }, set: { c.logSound = $0; c.playLogSound() })) {
                        ForEach(Station.systemSounds, id: \.self) { Text($0).tag($0) }
                    }
                    .labelsHidden().fixedSize()
                    .disabled(!c.soundOnLog)
                    Button { c.playLogSound() } label: { Image(systemName: "speaker.wave.2.fill") }
                        .buttonStyle(.borderless)
                        .disabled(!c.soundOnLog)
                        .help("Play it")
                }
                Text("Every QSO goes into QSO Studio's own log. Worked-before (new country, band, grid) also counts anything in WSJT-X's log.")
                    .font(.caption).foregroundStyle(.secondary)
            }

            Section {
                Toggle("Upload each QSO to LoTW as it's logged", isOn: $c.lotwUpload)
                    .disabled(dev.tqsl == nil)
                Picker("TQSL station location", selection: $c.lotwLocation) {
                    if !dev.locations.contains(where: { $0.name == c.lotwLocation }) {
                        Text(c.lotwLocation.isEmpty ? "None" : "\(c.lotwLocation) (not in TQSL)").tag(c.lotwLocation)
                    }
                    ForEach(dev.locations, id: \.name) { l in
                        Text(l.call.isEmpty ? l.name : "\(l.name) · \(l.call)").tag(l.name)
                    }
                }
                HStack {
                    if dev.tqsl == nil {
                        Label("TQSL isn't installed. Get it from arrl.org/tqsl.", systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                    } else {
                        Label(c.lotw.status, systemImage: c.lotw.queue.isEmpty ? "checkmark.circle.fill" : "clock")
                            .foregroundStyle(c.lotw.queue.isEmpty ? Color.green : Color.orange)
                    }
                    Spacer()
                    if !c.lotw.queue.isEmpty {
                        Button("Retry Now") { c.lotw.pump(location: c.lotwLocation, force: true) }.disabled(c.lotw.busy)
                    }
                    Button("Upload Whole Log") { c.lotw.uploadLog(Station.logURL, location: c.lotwLocation) }
                        .disabled(c.lotw.busy || dev.tqsl == nil)
                        .help("Sends every QSO in QSO Studio's log through TQSL. QSOs already on LoTW are skipped.")
                }
            } header: {
                Text("LoTW")
            } footer: {
                Text("Signed and uploaded with ARRL's TQSL, like GridTracker does. If TQSL or the internet isn't available, QSOs wait (even across restarts) and are retried every 5 minutes. TQSL skips anything already uploaded, so nothing is sent twice.")
                    .font(.caption).foregroundStyle(.secondary)
            }

            Section("Alerts and roster") {
                Toggle("Sound when a new country calls CQ", isOn: $c.alertNewCountry)
                Stepper("Keep stations in the roster for \(c.rosterMinutes) min", value: $c.rosterMinutes, in: 1...15)
                Toggle("Privacy mode (hide your call on screen)", isOn: $c.privacyMode)
            }

            Section {
                Toggle("Web page on the local network", isOn: $c.webEnabled)
                ForEach(c.webURLs, id: \.self) { u in
                    HStack {
                        Text(u).textSelection(.enabled).monospaced()
                        Spacer()
                        Button("Open") { if let url = URL(string: u) { NSWorkspace.shared.open(url) } }
                    }
                }
            } header: {
                Text("Web page")
            } footer: {
                Text("The same pages and controls on a phone or tablet on your network. Open the address there, then Share › Add to Home Screen. Anyone on your network can use it, controls included.").font(.caption).foregroundStyle(.secondary)
            }

            Section {
                HStack {
                    Text("QSO Studio is free. If it's earned a place in your shack, you can buy its developer a coffee.")
                    Spacer()
                    Link(destination: Links.kofi) {
                        Label("Support on Ko-fi", systemImage: "heart.fill")
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(Color(red: 1, green: 0x5E / 255, blue: 0x5B / 255))
                    .help(Links.kofi.absoluteString)
                }
            } header: {
                Text("Support")
            }
        }
        .formStyle(.grouped)
        .onAppear { dev.refresh() }
        .onReceive(SettingsDevices.tick) { _ in dev.refresh() }      // a radio or audio interface plugged in
    }
}

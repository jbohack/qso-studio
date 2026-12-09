import SwiftUI

// MARK: - Dashboard
//
// The one screen for operating: the controls along the top (Automatic or Manual), the map, the
// contact in progress, the waterfall and spectrum, and the CQs heard now, ready to call.
//
//   ┌ controls ─────────────────────────────────────────────┐
//   │ map                               │ contact + activity │
//   ├───────────────────────────────────┼────────────────────┤
//   │ waterfall / spectrum              │ CQs now            │
//   └───────────────────────────────────┴────────────────────┘

struct DashboardPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        VStack(spacing: 10) {
            DashboardNotices()
            ControlBar()
            GeometryReader { g in
                let side = min(440, max(340, g.size.width * 0.32))
                // Leave the waterfall room even with notices showing at the smallest window size.
                let topH = max(200, min(g.size.height - 170, max(260, g.size.height * 0.56)))
                VStack(spacing: 10) {
                    HStack(spacing: 10) {
                        OverviewMap(showPathCard: false)
                            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(.separator.opacity(0.6)))
                        ContactPanel().frame(width: side)
                    }
                    .frame(height: topH)
                    HStack(spacing: 10) {
                        WaterfallPanel()
                        CQPanel().frame(width: side)
                    }
                }
            }
        }
        .padding(12)
        .toolbar {
            ToolbarItem {
                Toggle(isOn: $c.overviewAutoZoom) {
                    Label("Auto Zoom", systemImage: "scope")
                }
                .toggleStyle(.button)
                .labelStyle(.titleAndIcon)
                .help(c.overviewAutoZoom ? "The map follows the action. Moving the map turns this off."
                                         : "Frame the map on what's happening again")
            }
        }
    }
}

/// Problems that need you (radio, audio, a failed transmission), above everything else.
struct DashboardNotices: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio
    @EnvironmentObject var rx: RxAudio

    var body: some View {
        if let n = c.notice {
            Notice(symbol: "exclamationmark.triangle.fill", tint: .orange, title: "Heads up", text: n) {
                Button("Dismiss") { c.clearNotice() }
            }
        }
        if case .denied = rx.state {
            Notice(symbol: "mic.slash.fill", tint: .red, title: "Microphone access is off",
                   text: "QSO Studio reads the radio's audio to decode. Allow it in System Settings › Privacy & Security › Microphone.") {
                Button("Open Settings…") {
                    NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")!)
                }
            }
        }
        if case .failed(let why) = radio.state {
            Notice(symbol: "cable.connector.slash", tint: .red, title: "Radio", text: why) {
                Button("Settings…") { c.page = .settings }
            }
        }
    }
}

// MARK: Controls

/// Status, Automatic / Manual, and the controls that go with each; mode, band and Tx frequency.
struct ControlBar: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio

    var body: some View {
        VStack(spacing: 8) {
            HStack(spacing: 14) {
                status
                Spacer(minLength: 8)
                Picker("Control", selection: $c.manualControl) {
                    Label("Automatic", systemImage: "wand.and.stars").tag(false)
                    Label("Manual", systemImage: "hand.point.up.left").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().fixedSize()
                .help("Automatic: Start works stations by itself. Manual: you pick each station (or Call CQ); one QSO at a time.")
                Divider().frame(height: 22)
                if c.manualControl { manualControls } else { automaticControls }
            }
            HStack(spacing: 14) {
                Picker("Mode", selection: Binding(get: { c.mode }, set: { c.setMode($0) })) {
                    ForEach(FTXMode.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented).labelsHidden().fixedSize()
                .disabled(c.wsjtxDialHz > 0 && !radio.state.isConnected)
                Picker("Band", selection: Binding(get: { c.band }, set: { c.setBand($0) })) {
                    if Bands.band(c.dialHz) == nil { Text("—").tag(c.band) }
                    ForEach(Bands.all) { b in Text(b.name).tag(b.name) }
                }
                .labelsHidden().fixedSize()
                .disabled(c.wsjtxDialHz > 0 && !radio.state.isConnected)
                Stepper(value: $c.txFreq, in: 200...2900, step: 10) {
                    Text(verbatim: "Tx \(c.txFreq) Hz").monospacedDigit()
                }
                .fixedSize()
                .help("Your transmit audio frequency. Click the waterfall to set it.")
                Button("Clear Spot") { if let f = c.clearFrequency() { c.txFreq = f } }
                    .help("Move Tx to a quiet spot (⇧⌘F)")
                Spacer(minLength: 8)
                Text(meters).font(.callout).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
                Text("Today \(c.stats.today) · Session \(c.qsos.count) · Last hour \(c.lastHourQSOs)")
                    .font(.callout).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
                if let t = c.clockDT {
                    Text(String(format: "DT %+.1f s", t.dt)).font(.callout.weight(abs(t.dt) > 0.5 ? .semibold : .regular))
                        .foregroundStyle(abs(t.dt) > 1 ? Color.red : abs(t.dt) > 0.5 ? Color.orange : .secondary)
                        .monospacedDigit().lineLimit(1).fixedSize()
                        .help(String(format: "Time offset: the median DT of the %d stations heard in the latest period. Near 0 means the Mac's clock is right; beyond ±1 s, check its time setting (System Settings › General › Date & Time).", t.count))
                }
            }
            .controlSize(.small)
            PeriodBar()
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(.separator.opacity(0.6)))
    }

    private var status: some View {
        HStack(spacing: 10) {
            if c.tunerStarted != nil {
                Image(systemName: "tuningfork")
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(.orange)
                    .symbolEffect(.pulse, isActive: true)
                    .frame(width: 26)
            } else {
                Image(systemName: c.transmitting ? "dot.radiowaves.up.forward" : c.running ? "antenna.radiowaves.left.and.right" : "ear")
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(c.transmitting ? .red : c.running ? Color.accentColor : .secondary)
                    .symbolEffect(.pulse, isActive: c.transmitting)
                    .frame(width: 26)
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(headline).font(.headline).lineLimit(1).truncationMode(.tail)
                    .foregroundStyle(c.tunerStarted != nil ? .orange : .primary)
                HStack(spacing: 6) {
                    if let t = c.tunerStarted {
                        // The radio's tuner is tuning (it transmits a carrier): how long, the SWR it reads.
                        // Counts by itself: nothing else redraws the bar every second now.
                        TimelineView(.periodic(from: t, by: 1)) { tl in
                            Text("\(max(0, Int(tl.date.timeIntervalSince(t)))) s"
                                 + (c.tunerSWR.map { String(format: " · SWR %.1f", $0) } ?? "")
                                 + " · QSO Studio waits until it's done")
                                .foregroundStyle(.secondary)
                        }
                    } else if let r = c.recentTunerResult, !c.transmitting {
                        Label(Station.tunerText(r), systemImage: (r.swr ?? 0) > 2 ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .foregroundStyle((r.swr ?? 0) > 2 ? .orange : .green)
                    } else if c.transmitting || (c.running && !c.txText.isEmpty) {
                        Text(c.transmitting ? "Sending" : "Next").foregroundStyle(.secondary)
                        Text(c.redact(c.txText)).font(.system(.caption, design: .monospaced).weight(.semibold))
                            .foregroundStyle(c.transmitting ? .red : .primary)
                    } else {
                        Text(subline).foregroundStyle(.secondary)
                    }
                }
                .font(.caption).lineLimit(1)
            }
        }
        .frame(minWidth: 220, alignment: .leading)
    }

    private var headline: String {
        if c.tunerStarted != nil {
            return radio.tunerTuning ? "Antenna tuner tuning…" : "Radio transmitting by itself"
        }
        if c.running { return c.redact(c.phase) }
        if !radio.state.isConnected { return c.sourceLine }
        return c.manualControl ? "Manual · pick a station to call" : "Ready"
    }

    private var subline: String {
        var bits = [c.mode.rawValue, c.band, String(format: "%.3f MHz", Double(c.dialHz) / 1e6)]
        if let p = radio.powerW, radio.state.isConnected { bits.append("\(p) W") }
        return bits.joined(separator: " · ")
    }

    private var meters: String {
        if radio.transmitting || c.tunerBusy {
            var bits: [String] = []
            if let po = radio.poMeter { bits.append("PO \(po)%") }
            if let alc = radio.alcMeter { bits.append("ALC \(alc)%") }
            if let s = radio.swr { bits.append(String(format: "SWR %.1f", s)) }
            return bits.joined(separator: " · ")
        }
        return c.lastTxReport
    }

    @ViewBuilder private var automaticControls: some View {
        Picker("Strategy", selection: $c.opMode) {
            ForEach(OpMode.allCases) { Text($0.label).tag($0) }
        }
        .pickerStyle(.segmented).labelsHidden().fixedSize()
        .help(c.opMode.detail)
        if c.running {
            Button { c.stop() } label: { Label("Stop", systemImage: "pause.fill").frame(minWidth: 70) }
                .controlSize(.large)
                .help("Stop the automation. A transmission on the air finishes. ⌘↩")
        } else {
            Button { c.start() } label: { Label("Start", systemImage: "play.fill").frame(minWidth: 70) }
                .controlSize(.large)
                .buttonStyle(.borderedProminent)
                .disabled(!c.canStart)
                .help(c.canStart ? "Start \(c.opMode.label). ⌘↩"
                      : radio.state.isConnected ? "Set your callsign and grid in Settings" : "Connect the radio in Settings to transmit")
        }
    }

    @ViewBuilder private var manualControls: some View {
        if c.running {
            Button { c.stop() } label: { Label("Stop", systemImage: "pause.fill").frame(minWidth: 70) }
                .controlSize(.large)
                .help("Stop this contact (a transmission on the air finishes). ⌘↩")
        } else {
            Button { c.callCQOnce() } label: { Label("Call CQ", systemImage: "megaphone.fill").frame(minWidth: 70) }
                .controlSize(.large)
                .buttonStyle(.borderedProminent)
                .disabled(!c.canStart)
                .help(c.canStart ? "Call CQ until someone answers, work them, then stop"
                      : radio.state.isConnected ? "Set your callsign and grid in Settings" : "Connect the radio in Settings to transmit")
        }
    }
}

// MARK: Period bar

/// The current period: red for a period we transmit in, green for one we listen in, the stretch the
/// signal is on the air (0.5 s in, 12.64 s FT8 / 5.04 s FT4), the decode point, and what's next.
/// The moving bar is a Core Animation layer the render server sweeps by itself; SwiftUI redraws
/// only once a second (a 30 fps TimelineView re-laid-out the whole window every frame).
struct PeriodBar: View {
    @EnvironmentObject var c: Station
    static let txColor = Color(red: 0.95, green: 0.25, blue: 0.22)
    static let rxColor = Color(red: 0.2, green: 0.75, blue: 0.35)

    var body: some View {
        TimelineView(PeriodTicks(period: c.mode.period)) { tl in
            let m = c.mode
            let now = tl.date.timeIntervalSince1970 + 0.05     // a tick lands on the boundary: count it as the new period
            let slot = m.slot(at: now)
            let into = now - m.start(ofSlot: slot)
            let atu = c.tunerBusy
            let tx = c.tuning || c.isTxSlot(slot) || atu
            let nextTx = c.isTxSlot(slot + 1)
            let color = atu ? Color.orange : tx ? Self.txColor : Self.rxColor
            HStack(spacing: 10) {
                Text(atu ? "ATU" : tx ? (c.tuning ? "TUNE" : "TX") : "RX")
                    .font(.caption.weight(.heavy)).foregroundStyle(.white)
                    .frame(width: 40)
                    .padding(.vertical, 2)
                    .background(color, in: Capsule())
                PeriodTrack(spec: .init(slotStart: m.start(ofSlot: slot), period: m.period,
                                        sigStart: FTXMode.txStart, sigLength: m.txDuration,
                                        decodeAt: tx ? nil : m.decodeAt, color: color))
                    .frame(height: 8)
                    .help(atu ? "The radio's antenna tuner is tuning (it transmits a carrier); QSO Studio won't key until it's done"
                          : tx ? "Transmitting this period (the shaded part is the signal on the air)"
                             : "Listening this period; it's decoded at the mark (\(String(format: "%.1f", m.decodeAt)) s)")
                Text("\(Int(max(0, m.period - into).rounded(.up))) s")
                    .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                    .frame(width: 44, alignment: .trailing)
                    .accessibilityLabel("\(Int(max(0, m.period - into).rounded(.up))) seconds left in this period")
                Text("Next: \(nextTx ? "Tx" : "Rx")")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(nextTx ? Self.txColor : .secondary)
                    .frame(width: 58, alignment: .leading)
            }
            .accessibilityElement(children: .combine)
        }
    }
}

/// Ticks each whole second counted from the period start, and at each period boundary (FT4's
/// 7.5 s periods start on the half second).
struct PeriodTicks: TimelineSchedule {
    let period: Double

    func entries(from start: Date, mode: TimelineScheduleMode) -> AnyIterator<Date> {
        var t = start.timeIntervalSince1970
        return AnyIterator {
            defer {
                let s = ((t + 0.001) / period).rounded(.down) * period
                t = min(s + (t - s + 0.001).rounded(.down) + 1, s + period)
            }
            return Date(timeIntervalSince1970: t)
        }
    }
}

/// The period bar's track: the signal's stretch, the elapsed fill (animated by Core Animation
/// from now to the period end) and the decode mark.
struct PeriodTrack: NSViewRepresentable {
    struct Spec: Equatable {
        var slotStart: Double, period: Double, sigStart: Double, sigLength: Double
        var decodeAt: Double?
        var color: Color
    }
    let spec: Spec

    func makeNSView(context: Context) -> TrackView { TrackView() }
    func updateNSView(_ v: TrackView, context: Context) { v.spec = spec }

    final class TrackView: NSView {
        private let track = CALayer(), sig = CALayer(), fill = CALayer(), mark = CALayer()
        var spec: Spec? {
            didSet {
                guard spec != oldValue else { return }
                needsLayout = true
                restart()
            }
        }

        init() {
            super.init(frame: .zero)
            wantsLayer = true
            track.masksToBounds = true
            fill.anchorPoint = CGPoint(x: 0, y: 0.5)      // scales out from the left
            track.addSublayer(sig)
            track.addSublayer(fill)
            layer?.addSublayer(track)
            layer?.addSublayer(mark)
        }
        required init?(coder: NSCoder) { fatalError() }

        // Display only: clicks and the tooltip belong to the SwiftUI view around it.
        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        override func layout() {
            super.layout()
            guard let s = spec else { return }
            let w = bounds.width, h = bounds.height
            let x = { (t: Double) in CGFloat(t / s.period) * w }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            track.frame = bounds
            track.cornerRadius = h / 2
            sig.frame = CGRect(x: x(s.sigStart), y: 0, width: x(s.sigLength), height: h)
            fill.bounds = CGRect(x: 0, y: 0, width: w, height: h)
            fill.position = CGPoint(x: 0, y: h / 2)
            mark.isHidden = s.decodeAt == nil
            mark.frame = CGRect(x: x(s.decodeAt ?? 0) - 0.75, y: -2, width: 1.5, height: h + 4)
            effectiveAppearance.performAsCurrentDrawingAppearance {
                let tint = NSColor(s.color)
                track.backgroundColor = NSColor.secondaryLabelColor.withAlphaComponent(0.18).cgColor
                mark.backgroundColor = NSColor.labelColor.withAlphaComponent(0.55).cgColor
                sig.backgroundColor = tint.withAlphaComponent(0.16).cgColor
                fill.backgroundColor = tint.withAlphaComponent(0.9).cgColor
            }
            CATransaction.commit()
        }

        override func viewDidChangeEffectiveAppearance() { needsLayout = true }

        /// Sweeps the fill from where the period is now to its end, in the render server.
        private func restart() {
            guard let s = spec else { return }
            let into = (Date().timeIntervalSince1970 - s.slotStart) / s.period
            let p = max(0, min(1, into))
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            fill.removeAnimation(forKey: "sweep")
            fill.transform = CATransform3DIdentity      // the end state: full
            if p < 1 {
                let a = CABasicAnimation(keyPath: "transform.scale.x")
                a.fromValue = p
                a.toValue = 1
                a.duration = (1 - p) * s.period
                fill.add(a, forKey: "sweep")
            }
            CATransaction.commit()
        }
    }
}

// MARK: Contact

/// The station being worked (or the last one): who, where, the reports, every message sent and
/// received; then what the station has been doing.
struct ContactPanel: View {
    @EnvironmentObject var c: Station

    var body: some View {
        let t = c.engine.target
        let call = t?.call ?? c.qsos.first?.call ?? ""
        Panel(title: t != nil ? "Working" : (call.isEmpty ? "Contact" : "Last contact"),
              trailing: AnyView(trailing)) {
            VStack(alignment: .leading, spacing: 0) {
                if call.isEmpty {
                    // Running with no contact yet (calling CQ, or waiting for one to answer): say so, not "Press Start".
                    Text(c.running ? "No contact yet: the station that answers shows here."
                         : c.manualControl ? "Click Call next to a CQ (or double-click any decode) to work that station."
                         : "Press Start: the contact in progress shows here.")
                        .font(.callout).foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .padding(16)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    header(call: call, target: t)
                        .padding(.horizontal, 12).padding(.vertical, 10)
                    Divider()
                    exchange(call: call)
                        .frame(minHeight: 90, maxHeight: .infinity)
                }
                Divider()
                activity
                    .frame(height: 112)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
        .frame(maxHeight: .infinity)
    }

    @ViewBuilder private var trailing: some View {
        if let t = c.engine.target {
            HStack(spacing: 8) {
                Text("\(t.tries) \(t.tries == 1 ? "try" : "tries")").font(.caption).foregroundStyle(.secondary)
                Button { c.skip() } label: { Label("Skip", systemImage: "forward.fill") }
                    .controlSize(.small)
                    .help("Drop \(t.call) now and move on. Not answered again for 10 minutes. ⌘⇧K")
            }
        }
    }

    private func header(call: String, target t: QSOEngine.Target?) -> some View {
        let country = CountryFile.shared.entity(forCall: call)?.name
        let region = c.region(of: call, urgent: true)
        return VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(call).font(.title2.weight(.bold))
                if let country {
                    Text([country, region].compactMap { $0 }.joined(separator: " · "))
                        .foregroundStyle(.secondary).lineLimit(1).truncationMode(.tail)
                        .help(region.map { "\($0), \(country) (from their grid)" } ?? country)
                }
                Spacer()
                if let t { Text(c.stepText(t.step)).font(.callout.weight(.medium)).foregroundStyle(Color.accentColor) }
            }
            if t != nil, let line = c.targetPathLine {
                Text(line).font(.callout).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
            }
            if let t {
                HStack(spacing: 14) {
                    Label(t.sent.isEmpty ? "—" : t.sent, systemImage: "arrow.up.right").help("Report sent")
                    Label(t.rcvd.isEmpty ? "—" : t.rcvd, systemImage: "arrow.down.left").help("Report received")
                    if t.manual { Text("picked by you").foregroundStyle(.secondary) }
                }
                .font(.callout.monospacedDigit())
            }
        }
    }

    private func exchange(call: String) -> some View {
        let lines = c.exchange(with: call)
        return ScrollView {
            VStack(alignment: .leading, spacing: 3) {
                if lines.isEmpty {
                    Text("Nothing sent or received yet").font(.callout).foregroundStyle(.secondary)
                }
                ForEach(Array(lines)) { r in
                    let sent = r.kind == .mine
                    HStack(spacing: 8) {
                        Image(systemName: sent ? "arrow.up.right" : "arrow.down.left")
                            .foregroundStyle(sent ? Color.accentColor : Hue.callingMe)
                            .frame(width: 14)
                        Text(r.utc).foregroundStyle(.secondary)
                        Text(c.redact(r.message)).fontWeight(.semibold).lineLimit(1)
                        Spacer(minLength: 4)
                        Text(sent ? "sent" : r.snr.map { String(format: "%+d dB", $0) } ?? "").foregroundStyle(.secondary)
                    }
                    .font(.system(.callout, design: .monospaced))
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .defaultScrollAnchor(.bottom)
    }

    private var activity: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(c.events.prefix(20)) { e in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(e.time, format: .dateTime.hour().minute())
                            .foregroundStyle(.tertiary).monospacedDigit()
                        Text(c.redact(e.text)).lineLimit(2).foregroundStyle(.secondary)
                    }
                    .font(.caption)
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

// MARK: CQs now

/// Everyone calling CQ in the latest period heard (replaced each period), best first (new countries, new on this band, new
/// grids, then signal). Call (or double-click) works that station.
struct CQPanel: View {
    @EnvironmentObject var c: Station

    var body: some View {
        let heard = c.newCQs
        let cqs = c.callFilterKey.isEmpty ? heard : heard.filter { c.shows($0.call, message: $0.message) }
        let callers = c.callingMe
        let fresh = cqs.filter { $0.newCountry || $0.newCountryBand }.count
        Panel(title: callers.isEmpty ? "CQs Now" : "Calling You · CQs Now", trailing: AnyView(HStack(spacing: 8) {
            CallFilterField(width: 120)
            Text(c.callFilterKey.isEmpty ? (fresh > 0 ? "\(cqs.count) · \(fresh) new" : "\(cqs.count)") : "\(cqs.count) of \(heard.count)")
                .font(.caption).foregroundStyle(fresh > 0 ? Color.pink : .secondary).monospacedDigit()
        })) {
            if cqs.isEmpty && callers.isEmpty {
                Text(c.callFilterKey.isEmpty ? "Stations calling CQ appear here after each period."
                     : "No CQ from “\(c.callFilterKey)” in the latest period. It shows here when heard.")
                    .font(.callout).foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(16)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(callers) { r in
                            callerRow(r)
                            Divider().padding(.leading, 12)
                        }
                        ForEach(cqs) { r in
                            row(r)
                            Divider().padding(.leading, 12)
                        }
                    }
                }
            }
        }
    }

    private func row(_ r: DecodeRow) -> some View {
        let working = Calls.same(r.call, c.qsoCall)
        let directed = CQInfo.parse(r.message)?.directed
        return HStack(spacing: 8) {
            Text(r.snr.map { String(format: "%+d", $0) } ?? "").font(.system(.callout, design: .monospaced))
                .foregroundStyle(.secondary).frame(width: 32, alignment: .trailing)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(r.call).font(.callout.weight(.semibold))
                        .foregroundStyle(r.workedBand ? .secondary : .primary)
                    if let tag = badge(r) {
                        Text(tag.0).font(.caption2.weight(.bold)).foregroundStyle(.white)
                            .padding(.horizontal, 4).padding(.vertical, 1)
                            .background(tag.1, in: Capsule())
                    }
                    if let directed {
                        Text(directed).font(.caption2.weight(.semibold)).foregroundStyle(Hue.cq)
                            .padding(.horizontal, 4).padding(.vertical, 1)
                            .overlay(Capsule().strokeBorder(Hue.cq.opacity(0.7)))
                    }
                }
                Text([r.country, c.region(of: r.call) ?? "", r.workedBand ? "worked today" : ""].filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer(minLength: 4)
            heard(r)
            if working {
                Text("Working").font(.caption.weight(.semibold)).foregroundStyle(Color.accentColor)
            } else {
                Button("Call") { if let d = r.decode { c.call(d) } }
                    .controlSize(.small)
                    .disabled(!c.canStart)
                    .help(c.canStart ? "Call \(r.call)" + (c.running ? " now (instead of the current station)" : " (one QSO)") : "Connect the radio to call")
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 5)
        .background(working ? Color.accentColor.opacity(0.12) : .clear)
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { if let d = r.decode { c.call(d) } }
        .help(c.redact(r.message))
    }

    /// Someone calling you: on top, in the "calling you" colour, with Answer. (Automatic answers
    /// them by itself; in Manual it's your call.)
    private func callerRow(_ r: DecodeRow) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "arrow.down.left").foregroundStyle(Hue.callingMe).frame(width: 32, alignment: .trailing)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(r.call).font(.callout.weight(.bold))
                    if let tag = badge(r) {
                        Text(tag.0).font(.caption2.weight(.bold)).foregroundStyle(.white)
                            .padding(.horizontal, 4).padding(.vertical, 1)
                            .background(tag.1, in: Capsule())
                    }
                    Text([r.snr.map { String(format: "%+d dB", $0) } ?? "", r.country, c.region(of: r.call) ?? ""]
                            .filter { !$0.isEmpty }.joined(separator: " · "))
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
                Text(c.redact(r.message)).font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer(minLength: 4)
            heard(r)
            Button("Answer") { if let d = r.decode { c.call(d) } }
                .controlSize(.small)
                .buttonStyle(.borderedProminent)
                .tint(Hue.callingMe)
                .disabled(!c.canStart)
                .help(c.canStart ? "Answer \(r.call)" : "Connect the radio to answer")
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Hue.callingMe.opacity(0.16))
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { if let d = r.decode { c.call(d) } }
        .help("\(r.call) is calling you: \(c.redact(r.message))")
    }

    /// When it was heard: the period's start, UTC to the second, as WSJT-X shows it.
    /// …and its time offset (DT), in orange when it's far off.
    private func heard(_ r: DecodeRow) -> some View {
        VStack(alignment: .trailing, spacing: 0) {
            Text(DecodeRow.clock(r.utc)).font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary)
            if let dt = r.dt {
                Text(String(format: "DT %+.1f", dt)).font(.system(.caption2, design: .monospaced))
                    .foregroundStyle(abs(dt) > 1 ? Color.orange : Color.secondary)
            }
        }
        .help("Heard at \(DecodeRow.clock(r.utc)) UTC" + (r.dt.map { String(format: ", time offset %+.1f s", $0) } ?? ""))
    }

    private func badge(_ r: DecodeRow) -> (String, Color)? {
        if r.newCountry { return ("NEW", .pink) }
        if r.newCountryBand { return ("BAND", .purple) }
        if r.newGrid { return ("GRID", .teal) }
        return nil
    }
}

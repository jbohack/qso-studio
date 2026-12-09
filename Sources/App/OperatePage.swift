import SwiftUI

// MARK: - Operate

struct OperatePage: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio

    var body: some View {
        // Everything for operating is on the Dashboard; this page is the full decode lists, the
        // Rx frequency and Tune.
        VStack(alignment: .leading, spacing: 12) {
            DashboardNotices()      // its own view: it watches the audio, which changes twice a second
            controls
            HStack(alignment: .top, spacing: 12) {
                DecodePane(title: "Band Activity", rxOnly: false)
                DecodePane(title: "Rx Frequency", rxOnly: true)
            }
        }
        .padding(16)
    }

    private var controls: some View {
        Card {
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 12) {
                GridRow {
                    Text("Mode").foregroundStyle(.secondary)
                    Picker("Mode", selection: Binding(get: { c.mode }, set: { c.setMode($0) })) {
                        ForEach(FTXMode.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .pickerStyle(.segmented).labelsHidden().fixedSize()
                    .disabled(c.wsjtxDialHz > 0 && !radio.state.isConnected)
                }
                GridRow {
                    Text("Band").foregroundStyle(.secondary)
                    HStack(spacing: 10) {
                        Picker("Band", selection: Binding(get: { c.band }, set: { c.setBand($0) })) {
                            if Bands.band(c.dialHz) == nil { Text("—").tag(c.band) }
                            ForEach(Bands.all) { b in Text(b.name).tag(b.name) }
                        }
                        .labelsHidden().fixedSize()
                        .disabled(c.wsjtxDialHz > 0 && !radio.state.isConnected)
                        if c.wsjtxDialHz > 0 && !radio.state.isConnected {
                            Text("Following WSJT-X's band and mode").font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
                GridRow {
                    Text("Tx / Rx").foregroundStyle(.secondary)
                    HStack(spacing: 14) {
                        Stepper(value: $c.txFreq, in: 200...2900, step: 10) {
                            Text(verbatim: "Tx \(c.txFreq) Hz").monospacedDigit().foregroundStyle(Color(red: 1, green: 0.3, blue: 0.3))
                        }
                        .fixedSize()
                        Stepper(value: $c.rxFreq, in: 200...2900, step: 10) {
                            Text(verbatim: "Rx \(c.rxFreq) Hz").monospacedDigit().foregroundStyle(Color(red: 0.2, green: 0.8, blue: 0.3))
                        }
                        .fixedSize()
                        Button("Clear Spot") { if let f = c.clearFrequency() { c.txFreq = f } }
                            .help("Move Tx to a quiet spot (⇧⌘F). In the waterfall, as in WSJT-X: click sets Rx, ⇧-click Tx, ⌘-click both.")
                    }
                }
                GridRow {
                    Text("Tune").foregroundStyle(.secondary)
                    tuneControl
                }
            }
        }
    }

    private var tuneControl: some View {
        HStack(spacing: 12) {
            if c.tuning {
                Button { c.toggleTune() } label: {
                    Label("Stop Tuning", systemImage: "stop.fill").frame(minWidth: 110)
                }
                .buttonStyle(.borderedProminent)
                .tint(.red)
                Label("Transmitting a steady tone at \(c.txFreq) Hz · stops by itself within 2 minutes",
                      systemImage: "dot.radiowaves.left.and.right")
                    .font(.callout).foregroundStyle(.red)
            } else {
                Button { c.toggleTune() } label: {
                    Label("Tune", systemImage: "tuningfork").frame(minWidth: 110)
                }
                .disabled(!radio.state.isConnected || c.transmitting)
                .overlay(RightClick { c.autoTune() })
                .help("Click: a steady tone (Tune). Right-click: the radio's automatic antenna tuner.")
                Text((c.running ? "Stops the automation first. " : "")
                     + "Click: a steady tone for adjusting power, 2 minutes at most. Right-click: the radio's antenna tuner.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

// MARK: - Decode panes

/// WSJT-X's Band Activity / Rx Frequency: double-click a line to call that station.
struct DecodePane: View {
    @EnvironmentObject var c: Station
    let title: String
    let rxOnly: Bool

    var body: some View {
        let lines = rxOnly
            ? c.rows.filter { abs($0.freq - c.rxFreq) <= 10 || $0.kind == .toMe || $0.kind == .mine || Calls.same($0.call, c.qsoCall) }
            : c.rows.filter { $0.kind != .mine && c.shows($0.call, message: $0.message) }
        let shown = Array(lines.suffix(400))
        Panel(title: title, trailing: AnyView(HStack(spacing: 8) {
            if !rxOnly { CallFilterField(width: 120) }
            Text(verbatim: rxOnly ? "\(c.rxFreq) Hz ±10" : "\(lines.count) lines")
                .font(.caption).foregroundStyle(.secondary).monospacedDigit()
        })) {
            if lines.isEmpty {
                Text(rxOnly ? "Decodes on your Rx frequency, calls to you and your own transmissions appear here."
                     : c.callFilterKey.isEmpty ? "Decodes appear here at the end of each period."
                     : "Nothing heard with “\(c.callFilterKey)” yet. It shows here when heard.")
                    .font(.callout).foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(20)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(shown.enumerated()), id: \.element.id) { i, l in
                                if i == 0 || shown[i - 1].slot != l.slot {
                                    separator(l)
                                }
                                row(l)
                            }
                            Color.clear.frame(height: 4).id("bottom")
                        }
                    }
                    .onAppear { proxy.scrollTo("bottom", anchor: .bottom) }
                    .onChange(of: lines.last?.id) { _, _ in
                        withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("bottom", anchor: .bottom) }
                    }
                }
            }
        }
    }

    private func separator(_ l: DecodeRow) -> some View {
        HStack(spacing: 6) {
            Rectangle().fill(.separator).frame(height: 1)
            Text("\(l.utc.prefix(2)):\(l.utc.dropFirst(2).prefix(2)):\(l.utc.suffix(2)) · \(l.band) \(l.mode.rawValue)")
                .font(.caption2).foregroundStyle(.tertiary).fixedSize()
            Rectangle().fill(.separator).frame(height: 1)
        }
        .padding(.horizontal, 10).padding(.vertical, 3)
    }

    private func row(_ l: DecodeRow) -> some View {
        HStack(spacing: 8) {
            Text(l.snr.map { String(format: "%+3d", $0) } ?? " Tx").frame(width: 30, alignment: .trailing)
                .foregroundStyle(.secondary)
            Text(l.dt.map { String(format: "%4.1f", $0) } ?? "    ").frame(width: 32, alignment: .trailing)
                .foregroundStyle(.tertiary)
            Text(verbatim: String(l.freq)).frame(width: 38, alignment: .trailing).foregroundStyle(.secondary)
            RoundedRectangle(cornerRadius: 1.5).fill(Hue.of(l.kind)).frame(width: 3, height: 14)
            Text(c.redact(l.message))
                .fontWeight(l.kind == .toMe || l.kind == .mine ? .semibold : .regular)
                .foregroundStyle(l.workedBand && l.kind == .cq ? .secondary : .primary)
                .lineLimit(1)
            Spacer(minLength: 4)
            if l.newCountry || l.newCountryBand {
                Text(l.newCountry ? "NEW" : "BAND")
                    .font(.caption2.weight(.bold)).foregroundStyle(.white)
                    .padding(.horizontal, 4).padding(.vertical, 1)
                    .background(l.newCountry ? Color.pink : Color.purple, in: Capsule())
            }
            Text(l.country).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                .frame(maxWidth: 120, alignment: .trailing)
        }
        .font(.system(.callout, design: .monospaced))
        .padding(.horizontal, 10).padding(.vertical, 2)
        .background(l.kind == .toMe ? Hue.callingMe.opacity(0.16) : l.kind == .mine ? Color.accentColor.opacity(0.12) : .clear)
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { if let d = l.decode { c.call(d) } }
        .help(l.decode == nil ? "" : "Double-click to call \(l.call)")
    }
}

// MARK: - Waterfall

final class FreqHover: ObservableObject {
    @Published var hz: Double?
}

/// WSJT-X-style Wide Graph: scale, waterfall (newest on top, a line and the time at each period),
/// spectrum, and the Rx (green) and Tx (red) markers. Click sets Rx, ⇧-click Tx, ⌘-click both (as in WSJT-X).
struct WaterfallPanel: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var audio: RxAudio
    private static let rxColor = Color(red: 0.2, green: 0.9, blue: 0.3)
    private static let txColor = Color(red: 1.0, green: 0.2, blue: 0.2)
    private static let trace = Color(red: 0.3, green: 1.0, blue: 0.3)
    private static let specBack = Color(red: 0.02, green: 0.06, blue: 0.42)
    /// The frequency under the mouse. Kept off the Station: set on every mouse move, it
    /// redrew every view in the window; now only the hover line redraws.
    private static let hover = FreqHover()

    var body: some View {
        Panel(title: "Waterfall", trailing: AnyView(header)) {
            graph
        }
        .onAppear { audio.band = c.band }
        .onChange(of: c.band) { _, b in audio.band = b }
    }

    private var header: some View {
        HStack(spacing: 10) {
            if case .running(let name) = audio.state {
                Text(name).font(.caption).foregroundStyle(.secondary)
                Text(String(format: "%.0f dBFS", audio.levelDB)).font(.caption).monospacedDigit()
                    .foregroundStyle(audio.levelDB > -10 ? .red : audio.levelDB < -60 ? .orange : .secondary)
                    .help("Input level. Aim for about −40 to −20 dBFS on a quiet band.")
            }
        }
    }

    private var graph: some View {
        GeometryReader { g in
            let stripH: CGFloat = 22
            let scaleH: CGFloat = 20
            let specH = max(60, (g.size.height - stripH - scaleH) * 0.3)
            let fallH = max(0, g.size.height - stripH - scaleH - specH)
            let w = g.size.width
            let bw = Double(c.mode.bandwidth)
            let rx = Double(c.rxFreq), tx = Double(c.txFreq)
            let x: (Double) -> CGFloat = { hz in CGFloat(hz / RxAudio.maxHz) * w }
            // What to watch now: while you transmit, your Tx passband; while you listen for a
            // reply, the station you're working (Rx follows them). The one that matters this
            // period is shaded and bold, and its label (in the strip above, clear of the
            // waterfall) is solid; the other is faint.
            let slot = c.mode.slot(at: Date().timeIntervalSince1970)
            let txNow = c.transmitting || c.tuning || c.isTxSlot(slot)
            let target = c.engine.target
            let awaiting = !txNow && target != nil

            VStack(spacing: 0) {
            Canvas { ctx, size in
                func tag(_ text: String, at hz: Double, _ color: Color, active: Bool, avoid: CGRect?) -> CGRect {
                    let t = ctx.resolve(Text(verbatim: text).font(.system(size: 11, weight: .bold)).foregroundStyle(.white))
                    let sz = t.measure(in: CGSize(width: 400, height: 40))
                    let w0 = sz.width + 12
                    var x0 = min(size.width - w0 - 2, max(2, x(hz)))
                    if let a = avoid, x0 < a.maxX + 4, x0 + w0 > a.minX - 4 {      // don't cover the other label
                        x0 = a.maxX + 4 + w0 <= size.width ? a.maxX + 4 : max(2, a.minX - 4 - w0)
                    }
                    let r = CGRect(x: x0, y: (size.height - sz.height - 4) / 2, width: w0, height: sz.height + 4)
                    ctx.fill(Path(roundedRect: r, cornerRadius: r.height / 2), with: .color(color.opacity(active ? 0.95 : 0.35)))
                    ctx.draw(t, at: CGPoint(x: r.midX, y: r.midY), anchor: .center)
                    return r
                }
                let onTarget = target.map { abs(Double($0.freq) - rx) <= 10 } ?? false
                let rxText = target != nil && onTarget
                    ? (awaiting ? "Listening for \(target!.call) · \(Int(rx))" : "RX \(target!.call) · \(Int(rx))")
                    : "RX \(Int(rx))"
                let txText = txNow ? (c.tuning ? "TUNE \(Int(tx))" : "TX \(Int(tx)) · sending") : "TX \(Int(tx))"
                let tr = tag(txText, at: tx, Self.txColor, active: txNow, avoid: nil)
                _ = tag(rxText, at: rx, Self.rxColor, active: awaiting, avoid: tr)
            }
            .frame(height: stripH)
            .background(Color(white: 0.09))

            ZStack(alignment: .topLeading) {
                Canvas { ctx, size in
                    ctx.fill(Path(CGRect(x: 0, y: 0, width: size.width, height: scaleH)), with: .color(Color(white: 0.12)))
                    for hz in stride(from: 0, through: 3000, by: 100) {
                        let major = hz % 500 == 0
                        var p = Path()
                        p.move(to: CGPoint(x: x(Double(hz)), y: scaleH))
                        p.addLine(to: CGPoint(x: x(Double(hz)), y: scaleH - (major ? 7 : 4)))
                        ctx.stroke(p, with: .color(.white.opacity(0.7)), lineWidth: 1)
                        if major && hz > 0 && hz < 3000 {
                            ctx.draw(Text(verbatim: "\(hz)").font(.system(size: 10)).foregroundStyle(.white.opacity(0.85)),
                                     at: CGPoint(x: x(Double(hz)), y: 7), anchor: .center)
                        }
                    }
                    bracket(ctx, x(rx), x(rx + bw), y: scaleH - 2, color: Self.rxColor)
                    bracket(ctx, x(tx), x(tx + bw), y: scaleH - 5, color: Self.txColor)

                    let fall = CGRect(x: 0, y: scaleH, width: size.width, height: fallH)
                    ctx.fill(Path(fall), with: .color(Color(red: 0, green: 0, blue: 0.1)))
                    if let img = audio.waterfall {
                        var c2 = ctx
                        c2.clip(to: Path(fall))
                        c2.draw(Image(decorative: img, scale: 1), in: fall)
                    }
                    let times = audio.rowTimes, bands = audio.rowBands
                    let p = c.mode.period
                    let rowH = fallH / CGFloat(RxAudio.rows)
                    if times.count > 1 {
                        for i in 0..<(times.count - 1) {
                            let a = (times[i].timeIntervalSince1970 / p).rounded(.down)
                            let b = (times[i + 1].timeIntervalSince1970 / p).rounded(.down)
                            guard a != b else { continue }
                            let y = scaleH + CGFloat(i + 1) * rowH
                            var line = Path()
                            line.move(to: CGPoint(x: 0, y: y)); line.addLine(to: CGPoint(x: size.width, y: y))
                            ctx.stroke(line, with: .color(Color(red: 0.2, green: 0.95, blue: 0.3).opacity(0.9)), lineWidth: 1)
                            let start = Int(a * p) % 86_400
                            let txt = String(format: "%02d:%02d:%02d  ", start / 3600, start / 60 % 60, start % 60) + (i < bands.count ? bands[i] : "")
                            if y - 12 > scaleH {
                                // On a dark backing: white on the busy waterfall was hard to read.
                                let label = ctx.resolve(Text(verbatim: txt).font(.system(size: 10, weight: .medium)).foregroundStyle(.white))
                                let sz = label.measure(in: CGSize(width: 200, height: 20))
                                let r = CGRect(x: 2, y: y - 2 - sz.height, width: sz.width + 4, height: sz.height)
                                ctx.fill(Path(roundedRect: r, cornerRadius: 3), with: .color(.black.opacity(0.45)))
                                ctx.draw(label, at: CGPoint(x: 4, y: y - 2), anchor: .bottomLeading)
                            }
                        }
                    }

                    let spec = CGRect(x: 0, y: scaleH + fallH, width: size.width, height: specH)
                    ctx.fill(Path(spec), with: .color(Self.specBack))
                    var grid = Path()
                    for hz in stride(from: 500.0, to: 3000, by: 500) {
                        grid.move(to: CGPoint(x: x(hz), y: spec.minY)); grid.addLine(to: CGPoint(x: x(hz), y: spec.maxY))
                    }
                    for k in 1..<4 {
                        let y = spec.minY + spec.height * CGFloat(k) / 4
                        grid.move(to: CGPoint(x: 0, y: y)); grid.addLine(to: CGPoint(x: size.width, y: y))
                    }
                    ctx.stroke(grid, with: .color(.white.opacity(0.35)), style: StrokeStyle(lineWidth: 0.8, dash: [1, 3]))
                    let s = audio.spectrum
                    if s.count == RxAudio.columns {
                        var path = Path()
                        for (i, v) in s.enumerated() {
                            let f = CGFloat(max(0, min(1, (Double(v) + 6) / 40)))
                            let pt = CGPoint(x: (CGFloat(i) + 0.5) / CGFloat(s.count) * size.width, y: spec.maxY - f * spec.height)
                            if i == 0 { path.move(to: pt) } else { path.addLine(to: pt) }
                        }
                        ctx.stroke(path, with: .color(Self.trace), lineWidth: 1.2)
                    }

                    func lines(_ hz: Double, _ color: Color, active: Bool) {
                        if active {
                            ctx.fill(Path(CGRect(x: x(hz), y: scaleH, width: x(hz + bw) - x(hz), height: size.height - scaleH)),
                                     with: .color(color.opacity(0.08)))
                        }
                        var l = Path()
                        for e in [hz, hz + bw] {
                            l.move(to: CGPoint(x: x(e), y: scaleH)); l.addLine(to: CGPoint(x: x(e), y: size.height))
                        }
                        ctx.stroke(l, with: .color(color.opacity(active ? 1 : 0.45)), lineWidth: active ? 2 : 1)
                    }
                    lines(rx, Self.rxColor, active: awaiting)
                    lines(tx, Self.txColor, active: txNow)
                }
                .accessibilityLabel("Waterfall and spectrum")
                .accessibilityHint("Click to set the Rx frequency, Shift-click to set Tx, Command-click to set both")
                HoverLine(hover: Self.hover, scaleH: scaleH)
                overlayMessage
            }
            .contentShape(Rectangle())
            .onContinuousHover { phase in
                switch phase {
                case .active(let pt): Self.hover.hz = max(0, min(RxAudio.maxHz, Double(pt.x / w) * RxAudio.maxHz))
                case .ended: Self.hover.hz = nil
                }
            }
            .gesture(SpatialTapGesture().onEnded { e in
                let hz = Int((Double(e.location.x / w) * RxAudio.maxHz / 5).rounded()) * 5
                let f = max(200, min(2900, hz))
                // As in WSJT-X: click Rx, Shift-click Tx, Command- (or Control-) click both.
                let mods = NSEvent.modifierFlags
                if mods.contains(.command) || mods.contains(.control) { c.rxFreq = f; c.txFreq = f }
                else if mods.contains(.shift) { c.txFreq = f } else { c.rxFreq = f }
            })
            }
        }
    }

    @ViewBuilder private var overlayMessage: some View {
        switch audio.state {
        case .running: EmptyView()
        case .off: message("Audio is off", "Pick the radio's audio input in Settings › Audio.")
        case .asking: message("Waiting for microphone permission…", "macOS asks once. QSO Studio only reads the radio's audio.")
        case .denied: message("Microphone access is off", "Allow QSO Studio in System Settings › Privacy & Security › Microphone.")
        case .noDevice(let n): message("Audio input not found", n.isEmpty ? "Pick an input in Settings › Audio." : "“\(n)” isn't connected.")
        case .failed(let why): message(why, "Pick another input in Settings › Audio.")
        }
    }

    private func message(_ title: String, _ detail: String) -> some View {
        VStack(spacing: 6) {
            Text(title).font(.headline)
            Text(detail).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
        }
        .padding(16)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// The line and frequency under the mouse.
    private struct HoverLine: View {
        @ObservedObject var hover: FreqHover
        let scaleH: CGFloat

        var body: some View {
            Canvas { ctx, size in
                guard let h = hover.hz else { return }
                let x = CGFloat(h / RxAudio.maxHz) * size.width
                var l = Path()
                l.move(to: CGPoint(x: x, y: scaleH)); l.addLine(to: CGPoint(x: x, y: size.height))
                ctx.stroke(l, with: .color(.white.opacity(0.6)), lineWidth: 1)
                ctx.draw(Text(verbatim: "\(Int(h)) Hz").font(.system(size: 11, weight: .semibold)).foregroundStyle(.white),
                         at: CGPoint(x: min(size.width - 50, x + 6), y: scaleH + 10), anchor: .leading)
            }
            .allowsHitTesting(false)
        }
    }

    private func bracket(_ ctx: GraphicsContext, _ x0: CGFloat, _ x1: CGFloat, y: CGFloat, color: Color) {
        var p = Path()
        p.move(to: CGPoint(x: x0, y: y + 3)); p.addLine(to: CGPoint(x: x0, y: y))
        p.addLine(to: CGPoint(x: x1, y: y)); p.addLine(to: CGPoint(x: x1, y: y + 3))
        ctx.stroke(p, with: .color(color), lineWidth: 2)
    }
}

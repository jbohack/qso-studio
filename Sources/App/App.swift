import SwiftUI

// Note: no @State here. The Command Line Tools toolchain ships without the SwiftUI
// macro plugin, so all view state lives in the Station (ObservableObject).

@main
struct QSOStudioApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var station = Station()

    var body: some Scene {
        Window("QSO Studio", id: "main") {
            RootView()
                .environmentObject(station)
                .environmentObject(station.rx)
                .environmentObject(station.radio)
                .environmentObject(station.space)
                .environmentObject(station.psk)
        }
        .commands {
            CommandGroup(after: .help) {
                Button("Support QSO Studio on Ko-fi…") { NSWorkspace.shared.open(Links.kofi) }
            }
            CommandGroup(after: .toolbar) {
                Toggle("Privacy Mode", isOn: $station.privacyMode)
                    .keyboardShortcut("p", modifiers: [.command, .shift])
            }
            CommandMenu("Operate") {
                Button(station.running ? "Stop" : station.manualControl ? "Call CQ" : "Start") {
                    if station.running { station.stop() } else if station.manualControl { station.callCQOnce() } else { station.start() }
                }
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!station.running && !station.canStart)
                Toggle("Manual Control", isOn: $station.manualControl)
                    .keyboardShortcut("m", modifiers: [.command, .shift])
                Button("Halt Tx") { station.haltTx() }
                    .keyboardShortcut(".", modifiers: .command)
                Button("Skip Current Contact") { station.skip() }
                    .keyboardShortcut("k", modifiers: [.command, .shift])
                    .disabled(station.qsoCall.isEmpty)
                Divider()
                Button("Move Tx to a Clear Frequency") {
                    if let f = station.clearFrequency() { station.txFreq = f }
                }
                .keyboardShortcut("f", modifiers: [.command, .shift])
            }
        }
        .defaultSize(width: 1180, height: 820)
        .windowResizability(.contentMinSize)
        .windowToolbarStyle(.unified)
    }
}

enum Links {
    /// Where to support QSO Studio's development.
    static let kofi = URL(string: "https://ko-fi.com/jbohack")!
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

// MARK: - Shell

struct RootView: View {
    @EnvironmentObject var c: Station

    var body: some View {
        NavigationSplitView {
            List(selection: Binding(get: { Optional(c.page) }, set: { if let p = $0 { c.page = p } })) {
                Section {
                    ForEach([Page.overview, .operate, .roster, .map, .propagation, .psk, .log, .stats]) { p in
                        Label(p.title, systemImage: p.symbol).tag(p)
                    }
                }
                Section {
                    ForEach([Page.activity, .settings]) { p in
                        Label(p.title, systemImage: p.symbol).tag(p)
                    }
                }
            }
            .navigationSplitViewColumnWidth(min: 170, ideal: 190, max: 240)
            .safeAreaInset(edge: .bottom) {
                SidebarStatus().padding(12)
            }
        } detail: {
            Group {
                switch c.page {
                case .overview: DashboardPage()
                case .operate: OperatePage()
                case .roster: RosterPage()
                case .map: MapPage()
                case .propagation: PropagationPage()
                case .psk: PSKReporterPage()
                case .log: LogPage()
                case .stats: StatsPage()
                case .activity: ActivityPage()
                case .settings: SettingsPage()
                }
            }
            .navigationTitle(c.page.title)
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    TxBadge()
                    if c.running && !c.qsoCall.isEmpty {
                        Button { c.skip() } label: {
                            Label("Skip \(c.qsoCall)", systemImage: "forward.fill")
                        }
                        .labelStyle(.titleAndIcon)
                        .help("Drop \(c.qsoCall) now and move on. Not answered again for 10 minutes. ⌘⇧K")
                    }
                    Button(role: .destructive) { c.haltTx() } label: {
                        Label("Halt Tx", systemImage: "stop.fill")
                    }
                    .labelStyle(.titleAndIcon)
                    .help("Stop transmitting now and stop the automation. ⌘.")
                    .disabled(!c.radioConnected)
                }
            }
        }
        .frame(minWidth: 980, minHeight: 660)
    }
}

/// Radio and audio summary at the bottom of the sidebar.
struct SidebarStatus: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio
    @EnvironmentObject var rx: RxAudio

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Circle()
                    .fill(radio.state.isConnected ? Color.green : Color.secondary.opacity(0.5))
                    .frame(width: 8, height: 8)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 4) {
                        Text(radio.state.isConnected ? radio.rigID : "Radio not connected").font(.callout.weight(.medium))
                        if c.privacyMode {
                            Image(systemName: "eye.slash.fill").font(.caption).foregroundStyle(.secondary)
                                .help("Privacy mode: your call is hidden (⇧⌘P)")
                        }
                    }
                    // Serial names are long (cu.usbserial-01D5…): keep both ends.
                    Text(radio.state.isConnected ? "CAT · \(URL(fileURLWithPath: c.serialPort).lastPathComponent)"
                         : c.wsjtxDialHz > 0 ? "Following WSJT-X · \(c.band)" : "Listening only · \(c.band)")
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                        .help(radio.state.isConnected ? c.serialPort : "")
                }
                Spacer(minLength: 0)
            }
            HStack(spacing: 8) {
                Circle()
                    .fill(audioOK ? Color.green : Color.orange)
                    .frame(width: 8, height: 8)
                VStack(alignment: .leading, spacing: 1) {
                    Text(audioText).font(.callout.weight(.medium)).lineLimit(1)
                    // Short enough for the sidebar (it was cut off); the tooltip says what the numbers are.
                    Text(audioOK ? String(format: "%.0f dBFS · %d ms", rx.levelDB, c.lastDecodeMs) : "Check Settings › Audio")
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1).monospacedDigit()
                        .help(audioOK ? "Input level, and how long the last period took to decode" : "")
                }
                Spacer(minLength: 0)
            }
            if !radio.state.isConnected {
                Button { c.page = .settings } label: {
                    Label("Connect Radio…", systemImage: "cable.connector")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.regular)
            }
        }
    }

    private var audioOK: Bool { if case .running = rx.state { true } else { false } }
    private var audioText: String {
        switch rx.state {
        case .running(let n): n
        case .off: "Audio off"
        case .asking: "Waiting for microphone access"
        case .denied: "Microphone access is off"
        case .noDevice: "Audio input not found"
        case .failed(let w): w
        }
    }
}

struct TxBadge: View {
    @EnvironmentObject var c: Station
    @EnvironmentObject var radio: Radio

    var body: some View {
        let (text, symbol, color): (String, String, Color) = {
            if c.tunerBusy { return (radio.tunerTuning ? "Tuner tuning" : "Radio transmitting", "tuningfork", .orange) }
            if radio.transmitting || c.transmitting { return (c.tuning ? "Tuning" : "Transmitting", "dot.radiowaves.up.forward", .red) }
            if c.running { return ("Tx Enabled", "checkmark.circle.fill", .orange) }
            if radio.state.isConnected { return ("Tx Off", "circle", .secondary) }
            return ("Listening", "ear", .secondary)
        }()
        Label(text, systemImage: symbol)
            .labelStyle(.titleAndIcon)
            .font(.callout.weight(.semibold))
            .foregroundStyle(color)
            .padding(.horizontal, 10).padding(.vertical, 3)
            .background(color.opacity(0.14), in: Capsule())
            .fixedSize()
    }
}

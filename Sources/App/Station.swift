import Foundation
import IOKit.pwr_mgt
import AppKit
import CoreLocation
import Combine
import SwiftUI
import MapKit
import Security

enum Page: String, CaseIterable, Identifiable {
    case overview, operate, roster, map, propagation, psk, log, stats, activity, settings
    var id: String { rawValue }
    var title: String {
        switch self {
        case .overview: "Dashboard"; case .operate: "Band Activity"; case .roster: "Call Roster"; case .map: "Map"; case .propagation: "Propagation"
        case .psk: "PSK Reporter"; case .log: "Log"; case .stats: "Statistics"; case .activity: "Activity"; case .settings: "Settings"
        }
    }
    var symbol: String {
        switch self {
        case .overview: "square.grid.2x2"; case .operate: "dot.radiowaves.left.and.right"; case .roster: "person.3.sequence"; case .map: "map"
        case .propagation: "sun.max"; case .psk: "antenna.radiowaves.left.and.right"; case .log: "list.bullet.rectangle"; case .stats: "chart.bar.xaxis"
        case .activity: "text.alignleft"; case .settings: "gearshape"
        }
    }
}

enum LogScope: String, CaseIterable, Identifiable {
    case session, today, all
    var id: String { rawValue }
    var title: String { switch self { case .session: "This Session"; case .today: "Today"; case .all: "All" } }
}

struct EventLine: Identifiable {
    let id = UUID()
    let time: Date
    let text: String
}

/// One line in Band Activity: a decode or one of our transmissions.
struct DecodeRow: Identifiable, Equatable {
    enum Kind: Int, Comparable {
        case toMe, cq, mine, other
        static func < (a: Kind, b: Kind) -> Bool { a.rawValue < b.rawValue }
    }
    let id = UUID()
    let decode: Decode?
    let slot: Int
    let mode: FTXMode
    let utc: String
    let snr: Int?
    let dt: Double?
    let freq: Int
    let message: String
    let kind: Kind
    let call: String
    let band: String
    var country = ""
    var newCountry = false
    var newCountryBand = false
    var newGrid = false
    var workedBand = false
    var lotw = false
    static func == (a: DecodeRow, b: DecodeRow) -> Bool { a.id == b.id }
    /// "HHMMSS" as "HH:MM:SS".
    static func clock(_ utc: String) -> String {
        guard utc.count == 6 else { return utc }
        let c = Array(utc)
        return "\(c[0])\(c[1]):\(c[2])\(c[3]):\(c[4])\(c[5])"
    }
}

/// A station heard recently (GridTracker's Call Roster).
struct RosterEntry: Identifiable, Equatable {
    var id: String { call }
    let call: String
    var grid: String
    var snr: Int
    var freq: Int
    var lastHeard: Date
    var message: String
    var kind: DecodeRow.Kind
    var country: String
    var continent: String
    var km: Double?
    var bearing: Double?
    var newCountry: Bool
    var newCountryBand: Bool
    var newGrid: Bool
    var workedBand: Bool
    var workedAny: Bool
    var lotw: Bool
    var directed: String?
    var decode: Decode
    static func == (a: RosterEntry, b: RosterEntry) -> Bool {
        a.call == b.call && a.lastHeard == b.lastHeard && a.workedBand == b.workedBand && a.kind == b.kind
    }

    /// GridTracker-style label for why it's interesting.
    var tag: String? {
        if newCountry { return "New Country" }
        if newCountryBand { return "New Band Country" }
        if newGrid { return "New Grid" }
        return nil
    }
}

/// QSO Studio: listens, decodes, works stations and logs them, with the radio on CAT.
final class Station: ObservableObject {
    static let tuneLimit: TimeInterval = 120

    let radio = Radio()
    let rx = RxAudio()
    /// Keeps the Mac awake while QSO Studio is open (the display may still turn off). Idle sleep
    /// suspends USB: the radio's audio stops, and its USB sound device can stay stuck after waking
    /// (error 35 until it's reset). Also keeps App Nap and timer coalescing off, for PTT timing.
    private let awake = ProcessInfo.processInfo.beginActivity(
        options: [.userInitiated, .latencyCritical],
        reason: "QSO Studio is listening and transmitting on schedule")

    /// That only stops idle sleep from starting: launched while the Mac is asleep (in a dark wake,
    /// say by the installer with the lid closed), it would slip back to sleep with USB audio
    /// unable to start. Counting the launch as user activity wakes it fully.
    private static func wakeFully() {
        var id = IOPMAssertionID(0)
        if IOPMAssertionDeclareUserActivity("QSO Studio started" as CFString, kIOPMUserActiveLocal, &id) == kIOReturnSuccess {
            DispatchQueue.main.asyncAfter(deadline: .now() + 5) { IOPMAssertionRelease(id) }
        }
    }
    private let tx = TxAudio()
    let engine = QSOEngine()
    let lotw = LoTW(dir: Station.supportDir)
    let regions = RegionLookup(dir: Station.supportDir)
    /// Space weather (the Propagation page, here and on the web page).
    let space: SpaceWeather = MainActor.assumeIsolated { SpaceWeather() }      // Station is made on the main thread
    /// Who hears you (the PSK Reporter page, here and on the web page).
    let psk: PSKReporter = MainActor.assumeIsolated { PSKReporter() }
    /// The last time the radio was keyed for a transmission (not Tune).
    private(set) var lastTxAt: Date?
    private let defaults = UserDefaults.standard

    // MARK: Settings

    @Published var myCall: String { didSet { save("myCall", myCall.uppercased()); syncEngine() } }
    @Published var myGrid: String { didSet { save("myGrid", myGrid.uppercased()); syncEngine() } }
    @Published var audioIn: String { didSet { save("audioIn", audioIn); restartAudio() } }
    @Published var audioOut: String { didSet { save("audioOut", audioOut); if tx.isOpen { _ = openTxAudio() } } }
    @Published var inRight: Bool { didSet { save("inRight", inRight); restartAudio() } }
    @Published var serialPort: String { didSet { save("serialPort", serialPort) } }
    @Published var baud: Int { didSet { save("baud", baud) } }
    @Published var txFreq: Int { didSet { save("txFreq", txFreq) } }
    @Published var rxFreq: Int { didSet { save("rxFreq", rxFreq) } }
    @Published var attenuation: Double { didSet { save("attenuation", attenuation) } }   // dB below full scale
    @Published var txDelay: Double { didSet { save("txDelay", txDelay) } }
    @Published var mode: FTXMode { didSet { save("mode", mode.rawValue); modeChanged() } }
    @Published var opMode: OpMode { didSet { save("opMode", opMode.rawValue); engine.setMode(opMode); syncEngine() } }
    /// Manual: nothing is called by itself; you pick a station (or Call CQ) and that one QSO is
    /// worked, then it waits for you again. Automatic: Start runs the strategy (Auto / Hunt / Run).
    @Published var manualControl: Bool {
        didSet {
            save("manualControl", manualControl)
            if manualControl, running, !engine.isOneShot {
                engine.finishThenStop("Stopped (Manual)")
                log(engine.running ? "Manual: finishing the contact with \(qsoCall), then waiting for you" : "Manual: automation stopped")
                if !engine.running { cancelPendingTx(); running = false; phase = engine.phase }
            }
        }
    }
    @Published var cqWord: String { didSet { save("cqWord", cqWord); syncEngine() } }
    @Published var txFirst: Bool { didSet { save("txFirst", txFirst); syncEngine() } }
    @Published var maxCalls: Int { didSet { save("maxCalls", maxCalls); syncEngine() } }
    @Published var maxCallsFT4: Int { didSet { save("maxCallsFT4", maxCallsFT4); syncEngine() } }
    @Published var skipWorked: Bool { didSet { save("skipWorked", skipWorked); syncEngine() } }
    @Published var watchdogMinutes: Int { didSet { save("watchdogMinutes", watchdogMinutes); syncEngine() } }
    @Published var depth: Int { didSet { save("depth", depth) } }
    @Published var writeWSJTXLog: Bool { didSet { save("writeWSJTXLog", writeWSJTXLog) } }
    @Published var autoClearFreq: Bool { didSet { save("autoClearFreq", autoClearFreq) } }
    /// Split operation, Fake It (as in WSJT-X): the dial moves in 500 Hz steps while transmitting
    /// so the Tx audio is always 1500-2000 Hz, where the radio's passband is flat and audio
    /// harmonics fall outside it, wherever the Tx frequency is on the waterfall.
    @Published var splitFakeIt: Bool { didSet { save("splitFakeIt", splitFakeIt) } }
    /// Without split: the highest Tx audio frequency to move to. Some radios cut high audio in DATA
    /// mode (an FT-991A with DATA MODE "OTHERS" lost most of its power above about 2 kHz).
    @Published var txMaxHz: Int { didSet { save("txMaxHz", txMaxHz) } }
    @Published var alertNewCountry: Bool { didSet { save("alertNewCountry", alertNewCountry) } }
    @Published var soundOnLog: Bool { didSet { save("soundOnLog", soundOnLog) } }
    @Published var logSound: String { didSet { save("logSound", logSound) } }
    /// The macOS alert sounds (System Settings › Sound), for the logged-QSO sound.
    static let systemSounds = ["Basso", "Blow", "Bottle", "Frog", "Funk", "Glass", "Hero", "Morse",
                               "Ping", "Pop", "Purr", "Sosumi", "Submarine", "Tink"]
    @Published var manualBand: String { didSet { save("manualBand", manualBand) } }
    @Published var webEnabled: Bool { didSet { save("webEnabled", webEnabled); updateWeb() } }
    @Published var privacyMode: Bool { didSet { save("privacyMode", privacyMode) } }
    @Published var rosterMinutes: Int { didSet { save("rosterMinutes", rosterMinutes) } }
    @Published var lotwUpload: Bool { didSet { save("lotwUpload", lotwUpload) } }
    @Published var lotwLocation: String { didSet { save("lotwLocation", lotwLocation) } }
    @Published var connectAtLaunch: Bool { didSet { save("connectAtLaunch", connectAtLaunch) } }
    @Published var mapClean: Bool { didSet { save("mapClean", mapClean) } }
    @Published var mapShowQSOs: Bool { didSet { save("mapShowQSOs", mapShowQSOs) } }

    // MARK: Live state

    @Published var page: Page = .overview
    @Published var overviewPosition: MapCameraPosition = .automatic
    @Published var overviewAutoZoom = true { didSet { if overviewAutoZoom && !oldValue { frameOverview(force: true) } } }
    private var lastFrame: (lat: Double, lon: Double, dLat: Double, dLon: Double)?
    private var framedTarget = ""
    /// The radio's antenna tuner (or the radio transmitting by itself): when it started, the SWR it
    /// read, and how the last tune ended (shown for a while after).
    @Published private(set) var tunerStarted: Date?
    /// The antenna tuner was started from QSO Studio and hasn't been seen tuning yet.
    @Published private(set) var tunerRequestedAt: Date?
    @Published private(set) var tunerSWR: Double?
    private var tunerWasATU = false
    struct TunerResult { let at: Date; let seconds: Double; let swr: Double?; let atu: Bool }
    @Published var tunerResult: TunerResult?
    /// The tuner (or the radio by itself) is transmitting now.
    var tunerBusy: Bool { radio.tunerTuning || radio.transmittingOnItsOwn }
    /// The last tune's result, for 30 s after it ended.
    var recentTunerResult: TunerResult? {
        guard let r = tunerResult, tunerStarted == nil, Date().timeIntervalSince(r.at) < 120 else { return nil }
        return r
    }
    static func tunerText(_ r: TunerResult) -> String {
        (r.atu ? "Tuner done in " : "Radio stopped transmitting after ") + "\(max(1, Int(r.seconds.rounded()))) s"
            + (r.swr.map { String(format: " · SWR %.1f", $0) + ($0 > 2 ? ", still high" : "") } ?? "")
    }
    private var followedRx: Int?
    private var foxNoted: String?
    @Published var logScope: LogScope = .all
    @Published var logSearch = ""
    @Published var rosterFilter = "all"           // all, cq, new
    /// The call sign filter shared by CQs Now, Band Activity and the Call Roster (not saved, so a
    /// forgotten filter can't hide stations after a restart).
    @Published var callFilter = "" { didSet { callFilterKey = Calls.filterKey(callFilter) } }
    /// `callFilter` as matched: upper case, letters, digits and "/" (the field keeps what was typed).
    private(set) var callFilterKey = ""
    func shows(_ call: String, message: String = "") -> Bool { Calls.matches(callFilterKey, call: call, message: message) }
    @Published var mapAllBands = false
    @Published private(set) var rows: [DecodeRow] = []
    @Published private(set) var roster: [RosterEntry] = []
    @Published private(set) var events: [EventLine] = []
    @Published private(set) var qsos: [QSORecord] = []
    let sessionStart = Date()
    @Published private(set) var answersSent = 0
    @Published private(set) var runQSOs = 0
    @Published private(set) var huntQSOs = 0
    @Published private(set) var manualQSOs = 0
    @Published private(set) var stats = LogStats()
    @Published private(set) var phase = "Stopped"
    @Published private(set) var running = false
    /// Which decoder produced the last period's decodes (shown in Settings).
    @Published private(set) var decoderInUse = ""
    /// WSJT-X's jt9 decodes when it's available (QSOSTUDIO_OWN_DECODER=1: QSO Studio's own only).
    static let useJT9 = ProcessInfo.processInfo.environment["QSOSTUDIO_OWN_DECODER"] == nil
    private let jt9Decoder = JT9Decoder()
    @Published private(set) var transmitting = false       // our audio is on the air now
    @Published private(set) var txText = ""                 // what's being (or about to be) sent
    @Published private(set) var tuning = false
    @Published private(set) var tuneStarted: Date?
    @Published private(set) var wsjtxDialHz: UInt64 = 0     // followed from WSJT-X's ALL.TXT
    @Published private(set) var wsjtxRunning = false
    @Published private(set) var lastDecodeMs = 0
    @Published private(set) var notice: String?
    @Published private(set) var webURLs: [String] = []

    // Worked-before sets, from the logs.
    private var workedCallBand = Set<String>()            // "CALL|band|yyyyMMdd" (UTC day): no repeat QSOs the same day
    /// One formatter: this runs for every decode and every log entry, and making a DateFormatter
    /// each time is slow. (Formatting is thread-safe; reloadLog uses it in the background.)
    private static let utcDayFormat: DateFormatter = {
        let f = DateFormatter(); f.timeZone = TimeZone(identifier: "UTC"); f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyyMMdd"; return f
    }()
    static func utcDay(_ d: Date = Date()) -> String { utcDayFormat.string(from: d) }
    private var workedCalls = Set<String>()
    private var workedEntities = Set<String>()
    private var workedEntityBand = Set<String>()
    private var workedGridBand = Set<String>()
    private var gridCache: [String: String] = [:]
    private var lotwUsers = Set<String>()

    private var decoders: [FTXMode: FTXDecoder] = [:]
    private let decodeQueue = DispatchQueue(label: "qsostudio.decode", qos: .userInitiated)
    private var processed = Set<Int>()                 // slots handed to the engine (per mode)
    private var txSlots = Set<Int>()                   // slots we transmitted in
    /// Whether we transmit (or are scheduled to) in `slot` of the current mode. For the period bar.
    func isTxSlot(_ slot: Int) -> Bool { txSlots.contains(slot) }
    /// Scheduled transmissions: PTT on/off work items, and when PTT goes on.
    private struct PendingTx { let slot: Int; let pttAt: Double; let offAt: Double; let shift: Int; let on: DispatchWorkItem; let off: DispatchWorkItem }
    private var pending: [PendingTx] = []
    /// A transmission is on the air or still to come. (`pending` keeps finished ones too.)
    private var txQueued: Bool {
        let now = Date().timeIntervalSince1970
        return pending.contains { !$0.off.isCancelled && $0.offAt > now }
    }
    /// What was (or will be) sent in each transmit period.
    private var sentInSlot: [Int: (text: String, freq: Int)] = [:]
    private var timer: Timer?
    private var lastFollow = Date.distantPast
    private var disconnectedByHand = false                 // don't reconnect the radio by ourselves
    private var lastAlert: [String: Date] = [:]
    private var web: WebServer?
    private var processedMode: FTXMode = .ft8
    private var radioSink: AnyCancellable?

    static var supportDir: URL {
        let u = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("QSO Studio")
        try? FileManager.default.createDirectory(at: u, withIntermediateDirectories: true)
        return u
    }
    /// Dry-run mode (QSOSTUDIO_SIMULATE=1): simulated radio, silent audio to QSOSTUDIO_SIM_OUT,
    /// and logs written to QSOSTUDIO_SIM_LOG instead of the real ones. For testing only.
    static let simulate = ProcessInfo.processInfo.environment["QSOSTUDIO_SIMULATE"] == "1"
    static var logURL: URL {
        if simulate, let p = ProcessInfo.processInfo.environment["QSOSTUDIO_SIM_LOG"] { return URL(fileURLWithPath: p) }
        return supportDir.appendingPathComponent("qsostudio_log.adi")
    }

    // MARK: Setup

    init() {
        // First launch: start from WSJT-X's settings.
        if defaults.string(forKey: "myCall") == nil, let w = WSJTXSettings.load() {
            defaults.set(w.call, forKey: "myCall"); defaults.set(w.grid, forKey: "myGrid")
            defaults.set(w.audioIn, forKey: "audioIn"); defaults.set(w.audioOut, forKey: "audioOut")
            defaults.set(w.inRight, forKey: "inRight"); defaults.set(w.serialPort, forKey: "serialPort")
            defaults.set(w.baud, forKey: "baud"); defaults.set(w.txFreq, forKey: "txFreq")
            defaults.set(w.outAttenuation, forKey: "attenuation"); defaults.set(w.txDelay, forKey: "txDelay")
            defaults.set(w.txFirst, forKey: "txFirst"); defaults.set(w.mode == "FT4" ? "FT4" : "FT8", forKey: "mode")
            defaults.set(Bands.name(w.dialHz), forKey: "manualBand")
            defaults.set(true, forKey: "importedWSJTX")
        }
        let savedCall = (UserDefaults.standard.string(forKey: "myCall") ?? "").uppercased()
        let locations = LoTW.stationLocations()
        let defaultLocation = locations.first { $0.call.uppercased() == savedCall }?.name ?? locations.first?.name ?? ""
        defaults.register(defaults: [
            "myCall": "", "myGrid": "", "audioIn": "USB Audio CODEC", "audioOut": "USB Audio CODEC", "inRight": false,
            "serialPort": "", "baud": 38_400, "txFreq": 1500, "rxFreq": 1500, "attenuation": 0.0, "txDelay": 0.2,
            "mode": "FT8", "opMode": "auto", "cqWord": "", "txFirst": true, "maxCalls": 2, "maxCallsFT4": 2,
            "skipWorked": true, "watchdogMinutes": 20, "depth": 3, "writeWSJTXLog": true, "autoClearFreq": true, "txMaxHz": 2600, "splitFakeIt": true,
            "alertNewCountry": true, "soundOnLog": true, "logSound": "Hero", "manualBand": "20m", "webEnabled": true, "privacyMode": false, "rosterMinutes": 3,
            "lotwUpload": true, "connectAtLaunch": true, "mapClean": true, "mapShowQSOs": true, "manualControl": false,
            "lotwLocation": defaultLocation,
        ])
        myCall = defaults.string(forKey: "myCall") ?? ""
        myGrid = defaults.string(forKey: "myGrid") ?? ""
        audioIn = defaults.string(forKey: "audioIn") ?? ""
        audioOut = defaults.string(forKey: "audioOut") ?? ""
        inRight = defaults.bool(forKey: "inRight")
        serialPort = defaults.string(forKey: "serialPort") ?? ""
        baud = defaults.integer(forKey: "baud")
        txFreq = defaults.integer(forKey: "txFreq")
        rxFreq = defaults.integer(forKey: "rxFreq")
        attenuation = defaults.double(forKey: "attenuation")
        txDelay = defaults.double(forKey: "txDelay")
        mode = FTXMode(rawValue: defaults.string(forKey: "mode") ?? "FT8") ?? .ft8
        opMode = OpMode(rawValue: defaults.string(forKey: "opMode") ?? "auto") ?? .auto
        manualControl = defaults.bool(forKey: "manualControl")
        cqWord = defaults.string(forKey: "cqWord") ?? ""
        txFirst = defaults.bool(forKey: "txFirst")
        maxCalls = defaults.integer(forKey: "maxCalls")
        maxCallsFT4 = defaults.integer(forKey: "maxCallsFT4")
        skipWorked = defaults.bool(forKey: "skipWorked")
        watchdogMinutes = defaults.integer(forKey: "watchdogMinutes")
        depth = defaults.integer(forKey: "depth")
        writeWSJTXLog = defaults.bool(forKey: "writeWSJTXLog")
        autoClearFreq = defaults.bool(forKey: "autoClearFreq")
        splitFakeIt = defaults.bool(forKey: "splitFakeIt")
        txMaxHz = min(3000, max(1000, defaults.integer(forKey: "txMaxHz")))
        alertNewCountry = defaults.bool(forKey: "alertNewCountry")
        soundOnLog = defaults.bool(forKey: "soundOnLog")
        logSound = defaults.string(forKey: "logSound") ?? "Hero"
        manualBand = defaults.string(forKey: "manualBand") ?? "20m"
        webEnabled = defaults.bool(forKey: "webEnabled")
        privacyMode = defaults.bool(forKey: "privacyMode")
        rosterMinutes = defaults.integer(forKey: "rosterMinutes")
        lotwUpload = defaults.bool(forKey: "lotwUpload")
        lotwLocation = defaults.string(forKey: "lotwLocation") ?? ""
        connectAtLaunch = defaults.bool(forKey: "connectAtLaunch")
        mapClean = defaults.bool(forKey: "mapClean")
        mapShowQSOs = defaults.bool(forKey: "mapShowQSOs")

        engine.setMode(opMode)
        syncEngine()
        radio.onSplitProblem = { [weak self] text in self?.log(text); self?.notice = text }
        MainActor.assumeIsolated {
            psk.context = { [weak self] in
                guard let self else { return ("", "", false) }
                return (Calls.clean(self.myCall).count >= 3 ? Calls.clean(self.myCall) : "", self.myGrid, self.transmittedLately)
            }
            psk.start()
        }
        radioSink = radio.objectWillChange.sink { [weak self] _ in
            DispatchQueue.main.async { self?.objectWillChange.send() }
        }
        if defaults.bool(forKey: "importedWSJTX") {
            defaults.set(false, forKey: "importedWSJTX")
            log("Imported station, radio and audio settings from WSJT-X")
        }
        Self.wakeFully()
        lotw.onChange = { [weak self] in self?.objectWillChange.send() }
        regions.onChange = { [weak self] in self?.objectWillChange.send() }
        lotw.report = { [weak self] in self?.log($0) }
        log("QSO Studio started")
        if Self.simulate { radio.simulate(dialHz: Bands.dial(manualBand, mode: mode) ?? 7_074_000); log("DRY RUN: simulated radio, silent audio") }
        importLogOnce()
        reloadLog()
        loadGridHistory()
        loadLoTW()
        restartAudio()
        processedMode = mode
        timer = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(timer!, forMode: .common)
        updateWeb()
        NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.willSleepNotification, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            if self.running || self.tuning || self.radio.transmitting || self.txQueued {
                self.haltTx()
                self.log("The Mac is going to sleep: stopped transmitting")
            }
        }
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { [weak self] _ in
            self?.shutdown()
        }
        // Standalone: take the radio straight away (never while WSJT-X has it). Operating still
        // waits for Start.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in self?.autoConnect() }
    }

    /// Connects the radio by itself (at launch, or when WSJT-X quits), unless turned off or
    /// disconnected by hand.
    private func autoConnect() {
        guard connectAtLaunch, !disconnectedByHand, !Self.simulate, !radioConnected, !serialPort.isEmpty,
              FileManager.default.fileExists(atPath: serialPort), !Radio.wsjtxRunning else { return }
        if case .failed = radio.state { return }
        log("Connecting to the radio on \(URL(fileURLWithPath: serialPort).lastPathComponent)")
        connectRadio()
    }

    /// The first time: copy WSJT-X's log into QSO Studio's own, so the log, worked-before and
    /// LoTW all work without WSJT-X.
    private func importLogOnce() {
        guard !Self.simulate, !defaults.bool(forKey: "importedWSJTXLog") else { return }
        defaults.set(true, forKey: "importedWSJTXLog")
        let fm = FileManager.default
        guard ADIF.records(Self.logURL).isEmpty, let data = try? Data(contentsOf: ADIF.wsjtxLog) else { return }
        let text = String(decoding: data, as: UTF8.self)
        let body = text.range(of: "<eoh>", options: .caseInsensitive).map { String(text[$0.upperBound...]) } ?? text
        let header = "QSO Studio log\n<adif_ver:5>3.1.4 <programid:10>QSO Studio <eoh>\n"
        let n = ADIF.records(ADIF.wsjtxLog).count
        if fm.fileExists(atPath: Self.logURL.path) { try? fm.removeItem(at: Self.logURL) }
        if fm.createFile(atPath: Self.logURL.path, contents: Data((header + body.drop { $0.isNewline } ).utf8)) {
            log("Copied WSJT-X's log (\(n) QSOs) into QSO Studio's log")
        }
    }

    private func save(_ key: String, _ v: Any) {
        defaults.set(v, forKey: key)
        if !Self.operatingKeys.contains(key) { settingsVersion &+= 1 }
    }
    /// Saved, but changed while operating rather than on the Settings page.
    private static let operatingKeys: Set<String> = ["txFreq", "rxFreq", "mode", "opMode", "manualControl", "manualBand", "mapClean", "mapShowQSOs"]
    /// Bumped by every settings change, so the phone's Settings page reloads when the Mac changes one.
    private(set) var settingsVersion = 0

    func clearNotice() { notice = nil }

    private func syncEngine() {
        var s = engine.settings
        // A manual Call CQ runs the engine in Run whatever the operating mode: a settings change
        // mustn't switch it to Hunt (and end it) halfway.
        s.myCall = myCall.uppercased(); s.myGrid = myGrid.uppercased()
        s.mode = engine.isOneShot && s.mode == .run ? .run : opMode
        s.cqParity = txFirst ? 0 : 1; s.cqWord = cqWord
        s.maxCalls = max(1, maxCalls); s.maxCallsFT4 = max(1, maxCallsFT4)
        s.skipWorked = skipWorked; s.watchdogMinutes = watchdogMinutes
        engine.settings = s
    }

    private func restartAudio() {
        guard timer != nil || rx.state == .off else { return }
        rx.start(device: audioIn, rightChannel: inRight)
    }

    private var audioRetryAt: TimeInterval = 0
    private var audioLostAt: TimeInterval?         // uptime when the input went silent
    /// Reopens the input when it has stopped delivering audio (the radio was power-cycled, USB
    /// reset, the Mac woke), or when the device was missing and may be back: without this the app
    /// stays deaf until it's restarted.
    private func watchAudio() {
        let now = ProcessInfo.processInfo.systemUptime
        if let lost = audioLostAt, case .running(let name) = rx.state, rx.silentFor < 2 {
            audioLostAt = nil
            log("Audio from \(name) is back (after \(Int(now - lost)) s)")
            if notice?.hasPrefix("No audio from") == true { notice = nil }
        }
        guard now >= audioRetryAt else { return }
        switch rx.state {
        case .running(let name) where rx.silentFor > 5:
            audioRetryAt = now + 10
            if audioLostAt == nil {
                audioLostAt = now - rx.silentFor
                log("No audio from \(name): opening it again (every 10 s until it's back)")
            } else if let lost = audioLostAt, now - lost > 30, notice == nil {
                notice = "No audio from \(name) for \(Int(now - lost)) s. Is the radio on and its USB cable connected? (If the Mac was asleep, it comes back by itself.)"
            }
            rx.start(device: audioIn, rightChannel: inRight)
        case .noDevice, .failed:
            audioRetryAt = now + 10
            rx.start(device: audioIn, rightChannel: inRight)
        default:
            break
        }
    }

    /// The radio moved to another band by hand while operating: the station being worked isn't
    /// there, and the QSO would be logged on the new band. Stop; Start again to operate there.
    /// (Band changes from the app stop first, in setBand.)
    private var bandSeen = ""
    private func watchBand() {
        let b = band
        guard b != bandSeen else { return }
        defer { bandSeen = b }
        guard !b.isEmpty, !bandSeen.isEmpty, running || txQueued else { return }
        haltTx()
        log("The radio moved to \(b): stopped. Press Start to operate there")
    }

    private var radioWasConnected = false
    private var radioLostAt: TimeInterval?         // uptime when contact with the radio was lost
    private var radioRetryAt: TimeInterval = 0
    /// Connects again by itself after losing contact with the radio (powered off, USB reset, RF
    /// into the USB cable): otherwise it stays disconnected until connected by hand. Only after a
    /// loss: never after Disconnect or a connect that failed. Operating waits for Start again.
    private func watchRadio() {
        let connected = radioConnected
        defer { radioWasConnected = connected }
        let now = ProcessInfo.processInfo.systemUptime
        if connected {
            if let lost = radioLostAt { radioLostAt = nil; log("The radio is back (after \(Int(now - lost)) s)") }
            return
        }
        if radioWasConnected, case .failed(let why) = radio.state, !disconnectedByHand, !Self.simulate {
            radioLostAt = now
            radioRetryAt = now + 10
            let wasOperating = running || tuning
            if wasOperating || txQueued { haltTx() }
            log("\(why)" + (wasOperating ? ": stopped" : "") + ". Connecting again every 10 s until it's back")
            return
        }
        guard radioLostAt != nil else { return }
        if disconnectedByHand { radioLostAt = nil; return }
        guard now >= radioRetryAt else { return }
        radioRetryAt = now + 10
        guard !serialPort.isEmpty, FileManager.default.fileExists(atPath: serialPort), !Radio.wsjtxRunning else { return }
        radio.connect(port: serialPort, baud: baud)
    }

    private func shutdown() {
        haltTx()
        radio.disconnect()
        rx.stop()
    }

    // MARK: Derived

    var dialHz: UInt64 {
        if radio.state.isConnected, radio.dialHz > 0 { return radio.dialHz }
        if wsjtxDialHz > 0 { return wsjtxDialHz }
        return Bands.dial(manualBand, mode: mode) ?? 14_074_000
    }
    var band: String { Bands.name(dialHz) }
    var radioConnected: Bool { radio.state.isConnected }
    /// The median time offset (DT) of the latest period heard, from 3 decodes or more: how far the
    /// Mac's clock is from everyone else's. Near 0 is right; beyond about ±1 s decoding suffers.
    var clockDT: (dt: Double, count: Int)? {
        let now = mode.slot(at: Date().timeIntervalSince1970), m = mode, b = band
        guard let last = rows.last(where: { $0.mode == m && $0.decode != nil && $0.band == b })?.slot, last >= now - 2 else { return nil }
        let v = rows.suffix(400).filter { $0.slot == last && $0.mode == m && $0.decode != nil }.compactMap(\.dt).sorted()
        guard v.count >= 3 else { return nil }
        let mid = v.count / 2
        return (v.count % 2 == 1 ? v[mid] : (v[mid - 1] + v[mid]) / 2, v.count)
    }

    /// Stations calling CQ in the latest period heard (this mode and band), best first: new
    /// countries, new countries on this band, new grids, then signal. Each period's decodes
    /// replace the list, so it's only who's calling now; while we transmit it keeps the last
    /// period heard (the one to answer). Empty once nothing's been heard for two periods.
    var newCQs: [DecodeRow] {
        let now = mode.slot(at: Date().timeIntervalSince1970), m = mode, b = band
        guard let heard = rows.last(where: { $0.mode == m && $0.decode != nil && $0.kind != .mine && $0.band == b })?.slot,
              heard >= now - 3 else { return [] }       // a period's decodes can land just after the next starts
        return recentRows(.cq, since: heard, excluding: myCall).sorted { a, b in
            func rank(_ r: DecodeRow) -> Int { (r.workedBand ? 0 : 1) * 1000 + (r.newCountry ? 3 : r.newCountryBand ? 2 : r.newGrid ? 1 : 0) * 100 + (r.snr ?? -30) }
            return rank(a) > rank(b)
        }
    }

    /// Stations calling you (or answering your CQ) in the last two periods, other than the one
    /// you're working: the newest message from each, strongest first. A finished contact isn't
    /// calling you: sign-offs (RR73, RRR, 73) and anyone logged on this band in the last 10
    /// minutes (their repeats of the QSO you just finished) are left out.
    var callingMe: [DecodeRow] {
        let t = Date(), now = mode.slot(at: t.timeIntervalSince1970), b = band, me = myCall
        let m = mode      // qsos is newest first
        let finished = qsos.prefix { t.timeIntervalSince($0.end) < 600 }.filter { $0.band == b && $0.mode == m }.map(\.call)
        return recentRows(.toMe, since: now - 3, excluding: qsoCall).filter { r in
            !finished.contains { Calls.same($0, r.call) }
                && !QSOEngine.directed(r.message).contains { Calls.same($0.to, me) && $0.isSignoff }
        }.sorted { ($0.snr ?? -30) > ($1.snr ?? -30) }
    }

    /// The last `limit` lines between us and `call` (theirs to us, ours to them), oldest first.
    /// Read back from the end, stopping once there are enough; the cheap call check comes before
    /// splitting a message into words.
    func exchange(with call: String, limit: Int = 12) -> [DecodeRow] {
        let me = myCall.uppercased()
        var out: [DecodeRow] = []
        for r in rows.reversed() {
            if out.count == limit { break }
            if r.kind == .mine {
                if (r.decode?.tokens ?? Calls.tokens(r.message)).first.map({ Calls.same($0, call) }) == true { out.append(r) }
            } else if Calls.same(r.call, call), (r.decode?.tokens ?? Calls.tokens(r.message)).first.map({ Calls.same($0, me) }) == true {
                out.append(r)
            }
        }
        return out.reversed()
    }

    /// The newest decoded line of `kind` from each station (other than `excluding`) since period
    /// `since`, in this mode and band. Views call this on every redraw: rows are in time order,
    /// so it reads back from the end and stops at the first older one, not all 1,500.
    private func recentRows(_ kind: DecodeRow.Kind, since: Int, excluding: String) -> [DecodeRow] {
        let m = mode, b = band
        var seen = Set<String>(), out: [DecodeRow] = []
        for r in rows.reversed() where r.mode == m {
            if r.slot < since { break }
            guard r.kind == kind, r.band == b, r.decode != nil, !Calls.same(r.call, excluding),
                  seen.insert(r.call).inserted else { continue }
            out.append(r)
        }
        return out
    }

    var canStart: Bool { radioConnected && !myCall.isEmpty && myGrid.count >= 4 && !tuning }
    var homeCoordinate: CLLocationCoordinate2D? { Geo.coordinate(grid: myGrid) }

    /// Where a station is: its grid if it's been heard sending one (or is in the log), else its
    /// country's location for small countries. `exact` is false for the country guess.
    func location(of call: String) -> (coordinate: CLLocationCoordinate2D, exact: Bool)? {
        location(of: call, rosterGrid: roster.first { $0.call == call }?.grid)
    }

    private func location(of call: String, rosterGrid: String?) -> (coordinate: CLLocationCoordinate2D, exact: Bool)? {
        let grid = rosterGrid.flatMap { $0.isEmpty ? nil : $0 } ?? gridCache[call]
        if let grid, let p = Geo.place(call: call, grid: grid) { return (p, true) }
        if let c = CountryFile.shared.approximateLocation(forCall: call) {
            return (CLLocationCoordinate2D(latitude: c.lat, longitude: c.lon), false)
        }
        return nil
    }

    /// The state, province or region a station is in, from its grid ("Maryland"; "Maryland /
    /// Pennsylvania" when the grid crosses the line). Nil until it's been looked up (the first
    /// time a grid is seen it takes a few seconds; `urgent` puts it first in line).
    func region(of call: String, urgent: Bool = false) -> String? {
        let fromTarget = engine.target.flatMap { Calls.same($0.call, call) && !$0.grid.isEmpty ? $0.grid : nil }
        let fromRoster = roster.first { $0.call == call }.flatMap { $0.grid.isEmpty ? nil : $0.grid }
        guard let grid = fromTarget ?? fromRoster ?? gridCache[Calls.clean(call)],
              let country = CountryFile.shared.entity(forCall: call)?.name else { return nil }
        return regions.region(grid: grid, country: country, urgent: urgent)
    }

    /// Two other stations in a QSO with each other, heard in the last few minutes (the roster's
    /// window), for the map.
    struct OtherQSO: Identifiable {
        var id: String { a + "|" + b }
        let a: String, b: String                 // a: the one heard (sending), b: who they're working
        let aAt: CLLocationCoordinate2D, bAt: CLLocationCoordinate2D
        let bExact: Bool
        let message: String
    }

    var otherQSOs: [OtherQSO] {
        let me = myCall
        var seen = Set<String>()
        var out: [OtherQSO] = []
        // Runs on every map redraw: look grids up in a table, not the roster one call at a time.
        let rosterGrids = Dictionary(roster.map { ($0.call, $0.grid) }, uniquingKeysWith: { a, b in a.isEmpty ? b : a })
        for r in roster.sorted(by: { $0.lastHeard > $1.lastHeard }) where r.kind == .other {
            guard let m = QSOEngine.directed(r.message).first, Calls.isCallsign(m.to), Calls.isCallsign(m.from),
                  !m.to.hasPrefix("<"), !m.from.hasPrefix("<"), !Calls.same(m.to, me), !Calls.same(m.from, me) else { continue }
            let key = [Calls.clean(m.to), Calls.clean(m.from)].sorted().joined(separator: "|")
            guard !seen.contains(key) else { continue }
            let to = Calls.clean(m.to)
            guard let a = location(of: r.call, rosterGrid: rosterGrids[r.call]), a.exact,
                  let b = location(of: to, rosterGrid: rosterGrids[to]) else { continue }
            // Same place (a local QSO, or both guessed to one spot): nothing to draw.
            guard abs(a.coordinate.latitude - b.coordinate.latitude) + abs(a.coordinate.longitude - b.coordinate.longitude) > 1.5 else { continue }
            seen.insert(key)
            out.append(OtherQSO(a: r.call, b: to, aAt: a.coordinate, bAt: b.coordinate, bExact: b.exact, message: r.message))
        }
        return out
    }
    var latitude: Double { homeCoordinate?.latitude ?? 0 }
    var longitude: Double { homeCoordinate?.longitude ?? 0 }
    var shownCall: String { privacyMode ? "••••••" : myCall }
    var shownGrid: String { privacyMode ? "••••" : myGrid }
    var qsoCall: String { engine.target?.call ?? "" }
    var lastHourQSOs: Int { qsos.filter { Date().timeIntervalSince($0.end) < 3600 }.count }

    var sourceLine: String {
        if radioConnected { return "\(radio.rigID) on CAT" }
        if wsjtxDialHz > 0 { return "Listening alongside WSJT-X" }
        return "Listening only (radio not connected)"
    }

    func redact(_ s: String) -> String {
        guard privacyMode, !myCall.isEmpty else { return s }
        return s.replacingOccurrences(of: myCall.uppercased(), with: "••••••")
    }

    func log(_ text: String) {
        events.insert(EventLine(time: Date(), text: text), at: 0)
        if events.count > 500 { events.removeLast(events.count - 500) }
    }

    // MARK: Clock

    private func tick() {
        let now = Date().timeIntervalSince1970
        let m = mode
        let slot = m.slot(at: now)
        let into = now - m.start(ofSlot: slot)
        if qsoCall != framedTarget { framedTarget = qsoCall; frameOverview(force: true) }   // new contact: go to them
        // Rx follows the station being worked, as in WSJT-X: their reply shows up there.
        if let f = engine.target?.freq {
            if f != followedRx { followedRx = f; if rxFreq != f { rxFreq = f } }
        } else { followedRx = nil }
        if transmitting != radio.transmitting { transmitting = radio.transmitting }
        trackTuner()
        watchAudio()
        watchRadio()
        watchBand()
        // Keep the app's idea of "running" in step with the sequencer (it can stop by itself).
        if running && !engine.running && !tuning {
            running = false
            engine.setMode(opMode)                  // after a one-shot CQ
            phase = engine.phase.isEmpty ? "Stopped" : engine.phase
            log("Automation stopped: \(phase)")
        }

        // Decode (or account for our own transmission) once per period.
        if into >= m.decodeAt, !processed.contains(slot) {
            processed.insert(slot)
            if processed.count > 200 { processed = Set(processed.filter { $0 > slot - 100 }) }
            finishSlot(slot, mode: m)
        }

        if Date().timeIntervalSince(lastFollow) > 3 {
            lastFollow = Date()
            followWSJTX()
            if lotwUpload && !Self.simulate { lotw.pump(location: lotwLocation) }
            if let t = tuneStarted, tuning, Date().timeIntervalSince(t) > Self.tuneLimit { stopTune() }
        }
    }

    /// Notices the radio's tuner (or the radio transmitting by itself) starting and finishing.
    private func trackTuner() {
        if tunerBusy { if tunerRequestedAt != nil { tunerRequestedAt = nil } }
        else if let r = tunerRequestedAt, Date().timeIntervalSince(r) > 5 {
            tunerRequestedAt = nil
            let text = "The radio didn't start tuning (no sign of it in 5 s). Look at its screen: is the tuner on (TUNER), and are you on HF or 6 m? The FT-991A has no tuner on 2 m and 70 cm."
            log(text); notice = text
        }
        if tunerBusy {
            if tunerStarted == nil {
                tunerStarted = Date(); tunerSWR = nil; tunerResult = nil; tunerWasATU = false
                log(radio.tunerTuning ? "Antenna tuner tuning…"
                    : "The radio is transmitting by itself (its tuner, MOX or the mic): QSO Studio won't key over it")
            }
            if radio.tunerTuning && !tunerWasATU {
                if radio.transmittingOnItsOwn { log("It's the antenna tuner, tuning") }
                tunerWasATU = true
            }
            if let s = radio.swr, s != tunerSWR { tunerSWR = s }
        } else if let t = tunerStarted {
            let r = TunerResult(at: Date(), seconds: Date().timeIntervalSince(t), swr: tunerSWR, atu: tunerWasATU)
            tunerStarted = nil
            tunerResult = r
            log(Self.tunerText(r) + ((r.swr ?? 0) > 2 ? ": the SWR is still high" : ""))
        }
    }

    private func finishSlot(_ slot: Int, mode m: FTXMode) {
        let heard = !txSlots.contains(slot) && !tuning
        let audioOK: Bool = { if case .running = rx.state { return rx.newestTime > m.start(ofSlot: slot) + m.decodeAt - 0.3 } else { return false } }()
        guard heard, audioOK else {
            if !heard { addOwnRow(slot: slot) }
            runEngine(slot: slot, decodes: [], heard: false)
            return
        }
        let samples = rx.samples(from: m.start(ofSlot: slot), count: Int(m.decodeAt * RxAudio.rate))
        let dec = decoders[m] ?? FTXDecoder(mode: m)
        decoders[m] = dec
        // Deep decoding of a busy band can take most of a second; while transmitting, keep the
        // answer in time for the next period.
        let depth = running && depth >= 3 && lastDecodeMs > 600 ? 2 : depth
        let dial = dialHz
        let me = myCall, dx = engine.target?.call ?? "", dxFreq = engine.target?.freq
        // WSJT-X's decoder (jt9) decodes; QSO Studio's own runs alongside on the same audio, to
        // name hashed calls jt9 shows as <...> and to stand in if jt9 fails or runs late.
        let jt9 = Self.useJT9 ? jt9Decoder : nil
        var ctx = JT9Decoder.Context()
        ctx.myCall = me; ctx.myGrid = myGrid; ctx.dxCall = dx; ctx.dxGrid = engine.target?.grid ?? ""
        ctx.rxFreq = dxFreq ?? txFreq
        ctx.progress = { switch engine.target?.step {
            case nil: return 0
            case .calling?: return 1
            case .report?: return 2
            case .rogerReport?: return 3
            case .rr73?: return 4
            case .seventyThree?: return 5
        } }()
        let jt9Timeout = m == .ft8 ? 1.1 : 0.75             // must leave time to answer in the next period
        decodeQueue.async { [weak self] in
            let t0 = Date()
            var jt9Raw: [FTXDecoder.Raw]?
            let group = DispatchGroup()
            if let jt9 {
                DispatchQueue.global(qos: .userInitiated).async(group: group) {
                    jt9Raw = jt9.decode(samples, mode: m, depth: depth, context: ctx, timeout: jt9Timeout)
                }
            }
            dec.setAP(myCall: me, dxCall: dx, dxFreq: dxFreq)
            let own = dec.decode(samples, depth: jt9 == nil ? depth : min(depth, 2))
            group.wait()
            var raw = own
            var by = "own"
            if let j = jt9Raw {
                raw = JT9Decoder.merge(jt9: j, own: own)
                by = "jt9"
            }
            let ms = Int(Date().timeIntervalSince(t0) * 1000)
            let decodes = raw.map { Decode(slot: slot, mode: m, snr: $0.snr, dt: $0.dt, freq: $0.freq, message: $0.text, dialHz: dial, ap: $0.ap) }
            DispatchQueue.main.async {
                guard let self, self.mode == m else { return }
                self.lastDecodeMs = ms
                let name = by == "jt9" ? "WSJT-X (jt9)" : (jt9 != nil ? "QSO Studio (jt9 failed or ran late)" : "QSO Studio")
                if name != self.decoderInUse { self.decoderInUse = name }
                self.ingest(decodes)
                self.runEngine(slot: slot, decodes: decodes, heard: true)
            }
        }
    }

    // MARK: Decodes, roster, alerts

    private func classify(_ d: Decode) -> DecodeRow {
        let t = d.tokens
        var kind = DecodeRow.Kind.other
        var call = ""
        var grid: String?
        if let cq = CQInfo.parse(d.message) {
            kind = .cq; call = Calls.clean(cq.call); grid = cq.grid
        } else if let m = QSOEngine.directed(d.message).first {
            call = m.from; grid = m.grid
            if Calls.same(m.to, myCall) { kind = .toMe }
        } else if t.count >= 2 {
            call = Calls.clean(t[1])
        }
        if let g = grid { gridCache[call] = String(g.prefix(4)) }
        let b = band
        var r = DecodeRow(decode: d, slot: d.slot, mode: d.mode, utc: d.utc, snr: d.snr, dt: d.dt, freq: d.freq,
                          message: d.message, kind: kind, call: call, band: b)
        if let e = CountryFile.shared.entity(forCall: call) {
            r.country = e.name
            r.newCountry = !workedEntities.contains(e.name)
            r.newCountryBand = !r.newCountry && !workedEntityBand.contains("\(e.name)|\(b)")
        }
        if let g = gridCache[call] { r.newGrid = !workedGridBand.contains("\(g)|\(b)") }
        r.workedBand = workedCallBand.contains("\(call)|\(b)|\(Self.utcDay())")
        r.lotw = lotwUsers.contains(call)
        return r
    }

    private func ingest(_ decodes: [Decode]) {
        Self.allLog(decodes.map { d in
            String(format: "%@ %9.3f Rx %@ %6d %4.1f %4d %@%@", Self.allStamp(d.time), Double(d.dialHz) / 1e6, d.mode.rawValue.padding(toLength: 4, withPad: " ", startingAt: 0),
                   d.snr, d.dt, d.freq, d.message, d.ap > 0 ? "  a\(d.ap)" : "")
        })
        let new = decodes.sorted { $0.freq < $1.freq }.map(classify)
        rows.append(contentsOf: new)
        if rows.count > 1500 { rows.removeFirst(rows.count - 1500) }

        let home = homeCoordinate
        let now = Date()
        var dict = Dictionary(uniqueKeysWithValues: roster.map { ($0.call, $0) })
        for r in new where !r.call.isEmpty && Calls.isCallsign(r.call) && !Calls.same(r.call, myCall) {
            guard let d = r.decode else { continue }
            let grid = gridCache[r.call] ?? ""
            let e = CountryFile.shared.entity(forCall: r.call)
            var entry = RosterEntry(call: r.call, grid: grid, snr: d.snr, freq: d.freq, lastHeard: now, message: d.message,
                                    kind: r.kind, country: e?.name ?? "", continent: e?.continent ?? "", km: nil, bearing: nil,
                                    newCountry: r.newCountry, newCountryBand: r.newCountryBand, newGrid: r.newGrid && !grid.isEmpty,
                                    workedBand: r.workedBand, workedAny: workedCalls.contains(r.call), lotw: r.lotw,
                                    directed: CQInfo.parse(d.message)?.directed, decode: d)
            if let home, let c = Geo.coordinate(grid: grid) {
                entry.km = Geo.distanceKm(home, c); entry.bearing = Geo.bearing(home, c)
            }
            // A CQ (or a call to us) stays the headline for a minute even if their next message isn't one.
            if let old = dict[r.call], old.kind < entry.kind, now.timeIntervalSince(old.lastHeard) < 60 {
                entry.kind = old.kind; entry.message = old.message; entry.decode = old.decode; entry.directed = old.directed
            }
            dict[r.call] = entry

            if r.kind == .cq, r.newCountry, alertNewCountry, now.timeIntervalSince(lastAlert[r.country] ?? .distantPast) > 600 {
                lastAlert[r.country] = now
                log("New country on \(r.band): \(r.call) (\(r.country)) calling CQ at \(d.snr) dB")
                NSSound(named: "Glass")?.play()
            }
        }
        let keep = Double(max(1, rosterMinutes)) * 60
        roster = dict.values.filter { now.timeIntervalSince($0.lastHeard) < keep }.sorted {
            if $0.kind != $1.kind { return $0.kind < $1.kind }
            let a = $0.newCountry ? 3 : $0.newCountryBand ? 2 : $0.newGrid ? 1 : 0
            let b = $1.newCountry ? 3 : $1.newCountryBand ? 2 : $1.newGrid ? 1 : 0
            return a != b ? a > b : $0.snr > $1.snr
        }
        frameOverview()
    }

    // MARK: Overview

    /// Where the station being worked is.
    var targetCoordinate: CLLocationCoordinate2D? {
        guard let t = engine.target else { return nil }
        if !t.grid.isEmpty, let p = Geo.place(call: t.call, grid: t.grid) { return p }
        return location(of: t.call)?.coordinate          // a grid heard before, or their country
    }

    /// "1,086 mi · 234° SW · EM20 · -12 dB" for the station being worked.
    var targetPathLine: String? {
        guard let t = engine.target else { return nil }
        let g = !t.grid.isEmpty ? t.grid : (roster.first { $0.call == t.call }?.grid ?? gridCache[t.call] ?? "")
        var bits: [String] = []
        if let home = homeCoordinate, let dx = Geo.coordinate(grid: g) {
            bits.append(LogPage.distance(Geo.distanceKm(home, dx)))
            let b = Geo.bearing(home, dx)
            bits.append("\(Int(b.rounded()))° \(Geo.compass(b))")
        }
        if !g.isEmpty { bits.append(g) }
        bits.append(String(format: "%+d dB", t.snr))
        return bits.joined(separator: " · ")
    }

    func stepText(_ s: QSOEngine.Step) -> String {
        switch s {
        case .calling: "calling"
        case .report: "sending report"
        case .rogerReport: "sending R-report"
        case .rr73: "sending RR73"
        case .seventyThree: "sending 73"
        }
    }

    /// Today's QSOs (UTC), newest first.
    var todaysContactList: [LogEntry] {
        let d0 = Calendar.utc.startOfDay(for: Date())
        return Array(stats.entries.prefix { $0.date >= d0 })     // entries are newest first
    }

    /// Today's QSOs placed on the map (one per call and band).
    var todaysContacts: [ContactPin] {
        let home = homeCoordinate
        var seen = Set<String>()
        var out: [ContactPin] = []
        for e in todaysContactList {
            let g = e.grid.isEmpty ? (gridCache[e.call] ?? "") : e.grid
            guard seen.insert(e.call + "|" + e.band).inserted, let p = Geo.place(call: e.call, grid: g) else { continue }
            let center = Geo.coordinate(grid: g)
            out.append(ContactPin(call: e.call, band: e.band, time: e.date, country: e.entity?.name ?? "", sent: e.sent, rcvd: e.rcvd,
                                  km: e.km, bearing: home.flatMap { h in center.map { Geo.bearing(h, $0) } }, coordinate: p))
        }
        return out
    }

    func bearingText(_ e: LogEntry) -> String? {
        let g = e.grid.isEmpty ? (gridCache[e.call] ?? "") : e.grid
        guard let h = homeCoordinate, let dx = Geo.coordinate(grid: g) else { return nil }
        let b = Geo.bearing(h, dx)
        return "\(Int(b.rounded()))° \(Geo.compass(b))"
    }

    /// Frames the overview map on what matters now: you, the station you're working, stations
    /// calling you, and the stations heard. Only moves when that area changes noticeably, so the
    /// map doesn't twitch every period.
    func frameOverview(force: Bool = false) {
        guard overviewAutoZoom, let home = homeCoordinate else { return }
        // Working someone: frame the path to them, you and them only (close in for a nearby
        // station, out to the whole arc for DX). Everyone else is framed when nobody is.
        if let t = targetCoordinate {
            var dLonT = t.longitude - home.longitude
            if dLonT > 180 { dLonT -= 360 } else if dLonT < -180 { dLonT += 360 }
            let la0 = min(home.latitude, t.latitude), la1 = max(home.latitude, t.latitude)
            let lo0 = min(0, dLonT), lo1 = max(0, dLonT)
            // The arc bows away from the straight line on long paths: leave room for it either side.
            let bow = min(25, hypot(la1 - la0, lo1 - lo0) * 0.12)
            let dLat = min(140, max(9, (la1 - la0) * 1.5 + 5 + bow * 2))
            let dLon = min(340, max(14, (lo1 - lo0) * 1.4 + 8))
            let lat = max(-60, min(70, (la0 + la1) / 2))
            let lon = home.longitude + (lo0 + lo1) / 2
            setFrame(lat: lat, lon: lon, dLat: dLat, dLon: dLon, force: force)
            return
        }
        var pts: [CLLocationCoordinate2D] = [home]
        if let t = targetCoordinate { pts.append(t) }
        pts += roster.compactMap { Geo.coordinate(grid: $0.grid) }
        // Longitudes relative to home, so a box across the date line stays small.
        let rel = pts.map { p -> (Double, Double) in
            var d = p.longitude - home.longitude
            if d > 180 { d -= 360 } else if d < -180 { d += 360 }
            return (p.latitude, d)
        }
        // Drop the farthest outliers (a lone JA or VK on 20m) unless it's the station being worked.
        let keep: [(Double, Double)] = {
            guard rel.count > 8 else { return rel }
            let sorted = rel.dropFirst().sorted { abs($0.1) + abs($0.0 - home.latitude) < abs($1.1) + abs($1.0 - home.latitude) }
            var k = [rel[0]] + Array(sorted.prefix(Int(Double(sorted.count) * 0.9)))
            if let t = targetCoordinate {
                var d = t.longitude - home.longitude
                if d > 180 { d -= 360 } else if d < -180 { d += 360 }
                k.append((t.latitude, d))
            }
            return k
        }()
        let lats = keep.map(\.0), lons = keep.map(\.1)
        guard let la0 = lats.min(), let la1 = lats.max(), let lo0 = lons.min(), let lo1 = lons.max() else { return }
        let dLat = min(140, max(18, (la1 - la0) * 1.35 + 6))
        let dLon = min(340, max(30, (lo1 - lo0) * 1.3 + 10))
        let lat = max(-60, min(70, (la0 + la1) / 2))
        let lon = home.longitude + (lo0 + lo1) / 2
        setFrame(lat: lat, lon: lon, dLat: dLat, dLon: dLon, force: force)
    }

    private func setFrame(lat: Double, lon: Double, dLat: Double, dLon: Double, force: Bool) {
        if !force, let f = lastFrame,
           abs(f.lat - lat) < f.dLat * 0.15, abs(f.lon - lon) < f.dLon * 0.15,
           abs(f.dLat - dLat) < f.dLat * 0.25, abs(f.dLon - dLon) < f.dLon * 0.25 { return }
        lastFrame = (lat, lon, dLat, dLon)
        let region = MKCoordinateRegion(center: CLLocationCoordinate2D(latitude: lat, longitude: lon),
                                        span: MKCoordinateSpan(latitudeDelta: dLat, longitudeDelta: dLon))
        withAnimation(.easeInOut(duration: 0.8)) { overviewPosition = .region(region) }
    }

    /// The radio's meters over the last transmission, e.g. "PO 64% · ALC 12% · SWR 1.2".
    @Published private(set) var lastTxReport = ""
    private var noPowerWarned = false
    /// The strongest transmission this session at the current power setting, and its audio
    /// frequency: a radio that filters high Tx audio shows up as much less power higher up.
    private var bestPO: (po: Int, freq: Int, setup: String)?
    /// Weak transmissions higher up in a row: one could be fading or a bad moment, so it takes two.
    private var weakHigh = 0

    private func noteTxMeters(freq: Int) {
        guard !Self.simulate else { return }
        let p = radio.txPeaks
        guard p.readings > 0 else { lastTxReport = "no meter readings"; return }
        lastTxReport = "PO \(p.po)% · ALC \(p.alc)%" + (p.swr.map { String(format: " · SWR %.1f", $0) } ?? "")
        if p.po >= 3 {
            // Power, band (antenna, SWR foldback) or drive level changed: start over.
            let setup = "\(radio.powerW ?? -1)|\(band)|\(attenuation)"
            if let b = bestPO, b.setup != setup { bestPO = nil; weakHigh = 0 }
            if bestPO.map({ p.po > $0.po }) ?? true { bestPO = (p.po, freq, setup) }
            if let b = bestPO, freq >= b.freq + 300, p.po * 2 < b.po {
                weakHigh += 1
                if weakHigh == 2 {
                    log("Low power at \(freq) Hz Tx audio: PO \(p.po)%, against \(b.po)% at \(b.freq) Hz. The radio is cutting high Tx audio "
                        + "(its DATA mode filter: set WIDTH to 3000 Hz and DATA HCUT FREQ to OFF). "
                        + (splitFakeIt ? "Until then, turn off Split operation in Settings and set Highest Tx audio below \(freq) Hz."
                           : "Or move your Tx frequency below \(freq) Hz and set Settings › Highest Tx audio there."))
                }
            } else {
                weakHigh = 0
            }
        }
        if p.po < 3 {
            if !noPowerWarned {
                noPowerWarned = true
                log("The radio showed no power output on that transmission (\(lastTxReport)). Check the radio's power, its USB audio input level (DATA MOD source USB), and that the audio output is “\(audioOut)”.")
            }
        } else {
            noPowerWarned = false
        }
    }

    /// Adds the row for what we sent in `slot`, once (it's called when PTT goes off and again
    /// when the period is over), with the message actually sent then.
    private func addOwnRow(slot: Int) {
        guard txSlots.contains(slot) else { return }
        let sent = sentInSlot[slot] ?? (text: txText, freq: txFreq)
        guard !sent.text.isEmpty,
              !rows.suffix(80).contains(where: { $0.kind == .mine && $0.slot == slot && $0.mode == mode }) else { return }
        let d = Decode(slot: slot, mode: mode, snr: 0, dt: 0, freq: sent.freq, message: sent.text, dialHz: dialHz)
        rows.append(DecodeRow(decode: nil, slot: slot, mode: mode, utc: d.utc, snr: nil, dt: nil, freq: sent.freq,
                              message: sent.text, kind: .mine, call: myCall, band: band))
    }

    // MARK: Engine

    private func context() -> EngineContext {
        let b = band
        let cb = workedCallBand, eb = workedEntityBand, ents = workedEntities, gb = workedGridBand, me = myCall
        var c = EngineContext(band: b, dialHz: dialHz, mode: mode, txFreq: txFreq)
        let today = Self.utcDay()
        c.workedOnBand = { cb.contains("\($0)|\(b)|\(today)") }
        c.tier = { call, grid in
            if let e = CountryFile.shared.entity(forCall: call) {
                if !ents.contains(e.name) { return 3 }
                if !eb.contains("\(e.name)|\(b)") { return 2 }
            }
            if let g = grid, !gb.contains("\(g.prefix(4))|\(b)") { return 1 }
            return 0
        }
        c.directedForMe = { word, caller in CQInfo.isFor(me: me, word: word, caller: caller) }
        return c
    }

    private func runEngine(slot: Int, decodes: [Decode], heard: Bool) {
        let wasRunning = engine.running
        let events = engine.process(slot: slot, decodes: decodes, heard: heard, ctx: context())
        handle(events)
        phase = engine.phase
        if wasRunning && !engine.running { running = false; haltTx() }
        if let plan = engine.plan, running { schedule(plan) } else { cancelPendingTx() }
        objectWillChange.send()
    }

    private func handle(_ events: [QSOEngine.Event]) {
        for e in events {
            switch e {
            case .info(let s): log(s)
            case .started(let c):
                if engine.target?.answeredCQ == true { answersSent += 1 }
                let country = CountryFile.shared.entity(forCall: c)?.name
                log("Working \(c)" + (country.map { " (\($0))" } ?? ""))
            case .gaveUp(let c): log("Moved on from \(c)")
            case .watchdog:
                log("Tx watchdog: no replies for \(watchdogMinutes) minutes, stopped")
                notice = "Stopped after \(watchdogMinutes) minutes with no replies (Tx watchdog). Press Start to go again."
            case .logged(let q): logQSO(q)
            }
        }
    }

    // MARK: Start / stop

    func start() {
        guard canStart else { return }
        if let err = openTxAudio() { notice = err; log(err); return }
        notice = nil
        syncEngine()
        engine.start()
        running = true
        phase = engine.phase
        radio.setDial(dialHz)                       // also puts the radio in DATA-USB
        log("Started · \(opMode.label) on \(band) \(mode.rawValue)")
    }

    /// Manual: calls CQ until someone answers, works that one QSO, then stops (as a double-click
    /// on a CQ works one station).
    func callCQOnce() {
        guard canStart, !running else { return }
        if let err = openTxAudio() { notice = err; log(err); return }
        notice = nil
        syncEngine()
        engine.setMode(.run)
        engine.start(oneShot: true)
        running = true
        phase = engine.phase
        radio.setDial(dialHz)                       // also puts the radio in DATA-USB
        log("Manual · calling CQ (stops after one QSO)")
    }

    /// Stops the automation. A transmission already on the air finishes (as in WSJT-X); one that
    /// hasn't started yet is cancelled. Halt Tx stops the current one too.
    func stop() {
        engine.stop()
        engine.setMode(opMode)
        cancelPendingTx()
        running = false
        phase = "Stopped"
        log("Stopped")
    }

    /// Cancels scheduled transmissions that haven't keyed the radio yet, so they neither key the
    /// radio nor count as sent periods. With `current`, also stops the one on the air now.
    private func cancelPendingTx(current: Bool = false) {
        let now = Date().timeIntervalSince1970
        var cancelled = false
        for p in pending where p.pttAt > now + 0.02 {
            p.on.cancel(); p.off.cancel()
            txSlots.remove(p.slot); sentInSlot[p.slot] = nil
            cancelled = true
        }
        if current { pending.forEach { $0.on.cancel() } }      // one about to key, too
        pending.removeAll { $0.on.isCancelled }
        if current {
            tx.stop()
            radio.ptt(false)
            let radio = self.radio
            Self.pttQueue.async { radio.keyLine(false) }   // after any PTT-on already in flight
            txText = ""
        } else if cancelled && !radio.transmitting {
            tx.stop()                                      // the queued audio, too
            txText = ""
        }
    }

    /// Stops transmitting now (and the automation).
    func haltTx() {
        cancelPendingTx(current: true)
        pending = []
        if tuning { tuning = false; tuneStarted = nil }
        if engine.running { engine.stop("Stopped (Halt Tx)"); running = false; phase = "Stopped" }
        txText = ""
    }

    /// Drops the station being worked now: the transmission to them stops, even mid-period.
    func skip() {
        let call = engine.target?.call ?? ""
        if let e = engine.skip() { handle([e]) }
        let toThem = !call.isEmpty && Calls.tokens(txText).first.map { Calls.same($0, call) } == true
        cancelPendingTx(current: radio.transmitting && toThem)
        phase = engine.phase
        if running, let p = engine.plan { schedule(p) }
        objectWillChange.send()
    }

    /// Double-click on a decode or a roster entry: call that station.
    func call(_ d: Decode) {
        guard canStart else {
            notice = radioConnected ? "Set your callsign and grid in Settings first." : "Connect the radio (Settings › Radio) to call stations."
            return
        }
        // A line from before a mode or band change: its period numbers and frequency don't apply.
        guard d.mode == mode, d.dialHz == 0 || abs(Int64(d.dialHz) - Int64(dialHz)) < 500_000 else {
            notice = "That line is from \(d.mode.rawValue) on another band or mode; double-click one from now."
            return
        }
        let wasRunning = running
        if !wasRunning {
            if let err = openTxAudio() { notice = err; log(err); return }
            syncEngine()
        }
        let events = engine.callManually(d, ctx: context(), earliest: earliestTxSlot())
        let started = events.contains { if case .started = $0 { return true } else { return false } }
        guard started, engine.running, engine.target != nil else {
            // Nothing to answer in that message (or no sensible reply): stay as we were.
            handle(events)
            phase = engine.phase
            if !wasRunning { running = false; phase = "Stopped" }
            notice = "Nothing to answer in “\(d.message)”."
            return
        }
        notice = nil
        if !wasRunning {
            running = true
            radio.setDial(dialHz)                   // also puts the radio in DATA-USB
            log("Manual · calling \(engine.target?.call ?? "") (stops after this QSO)")
        }
        handle(events)
        phase = engine.phase
        if let p = engine.plan { schedule(p) }
    }

    /// How late into a period a transmission may still start (the message start is cut).
    static func lateLimit(_ m: FTXMode) -> Double { m == .ft8 ? 2.5 : 1.0 }
    /// The first period a transmission can still start in.
    private func earliestTxSlot() -> Int {
        let m = mode, now = Date().timeIntervalSince1970
        let s = m.slot(at: now)
        return now > m.start(ofSlot: s) + FTXMode.txStart + Self.lateLimit(m) ? s + 1 : s
    }

    func setMode(_ m: FTXMode) { mode = m }

    func setBand(_ b: String) {
        if radioConnected, let hz = Bands.dial(b, mode: mode) {
            // Never retune while keyed or with a transmission queued for the old band.
            if running || tuning || radio.transmitting || txQueued { haltTx() }
            radio.setDial(hz)
            log("Band \(b)")
        } else {
            manualBand = b
        }
    }

    private func modeChanged() {
        processed.removeAll()
        if running || tuning || radio.transmitting || txQueued { haltTx() }
        if radioConnected, let hz = Bands.dial(band, mode: mode) { radio.setDial(hz) }
    }

    // MARK: Transmit

    private func openTxAudio() -> String? {
        if Self.simulate {
            // Never the radio's audio in a dry run.
            guard let dev = ProcessInfo.processInfo.environment["QSOSTUDIO_SIM_OUT"], dev != audioOut else {
                return "Dry run: set QSOSTUDIO_SIM_OUT to an output that isn't the radio"
            }
            return tx.isOpen && tx.deviceName == dev ? nil : tx.open(device: dev)
        }
        if tx.isOpen && tx.deviceName == audioOut { return nil }
        if tx.deviceName == audioOut {
            log(tx.strayDeviceName.map { "Tx audio had moved off \(audioOut) (to \($0)): opened \(audioOut) again" }
                ?? "Tx audio to \(audioOut) had stopped (an audio device changed): opened it again")
        }
        return tx.open(device: audioOut)
    }

    private var gain: Float { Self.simulate ? 0 : Float(pow(10, -max(0, attenuation) / 20)) * 0.98 }

    private func schedule(_ plan: TxPlan) {
        guard radioConnected else { return }
        if !tx.isOpen, let err = openTxAudio() {
            // The output went away (radio power-cycled, device changed): don't let the automation
            // count calls that never went out.
            notice = err
            log("Can't transmit: \(err). Stopped.")
            stop()
            return
        }
        var text = plan.message
        let fox = plan.call.map { engine.isFox($0) } ?? false
        if fox, plan.kind == .grid, foxNoted != plan.call {
            foxNoted = plan.call
            log("\(plan.call ?? "") is a DXpedition in Fox/Hound mode: calling it above 1000 Hz, as WSJT-X's Hound mode does")
        }
        // Before a CQ or a call (Manual or Automatic), never mid-contact: once a station has
        // answered, it is listening for us where we were. Not while a transmission is on the air:
        // its audio is already at the old frequency.
        let onAir = pending.contains { $0.pttAt <= Date().timeIntervalSince1970 && $0.offAt > Date().timeIntervalSince1970 }
        if plan.kind == .cq || plan.kind == .grid, autoClearFreq || (fox && txFreq < 1000), !onAir,
           let f = clearFrequency(forFox: fox, parity: plan.slot & 1,
                                  avoid: plan.kind == .grid ? engine.target.flatMap { Calls.same($0.call, plan.call ?? "") ? $0.freq : nil } : nil),
           f != txFreq {
            let r = txRange(forFox: fox)
            let why = txFreq > r.upperBound ? "is above \(r.upperBound) Hz (\(txLimitReason))"
                : txFreq < r.lowerBound ? (fox ? "is below 1000 Hz, where a Fox doesn't listen" : "is below \(r.lowerBound) Hz") : "is busy"
            log("Tx frequency \(txFreq) Hz \(why), moved to \(f) Hz" + (plan.call.map { " to call \($0)" } ?? " for the CQ"))
            txFreq = f
        }
        // Hound: the R+report goes out on the frequency the Fox called us on; if that try brings
        // no RR73, 300 Hz off it (kept under 900 Hz), as WSJT-X does.
        var freq = txFreq
        if fox, plan.kind == .rogerReport, let t = engine.target, Calls.same(t.call, plan.call ?? "") {
            freq = t.tries <= 1 ? t.freq : (t.freq > 600 ? t.freq - 300 : t.freq + 300)
        }
        let shift = splitFakeIt && radio.splitReady ? Self.splitShift(freq) : 0
        guard let enc = FTXEncoder.tones(text, mode: mode) else {
            log("Can't send “\(text)” (not a valid FT8/FT4 message)")
            return
        }
        text = enc.normalized
        let m = mode
        let now = Date().timeIntervalSince1970
        var slot = plan.slot
        let lateLimit = Self.lateLimit(m)
        if now > m.start(ofSlot: slot) + FTXMode.txStart + lateLimit {
            // Too late for that period: the next one of the same parity (computed, not stepped:
            // a stale slot number mustn't spin here).
            let behind = Int(((now - (m.start(ofSlot: slot) + FTXMode.txStart + lateLimit)) / m.period).rounded(.up))
            slot += behind + (behind & 1)
            if slot - plan.slot > 4 { log("Transmission for an old period dropped"); return }
        }
        let sr = tx.sampleRate
        var samples = FTXEncoder.audio(tones: enc.tones, mode: m, baseHz: Double(freq - shift), sampleRate: sr)
        // Key up well before the audio, as WSJT-X does (it keys at the start of the period and the
        // signal starts 0.5 s in): relays and the radio's own Tx delay never clip the first tones.
        let lead = max(Self.pttLead, txDelay)
        var playAt = m.start(ofSlot: slot) + FTXMode.txStart
        if now + lead + 0.05 > playAt {                           // late: drop the part already gone
            let skip = Int((now + lead + 0.05 - playAt) * sr)
            samples.removeFirst(min(skip, samples.count))
            playAt = now + lead + 0.05
            if plan.kind != .cq || skip > 0 {
                log(String(format: "Transmission started %.1f s late (the start of the message is cut)", Double(skip) / sr))
            }
        }
        let duration = Double(samples.count) / sr
        let pttAt = max(m.start(ofSlot: slot), playAt - lead)
        // On the air with an earlier period's message (a double-click while transmitting): starting
        // this one's audio would cut that audio while PTT stays keyed, so end it cleanly now.
        // Or on the air with a different split move: the dial can't move under a transmission.
        if pending.contains(where: { ($0.slot != slot || $0.shift != shift) && $0.pttAt <= now && $0.offAt > now }) { cancelPendingTx(current: true) }
        // A new plan replaces any transmission that hasn't started yet (otherwise its PTT would
        // still key the radio, silently, in a period we should be listening in).
        cancelPendingTx()
        txSlots.insert(slot)
        sentInSlot[slot] = (text, freq)
        if sentInSlot.count > 100 { sentInSlot = sentInSlot.filter { $0.key > slot - 50 } }
        if txSlots.count > 100 { txSlots = Set(txSlots.filter { $0 > slot - 50 }) }

        // PTT runs on its own timing queue, so a busy main thread (drawing the map, say) can't make
        // it late; only the display updates go to the main thread.
        let radio = self.radio
        let dial = dialHz, audioHz = freq - shift
        let off = DispatchWorkItem { [weak self] in
            radio.keyLine(false)
            DispatchQueue.main.async {
                guard let self else { return }
                self.transmitting = false
                self.addOwnRow(slot: slot)
                self.noteTxMeters(freq: audioHz)
            }
        }
        let on = DispatchWorkItem { [weak self] in
            // Late by more than a moment (the Mac slept, say): the audio isn't there; don't key.
            guard Date().timeIntervalSince1970 < playAt + 0.5 else {
                off.cancel()                    // nothing was sent: no "sent" line or meter report for it
                DispatchQueue.main.async { self?.tx.stop(); self?.log("Tx skipped: too late to start “\(text)” this period") }
                return
            }
            // The radio is transmitting by itself (its tuner tuning): don't key over it, and don't
            // unkey it either (TX0 could cut the tune short). This period's message isn't sent.
            if radio.busyOnItsOwn {
                off.cancel()
                DispatchQueue.main.async {
                    self?.tx.stop()
                    self?.log("Tx held: the radio is transmitting by itself (antenna tuner). “\(text)” wasn't sent this period")
                }
                return
            }
            radio.keyLine(true, maxSeconds: duration + 1.5, splitShift: shift)
            DispatchQueue.main.async { self?.lastTxAt = Date() }
            Self.logTiming("PTT on", target: pttAt)
            Self.allLog([String(format: "%@ %9.3f Tx %@ %6d %4.1f %4d %@", Self.allStamp(Date(timeIntervalSince1970: m.start(ofSlot: slot))),
                                Double(dial) / 1e6, m.rawValue.padding(toLength: 4, withPad: " ", startingAt: 0), 0, 0.0, freq, text)])
            DispatchQueue.main.async { self?.txText = text; self?.transmitting = true }
        }
        let offAt = playAt + duration + 0.12
        pending.append(PendingTx(slot: slot, pttAt: pttAt, offAt: offAt, shift: shift, on: on, off: off))
        if pending.count > 20 { pending.removeFirst(pending.count - 20) }
        Self.runAt(pttAt, on)
        Self.runAt(offAt, off)
        if !tx.play(samples, at: playAt, gain: gain) {
            on.cancel(); off.cancel()
            txSlots.remove(slot); sentInSlot[slot] = nil
            log("Couldn't play the Tx audio; nothing sent")
            return
        }
        txText = text
        if Self.simulate {
            let late = playAt - (m.start(ofSlot: slot) + FTXMode.txStart)
            log(String(format: "DRY RUN Tx slot %d (%@) “%@” at %d Hz, PTT in %.2f s%@", slot, slot & 1 == 0 ? "even" : "odd",
                       text, freq, pttAt - now, late > 0.01 ? String(format: ", late %.2f s", late) : ""))
        }
    }

    // MARK: ALL.TXT

    /// Every decode and transmission, one line each, in WSJT-X's ALL.TXT format (QSO Studio's own
    /// file, in its support folder): what was heard and sent, to compare with WSJT-X.
    private static let allQueue = DispatchQueue(label: "qsostudio.alltxt", qos: .utility)
    private static let allStampFormat: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX"); f.timeZone = TimeZone(identifier: "UTC"); f.dateFormat = "yyMMdd_HHmmss"
        return f
    }()
    static func allStamp(_ t: Date) -> String { allStampFormat.string(from: t) }

    static func allLog(_ lines: [String]) {
        guard !lines.isEmpty, !simulate || ProcessInfo.processInfo.environment["QSOSTUDIO_SIM_ALL"] != nil else { return }
        allQueue.async {
            let url = ProcessInfo.processInfo.environment["QSOSTUDIO_SIM_ALL"].map { URL(fileURLWithPath: $0) }
                ?? supportDir.appendingPathComponent("ALL.TXT")
            let data = Data((lines.joined(separator: "\n") + "\n").utf8)
            if let h = try? FileHandle(forWritingTo: url) {
                defer { try? h.close() }
                _ = try? h.seekToEnd()
                try? h.write(contentsOf: data)
            } else {
                try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try? data.write(to: url)
            }
        }
    }

    /// How long before the audio the transmitter is keyed.
    static let pttLead = 0.4
    static let pttQueue = DispatchQueue(label: "qsostudio.ptt-timing", qos: .userInteractive)

    private static var timers: [ObjectIdentifier: DispatchSourceTimer] = [:]   // used on pttQueue only

    /// Runs `item` (unless cancelled by then) at UTC time `t` on the timing queue. A strict timer:
    /// within about a millisecond, where asyncAfter may be coalesced 100 ms or more.
    static func runAt(_ t: Double, _ item: DispatchWorkItem) {
        pttQueue.async {
            let timer = DispatchSource.makeTimerSource(flags: .strict, queue: pttQueue)
            let key = ObjectIdentifier(timer)
            timer.schedule(wallDeadline: .now() + max(0, t - Date().timeIntervalSince1970), leeway: .milliseconds(1))
            timer.setEventHandler {
                timers[key]?.cancel()
                timers[key] = nil
                if !item.isCancelled { item.perform() }
            }
            timers[key] = timer
            timer.resume()
        }
    }

    /// Notes in the log when PTT fires noticeably late (the main thread or the system was busy).
    static func logTiming(_ what: String, target: Double) {
        let late = Date().timeIntervalSince1970 - target
        if late > 0.08 { NSLog("QSO Studio: %@ %.0f ms late", what, late * 1000) }
    }

    /// A quiet spot for our transmissions if the current one has signals on it.
    /// With `parity`, only signals sent in the same half of the cycle count: they're the ones our
    /// transmission would land on. Signals in the other half (stations answering a CQ on our own
    /// frequency, say) don't collide with us. `avoid` (the station being called) counts as busy
    /// too: its other callers pile up there in our half.
    func clearFrequency(forFox fox: Bool = false, parity: Int? = nil, avoid: Int? = nil) -> Int? {
        let recent = recentSignals(parity: parity) + (avoid.map { [$0] } ?? [])
        let r = txRange(forFox: fox)
        guard txSpotBusy(recent, range: r) else { return nil }
        return Self.clearSpot(signals: recent, from: txFreq, bandwidth: mode.bandwidth, range: r)
    }

    /// Is the Tx frequency on top of someone heard lately, or outside where Tx may go?
    var txFreqBusy: Bool { txSpotBusy(recentSignals(parity: nil), range: txRange()) }

    private func txSpotBusy(_ signals: [Int], range r: ClosedRange<Int>) -> Bool {
        signals.contains { abs($0 - txFreq) < mode.bandwidth + 10 } || !r.contains(txFreq)
    }

    /// Others' audio frequencies in the last 8 slots on this band and mode (one half of the cycle, if given).
    private func recentSignals(parity: Int?) -> [Int] {
        let m = mode, b = band
        let since = m.slot(at: Date().timeIntervalSince1970) - 8
        return rows.filter { $0.kind != .mine && $0.slot >= since && $0.mode == m && $0.band == b
            && (parity == nil || $0.slot & 1 == parity) }.map(\.freq)
    }

    /// Where an automatic move may put the Tx frequency. With split the audio is always
    /// 1500-2000 Hz, so the whole waterfall is clean: 500 Hz up (most stations' receive passbands
    /// start lower, but the bottom is where Fox stations and weak-signal QRM sit). Without split,
    /// 1000 Hz up (lower audio puts harmonics in the passband) and no higher than Highest Tx audio.
    /// Never above the top of the radio's receive passband (measured from the waterfall's noise
    /// floor): signals it can't hear can't be avoided. A Fox listens only above 1000 Hz.
    func txRange(forFox fox: Bool = false) -> ClosedRange<Int> {
        let split = splitFakeIt && radio.splitReady
        var hi = split ? 2900 : min(2900, txMaxHz)
        if let top = rx.passbandTopHz(band: band) { hi = min(hi, max(1100, top - mode.bandwidth)) }
        let lo = fox || !split ? 1000 : Self.lowestTxHz
        return lo...max(lo + 100, hi)
    }

    private var txLimitReason: String {
        let split = splitFakeIt && radio.splitReady
        if let top = rx.passbandTopHz(band: band), top - mode.bandwidth < (split ? 2900 : txMaxHz) {
            return "the radio's receive passband ends about \(top) Hz, and signals it can't hear can't be avoided"
        }
        return split ? "the top of the band" : "Settings › Highest Tx audio"
    }

    /// WSJT-X's split offset: the dial moves by this so the audio (Tx frequency less it) is
    /// 1500-1999 Hz.
    static func splitShift(_ txHz: Int) -> Int { Int((Double(txHz) / 500).rounded(.down)) * 500 - 1500 }

    /// The nearest gap with room for our signal. A wider gap counts for a little (up to 50 Hz
    /// of extra room), so it doesn't run to the empty edges of the passband, where radios' DATA
    /// filters cut and few listen. 500 Hz and up, as most stations' receive passbands start there.
    static let lowestTxHz = 500

    static func clearSpot(signals: [Int], from: Int, bandwidth bw: Int, range: ClosedRange<Int>) -> Int? {
        var best: (f: Int, score: Double)?
        for f in stride(from: range.lowerBound, through: range.upperBound, by: 10) {
            let nearest = signals.map { abs($0 - f) }.min() ?? 1000
            guard nearest >= bw + 15 else { continue }
            let score = Double(min(nearest - bw, 50)) - Double(abs(f - from)) * 0.1
            if best == nil || score > best!.score { best = (f, score) }
        }
        return best?.f
    }

    // MARK: Tune

    func toggleTune() { tuning ? stopTune() : startTune() }

    private func startTune() {
        guard radioConnected else { return }
        if running { stop() }
        cancelPendingTx()
        guard !radio.transmitting else { notice = "Wait for the current transmission to end (or Halt Tx) before tuning."; return }
        guard !tunerBusy else { notice = "The radio's antenna tuner is tuning: wait for it to finish."; return }
        if let err = openTxAudio() { notice = err; return }
        let sr = tx.sampleRate
        let n = Int(sr * Self.tuneLimit)
        var tone = [Float](repeating: 0, count: n)
        let shift = splitFakeIt && radio.splitReady ? Self.splitShift(txFreq) : 0
        let w = 2 * Double.pi * Double(txFreq - shift) / sr
        for i in 0..<n { tone[i] = Float(sin(w * Double(i))) }
        tuning = true
        tuneStarted = Date()
        radio.pollFaster(for: Self.tuneLimit + 2)                // live SWR and power while tuning
        radio.ptt(true, maxSeconds: Self.tuneLimit + 2, splitShift: shift)
        _ = tx.play(tone, at: Date().timeIntervalSince1970 + max(0.05, txDelay), gain: gain)
        log("Tune: steady tone at \(txFreq) Hz")
    }

    /// The radio's automatic antenna tuner.
    func autoTune() {
        guard radioConnected, !tuning, !tunerBusy, tunerRequestedAt == nil else { return }
        guard !radio.transmitting else { notice = "Wait for the current transmission to end before starting the tuner."; return }
        if running { stop() }
        cancelPendingTx()
        tunerResult = nil
        tunerRequestedAt = Date()
        radio.autoTune()
        log("Antenna tuner started from QSO Studio")
    }

    func stopTune() {
        tx.stop()
        radio.ptt(false)
        tuning = false
        tuneStarted = nil
    }

    /// Worked 4-character grids, on one band or all.
    func workedGrids(band: String?) -> [String] {
        if let band { return workedGridBand.compactMap { k in k.hasSuffix("|\(band)") ? String(k.prefix(4)) : nil } }
        return Array(Set(workedGridBand.map { String($0.prefix(4)) }))
    }

    /// Copies station, radio and audio settings from WSJT-X again.
    func importWSJTX() {
        guard let w = WSJTXSettings.load() else { notice = "Couldn't read WSJT-X's settings."; return }
        myCall = w.call; myGrid = w.grid
        if !w.audioIn.isEmpty { audioIn = w.audioIn }
        if !w.audioOut.isEmpty { audioOut = w.audioOut }
        inRight = w.inRight
        if !w.serialPort.isEmpty { serialPort = w.serialPort }
        baud = w.baud; txFreq = w.txFreq; attenuation = w.outAttenuation; txDelay = w.txDelay; txFirst = w.txFirst
        log("Imported settings from WSJT-X")
    }

    // MARK: Radio

    func connectRadio() {
        disconnectedByHand = false
        radio.connect(port: serialPort, baud: baud)
    }

    func disconnectRadio() {
        disconnectedByHand = true
        haltTx()
        radio.disconnect()
        tx.close()
        log("Radio disconnected")
    }

    // MARK: WSJT-X (listen-only: follow its band and mode)

    private func followWSJTX() {
        let was = wsjtxRunning
        let now = Radio.wsjtxRunning
        if now != was { wsjtxRunning = now }
        if was && !now {                           // WSJT-X let go of the radio
            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in self?.autoConnect() }
        }
        guard !radioConnected, wsjtxRunning else { if wsjtxDialHz != 0 { wsjtxDialHz = 0 }; return }
        let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/WSJT-X/ALL.TXT")
        guard let h = try? FileHandle(forReadingFrom: url) else { return }
        defer { try? h.close() }
        let end = (try? h.seekToEnd()) ?? 0
        try? h.seek(toOffset: end > 2048 ? end - 2048 : 0)
        guard let data = try? h.readToEnd(), let text = String(data: data, encoding: .utf8) else { return }
        guard let last = text.split(whereSeparator: \.isNewline).last else { return }
        let f = last.split(separator: " ", omittingEmptySubsequences: true)
        guard f.count >= 4, let mhz = Double(f[1]) else { return }
        // Only if WSJT-X wrote it in the last few minutes.
        let stamp = String(f[0])
        if let t = Self.allStampFormat.date(from: stamp), Date().timeIntervalSince(t) > 300 { if wsjtxDialHz != 0 { wsjtxDialHz = 0 }; return }
        let hz = UInt64((mhz * 1000).rounded()) * 1000
        if hz != wsjtxDialHz { wsjtxDialHz = hz }
        if let m = FTXMode(rawValue: String(f[3])), m != mode, !running { mode = m }
    }

    // MARK: Log

    /// The logged-QSO sound (also Settings' preview). A new NSSound each time, so two QSOs logged
    /// close together both sound.
    func playLogSound() {
        // Never into the radio: if the Mac's sound output is the Tx audio device, stay silent.
        guard AudioDevices.defaultOutputName().map({ $0 != audioOut }) ?? false else {
            log("Logged-QSO sound not played: the Mac's sound output is the radio (\(audioOut))")
            return
        }
        let url = URL(fileURLWithPath: "/System/Library/Sounds/\(logSound).aiff")
        (NSSound(contentsOf: url, byReference: true) ?? NSSound(named: logSound))?.play()
    }

    private func logQSO(_ rec: QSORecord) {
        // No grid in the QSO itself (they answered with a report): the one they sent earlier, if heard.
        let known = rec.grid.isEmpty ? (gridCache[Calls.clean(rec.call)] ?? gridCache[rec.call] ?? "") : rec.grid
        let q = known == rec.grid ? rec
            : QSORecord(call: rec.call, grid: known, sent: rec.sent, rcvd: rec.rcvd, start: rec.start, end: rec.end,
                        band: rec.band, mode: rec.mode, dialHz: rec.dialHz, txFreq: rec.txFreq)
        qsos.insert(q, at: 0)
        if soundOnLog { playLogSound() }
        if engine.target?.manual == true || engine.isOneShot { manualQSOs += 1 }
        else if engine.target.map({ !$0.answeredCQ }) ?? (engine.settings.mode == .run) { runQSOs += 1 } else { huntQSOs += 1 }
        let utc = DateFormatter()
        utc.timeZone = TimeZone(identifier: "UTC")
        utc.dateFormat = "yyyyMMdd"
        let tm = DateFormatter()
        tm.timeZone = TimeZone(identifier: "UTC")
        tm.dateFormat = "HHmmss"
        let freq = String(format: "%.6f", Double(q.dialHz + UInt64(max(0, q.txFreq))) / 1e6)
        var fields: [(String, String)] = [("call", q.call), ("gridsquare", q.grid)]
        fields += q.mode == .ft4 ? [("mode", "MFSK"), ("submode", "FT4")] : [("mode", "FT8")]
        fields += [("rst_sent", q.sent), ("rst_rcvd", q.rcvd),
                   ("qso_date", utc.string(from: q.start)), ("time_on", tm.string(from: q.start)),
                   ("qso_date_off", utc.string(from: q.end)), ("time_off", tm.string(from: q.end)),
                   ("band", q.band), ("freq", freq), ("station_callsign", myCall.uppercased()),
                   ("my_gridsquare", myGrid.uppercased())]
        if let p = radio.powerW { fields.append(("tx_pwr", "\(p)")) }
        let ok = ADIF.append(fields, to: Self.logURL)
        if writeWSJTXLog && !Self.simulate,
           FileManager.default.fileExists(atPath: ADIF.wsjtxLog.deletingLastPathComponent().path) { ADIF.append(fields, to: ADIF.wsjtxLog) }
        if lotwUpload && !Self.simulate { lotw.add(call: q.call, record: ADIF.record(fields)) }
        let country = CountryFile.shared.entity(forCall: q.call)?.name
        log("Logged \(q.call)" + (country.map { " (\($0))" } ?? "") + " on \(q.band) · sent \(q.sent), rcvd \(q.rcvd)" + (ok ? "" : " · couldn't write the log file!"))
        workedCallBand.insert("\(q.call)|\(q.band)|\(Self.utcDay(q.start))")
        workedCalls.insert(q.call)
        if let c = country { workedEntities.insert(c); workedEntityBand.insert("\(c)|\(q.band)") }
        if q.grid.count >= 4 { workedGridBand.insert("\(q.grid.prefix(4))|\(q.band)") }
        if let i = roster.firstIndex(where: { $0.call == q.call }) {
            roster[i].workedBand = true; roster[i].workedAny = true
            roster[i].newCountry = false; roster[i].newCountryBand = false; roster[i].newGrid = false
            if roster[i].kind == .toMe { roster[i].kind = .other }
        }
        reloadLog()
    }

    /// Grids of every station heard before, from QSO Studio's and WSJT-X's ALL.TXT (a CQ or a reply
    /// carrying a grid), so stations heard now without one can still be placed on the map. Only
    /// fills in calls not heard with a grid this session. Only the last 16 MB of each file is read
    /// (WSJT-X never trims its ALL.TXT): well under a second.
    private func loadGridHistory() {
        let files = [Self.supportDir.appendingPathComponent("ALL.TXT"),
                     FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/WSJT-X/ALL.TXT")]
        DispatchQueue.global(qos: .utility).async { [weak self] in
            var grids: [String: String] = [:]
            for url in files.reversed() {                      // WSJT-X's (older) first: QSO Studio's wins
                guard let fh = try? FileHandle(forReadingFrom: url) else { continue }
                defer { try? fh.close() }
                let size = (try? fh.seekToEnd()) ?? 0
                let keep: UInt64 = 16 << 20
                try? fh.seek(toOffset: size > keep ? size - keep : 0)
                guard var data = try? fh.readToEnd() else { continue }
                if size > keep, let nl = data.firstIndex(of: 0x0A) { data = data[(nl + 1)...] }   // drop the cut-off first line
                let text = String(decoding: data, as: UTF8.self)
                for line in text.split(separator: "\n") {
                    var t = line.split(separator: " ")
                    if let last = t.last, last.count == 2, last.first == "a", last.last?.isNumber == true { t.removeLast() }  // AP mark
                    guard t.count >= 3, let g = t.last, g.count == 4, Geo.isGrid(String(g)) else { continue }
                    let call = String(t[t.count - 2])
                    guard !call.hasPrefix("<"), Calls.isCallsign(call) else { continue }
                    grids[Calls.clean(call)] = String(g)
                }
            }
            DispatchQueue.main.async {
                guard let self else { return }
                for (k, v) in grids where self.gridCache[k] == nil { self.gridCache[k] = v }
            }
        }
    }

    /// Bumped per reload: loads run concurrently, and an older one finishing last would put back
    /// worked-before sets without the QSO just logged (and the sequencer could work them again).
    private var logGeneration = 0

    func reloadLog() {
        let urls = [Self.logURL, ADIF.wsjtxLog]
        logGeneration += 1
        let gen = logGeneration
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let st = LogStats.load(urls: urls)
            var cb = Set<String>(), calls = Set<String>(), ents = Set<String>(), eb = Set<String>(), gb = Set<String>()
            var grids: [String: String] = [:]
            for e in st.entries {
                cb.insert("\(e.call)|\(e.band)|\(Station.utcDay(e.date))"); calls.insert(e.call)
                if let n = e.entity?.name { ents.insert(n); eb.insert("\(n)|\(e.band)") }
                if e.grid.count >= 4 { gb.insert("\(e.grid.prefix(4))|\(e.band)"); grids[e.call] = grids[e.call] ?? String(e.grid.prefix(4)) }
            }
            DispatchQueue.main.async {
                guard let self, gen == self.logGeneration else { return }
                self.stats = st
                self.workedCallBand = cb; self.workedCalls = calls; self.workedEntities = ents
                self.workedEntityBand = eb; self.workedGridBand = gb
                for (k, v) in grids where self.gridCache[k] == nil { self.gridCache[k] = v }
            }
        }
    }

    private func loadLoTW() {
        let own = Self.supportDir.appendingPathComponent("lotw-user-activity.csv")
        let age = (try? own.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate).map { Date().timeIntervalSince($0) }
        if age == nil || age! > 7 * 86_400, !Self.simulate, let src = URL(string: "https://lotw.arrl.org/lotw-user-activity.csv") {
            URLSession.shared.downloadTask(with: src) { [weak self] tmp, resp, _ in
                guard let tmp, (resp as? HTTPURLResponse)?.statusCode == 200 else { return }
                try? FileManager.default.removeItem(at: own)
                guard (try? FileManager.default.moveItem(at: tmp, to: own)) != nil else { return }
                DispatchQueue.main.async { self?.loadLoTWFile() }
            }.resume()
        }
        loadLoTWFile()
    }

    private func loadLoTWFile() {
        let own = Self.supportDir.appendingPathComponent("lotw-user-activity.csv")
        let wsjtx = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/WSJT-X/lotw-user-activity.csv")
        let url = FileManager.default.fileExists(atPath: own.path) ? own : wsjtx
        DispatchQueue.global(qos: .utility).async { [weak self] in
            guard let text = try? String(contentsOf: url, encoding: .utf8) else { return }
            let cutoff: String = {
                let f = DateFormatter(); f.dateFormat = "yyyy-MM-dd"; f.timeZone = TimeZone(identifier: "UTC")
                return f.string(from: Date().addingTimeInterval(-365 * 86_400))
            }()
            var set = Set<String>()
            for line in text.split(whereSeparator: \.isNewline) {
                let f = line.split(separator: ",")
                if f.count >= 2, String(f[1]) >= cutoff { set.insert(String(f[0]).uppercased()) }
            }
            DispatchQueue.main.async { self?.lotwUsers = set }
        }
    }

    var scopedEntries: [LogEntry] { logEntries(scope: logScope, search: logSearch) }

    func logEntries(scope: LogScope, search: String) -> [LogEntry] {
        let all: [LogEntry]
        switch scope {
        case .all: all = stats.entries
        // Entries are newest first: read only as far back as the scope goes (the log page redraws
        // often, and a whole log can be many thousands).
        case .today:
            let d0 = Calendar.utc.startOfDay(for: Date())
            all = Array(stats.entries.prefix { $0.date >= d0 })
        case .session:
            let calls = Set(qsos.map { "\($0.call)|\(Int($0.start.timeIntervalSince1970 / 60))" })
            let since = sessionStart.addingTimeInterval(-180)
            all = calls.isEmpty ? [] : stats.entries.prefix { $0.date >= since }.filter { e in
                (-2...2).contains { calls.contains("\(e.call)|\(Int(e.date.timeIntervalSince1970 / 60) + $0)") }
            }
        }
        let q = search.trimmingCharacters(in: .whitespaces).uppercased()
        guard !q.isEmpty else { return all }
        return all.filter { $0.call.contains(q) || $0.grid.contains(q) || ($0.entity?.name.uppercased().contains(q) ?? false) || $0.band.uppercased() == q }
    }

    // MARK: Web page

    private func updateWeb() {
        if webEnabled, web == nil {
            web = WebServer(port: Self.webPort,
                            api: { [weak self] name, q in self?.webAPI(name, q) },
                            perform: { [weak self] a, v in self?.webPerform(a, v) ?? .init(ok: false, message: "Not ready") })
            web?.start()
            webURLs = WebServer.addresses().map { "http://\($0):\(Self.webPort)/" }
            UserDefaults.standard.removeObject(forKey: "webKey")     // the old control key, no longer used
        } else if !webEnabled {
            web?.stop(); web = nil; webURLs = []
        }
    }

    /// 8075; a dry run can use another (QSOSTUDIO_WEB_PORT) so it runs beside the real app.
    static var webPort: UInt16 {
        ProcessInfo.processInfo.environment["QSOSTUDIO_WEB_PORT"].flatMap(UInt16.init) ?? 8075
    }
}

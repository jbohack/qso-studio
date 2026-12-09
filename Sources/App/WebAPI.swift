import CoreLocation
import Foundation

// MARK: - The web page's data and controls
//
// The phone / tablet page (Resources/web) asks for these as JSON: /api/state every second (what
// the Dashboard shows), the rest when it opens a page or when `versions` says something changed.
// Everything shown is what the Mac app shows, worked out the same way; private mode is honoured.

extension Station {
    /// Formatters are slow to make, and these run on the main thread every second. Local times
    /// follow the Mac's time zone if it changes while QSO Studio runs (autoupdatingCurrent).
    private static let webHHMM: DateFormatter = { let f = DateFormatter(); f.timeZone = .autoupdatingCurrent; f.dateFormat = "HH:mm"; return f }()
    private static let webHHMMSS: DateFormatter = { let f = DateFormatter(); f.timeZone = .autoupdatingCurrent; f.dateFormat = "HH:mm:ss"; return f }()
    private static let webUTCDateTime: DateFormatter = {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC"); f.dateFormat = "yyyy-MM-dd HH:mm"; return f
    }()
    private static let webUTCDay: DateFormatter = {
        let f = DateFormatter(); f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC"); f.dateFormat = "yyyy-MM-dd"; return f
    }()
    private static let webShortTime: DateFormatter = {
        let f = DateFormatter(); f.timeZone = .autoupdatingCurrent; f.dateStyle = .none; f.timeStyle = .short; return f
    }()
    private static let webISO = ISO8601DateFormatter()

    func webAPI(_ name: String, _ q: [String: String]) -> Data? {
        let obj: Any
        switch name {
        case "state": obj = webState()
        case "decodes": obj = webDecodes()
        case "roster": obj = webRoster()
        case "map": obj = webMap(allBands: q["all"] == "1")
        case "waterfall": obj = rx.webWaterfall(since: Int(q["since"] ?? "") ?? 0)
        case "log": obj = webLog(scope: q["scope"] ?? "today", search: q["q"] ?? "")
        case "stats": obj = webStats()
        case "propagation": obj = webPropagation()
        case "psk": obj = MainActor.assumeIsolated { pskJSON(window: Double(q["window"] ?? "") ?? 3600, allBands: q["all"] == "1") }
        case "settings": obj = webSettings()
        case "events": obj = webEvents()
        default: return nil
        }
        // A NaN or infinity makes JSONSerialization raise an Objective-C exception, which would
        // take the whole app down: those become null.
        let clean = Self.finite(obj)
        guard JSONSerialization.isValidJSONObject(clean) else { return nil }
        return try? JSONSerialization.data(withJSONObject: clean)
    }

    private static func finite(_ v: Any) -> Any {
        switch v {
        case let d as Double: return d.isFinite ? d : NSNull()
        case let f as Float: return f.isFinite ? Double(f) : NSNull()
        case let a as [Any]: return a.map(finite)
        case let m as [String: Any]: return m.mapValues(finite)
        default: return v
        }
    }

    // MARK: State (the Dashboard, every second)

    private func webState() -> [String: Any] {
        let now = Date().timeIntervalSince1970
        let pskVersion: Double = MainActor.assumeIsolated { psk.lastFetch?.timeIntervalSince1970 ?? 0 }
        let m = mode
        let slot = m.slot(at: now)
        let t = engine.target
        let contactCall = t?.call ?? qsos.first?.call ?? ""
        let hhmm = Self.webHHMM

        var radioState = "disconnected", radioText = ""
        switch radio.state {
        case .connected(let rig): radioState = "connected"; radioText = rig
        case .failed(let why): radioState = "failed"; radioText = why
        case .disconnected: radioText = wsjtxRunning ? "WSJT-X is running and owns the radio" : "Not connected"
        }

        var audio: [String: Any] = ["ok": false, "title": "", "detail": "", "name": "", "level": Double(rx.levelDB)]
        switch rx.state {
        case .running(let name): audio["ok"] = true; audio["name"] = name
        case .off: audio["title"] = "Audio is off"; audio["detail"] = "Pick the radio's audio input in Settings › Audio (on the Mac)."
        case .asking: audio["title"] = "Waiting for microphone permission…"; audio["detail"] = "macOS asks once, on the Mac."
        case .denied: audio["title"] = "Microphone access is off"
            audio["detail"] = "Allow QSO Studio in System Settings › Privacy & Security › Microphone, on the Mac."
        case .noDevice(let n): audio["title"] = "Audio input not found"; audio["detail"] = n.isEmpty ? "Pick an input in Settings › Audio." : "“\(n)” isn't connected."
        case .failed(let why): audio["title"] = why; audio["detail"] = "Pick another input in Settings › Audio."
        }

        let headline: String = {
            if tunerStarted != nil { return radio.tunerTuning ? "Antenna tuner tuning…" : "Radio transmitting by itself" }
            if running { return redact(phase) }
            if !radioConnected { return sourceLine }
            return manualControl ? "Manual · pick a station to call" : "Ready"
        }()
        var sub = [m.rawValue, band, String(format: "%.3f MHz", Double(dialHz) / 1e6)]
        if let p = radio.powerW, radioConnected { sub.append("\(p) W") }
        let meters: String = {
            guard radio.transmitting || tunerBusy else { return lastTxReport }
            var bits: [String] = []
            if let po = radio.poMeter { bits.append("PO \(po)%") }
            if let alc = radio.alcMeter { bits.append("ALC \(alc)%") }
            if let s = radio.swr { bits.append(String(format: "SWR %.1f", s)) }
            return bits.joined(separator: " · ")
        }()
        var split = ["\(runQSOs) run", "\(huntQSOs) hunt"]
        if manualQSOs > 0 { split.append("\(manualQSOs) manual") }

        var contact: [String: Any] = ["title": t != nil ? "Working" : (contactCall.isEmpty ? "Contact" : "Last contact"),
                                      "call": contactCall, "working": t != nil]
        if !contactCall.isEmpty {
            contact["country"] = CountryFile.shared.entity(forCall: contactCall)?.name ?? ""
            contact["region"] = region(of: contactCall, urgent: true) ?? ""
        }
        if let t {
            contact["step"] = stepText(t.step)
            contact["path"] = targetPathLine ?? ""
            contact["sent"] = t.sent; contact["rcvd"] = t.rcvd
            contact["manual"] = t.manual; contact["tries"] = t.tries; contact["freq"] = t.freq
        }
        // The last 12 lines between you and them (the call is checked before a message is split).
        let lines = contactCall.isEmpty ? [] : self.exchange(with: contactCall)
        let exchange: [[String: Any]] = lines.map { r in
            ["sent": r.kind == .mine, "utc": r.utc, "message": redact(r.message), "snr": r.snr.map { $0 as Any } ?? NSNull()]
        }

        let tuneLeft = max(0, Int(Self.tuneLimit - Date().timeIntervalSince(tuneStarted ?? Date())))
        return [
            "now": now, "privacy": privacyMode,
            "station": ["call": shownCall, "grid": shownGrid],
            "versions": ["rows": rows.last?.id.uuidString ?? "",
                         "log": "\(stats.total)|\(qsos.count)|\(stats.entries.first?.date.timeIntervalSince1970 ?? 0)",
                         "events": events.first?.id.uuidString ?? "", "settings": settingsVersion, "psk": pskVersion],
            "radio": ["state": radioState, "text": radioText],
            "connected": radioConnected,
            "followingWSJTX": wsjtxDialHz > 0 && !radioConnected,
            "running": running, "manual": manualControl, "opMode": opMode.rawValue,
            "opModes": OpMode.allCases.map { ["id": $0.rawValue, "label": $0.label, "detail": $0.detail] },
            "canStart": canStart,
            "startWhy": canStart ? "" : (radioConnected ? "Set your callsign and grid in Settings" : "Connect the radio to transmit"),
            "headline": headline, "subline": sub.joined(separator: " · "),
            "txText": redact(txText), "transmitting": transmitting, "tuning": tuning, "tuneLeft": tuneLeft,
            "tuner": ["busy": tunerBusy, "atu": radio.tunerTuning, "starting": tunerRequestedAt != nil && !tunerBusy,
                      "seconds": tunerStarted.map { max(0, Int(Date().timeIntervalSince($0))) } ?? 0,
                      "swr": (tunerBusy || tuning) ? (radio.swr ?? -1) : -1,
                      "po": (tunerBusy || tuning) ? (radio.poMeter ?? -1) : -1,
                      "result": recentTunerResult.map(Self.tunerText) ?? "",
                      "resultSWR": recentTunerResult?.swr ?? -1,
                      "resultWarn": (recentTunerResult?.swr ?? 0) > 2],
            "mode": ["name": m.rawValue, "period": m.period, "txStart": FTXMode.txStart, "txDuration": m.txDuration,
                     "decodeAt": m.decodeAt, "bandwidth": m.bandwidth],
            "modes": FTXMode.allCases.map(\.rawValue),
            "slot": slot, "txSlots": (-1...2).map { isTxSlot(slot + $0) },
            "band": band, "bands": Bands.all.map(\.name), "bandKnown": Bands.band(dialHz) != nil,
            "txFreq": txFreq, "rxFreq": rxFreq,
            "meters": meters,
            "clockDT": clockDT.map { ["dt": $0.dt, "count": $0.count] as Any } ?? NSNull(),
            "counts": ["today": stats.today, "session": qsos.count, "lastHour": lastHourQSOs,
                       "split": split.joined(separator: " · "), "total": stats.total, "countries": stats.entities],
            "notice": notice ?? "",
            "audio": audio,
            "qsoCall": qsoCall,
            "contact": contact,
            "exchange": exchange,
            "events": events.prefix(20).map { ["t": hhmm.string(from: $0.time), "text": redact($0.text)] },
            "callers": callingMe.map(webRow),
            "cqs": newCQs.map(webRow),
        ]
    }

    /// A line in Calling You / CQs Now.
    private func webRow(_ r: DecodeRow) -> [String: Any] {
        ["id": r.id.uuidString, "call": r.call, "snr": r.snr.map { $0 as Any } ?? NSNull(), "country": r.country,
         "region": region(of: r.call) ?? "", "workedBand": r.workedBand,
         "badge": r.newCountry ? "NEW" : r.newCountryBand ? "BAND" : r.newGrid ? "GRID" : "",
         "directed": CQInfo.parse(r.message)?.directed ?? "", "message": redact(r.message),
         "working": Calls.same(r.call, qsoCall), "heard": DecodeRow.clock(r.utc), "dt": r.dt.map { $0 as Any } ?? NSNull()]
    }

    private static func kindName(_ k: DecodeRow.Kind) -> String {
        switch k { case .toMe: "toMe"; case .cq: "cq"; case .mine: "mine"; case .other: "other" }
    }

    // MARK: Band Activity

    private func webDecodes() -> [String: Any] {
        let rx = rxFreq, q = qsoCall
        return ["rxFreq": rx, "rows": rows.suffix(400).map { r -> [String: Any] in
            ["id": r.id.uuidString, "slot": r.slot, "utc": r.utc, "band": r.band, "mode": r.mode.rawValue,
             "snr": r.snr.map { $0 as Any } ?? NSNull(), "dt": r.dt.map { $0 as Any } ?? NSNull(), "freq": r.freq,
             "message": redact(r.message), "kind": Self.kindName(r.kind), "call": r.kind == .mine ? "" : r.call, "country": r.country,
             "newCountry": r.newCountry, "newCountryBand": r.newCountryBand, "workedBand": r.workedBand,
             "rx": abs(r.freq - rx) <= 10 || r.kind == .toMe || r.kind == .mine || Calls.same(r.call, q),
             "canCall": r.decode != nil]
        }]
    }

    // MARK: Call Roster

    private func webRoster() -> [String: Any] {
        ["minutes": rosterMinutes, "band": band, "mode": mode.rawValue,
         "entries": roster.map { e -> [String: Any] in
            ["call": e.call, "kind": Self.kindName(e.kind), "tag": e.tag ?? "", "newCountry": e.newCountry,
             "newCountryBand": e.newCountryBand, "newGrid": e.newGrid, "country": e.country, "region": region(of: e.call) ?? "",
             "grid": e.grid, "dist": e.km.map(LogPage.distance) ?? "",
             "heading": e.bearing.map { "\(Int($0.rounded()))° \(Geo.compass($0))" } ?? "",
             "snr": e.snr, "freq": e.freq, "lotw": e.lotw, "message": redact(e.message), "workedBand": e.workedBand]
         }]
    }

    // MARK: Map

    private func webMap(allBands: Bool) -> [String: Any] {
        func ll(_ c: CLLocationCoordinate2D) -> [Double] { [c.latitude, c.longitude] }
        let target = qsoCall
        let heard = roster.filter { !$0.grid.isEmpty }
        let heardCalls = Set(heard.map(\.call))
        var out: [String: Any] = ["band": band, "grids": workedGrids(band: allBands ? nil : band)]
        if let h = homeCoordinate { out["home"] = ["call": shownCall, "at": ll(h)] }
        if let t = engine.target, let p = targetCoordinate { out["target"] = ["call": t.call, "at": ll(p)] }
        out["heard"] = heard.compactMap { s -> [String: Any]? in
            guard let p = Geo.place(call: s.call, grid: s.grid) else { return nil }
            let isTarget = Calls.same(s.call, target)
            let info = "\(s.call)\(s.country.isEmpty ? "" : " · \(s.country)") · \(s.snr) dB"
                + (s.km.map { " · \(LogPage.distance($0))" } ?? "") + (s.tag.map { " · \($0)" } ?? "")
                + (s.workedBand ? " · worked today" : "")
            return ["call": s.call, "at": ll(p), "kind": Self.kindName(s.kind), "workedBand": s.workedBand,
                    "ringed": s.tag != nil, "isTarget": isTarget,
                    "labelled": isTarget || s.kind == .toMe || s.newCountry || s.newCountryBand,
                    "info": info, "message": redact(s.message)]
        }
        out["others"] = otherQSOs.map { q -> [String: Any] in
            ["a": q.a, "b": q.b, "aAt": ll(q.aAt), "bAt": ll(q.bAt), "bExact": q.bExact,
             "bHeard": heardCalls.contains(q.b), "message": redact(q.message)]
        }
        out["pins"] = todaysContacts.filter { !heardCalls.contains($0.call) && !Calls.same($0.call, target) }.map { p -> [String: Any] in
            var bits = ["\(p.call) · worked \(OverviewMap.hhmm.string(from: p.time)) UTC on \(p.band)"]
            if !p.country.isEmpty { bits.append(p.country) }
            if let km = p.km { bits.append(LogPage.distance(km) + (p.bearing.map { " \(Geo.compass($0))" } ?? "")) }
            bits.append("sent \(p.sent), rcvd \(p.rcvd)")
            return ["call": p.call, "at": ll(p.coordinate), "info": bits.joined(separator: " · ")]
        }
        return out
    }

    // MARK: Log

    private func webLog(scope: String, search: String) -> [String: Any] {
        let s = LogScope(rawValue: scope) ?? .today
        let list = logEntries(scope: s, search: search)
        let f = Self.webUTCDateTime
        return ["scope": s.rawValue, "count": list.count,
                "entries": list.prefix(2000).map { e -> [String: Any] in
                    ["time": f.string(from: e.date), "call": e.call, "country": e.entity?.name ?? "", "grid": e.grid,
                     "band": e.band, "mode": e.mode, "sent": e.sent, "rcvd": e.rcvd, "dist": e.km.map(LogPage.distance) ?? ""]
                }]
    }

    // MARK: Statistics

    private func webStats() -> [String: Any] {
        let st = stats
        let day = Self.webUTCDay
        func counts(_ c: [Count]) -> [[String: Any]] { c.map { ["label": $0.label, "count": $0.count] } }
        let up = Int(Date().timeIntervalSince(sessionStart) / 60)
        let tiles: [[String: String]] = [
            ["title": "Total QSOs", "value": "\(st.total)", "detail": "in your logs"],
            ["title": "Today", "value": "\(st.today)", "detail": "UTC"],
            ["title": "Last 7 days", "value": "\(st.last7)", "detail": "QSOs"],
            ["title": "Countries", "value": "\(st.entities)", "detail": "DXCC entities"],
            ["title": "Continents", "value": "\(st.continents.count) of 6", "detail": st.continents.map(\.label).prefix(3).joined(separator: ", ")],
            ["title": "Grids", "value": "\(st.grids)", "detail": "4-character squares"],
            ["title": "Best DX", "value": st.best?.km.map(LogPage.distance) ?? "—",
             "detail": st.best.map { "\($0.call) · \($0.entity?.name ?? $0.grid)" } ?? ""],
        ]
        let started = Self.webShortTime
        let session: [[String]] = [
            ["Started", started.string(from: sessionStart)],
            ["Running for", up >= 60 ? "\(up / 60) hr \(up % 60) min" : "\(up) min"],
            ["QSOs logged", "\(qsos.count)  (\(runQSOs) calling CQ, \(huntQSOs) hunting, \(manualQSOs) by hand)"],
            ["Last hour", "\(lastHourQSOs) QSOs"],
            ["Stations answered", answersSent == 0 ? "—"
                : "\(answersSent), \(Int((Double(huntQSOs) / Double(answersSent) * 100).rounded()))% logged"],
        ]
        return ["total": st.total, "tiles": tiles,
                "perDay": st.perDay.map { ["day": day.string(from: $0.day), "count": $0.count] },
                "byBand": counts(st.byBand), "continents": counts(st.continents), "byHour": counts(st.byHour),
                "topCountries": counts(st.topCountries), "session": session]
    }

    // MARK: Propagation

    /// Called on the main thread (as every web request is answered).
    private func webPropagation() -> [String: Any] {
        MainActor.assumeIsolated { propagationJSON() }
    }

    /// The PSK Reporter page: who hears you.
    @MainActor private func pskJSON(window: TimeInterval, allBands: Bool) -> [String: Any] {
        psk.viewed()
        let w = Self.pskWindows.contains { $0.0 == window } ? window : 3600
        let s = pskSummary(window: w, allBands: allBands)
        let home = homeCoordinate
        func rnd(_ x: Double) -> Double { (x * 1000).rounded() / 1000 }
        let tiles: [[String: String]] = [
            ["title": "Receivers", "value": "\(s.latest.count)", "detail": "stations that decoded you"],
            ["title": "Countries", "value": "\(s.countries)", "detail": s.byContinent.prefix(3).map(\.label).joined(separator: ", ")],
            ["title": "Farthest", "value": s.farthest?.km.map(LogPage.distance) ?? "—",
             "detail": s.farthest.map { "\($0.receiver) · \($0.country)" } ?? ""],
            ["title": "Median SNR", "value": s.medianSNR.map { "\($0) dB" } ?? "—", "detail": s.bestSNR.map { "best \($0) dB" } ?? ""],
            ["title": "Last report", "value": s.latest.first.map { Self.ago($0.time) } ?? "—", "detail": s.latest.first?.receiver ?? ""],
        ]
        return [
            "status": Self.statusName(s.status), "headline": s.headline, "detail": s.detail,
            "updated": psk.lastFetch.map { Self.webShortTime.string(from: $0) } ?? "",
            "loading": psk.loading, "error": psk.lastFetch != nil ? (psk.error ?? "") : "",
            "band": band, "window": w, "allBands": allBands,
            "windows": Self.pskWindows.map { ["s": $0.0, "label": $0.1] },
            "tiles": tiles,
            "byBand": s.byBand.map { ["label": $0.label, "count": $0.count] },
            "byContinent": s.byContinent.map { ["label": $0.label, "count": $0.count] },
            "compareText": s.compareText,
            "pairs": s.pairs.sorted { abs($0.theyHearMe - $0.iHearThem) > abs($1.theyHearMe - $1.iHearThem) }.prefix(12)
                .map { ["call": $0.call, "them": $0.theyHearMe, "me": $0.iHearThem] },
            "home": home.map { ["at": [rnd($0.latitude), rnd($0.longitude)], "call": shownCall] as [String: Any] } ?? NSNull(),
            "total": s.latest.count,
            "receivers": s.latest.prefix(800).map { x -> [String: Any] in
                ["call": x.receiver, "country": x.country, "region": x.region, "grid": x.grid, "band": x.band, "mode": x.mode,
                 "snr": x.snr.map { $0 as Any } ?? NSNull(), "ago": Self.ago(x.time), "t": x.time.timeIntervalSince1970,
                 "km": x.km.map { $0 as Any } ?? NSNull(),
                 "dist": x.km.map { LogPage.distance($0) + (x.bearing.map { " " + Geo.compass($0) } ?? "") } ?? "",
                 "at": x.coordinate.map { [rnd($0.latitude), rnd($0.longitude)] as Any } ?? NSNull()]
            },
        ]
    }

    static func statusName(_ s: Status) -> String {
        switch s { case .good: "good"; case .warning: "warning"; case .serious: "serious"; case .critical: "critical" }
    }

    @MainActor private func propagationJSON() -> [String: Any] {
        space.start()
        let cur = space.current
        let (status, headline, detail) = PropagationPage.assess(cur)
        func name(_ s: Status) -> String {
            switch s { case .good: "good"; case .warning: "warning"; case .serious: "serious"; case .critical: "critical" }
        }
        let isDay = homeCoordinate.map { SunMath.isDay(at: $0) }
        let mine = PropagationPage.group(for: band)
        var qth: [String] = []
        if let isDay { qth.append(isDay ? "Daytime at your station" : "Night at your station") }
        if let g = mine, let cond = cur.bands[g] {
            qth.append("\(band) is \(((isDay ?? true) ? cond.day : cond.night).lowercased()) right now")
        }
        let iso = Self.webISO
        let tiles: [[String: String]] = [
            ["title": "Solar flux", "value": cur.sfi.map(String.init) ?? "—", "detail": "SFI, 10.7 cm"],
            ["title": "Sunspots", "value": cur.sunspots.map(String.init) ?? "—", "detail": "sunspot number"],
            ["title": "K index", "value": cur.k.map(String.init) ?? "—", "detail": cur.k.map { Status.kpWord(Double($0)) } ?? ""],
            ["title": "A index", "value": cur.a.map(String.init) ?? "—", "detail": "daily, geomagnetic"],
            ["title": "X-ray", "value": cur.xray.isEmpty ? "—" : cur.xray, "detail": "flare class"],
            ["title": "Solar wind", "value": cur.solarWind.map { String(format: "%.0f", $0) } ?? "—", "detail": "km/s"],
            ["title": "Bz", "value": cur.bz.map { String(format: "%+.1f", $0) } ?? "—",
             "detail": (cur.bz ?? 0) < -5 ? "nT, southward: storms likelier" : "nT"],
            ["title": "Geomagnetic field", "value": cur.geomag.isEmpty ? "—" : cur.geomag, "detail": ""],
            ["title": "Noise", "value": cur.noise.isEmpty ? "—" : cur.noise, "detail": "expected S-meter noise"],
            ["title": "Aurora", "value": cur.aurora.map(String.init) ?? "—", "detail": "activity, 0–10"],
        ]
        return [
            "status": name(status), "headline": headline, "detail": detail, "qth": qth.joined(separator: " · "),
            "updated": cur.updated, "loading": space.loading, "error": space.error ?? "",
            "tiles": tiles,
            "isDay": isDay.map { $0 as Any } ?? NSNull(),
            "bands": SpaceWeather.bandGroups.map { g in
                ["group": g, "day": cur.bands[g]?.day ?? "", "night": cur.bands[g]?.night ?? "", "mine": g == mine]
            },
            "kp": space.kp.map { ["t": iso.string(from: $0.id), "kp": $0.kp] },
            "flux": space.flux.map { ["t": iso.string(from: $0.id), "flux": $0.flux, "mean": $0.mean.map { $0 as Any } ?? NSNull()] },
            "xray": space.xray.map { ["t": iso.string(from: $0.id), "flux": $0.flux] },
        ]
    }

    // MARK: Activity

    private func webEvents() -> [String: Any] {
        let f = Self.webHHMMSS
        return ["events": events.map { ["t": f.string(from: $0.time), "text": redact($0.text)] }]
    }

    // MARK: Settings

    private func webSettings() -> [String: Any] {
        var radioText = "Not connected"
        switch radio.state {
        case .connected(let rig): radioText = "\(rig) connected · \(String(format: "%.3f MHz", Double(radio.dialHz) / 1e6))"
        case .failed(let why): radioText = why
        case .disconnected: radioText = wsjtxRunning ? "WSJT-X is running and owns the radio. Quit it and QSO Studio connects." : "Not connected"
        }
        return [
            "station": ["call": shownCall, "grid": shownGrid],
            "radio": ["connected": radioConnected, "text": radioText, "port": serialPort, "baud": baud,
                      "canConnect": !serialPort.isEmpty && !wsjtxRunning, "connectAtLaunch": connectAtLaunch],
            "audio": ["in": audioIn, "right": inRight, "out": audioOut, "attenuation": attenuation, "txDelay": txDelay],
            "operating": ["txFirst": txFirst, "cqWord": cqWord, "maxCalls": maxCalls, "maxCallsFT4": maxCallsFT4,
                          "skipWorked": skipWorked, "autoClearFreq": autoClearFreq, "splitFakeIt": splitFakeIt, "txMaxHz": txMaxHz, "watchdogMinutes": watchdogMinutes, "rosterMinutes": rosterMinutes,
                          "depth": depth,
                          "decoder": decoderInUse.isEmpty ? (JT9Decoder.executable != nil ? "WSJT-X (jt9)" : "QSO Studio") : decoderInUse],
            "log": ["writeWSJTXLog": writeWSJTXLog, "soundOnLog": soundOnLog, "logSound": logSound, "sounds": Self.systemSounds],
            "lotw": ["upload": lotwUpload, "location": lotwLocation, "status": lotw.status, "queued": lotw.queue.count],
            "alerts": ["alertNewCountry": alertNewCountry, "privacyMode": privacyMode],
        ]
    }

    // MARK: Controls

    func webPerform(_ action: String, _ value: String?) -> WebServer.ActionResult {
        func fail(_ m: String) -> WebServer.ActionResult { .init(ok: false, message: m) }
        let notConnected = "The radio isn't connected"
        let cantStart = !radioConnected ? notConnected : tuning ? "Tuning: stop it first"
            : tunerBusy ? "The antenna tuner is tuning" : "Set your call and grid first"
        switch action {
        case "start":
            // The phone's picture can be a second old: don't restart what's running, or start
            // the automation after the Mac switched to Manual.
            if running { return .init(ok: true, message: "") }
            guard !manualControl else { return fail("Switched to Manual on the Mac: pick a station, or Call CQ") }
            guard canStart else { return fail(cantStart) }
            start()
        case "callCQ":
            if running { return .init(ok: true, message: "") }
            guard manualControl else { return fail("Switched to Automatic on the Mac: press Start") }
            guard canStart else { return fail(cantStart) }
            callCQOnce()
        case "stop": stop()
        case "halt": haltTx()
        case "skip":
            // For the station the phone showed: if it's moved on since, don't skip the new one.
            guard let t = engine.target else { return .init(ok: true, message: "") }
            if let v = value, !v.isEmpty, !Calls.same(v, t.call) { return fail("Already moved on from \(v)") }
            skip()
        case "manual": manualControl = value == "1"
        case "strategy":
            guard let v = value, let m = OpMode(rawValue: v) else { return fail("Unknown strategy") }
            opMode = m
        case "mode" where wsjtxDialHz > 0 && !radioConnected, "band" where wsjtxDialHz > 0 && !radioConnected:
            return fail("Following WSJT-X: change it there")
        case "mode":
            guard let v = value, let m = FTXMode(rawValue: v) else { return fail("Unknown mode") }
            setMode(m)
        case "band":
            guard let v = value, Bands.dial(v, mode: mode) != nil else { return fail("Unknown band") }
            setBand(v)
        case "txFreq", "rxFreq":
            guard let f = value.flatMap(Int.init), (200...2900).contains(f) else { return fail("Out of range (200–2900 Hz)") }
            if action == "txFreq" { txFreq = f } else { rxFreq = f }
        case "clearSpot":
            guard let f = clearFrequency() else {
                return txFreqBusy ? fail("No clear spot found") : .init(ok: true, message: "Tx is already on a clear spot")
            }
            txFreq = f
        case "call":
            // A decode, by its id (Band Activity, CQs Now, Calling You).
            guard canStart else { return fail(cantStart) }
            guard let id = value, let r = rows.last(where: { $0.id.uuidString == id }), let d = r.decode else {
                return fail("That decode is gone: pick a newer one")
            }
            call(d)
        case "callStation":
            // A station in the roster or on the map, by call: its latest message.
            guard canStart else { return fail(cantStart) }
            guard let c = value, let e = roster.first(where: { $0.call == c }) else { return fail("Not heard recently") }
            call(e.decode)
        case "tune":
            // "1" start, "0" stop: a stale or double tap on Stop must never start a tune.
            guard radioConnected else { return fail(notConnected) }
            let want = value == "1"
            if want != tuning { toggleTune() }
        case "autotune":
            guard radioConnected else { return fail(notConnected) }
            autoTune()
        case "dismissNotice": clearNotice()
        case "connect":
            guard !radioConnected else { return .init(ok: true, message: "") }
            connectRadio()
        case "disconnect":
            if running || tuning || radio.transmitting { return fail("Stop operating first") }
            disconnectRadio()
        case "refreshPropagation": MainActor.assumeIsolated { space.refresh() }
        case "set":
            return webSet(value ?? "")
        default:
            return fail("Unknown action")
        }
        return .init(ok: true, message: "")
    }

    /// A setting, as "key=value". Only the ones a phone should change; the rest stay on the Mac.
    private func webSet(_ kv: String) -> WebServer.ActionResult {
        guard let eq = kv.firstIndex(of: "=") else { return .init(ok: false, message: "Bad setting") }
        let k = String(kv[..<eq]), v = String(kv[kv.index(after: eq)...])        // v may be empty (cqWord)
        let on = v == "1" || v == "true"
        func int(_ r: ClosedRange<Int>) -> Int? { Int(v).flatMap { r.contains($0) ? $0 : nil } }
        func dbl(_ r: ClosedRange<Double>) -> Double? { Double(v).flatMap { r.contains($0) ? $0 : nil } }
        let bad = WebServer.ActionResult(ok: false, message: "Out of range")
        switch k {
        case "txFirst": txFirst = on
        case "cqWord":
            let w = v.uppercased().filter { $0.isLetter || $0.isNumber }
            guard w.count <= 4 else { return .init(ok: false, message: "A directed CQ is at most 4 letters (DX, NA, POTA…)") }
            cqWord = w
        case "maxCalls": guard let n = int(1...20) else { return bad }; maxCalls = n
        case "maxCallsFT4": guard let n = int(1...30) else { return bad }; maxCallsFT4 = n
        case "watchdogMinutes": guard let n = int(0...60) else { return bad }; watchdogMinutes = n
        case "rosterMinutes": guard let n = int(1...15) else { return bad }; rosterMinutes = n
        case "txMaxHz": guard let n = int(1000...3000) else { return bad }; txMaxHz = n
        case "depth": guard let n = int(1...3) else { return bad }; depth = n
        case "attenuation": guard let d = dbl(0...30) else { return bad }; attenuation = (d * 2).rounded() / 2
        case "txDelay": guard let d = dbl(0...0.5) else { return bad }; txDelay = (d * 10).rounded() / 10
        case "skipWorked": skipWorked = on
        case "autoClearFreq": autoClearFreq = on
        case "splitFakeIt": splitFakeIt = on
        case "writeWSJTXLog": writeWSJTXLog = on
        case "soundOnLog": soundOnLog = on
        case "logSound":
            guard Self.systemSounds.contains(v) else { return bad }
            logSound = v
        case "lotwUpload": lotwUpload = on
        case "alertNewCountry": alertNewCountry = on
        case "privacyMode": privacyMode = on
        case "connectAtLaunch": connectAtLaunch = on
        default:
            return .init(ok: false, message: "Can't change that here")
        }
        return .init(ok: true, message: "")
    }
}

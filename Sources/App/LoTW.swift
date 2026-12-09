import Foundation

/// Uploads logged QSOs to LoTW through ARRL's TQSL, as GridTracker does: each QSO is signed with
/// your TQSL station location and sent as soon as it's logged. QSOs wait in a queue kept on disk
/// while TQSL or the network isn't available, and are retried every few minutes. TQSL keeps its
/// own record of what it has uploaded, so a QSO is never sent to LoTW twice.
final class LoTW {
    struct Pending: Codable, Equatable { var call: String; var record: String; var since: Date }

    private(set) var queue: [Pending] = []
    private(set) var busy = false
    private(set) var lastResult = ""
    private(set) var lastUpload: Date?
    private var retryAt = Date.distantPast
    private var lastFailure = ""
    private let queueURL: URL
    private let workDir: URL
    var onChange: () -> Void = {}
    var report: (String) -> Void = { _ in }

    init(dir: URL) {
        queueURL = dir.appendingPathComponent("lotw_queue.json")
        workDir = dir.appendingPathComponent("LoTW", isDirectory: true)
        if let d = try? Data(contentsOf: queueURL), let q = try? JSONDecoder().decode([Pending].self, from: d) { queue = q }
    }

    // MARK: TQSL

    static func findTQSL() -> String? {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return ["/Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl", "/Applications/tqsl.app/Contents/MacOS/tqsl",
                "\(home)/Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl", "\(home)/Applications/tqsl.app/Contents/MacOS/tqsl",
                "/opt/homebrew/bin/tqsl", "/usr/local/bin/tqsl"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    /// Station locations set up in TQSL, with their callsigns.
    static func stationLocations() -> [(name: String, call: String)] {
        let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".tqsl/station_data")
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return [] }
        var out: [(String, String)] = []
        for block in text.components(separatedBy: "<StationData ").dropFirst() {
            guard let n = block.range(of: "name=\""), let e = block[n.upperBound...].firstIndex(of: "\"") else { continue }
            let name = String(block[n.upperBound..<e])
            var call = ""
            if let c = block.range(of: "<CALL>"), let ce = block.range(of: "</CALL>"), c.upperBound <= ce.lowerBound {
                call = String(block[c.upperBound..<ce.lowerBound])
            }
            out.append((name, call))
        }
        return out
    }

    // MARK: Queue

    func add(call: String, record: String) {
        queue.append(Pending(call: call, record: record, since: Date()))
        save()
        retryAt = .distantPast
        onChange()
    }

    /// Sends what's waiting. Call it often: after a failure it waits 5 minutes (unless forced).
    func pump(location: String, force: Bool = false) {
        guard !busy, !queue.isEmpty, force || Date() >= retryAt else { return }
        guard let tqsl = Self.findTQSL() else { fail("TQSL isn't installed (get it from arrl.org/tqsl)"); return }
        guard !location.isEmpty else { fail("Choose your TQSL station location in Settings › LoTW"); return }
        let batch = queue
        upload(records: batch.map(\.record), tqsl: tqsl, location: location) { [weak self] ok, message in
            guard let self else { return }
            if ok {
                self.queue.removeAll { batch.contains($0) }
                self.save()
                self.lastUpload = Date()
                self.lastFailure = ""
                self.lastResult = message
                self.report("LoTW: \(message) (\(batch.map(\.call).joined(separator: ", ")))")
            } else {
                self.fail(message)
            }
            self.onChange()
        }
    }

    /// Sends a whole log. TQSL skips every QSO it has already uploaded.
    func uploadLog(_ url: URL, location: String) {
        guard !busy else { return }
        guard let tqsl = Self.findTQSL() else { fail("TQSL isn't installed (get it from arrl.org/tqsl)"); onChange(); return }
        guard !location.isEmpty else { fail("Choose your TQSL station location in Settings › LoTW"); onChange(); return }
        let records = ADIF.records(url).map { r in
            ADIF.record(r.filter { !$0.key.hasPrefix("app_") }.sorted { $0.key < $1.key }.map { ($0.key, $0.value) })
        }
        guard !records.isEmpty else { report("LoTW: the log is empty"); return }
        report("LoTW: sending the whole log (\(records.count) QSOs) through TQSL…")
        upload(records: records, tqsl: tqsl, location: location) { [weak self] ok, message in
            guard let self else { return }
            if ok { self.lastUpload = Date(); self.lastResult = message; self.lastFailure = "" }
            self.report(ok ? "LoTW: \(message)" : "LoTW: \(message)")
            self.onChange()
        }
    }

    private func fail(_ message: String) {
        retryAt = Date().addingTimeInterval(300)
        lastResult = message
        if message != lastFailure {
            lastFailure = message
            report("LoTW: \(message). \(queue.count) QSO\(queue.count == 1 ? "" : "s") waiting, retrying every 5 minutes")
        }
    }

    private func save() {
        try? FileManager.default.createDirectory(at: queueURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? JSONEncoder().encode(queue).write(to: queueURL, options: .atomic)
    }

    // MARK: Running TQSL

    private func upload(records: [String], tqsl: String, location: String, done: @escaping (Bool, String) -> Void) {
        busy = true
        onChange()
        let fm = FileManager.default
        try? fm.createDirectory(at: workDir, withIntermediateDirectories: true)
        let stamp = Int(Date().timeIntervalSince1970)
        let file = workDir.appendingPathComponent("upload-\(stamp).adi")
        let body = "QSO Studio LoTW upload\n<adif_ver:5>3.1.4 <programid:10>QSO Studio <eoh>\n" + records.joined()
        DispatchQueue.global(qos: .utility).async { [weak self] in
            var ok = false, message = ""
            do {
                try body.write(to: file, atomically: true, encoding: .utf8)
                let p = Process()
                p.executableURL = URL(fileURLWithPath: tqsl)
                // -x exit when done, -d no date-range prompt, -q quiet, -a compliant: sign the QSOs
                // that match the station location and skip ones already uploaded, -u upload.
                p.arguments = ["-x", "-d", "-q", "-a", "compliant", "-l", location, "-u", file.path]
                let out = Pipe()
                p.standardOutput = out
                p.standardError = out
                try p.run()
                // A stuck TQSL (a dialog waiting for someone) is stopped, and killed if that's ignored,
                // so `busy` can't stay set for good.
                let killer = DispatchWorkItem {
                    guard p.isRunning else { return }
                    p.terminate()
                    let pid = p.processIdentifier
                    DispatchQueue.global().asyncAfter(deadline: .now() + 10) { if p.isRunning { kill(pid, SIGKILL) } }
                }
                DispatchQueue.global().asyncAfter(deadline: .now() + 180, execute: killer)
                let data = out.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                killer.cancel()
                let text = String(decoding: data, as: UTF8.self)
                let detail = text.split(whereSeparator: \.isNewline).map(String.init)
                    .last { !$0.hasPrefix("Final Status") && !$0.trimmingCharacters(in: .whitespaces).isEmpty } ?? ""
                let n = records.count
                // Killed by a signal, terminationStatus is the signal number: SIGKILL's 9 must not
                // read as TQSL's 9 ("uploaded") and drop the queue.
                switch p.terminationStatus {
                case _ where p.terminationReason == .uncaughtSignal:
                    message = "TQSL was stopped before it finished (it took too long, or was quit)"
                case 0: ok = true; message = "uploaded \(n) QSO\(n == 1 ? "" : "s")"
                case 8: ok = true; message = n == 1 ? "already on LoTW" : "all \(n) QSOs were already on LoTW"
                case 9: ok = true; message = "uploaded the new QSOs (the rest were already on LoTW)"
                case 11: message = "couldn't reach LoTW"
                case 2: message = "LoTW rejected the upload: \(detail)"
                default: message = "TQSL error \(p.terminationStatus): \(detail)"
                }
                if ok { try? fm.removeItem(at: file) }
            } catch {
                message = "couldn't run TQSL (\(error.localizedDescription))"
            }
            // Keep the folder tidy: failed upload files older than a week go.
            if let items = try? fm.contentsOfDirectory(at: self?.workDir ?? file.deletingLastPathComponent(),
                                                       includingPropertiesForKeys: [.contentModificationDateKey]) {
                for u in items where ((try? u.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? Date())
                    < Date().addingTimeInterval(-7 * 86_400) { try? fm.removeItem(at: u) }
            }
            DispatchQueue.main.async {
                self?.busy = false
                done(ok, message)
            }
        }
    }

    private static let hhmm: DateFormatter = { let f = DateFormatter(); f.dateFormat = "HH:mm"; return f }()

    /// Shown in Settings and sent to the web page on every refresh.
    var status: String {
        if busy { return "Uploading…" }
        if !queue.isEmpty { return "\(queue.count) QSO\(queue.count == 1 ? "" : "s") waiting" + (lastResult.isEmpty ? "" : " · \(lastResult)") }
        if let t = lastUpload {
            return "Up to date · last upload \(Self.hhmm.string(from: t))" + (lastResult.isEmpty ? "" : ", \(lastResult)")
        }
        return "Up to date"
    }
}

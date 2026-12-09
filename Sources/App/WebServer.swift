import Foundation
import Network

/// QSO Studio on the local network: http://<this Mac>:8075 is the app for a phone or tablet: the
/// same pages (Dashboard, Band Activity, Call Roster, Map, Propagation, Log, Statistics,
/// Activity, Settings) and the same controls. The page itself is in Resources/web; its data
/// comes from /api/... (JSON, read on the main thread).
/// Anyone on the network can use it, controls included. What keeps other web sites (open in a
/// browser on the network) out: requests must name this Mac as their Host (no DNS rebinding), and
/// actions must be JSON from this page's own origin, which a page elsewhere can't send (no CORS
/// here, so the browser's preflight fails).
final class WebServer {

    struct ActionResult { let ok: Bool; let message: String }

    private var listener: NWListener?
    private let queue = DispatchQueue(label: "qsostudio.web")
    private let port: UInt16
    /// JSON for GET /api/<name>; nil: not found. Main thread.
    private let api: (_ name: String, _ query: [String: String]) -> Data?
    /// The page's files (Resources/web), by path, with their content types.
    private var files: [String: (type: String, data: Data)]
    /// For working on the page: QSOSTUDIO_WEB_DIR serves it from there, read again on every request.
    private static let devDir = ProcessInfo.processInfo.environment["QSOSTUDIO_WEB_DIR"].map { URL(fileURLWithPath: $0) }
    /// Runs a control action. Main thread.
    private let perform: (_ action: String, _ value: String?) -> ActionResult

    init(port: UInt16, api: @escaping (String, [String: String]) -> Data?,
         perform: @escaping (String, String?) -> ActionResult) {
        self.port = port
        self.api = api
        self.perform = perform
        self.files = Self.loadFiles()
    }

    /// Reads Resources/web once. index.html gets a version stamp on its script and style links
    /// ("?v=…", from the files' contents), so a phone never runs a stale copy after an update.
    private static func loadFiles() -> [String: (type: String, data: Data)] {
        guard let root = devDir ?? Bundle.main.resourceURL?.appendingPathComponent("web"),
              let e = FileManager.default.enumerator(at: root, includingPropertiesForKeys: [.isRegularFileKey]) else { return [:] }
        let types = ["html": "text/html; charset=utf-8", "js": "text/javascript; charset=utf-8", "css": "text/css; charset=utf-8",
                     "png": "image/png", "svg": "image/svg+xml", "webmanifest": "application/manifest+json", "json": "application/json"]
        var out: [String: (type: String, data: Data)] = [:]
        var stamp: UInt64 = 1469598103934665603
        for case let url as URL in e {
            guard (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
                  let type = types[url.pathExtension.lowercased()], let data = try? Data(contentsOf: url) else { continue }
            let rel = "/" + url.path.dropFirst(root.path.count).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            out[rel] = (type, data)
            for b in data { stamp = (stamp ^ UInt64(b)) &* 1099511628211 }
        }
        if let page = out["/index.html"] {
            let v = String(stamp % 0xFFFFFFFF, radix: 36)
            let html = String(decoding: page.data, as: UTF8.self).replacingOccurrences(of: "{{v}}", with: v)
            out["/index.html"] = (page.type, Data(html.utf8))
        }
        return out
    }

    @discardableResult
    func start() -> Bool {
        guard listener == nil, let port = NWEndpoint.Port(rawValue: port) else { return listener != nil }
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        guard let l = try? NWListener(using: params, on: port) else { return false }
        l.newConnectionHandler = { [weak self] c in self?.accept(c) }
        l.stateUpdateHandler = { [weak self] state in
            if case .failed = state { self?.stop() }
        }
        l.start(queue: queue)
        listener = l
        return true
    }

    func stop() {
        listener?.cancel()
        listener = nil
    }

    // MARK: - HTTP

    private struct Request {
        var method = "", path = "", query: [String: String] = [:], headers: [String: String] = [:], body = Data()
    }

    private func accept(_ c: NWConnection) {
        c.start(queue: queue)
        read(c, Data())
        queue.asyncAfter(deadline: .now() + 10) { c.cancel() }          // never hold a connection open
    }

    private func read(_ c: NWConnection, _ buffer: Data) {
        c.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { [weak self] data, _, done, error in
            guard let self else { c.cancel(); return }
            var buf = buffer
            if let data { buf.append(data) }
            if let req = Self.parse(buf) {
                self.respond(c, req)
            } else if done || error != nil || buf.count > 65_536 {
                c.cancel()
            } else {
                self.read(c, buf)
            }
        }
    }

    /// A complete request (head and, per Content-Length, body), or nil if more is needed.
    private static func parse(_ buf: Data) -> Request? {
        guard let end = buf.range(of: Data("\r\n\r\n".utf8)) else { return nil }
        let lines = String(decoding: buf[..<end.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
        var r = Request()
        let first = (lines.first ?? "").split(separator: " ")
        r.method = first.first.map(String.init) ?? ""
        let target = first.count > 1 ? String(first[1]) : "/"
        let parts = target.split(separator: "?", maxSplits: 1)
        r.path = parts.first.map(String.init) ?? "/"
        if parts.count > 1 {
            for pair in parts[1].split(separator: "&") {
                let kv = pair.split(separator: "=", maxSplits: 1).map { String($0).removingPercentEncoding ?? String($0) }
                if let k = kv.first { r.query[k] = kv.count > 1 ? kv[1] : "" }
            }
        }
        for line in lines.dropFirst() {
            guard let i = line.firstIndex(of: ":") else { continue }
            r.headers[line[..<i].lowercased()] = line[line.index(after: i)...].trimmingCharacters(in: .whitespaces)
        }
        let length = min(Int(r.headers["content-length"] ?? "0") ?? 0, 16_384)
        let body = buf[end.upperBound...]
        guard body.count >= length else { return nil }
        r.body = Data(body.prefix(length))
        return r
    }

    /// An action from this page: JSON (a cross-site page would need CORS for that), and if the
    /// browser names the page it came from, it's this server's own.
    private func fromOwnPage(_ r: Request) -> Bool {
        guard (r.headers["content-type"] ?? "").lowercased().hasPrefix("application/json") else { return false }
        guard let origin = r.headers["origin"], !origin.isEmpty else { return true }
        let host = (r.headers["host"] ?? "").lowercased()
        return origin.lowercased() == "http://" + host
    }

    /// The Host header names this Mac (localhost, one of its addresses, or its .local name), so a
    /// web page on some other site can't reach the server through a DNS name it controls.
    private func hostAllowed(_ r: Request) -> Bool {
        guard var h = r.headers["host"]?.lowercased(), !h.isEmpty else { return false }
        if h.hasPrefix("[") { h = String(h.prefix { $0 != "]" }.dropFirst()) }
        else if let i = h.lastIndex(of: ":") { h = String(h[..<i]) }
        if ["localhost", "127.0.0.1", "::1"].contains(h) || h.hasSuffix(".local") { return true }
        return Self.addresses().contains(h)
    }

    private func respond(_ c: NWConnection, _ r: Request) {
        guard hostAllowed(r) else {
            send(c, "421 Misdirected Request", "text/plain", Data("Use this Mac's address or name\n".utf8))
            return
        }
        if Self.devDir != nil { files = Self.loadFiles() }
        switch (r.method, r.path) {
        case (let m, let p) where (m == "GET" || m == "HEAD") && files[p == "/" ? "/index.html" : p] != nil:
            let f = files[p == "/" ? "/index.html" : p]!
            // The page itself is always fetched fresh; its scripts and styles carry a version
            // stamp, so they can be kept.
            let cache = f.type.hasPrefix("text/html") ? "no-store" : "max-age=86400"
            send(c, "200 OK", f.type, f.data, head: r.method == "HEAD", cache: cache)
        case ("GET", let p) where p.hasPrefix("/api/") && p != "/api/action":
            let name = String(p.dropFirst(5))
            let q = r.query
            guard let body = DispatchQueue.main.sync(execute: { api(name, q) }) else {
                send(c, "404 Not Found", "text/plain", Data("Not found\n".utf8))
                return
            }
            send(c, "200 OK", "application/json", body)
        case ("POST", "/api/action"):
            guard fromOwnPage(r) else {
                let out = (try? JSONSerialization.data(withJSONObject: ["ok": false, "message": "Not from this page"])) ?? Data()
                send(c, "403 Forbidden", "application/json", out)
                return
            }
            let json = (try? JSONSerialization.jsonObject(with: r.body)) as? [String: Any] ?? [:]
            let action = json["action"] as? String ?? ""
            let value = json["value"] as? String
            let result: ActionResult = DispatchQueue.main.sync { perform(action, value) }
            let out = (try? JSONSerialization.data(withJSONObject: ["ok": result.ok, "message": result.message])) ?? Data()
            send(c, result.ok ? "200 OK" : "403 Forbidden", "application/json", out)
        case (_, "/"), (_, "/api/action"):
            send(c, "405 Method Not Allowed", "text/plain", Data("Method not allowed\n".utf8))
        default:
            send(c, "404 Not Found", "text/plain", Data("Not found\n".utf8))
        }
    }

    private func send(_ c: NWConnection, _ status: String, _ type: String, _ body: Data, head: Bool = false, cache: String = "no-store") {
        var out = Data(("HTTP/1.1 \(status)\r\nContent-Type: \(type)\r\nContent-Length: \(body.count)\r\n"
                        + "Cache-Control: \(cache)\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n"
                        + "Connection: close\r\n\r\n").utf8)
        if !head { out.append(body) }
        c.send(content: out, completion: .contentProcessed { _ in c.cancel() })
    }

    /// This Mac's IPv4 addresses on the local network (Wi-Fi, Ethernet), for showing the URL.
    static func addresses() -> [String] {
        var out: [String] = []
        var ifap: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifap) == 0, let first = ifap else { return [] }
        defer { freeifaddrs(ifap) }
        for p in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let i = p.pointee
            guard let sa = i.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
                  (i.ifa_flags & UInt32(IFF_UP)) != 0, (i.ifa_flags & UInt32(IFF_LOOPBACK)) == 0 else { continue }
            let name = String(cString: i.ifa_name)
            guard name.hasPrefix("en") else { continue }                // Wi-Fi / Ethernet, not VPNs or bridges
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            if getnameinfo(sa, socklen_t(sa.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                out.append(String(cString: host))
            }
        }
        return out
    }
}

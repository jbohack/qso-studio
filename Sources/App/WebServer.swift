import Foundation
import Network

/// QSO Studio on the local network: http://<this Mac>:8075 shows what the app shows (Operate,
/// decodes, log, statistics, activity) with the same controls (Start, Stop, Halt Tx, Skip,
/// strategy, mode, band, Tune).
/// Controls need the key in the control link (Settings › Web page): without it the page is view
/// only. Requests must name this Mac as their Host (no DNS rebinding), and actions must be JSON
/// with the key in a header, which a web page elsewhere can't send to it (no CORS here).
final class WebServer {

    struct ActionResult { let ok: Bool; let message: String }

    private var listener: NWListener?
    private let queue = DispatchQueue(label: "qsostudio.web")
    private let port: UInt16
    /// JSON for /api/state, for a client that may (or may not) control. Main thread.
    private let snapshot: (_ canControl: Bool) -> Data
    /// The control key.
    private let key: String
    /// Runs a control action. Main thread.
    private let perform: (_ action: String, _ value: String?) -> ActionResult

    init(port: UInt16, key: String, snapshot: @escaping (Bool) -> Data, perform: @escaping (String, String?) -> ActionResult) {
        self.port = port
        self.key = key
        self.snapshot = snapshot
        self.perform = perform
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
        var method = "", path = "", headers: [String: String] = [:], body = Data()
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
        r.path = first.count > 1 ? String(first[1].split(separator: "?").first ?? "") : "/"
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

    /// The request carries the control key (compared in constant time).
    private func hasKey(_ r: Request) -> Bool {
        let a = Array((r.headers["x-qsostudio-key"] ?? "").utf8), b = Array(key.utf8)
        guard !b.isEmpty, a.count == b.count else { return false }
        var d: UInt8 = 0
        for i in 0..<a.count { d |= a[i] ^ b[i] }
        return d == 0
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
        switch (r.method, r.path) {
        case ("GET", "/"), ("GET", "/index.html"), ("HEAD", "/"):
            send(c, "200 OK", "text/html; charset=utf-8", Data(Self.page.utf8), head: r.method == "HEAD")
        case ("GET", "/api/state"):
            let can = hasKey(r)
            let body = DispatchQueue.main.sync { snapshot(can) }
            send(c, "200 OK", "application/json", body)
        case ("POST", "/api/action"):
            guard (r.headers["content-type"] ?? "").lowercased().hasPrefix("application/json"), hasKey(r) else {
                let out = (try? JSONSerialization.data(withJSONObject: ["ok": false, "message":
                    "View only: open the control link from QSO Studio › Settings › Web page to use the controls."])) ?? Data()
                send(c, "403 Forbidden", "application/json", out)
                return
            }
            let json = (try? JSONSerialization.jsonObject(with: r.body)) as? [String: Any] ?? [:]
            let action = json["action"] as? String ?? ""
            let value = json["value"] as? String
            let result: ActionResult = DispatchQueue.main.sync { perform(action, value) }
            let out = (try? JSONSerialization.data(withJSONObject: ["ok": result.ok, "message": result.message])) ?? Data()
            send(c, result.ok ? "200 OK" : "403 Forbidden", "application/json", out)
        case (_, "/"), (_, "/api/state"), (_, "/api/action"):
            send(c, "405 Method Not Allowed", "text/plain", Data("Method not allowed\n".utf8))
        default:
            send(c, "404 Not Found", "text/plain", Data("Not found\n".utf8))
        }
    }

    private func send(_ c: NWConnection, _ status: String, _ type: String, _ body: Data, head: Bool = false) {
        var out = Data(("HTTP/1.1 \(status)\r\nContent-Type: \(type)\r\nContent-Length: \(body.count)\r\n"
                        + "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n"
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

    // MARK: - The page

    static let page = #"""
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="theme-color" content="#f5f6f8" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#0f1115" media="(prefers-color-scheme: dark)">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-title" content="QSO Studio">
<title>QSO Studio</title>
<style>
  :root {
    --bg: #f5f6f8; --card: #ffffff; --ink: #14161b; --muted: #667085; --faint: #98a2b3; --line: #e5e7eb;
    --accent: #2563eb; --accent-ink: #ffffff; --good: #15803d; --tx: #dc2626; --warn: #b45309; --chip: #eef1f5;
    --seg: #e9ecf1; --radius: 14px;
  }
  @media (prefers-color-scheme: dark) {
    :root { --bg: #0f1115; --card: #171a21; --ink: #e8eaef; --muted: #a0a8b8; --faint: #6b7385; --line: #262b35;
            --accent: #3b82f6; --good: #4ade80; --tx: #f87171; --warn: #fbbf24; --chip: #222733; --seg: #232833; }
  }
  * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
  [hidden] { display: none !important; }
  html { -webkit-text-size-adjust: 100%; }
  body { margin: 0; background: var(--bg); color: var(--ink);
         font: 15px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
  button, select, input { font: inherit; color: inherit; }

  /* Top bar */
  .top { position: sticky; top: 0; z-index: 5; background: color-mix(in srgb, var(--bg) 88%, transparent);
         backdrop-filter: saturate(1.4) blur(14px); -webkit-backdrop-filter: saturate(1.4) blur(14px);
         border-bottom: 1px solid var(--line); padding: calc(env(safe-area-inset-top) + 10px) 16px 10px; }
  .top-in { max-width: 1100px; margin: 0 auto; display: flex; align-items: center; gap: 10px; }
  .top h1 { font-size: 17px; margin: 0; font-weight: 700; }
  .station { color: var(--muted); font-size: 13px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .conn { margin-left: auto; display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--muted); white-space: nowrap; }
  .conn .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--faint); }
  .conn.ok .dot { background: var(--good); }
  .conn.bad { color: var(--tx); } .conn.bad .dot { background: var(--tx); }

  /* Tabs: bottom bar on phones, under the top bar on wide screens */
  nav.tabs { position: fixed; left: 0; right: 0; bottom: 0; z-index: 6; display: flex;
             background: color-mix(in srgb, var(--card) 92%, transparent);
             backdrop-filter: saturate(1.4) blur(14px); -webkit-backdrop-filter: saturate(1.4) blur(14px);
             border-top: 1px solid var(--line); padding-bottom: env(safe-area-inset-bottom); }
  nav.tabs button { flex: 1; border: 0; background: none; padding: 8px 2px 7px; display: flex; flex-direction: column;
                    align-items: center; gap: 2px; font-size: 11px; color: var(--muted); cursor: pointer; }
  nav.tabs button svg { width: 22px; height: 22px; }
  nav.tabs button.on { color: var(--accent); font-weight: 600; }
  main { max-width: 1100px; margin: 0 auto; padding: 14px 14px calc(84px + env(safe-area-inset-bottom)); }
  @media (min-width: 900px) {
    nav.tabs { position: sticky; top: 49px; bottom: auto; justify-content: center; gap: 6px; padding: 6px; border-top: 0;
               border-bottom: 1px solid var(--line); background: color-mix(in srgb, var(--bg) 88%, transparent); }
    nav.tabs button { flex: 0 0 auto; flex-direction: row; gap: 7px; padding: 7px 14px; border-radius: 10px; font-size: 14px; }
    nav.tabs button svg { width: 18px; height: 18px; }
    nav.tabs button.on { background: var(--seg); }
    main { padding: 20px 20px 40px; }
  }
  section.view { display: none; } section.view.on { display: block; }

  .card { background: var(--card); border: 1px solid var(--line); border-radius: var(--radius); padding: 14px; margin-bottom: 12px; }
  .card h2 { font-size: 12px; text-transform: uppercase; letter-spacing: 0.05em; color: var(--muted); margin: 0 0 10px; font-weight: 600;
             display: flex; justify-content: space-between; align-items: center; }
  .muted { color: var(--muted); } .faint { color: var(--faint); }
  .empty { color: var(--muted); padding: 14px 0; text-align: center; font-size: 14px; }

  /* Hero */
  .hero { display: grid; grid-template-columns: 52px 1fr; gap: 12px; align-items: center; }
  .badge { width: 52px; height: 52px; border-radius: 14px; background: var(--faint); display: grid; place-items: center; color: #fff; }
  .badge svg { width: 26px; height: 26px; }
  .badge.run { background: var(--accent); } .badge.tx { background: var(--tx); animation: pulse 1.2s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: .65; } }
  .card.tuner { border-color: var(--warn); background: color-mix(in srgb, var(--warn) 10%, var(--card)); }
  .card.tuner.ok { border-color: var(--good); background: color-mix(in srgb, var(--good) 10%, var(--card)); }
  .tunerRow { display: flex; align-items: center; gap: 12px; }
  .tunerIcon { width: 30px; height: 30px; color: var(--warn); flex: none; } .tunerIcon svg { width: 30px; height: 30px; }
  .card.tuner.ok .tunerIcon, .card.tuner.ok .tunerTitle { color: var(--good); }
  .card.tuner.live .tunerIcon { animation: pulse 1.2s ease-in-out infinite; }
  .tunerTitle { font-weight: 700; font-size: 17px; color: var(--warn); }
  .tunerText { font-size: 13px; color: var(--muted); margin-top: 2px; }
  .tunerSWR { margin-left: auto; text-align: right; font-variant-numeric: tabular-nums; }
  .tunerSWR b { display: block; font-size: 30px; line-height: 1.1; } .tunerSWR span { font-size: 12px; color: var(--muted); }
  .role { font-size: 11px; font-weight: 700; color: var(--muted); text-transform: uppercase; letter-spacing: .05em; }
  .phase { font-size: 20px; font-weight: 650; line-height: 1.25; overflow-wrap: anywhere; }
  .rig { color: var(--muted); font-size: 13px; overflow-wrap: anywhere; }
  .flags { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 10px; }
  .flag { font-size: 12px; font-weight: 600; padding: 3px 9px; border-radius: 999px; background: var(--chip); color: var(--muted); }
  .flag.tx { background: color-mix(in srgb, var(--tx) 16%, transparent); color: var(--tx); }
  .flag.lock { background: color-mix(in srgb, var(--warn) 16%, transparent); color: var(--warn); }
  .flag.call { background: color-mix(in srgb, var(--accent) 14%, transparent); color: var(--accent); }

  .actions { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; margin-top: 14px; }
  .btn { border: 1px solid var(--line); background: var(--card); border-radius: 12px; padding: 12px 10px; font-weight: 600;
         display: flex; align-items: center; justify-content: center; gap: 7px; cursor: pointer; min-height: 46px; }
  .btn svg { width: 17px; height: 17px; }
  .btn.primary { background: var(--accent); color: var(--accent-ink); border-color: transparent; }
  .btn.danger { color: var(--tx); border-color: color-mix(in srgb, var(--tx) 45%, var(--line)); }
  .btn.solid-danger { background: var(--tx); color: #fff; border-color: transparent; }
  .btn.wide { grid-column: 1 / -1; font-size: 17px; min-height: 52px; }
  .btn:disabled { opacity: .45; cursor: default; }
  .btn:active:not(:disabled) { transform: scale(.98); }

  /* Controls */
  .row { display: grid; gap: 6px; padding: 10px 0; border-top: 1px solid var(--line); }
  .row:first-of-type { border-top: 0; padding-top: 0; }
  .row > label { font-size: 13px; color: var(--muted); font-weight: 600; }
  .seg { display: flex; background: var(--seg); border-radius: 10px; padding: 3px; gap: 3px; }
  .seg button { flex: 1; border: 0; background: none; border-radius: 8px; padding: 8px 6px; font-weight: 600; font-size: 14px; color: var(--muted); cursor: pointer; }
  .seg button.on { background: var(--card); color: var(--ink); box-shadow: 0 1px 2px rgba(0,0,0,.12); }
  .seg button:disabled { cursor: default; }
  .seg.off { opacity: .55; }
  select { width: 100%; padding: 10px 12px; border-radius: 10px; border: 1px solid var(--line); background: var(--card); min-height: 44px; }
  .hint { font-size: 12.5px; color: var(--muted); }
  .tune { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }

  /* Tiles */
  .tiles { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10px; margin-bottom: 12px; }
  @media (min-width: 700px) { .tiles { grid-template-columns: repeat(4, 1fr); } }
  .tile { background: var(--card); border: 1px solid var(--line); border-radius: var(--radius); padding: 12px 14px; }
  .tile .k { font-size: 11.5px; color: var(--muted); text-transform: uppercase; letter-spacing: .04em; font-weight: 600; }
  .tile .v { font-size: 26px; font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1.2; }
  .tile .d { font-size: 12px; color: var(--faint); }

  .two { display: grid; gap: 12px; } @media (min-width: 900px) { .two { grid-template-columns: 1fr 1fr; } .two .card { margin-bottom: 0; } }

  /* Lists */
  .qso { display: grid; grid-template-columns: 1fr auto; gap: 1px 10px; padding: 9px 0; border-top: 1px solid var(--line); }
  .qso:first-child { border-top: 0; }
  .qso .c { font-weight: 700; font-size: 15.5px; }
  .qso .r { text-align: right; color: var(--muted); font-size: 13px; font-variant-numeric: tabular-nums; }
  .qso .s { color: var(--muted); font-size: 13px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ev { display: grid; grid-template-columns: auto 1fr; gap: 8px; padding: 6px 0; border-top: 1px solid var(--line); font-size: 14px; }
  .ev:first-child { border-top: 0; }
  .ev time { white-space: nowrap; min-width: 4.2em; color: var(--faint); font-variant-numeric: tabular-nums; font-size: 13px; padding-top: 1px; }
  .ev div { overflow-wrap: anywhere; }

  .dec { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12.5px; line-height: 1.55; }
  .dec .l { display: grid; grid-template-columns: 4.3em 2.6em 3.4em 1fr; gap: 6px; padding: 2px 0; }
  .dec .sep { color: var(--faint); font-size: 11px; padding: 6px 0 2px; border-top: 1px dashed var(--line); margin-top: 4px; }
  .dec .l .m { overflow-wrap: anywhere; }
  .k-cq .m { color: var(--good); } .k-toMe { background: color-mix(in srgb, var(--tx) 10%, transparent); border-radius: 4px; }
  .k-toMe .m { color: var(--tx); font-weight: 700; } .k-mine .m { color: var(--accent); }
  .worked .m { opacity: .55; }
  .tag { font: 700 10px/1 -apple-system, sans-serif; padding: 2px 5px; border-radius: 4px; margin-left: 6px; vertical-align: 1px;
         background: color-mix(in srgb, var(--warn) 18%, transparent); color: var(--warn); }

  .search { width: 100%; padding: 10px 12px; border-radius: 10px; border: 1px solid var(--line); background: var(--card); margin-bottom: 10px; min-height: 44px; }

  /* Stats */
  .bars { display: grid; gap: 7px; }
  .bar { display: grid; grid-template-columns: minmax(70px, 34%) 1fr 34px; gap: 8px; align-items: center; font-size: 13.5px; }
  .bar .n { text-align: right; font-variant-numeric: tabular-nums; color: var(--muted); }
  .bar .t { height: 10px; border-radius: 5px; background: var(--seg); overflow: hidden; }
  .bar .t i { display: block; height: 100%; background: var(--accent); border-radius: 5px; }
  .bar .lbl { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .cols { display: flex; align-items: flex-end; gap: 2px; height: 110px; }
  .cols i { flex: 1; background: var(--accent); border-radius: 3px 3px 0 0; min-height: 2px; opacity: .9; }
  .cols i.zero { background: var(--seg); }
  .axis { display: flex; justify-content: space-between; font-size: 11px; color: var(--faint); margin-top: 5px; }

  .note { font-size: 13px; padding: 10px 12px; border-radius: 12px; margin-bottom: 12px;
          background: color-mix(in srgb, var(--warn) 12%, transparent); color: var(--ink); border: 1px solid color-mix(in srgb, var(--warn) 30%, transparent); }
  .toast { position: fixed; left: 50%; transform: translateX(-50%); bottom: calc(76px + env(safe-area-inset-bottom)); z-index: 9;
           background: var(--ink); color: var(--bg); padding: 10px 14px; border-radius: 12px; font-size: 14px; max-width: calc(100% - 32px);
           box-shadow: 0 6px 24px rgba(0,0,0,.25); opacity: 0; pointer-events: none; transition: opacity .2s; }
  .toast.on { opacity: 1; }
  @media (min-width: 900px) { .toast { bottom: 24px; } }
</style>
</head>
<body>
<header class="top"><div class="top-in">
  <h1>QSO Studio</h1>
  <span id="station" class="station"></span>
  <span id="conn" class="conn"><span class="dot"></span><span id="connText">Connecting…</span></span>
</div></header>

<nav class="tabs" id="tabs">
  <button data-tab="operate" class="on"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12.5a7 7 0 0 1 14 0"/><path d="M8.5 12.5a3.5 3.5 0 0 1 7 0"/><circle cx="12" cy="13" r="1.2"/><path d="M12 14v6"/></svg>Operate</button>
  <button data-tab="decodes"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 12h2l2-6 3 12 3-9 2 5 2-2h4"/></svg>Decodes</button>
  <button data-tab="log"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 6h12M8 12h12M8 18h12"/><circle cx="4" cy="6" r="1"/><circle cx="4" cy="12" r="1"/><circle cx="4" cy="18" r="1"/></svg>Log</button>
  <button data-tab="stats"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 20V10M12 20V4M19 20v-7"/></svg>Stats</button>
  <button data-tab="activity"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 6h16M4 10h10M4 14h16M4 18h8"/></svg>Activity</button>
</nav>

<main>
  <!-- Operate -->
  <section class="view on" id="v-operate">
    <div class="card">
      <div class="hero">
        <div id="badge" class="badge"></div>
        <div>
          <div id="role" class="role">—</div>
          <div id="phase" class="phase">Connecting…</div>
          <div id="rig" class="rig"></div>
        </div>
      </div>
      <div class="flags" id="flags"></div>
      <div class="actions">
        <button id="startStop" class="btn primary wide"></button>
        <button id="skip" class="btn" hidden></button>
        <button id="halt" class="btn danger"><svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>Halt Tx</button>
      </div>
    </div>

    <div class="card tuner" id="tunerCard" hidden>
      <div class="tunerRow">
        <div class="tunerIcon" id="tunerIcon"></div>
        <div><div class="tunerTitle" id="tunerTitle"></div><div class="tunerText" id="tunerText"></div></div>
        <div class="tunerSWR" id="tunerSWR"></div>
      </div>
    </div>

    <div class="card" id="controls">
      <div class="row">
        <label>Strategy</label>
        <div class="seg" id="strategy">
          <button data-v="run">Run</button><button data-v="hunt">Hunt</button><button data-v="auto">Auto</button>
        </div>
        <div class="hint" id="strategyHint"></div>
      </div>
      <div class="row">
        <label>Mode</label>
        <div class="seg" id="mode"><button data-v="FT8">FT8</button><button data-v="FT4">FT4</button></div>
      </div>
      <div class="row">
        <label>Band</label>
        <select id="band"></select>
        <div class="hint" id="bandHint"></div>
      </div>
      <div class="row">
        <label>Tune</label>
        <div class="tune">
          <button id="tune" class="btn"></button>
          <button id="autotune" class="btn">Autotune</button>
        </div>
        <div class="hint" id="tuneHint"></div>
      </div>
    </div>

    <div class="tiles">
      <div class="tile"><div class="k">This session</div><div class="v" id="tSession">–</div><div class="d" id="tSessionD"></div></div>
      <div class="tile"><div class="k">Last hour</div><div class="v" id="tHour">–</div><div class="d">QSOs</div></div>
      <div class="tile"><div class="k">Today</div><div class="v" id="tToday">–</div><div class="d">UTC</div></div>
      <div class="tile"><div class="k">Countries</div><div class="v" id="tCountries">–</div><div class="d">DXCC entities</div></div>
    </div>

    <div class="two">
      <div class="card"><h2>Recent QSOs</h2><div id="recentQ"></div></div>
      <div class="card"><h2>Activity</h2><div id="recentE"></div></div>
    </div>
  </section>

  <!-- Decodes -->
  <section class="view" id="v-decodes">
    <div class="seg" id="decFilter" style="margin-bottom:12px">
      <button data-v="all" class="on">Band Activity</button><button data-v="rx">Rx Frequency</button><button data-v="cq">CQs</button>
    </div>
    <div class="card dec" id="decodes"></div>
  </section>

  <!-- Log -->
  <section class="view" id="v-log">
    <div class="seg" id="logScope" style="margin-bottom:10px">
      <button data-v="session">This Session</button><button data-v="today" class="on">Today</button><button data-v="all">All</button>
    </div>
    <input id="logSearch" class="search" type="search" placeholder="Search call, country, grid, band" autocomplete="off" autocapitalize="characters">
    <div class="card"><h2><span id="logTitle">Log</span><span id="logCount" class="faint"></span></h2><div id="log"></div></div>
  </section>

  <!-- Stats -->
  <section class="view" id="v-stats">
    <div class="tiles">
      <div class="tile"><div class="k">Total QSOs</div><div class="v" id="sTotal">–</div><div class="d">in the log</div></div>
      <div class="tile"><div class="k">Today</div><div class="v" id="sToday">–</div><div class="d">UTC</div></div>
      <div class="tile"><div class="k">Last 7 days</div><div class="v" id="s7">–</div><div class="d">QSOs</div></div>
      <div class="tile"><div class="k">Countries</div><div class="v" id="sEnt">–</div><div class="d" id="sGrids"></div></div>
    </div>
    <div class="card"><h2>Last 30 days</h2><div class="cols" id="perDay"></div><div class="axis"><span id="dayFrom"></span><span id="dayTo"></span></div></div>
    <div class="two">
      <div class="card"><h2>By band</h2><div class="bars" id="byBand"></div></div>
      <div class="card"><h2>Top countries</h2><div class="bars" id="topC"></div></div>
    </div>
    <div class="two" style="margin-top:12px">
      <div class="card"><h2>Continents</h2><div class="bars" id="conts"></div></div>
      <div class="card"><h2>By hour (UTC)</h2><div class="cols" id="byHour"></div><div class="axis"><span>00</span><span>06</span><span>12</span><span>18</span><span>23</span></div></div>
    </div>
    <div class="card" id="bestCard" style="margin-top:12px" hidden><h2>Farthest contact</h2><div id="best"></div></div>
  </section>

  <!-- Activity -->
  <section class="view" id="v-activity">
    <div class="card"><h2>Activity</h2><div id="events"></div></div>
  </section>
</main>
<div class="toast" id="toast"></div>

<script>
const $ = id => document.getElementById(id);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
const icon = {
  play: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M7 5v14l12-7z"/></svg>',
  pause: '<svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="5" width="4" height="14" rx="1"/><rect x="14" y="5" width="4" height="14" rx="1"/></svg>',
  skip: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M5 5v14l9-7zM14 5v14l9-7z"/></svg>',
  ant: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 12.5a7 7 0 0 1 14 0"/><path d="M8.5 12.5a3.5 3.5 0 0 1 7 0"/><path d="M12 13v7"/></svg>',
  mega: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"><path d="M3 10v4h3l7 4V6L6 10z"/><path d="M17 9a4 4 0 0 1 0 6"/></svg>',
  scope: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="7"/><path d="M12 2v5M12 17v5M2 12h5M17 12h5"/></svg>',
  off: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 12.5a7 7 0 0 1 14 0"/><path d="M4 4l16 16"/></svg>',
  stop: '<svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>',
  fork: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M9 3v8a3 3 0 0 0 6 0V3M12 14v7"/></svg>',
};

// The control key: from the control link (#key=...), kept on this device.
(() => {
  const m = location.hash.match(/key=([A-Za-z0-9]+)/);
  if (m) { localStorage.setItem("qsopilotKey", m[1]); history.replaceState(null, "", location.pathname); }
})();
const key = () => localStorage.getItem("qsopilotKey") || "";

let S = null, tab = "operate", decFilter = "all", logScope = "today", busy = false;

// Tabs
for (const b of document.querySelectorAll("#tabs button")) b.onclick = () => {
  tab = b.dataset.tab;
  for (const x of document.querySelectorAll("#tabs button")) x.classList.toggle("on", x === b);
  for (const v of document.querySelectorAll("section.view")) v.classList.toggle("on", v.id === "v-" + tab);
  window.scrollTo(0, 0);
  if (S) render(S);
};
function segInit(id, cb) { for (const b of $(id).querySelectorAll("button")) b.onclick = () => cb(b.dataset.v); }
function segSet(id, v) { for (const b of $(id).querySelectorAll("button")) b.classList.toggle("on", b.dataset.v === v); }
segInit("decFilter", v => { decFilter = v; segSet("decFilter", v); renderDecodes(); });
segInit("logScope", v => { logScope = v; segSet("logScope", v); renderLog(); });
$("logSearch").oninput = () => renderLog();

// Actions
function toast(t) { const e = $("toast"); e.textContent = t; e.classList.add("on"); clearTimeout(toast.t); toast.t = setTimeout(() => e.classList.remove("on"), 2800); }
async function act(action, value, confirmText) {
  if (!S || !S.canControl || busy) return;
  if (confirmText && !confirm(confirmText)) return;
  busy = true;
  try {
    const r = await fetch("/api/action", { method: "POST", headers: { "Content-Type": "application/json", "X-QSOStudio-Key": key() },
                                           body: JSON.stringify({ action, value }) });
    const j = await r.json();
    toast(j.message || (j.ok ? "Done" : "Didn't work"));
  } catch { toast("Can't reach QSO Studio"); }
  busy = false;
  refresh();
}
$("startStop").onclick = () => S && act(S.running ? "stop" : "start");
$("skip").onclick = () => S && act("skip");
$("halt").onclick = () => act("halt", null, "Halt Tx now? This also stops the automation.");
segInit("strategy", v => act("strategy", v));
segInit("mode", v => act("mode", v));
$("band").onchange = e => act("band", e.target.value);
$("tune").onclick = () => S && act("tune", null, S.tune.on ? null : "Transmit a steady tone (Tune) for up to 2 minutes?");
$("autotune").onclick = () => act("autotune", null, "Run the radio's automatic antenna tuner?");

// Formatting
const hm = iso => new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
const utcDay = iso => new Date(iso).toISOString().slice(0, 10);
const utcShort = iso => { const s = new Date(iso).toISOString(); return s.slice(5, 7) + "/" + s.slice(8, 10) + " " + s.slice(11, 16); };

function render(s) {
  S = s;
  $("station").textContent = [s.station.call, s.station.grid].filter(Boolean).join(" · ");
  const conn = $("conn");
  conn.className = "conn " + (s.connected ? "ok" : "bad");
  $("connText").textContent = s.connected ? (s.tune.autotuning ? s.tune.tuner : s.radio.transmitting ? "Transmitting" : "Radio connected") : "Radio not connected";
  if (tab === "operate") renderOperate();
  if (tab === "decodes") renderDecodes();
  if (tab === "log") renderLog();
  if (tab === "stats") renderStats();
  if (tab === "activity") renderEvents($("events"), s.events, 200);
}

function renderOperate() {
  const s = S, tx = s.radio.transmitting, can = s.canControl;
  const b = $("badge");
  b.className = "badge" + (tx ? " tx" : s.running ? " run" : "");
  b.innerHTML = !s.connected ? icon.off : !s.running ? icon.ant : s.active === "run" ? icon.mega : icon.scope;
  $("role").textContent = s.running ? s.strategy : "Stopped";
  $("phase").textContent = s.running ? s.phase : (s.connected ? "Ready" : "Radio not connected");
  $("rig").textContent = s.radio.band ? [s.radio.mode, s.radio.band, s.radio.dialMHz.toFixed(3) + " MHz", "Tx " + s.radio.txDF + " Hz", s.radio.dxCall ? "DX " + s.radio.dxCall : ""].filter(Boolean).join(" · ") : "";
  const flags = $("flags"); flags.replaceChildren();
  if (tx && !s.tune.autotuning) flags.append(el("span", "flag tx", "Transmitting"));
  renderTuner(s);
  if (s.qsoCall) flags.append(el("span", "flag call", s.qsoCall + (s.qsoCountry ? " · " + s.qsoCountry : "")));
  if (!can) flags.append(el("span", "flag", "View only · open the control link from QSO Studio › Settings"));

  const ss = $("startStop");
  ss.className = "btn wide " + (s.running ? "" : "primary");
  ss.innerHTML = (s.running ? icon.pause + "Stop" : icon.play + "Start");
  ss.disabled = !can || (!s.running && !s.canStart);
  const sk = $("skip");
  sk.hidden = !(s.running && s.qsoCall);
  sk.innerHTML = icon.skip;
  sk.append("Skip " + (s.qsoCall || ""));
  sk.disabled = !can;
  $("halt").disabled = !can || !s.connected;
  $("halt").classList.toggle("wide", sk.hidden);
  $("halt").style.gridColumn = sk.hidden ? "1 / -1" : "";

  segSet("strategy", s.opMode);
  for (const x of $("strategy").querySelectorAll("button")) x.disabled = !can;
  $("strategy").classList.toggle("off", !can);
  $("strategyHint").textContent = s.opModeDetail;

  segSet("mode", s.radio.mode);
  for (const x of $("mode").querySelectorAll("button")) x.disabled = !can || !s.connected || !!s.switching;
  $("mode").classList.toggle("off", !can || !s.connected || !!s.switching);

  const sel = $("band");
  const sig = JSON.stringify([s.bands, s.currentBand]);
  if (sel.dataset.sig !== sig) {
    sel.replaceChildren();
    if (!s.bands.some(x => x.button === s.currentBand)) sel.append(new Option("—", ""));
    for (const x of s.bands) sel.append(new Option(x.name, x.button, false, x.button === s.currentBand));
    sel.dataset.sig = sig;
  }
  sel.disabled = !can || !s.connected || !!s.switching || !s.bands.length;
  sel.hidden = !s.bands.length;
  $("bandHint").textContent = s.bands.length ? "" : (!s.connected ? "Not connected"
    : s.locked ? `${s.radio.band || "—"} · band buttons can't be read while the screen is locked`
    : "");

  const t = $("tune");
  t.className = "btn " + (s.tune.on ? "solid-danger" : "");
  t.innerHTML = s.tune.on ? icon.stop + "Stop Tuning" : icon.fork + (s.tune.autotuning ? "Autotuning…" : "Tune");
  t.disabled = !can || !s.connected || (!s.tune.on && (tx || s.tune.autotuning));
  $("autotune").disabled = !can || !s.connected || tx || s.tune.on || s.tune.autotuning;
  $("tuneHint").textContent = s.tune.on
    ? `Transmitting a steady tone at ${s.radio.txDF} Hz · stops by itself in ${Math.floor(s.tune.left / 60)}:${String(s.tune.left % 60).padStart(2, "0")}`
    : (s.running ? "Stops the automation first. " : "") + "Tune: a steady tone for adjusting power, 2 minutes at most. Autotune: the radio's antenna tuner.";

  $("tSession").textContent = s.counts.session;
  $("tSessionD").textContent = s.counts.sessionSplit;
  $("tHour").textContent = s.counts.lastHour;
  $("tToday").textContent = s.counts.today;
  $("tCountries").textContent = s.counts.countries;

  const rq = $("recentQ"); rq.replaceChildren();
  if (!s.session.length) rq.append(el("div", "empty", "Contacts you log this session appear here."));
  for (const q of s.session.slice(0, 6)) rq.append(qsoRow(q, true));
  renderEvents($("recentE"), s.events, 7);
}

function qsoRow(q, local) {
  const r = el("div", "qso");
  r.append(el("div", "c", q.call), el("div", "r", (q.band || "") + "  " + (local ? hm(q.time) : utcShort(q.time))));
  const bits = [q.country || q.grid, q.grid && q.country ? q.grid : "", q.sent || q.rcvd ? `${q.sent || "–"} / ${q.rcvd || "–"}` : ""].filter(Boolean);
  r.append(el("div", "s", bits.join(" · ")), el("div", "r", q.mi != null ? q.mi.toLocaleString() + " mi" : ""));
  return r;
}

function renderEvents(box, evs, n) {
  box.replaceChildren();
  if (!evs.length) { box.append(el("div", "empty", "Nothing yet.")); return; }
  for (const e of evs.slice(0, n)) { const r = el("div", "ev"); r.append(el("time", null, hm(e.time)), el("div", null, e.text)); box.append(r); }
}

function renderDecodes() {
  if (!S) return;
  const box = $("decodes"); box.replaceChildren();
  let list = S.decodes;
  if (decFilter === "rx") list = list.filter(d => d.nearRx || d.kind === "toMe" || d.kind === "mine");
  if (decFilter === "cq") list = list.filter(d => d.kind === "cq");
  if (!list.length) { box.append(el("div", "empty", "No decodes yet.")); return; }
  let last = null;
  for (const d of list) {
    if (d.utc !== last) { box.append(el("div", "sep", d.utc.slice(0, 2) + ":" + d.utc.slice(2, 4) + ":" + d.utc.slice(4, 6) + " UTC · " + d.band)); last = d.utc; }
    const r = el("div", "l k-" + d.kind + (d.worked ? " worked" : ""));
    r.append(el("span", "faint", d.snr == null ? "Tx" : (d.snr > 0 ? "+" : "") + d.snr), el("span", "faint", d.dt == null ? "" : d.dt.toFixed(1)),
             el("span", "faint", String(d.df)));
    const m = el("span", "m", d.message);
    if (d.newCountry) m.append(el("span", "tag", "NEW"));
    r.append(m);
    box.append(r);
  }
}

function renderLog() {
  if (!S) return;
  const q = $("logSearch").value.trim().toUpperCase();
  const today = new Date().toISOString().slice(0, 10);
  let list = logScope === "session" ? S.session : logScope === "today" ? S.log.filter(x => utcDay(x.time) === today) : S.log;
  if (q) list = list.filter(x => [x.call, x.country, x.grid, x.band].some(v => (v || "").toUpperCase().includes(q)));
  $("logTitle").textContent = { session: "This session", today: "Today (UTC)", all: "All QSOs" }[logScope];
  $("logCount").textContent = list.length + (list.length === 1 ? " QSO" : " QSOs");
  const box = $("log"); box.replaceChildren();
  if (!list.length) { box.append(el("div", "empty", q ? "No matches." : "No QSOs here yet.")); return; }
  for (const x of list.slice(0, 500)) box.append(qsoRow(x, logScope === "session"));
}

function bars(box, items, labelKey) {
  box.replaceChildren();
  if (!items.length) { box.append(el("div", "empty", "No data yet.")); return; }
  const max = Math.max(...items.map(i => i.count), 1);
  for (const i of items) {
    const r = el("div", "bar"), t = el("div", "t"), f = el("i");
    f.style.width = (100 * i.count / max) + "%"; t.append(f);
    r.append(el("span", "lbl", i[labelKey]), t, el("span", "n", String(i.count)));
    box.append(r);
  }
}
function cols(box, values) {
  box.replaceChildren();
  const max = Math.max(...values, 1);
  for (const v of values) { const c = el("i", v ? "" : "zero"); c.style.height = Math.max(2, 100 * v / max) + "%"; c.title = String(v); box.append(c); }
}
function renderStats() {
  const st = S.stats;
  $("sTotal").textContent = st.total; $("sToday").textContent = st.today; $("s7").textContent = st.last7;
  $("sEnt").textContent = st.entities; $("sGrids").textContent = st.grids + " grids";
  cols($("perDay"), st.perDay.map(d => d.count));
  $("dayFrom").textContent = st.perDay.length ? st.perDay[0].day.slice(5).replace("-", "/") : "";
  $("dayTo").textContent = st.perDay.length ? "Today" : "";
  bars($("byBand"), st.byBand, "label");
  bars($("topC"), st.topCountries, "label");
  bars($("conts"), st.continents, "label");
  const hours = Array.from({ length: 24 }, (_, h) => (st.byHour.find(x => Number(x.label) === h) || { count: 0 }).count);
  cols($("byHour"), hours);
  $("bestCard").hidden = !st.best;
  if (st.best) { const b = $("best"); b.replaceChildren(qsoRow(st.best, false)); }
}

// The radio's antenna tuner, or QSO Studio's steady Tune tone: live SWR, big enough to read
// from across the yard; then the result for a while after.
function renderTuner(s) {
  const card = $("tunerCard"), t = s.tune;
  const live = t.autotuning || t.on;
  card.hidden = !live && !t.result;
  if (card.hidden) return;
  card.className = "card tuner" + (live ? " live" : t.resultWarn ? "" : " ok");
  $("tunerIcon").innerHTML = icon.fork;
  const swr = t.swr > 0 ? t.swr.toFixed(1) : "–";
  if (t.autotuning) {
    $("tunerTitle").textContent = t.tuner + "…";
    $("tunerText").textContent = t.seconds + " s · QSO Studio won't transmit until it's done";
  } else if (t.on) {
    $("tunerTitle").textContent = "Tune: steady tone";
    $("tunerText").textContent = `${s.radio.txDF} Hz` + (t.po >= 0 ? ` · PO ${t.po}%` : "")
      + ` · stops in ${Math.floor(t.left / 60)}:${String(t.left % 60).padStart(2, "0")}`;
  } else {
    $("tunerTitle").textContent = t.result;
    $("tunerText").textContent = t.resultWarn ? "The SWR is still high: check the antenna" : "Ready";
  }
  $("tunerSWR").innerHTML = live || t.resultSWR > 0
    ? `<b>${live ? swr : t.resultSWR.toFixed(1)}</b><span>SWR</span>` : "";
}

async function refresh() {
  try {
    const r = await fetch("/api/state", { cache: "no-store", headers: { "X-QSOStudio-Key": key() } });
    render(await r.json());
  } catch {
    $("conn").className = "conn bad";
    $("connText").textContent = "Can't reach QSO Studio";
  }
}
refresh();
// Every 2.5 s; every second while tuning (to watch the SWR).
let lastRefresh = 0;
setInterval(() => {
  if (document.hidden) return;
  const fast = S && S.tune && (S.tune.on || S.tune.autotuning);
  if (fast || Date.now() - lastRefresh >= 2400) { lastRefresh = Date.now(); refresh(); }
}, 1000);
document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
</script>
</body>
</html>
"""#
}

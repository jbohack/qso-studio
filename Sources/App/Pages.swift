import SwiftUI
import Charts

// MARK: - Log

struct LogPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        let rows = c.scopedEntries
        VStack(spacing: 0) {
            HStack {
                Picker("Show", selection: $c.logScope) {
                    ForEach(LogScope.allCases) { Text($0.title).tag($0) }
                }
                .pickerStyle(.segmented).labelsHidden().frame(width: 280)
                Spacer()
                Text("\(rows.count) QSO\(rows.count == 1 ? "" : "s")").foregroundStyle(.secondary)
                Button { c.reloadLog() } label: { Image(systemName: "arrow.clockwise") }
                    .help("Reload the logs")
            }
            .padding(.horizontal, 16).padding(.vertical, 10)
            Divider()
            LogTable(rows: rows).equatable()
                .overlay {
                    if rows.isEmpty {
                        ContentUnavailableView(c.logScope == .session ? "No QSOs This Session" : "No QSOs",
                                               systemImage: "list.bullet.rectangle",
                                               description: Text("Your logged contacts appear here."))
                    }
                }
        }
    }

    private static let timeFormat: DateFormatter = {
        let f = DateFormatter()
        f.timeZone = TimeZone(identifier: "UTC")
        f.dateFormat = "yyyy-MM-dd HH:mm"
        return f
    }()

    static func time(_ d: Date) -> String { timeFormat.string(from: d) }

    /// Always in miles.
    static func distance(_ km: Double) -> String {
        Measurement(value: km, unit: UnitLength.kilometers).converted(to: .miles)
            .formatted(.measurement(width: .abbreviated, usage: .asProvided, numberFormatStyle: .number.precision(.fractionLength(0))))
    }
}

/// The log table, redrawn only when its rows change: a log runs to thousands of QSOs, and the
/// page body runs on every Station change.
private struct LogTable: View, Equatable {
    let rows: [LogEntry]

    static func == (a: Self, b: Self) -> Bool {
        // Every shown field, not just the id: a reload can fill in a grid or report.
        a.rows.count == b.rows.count && zip(a.rows, b.rows).allSatisfy { x, y in
            x.id == y.id && x.grid == y.grid && x.mode == y.mode && x.sent == y.sent && x.rcvd == y.rcvd
                && x.entity == y.entity && x.km == y.km
        }
    }

    var body: some View {
        Table(rows) {
            TableColumn("Time (UTC)") { e in Text(LogPage.time(e.date)).monospacedDigit().foregroundStyle(.secondary) }
                .width(min: 110, ideal: 120)
            TableColumn("Call") { e in Text(e.call).fontWeight(.semibold) }
                .width(min: 70, ideal: 85)
            TableColumn("Country") { e in Text(e.entity?.name ?? "—") }
                .width(min: 90, ideal: 140)
            TableColumn("Grid") { e in Text(e.grid) }
                .width(min: 40, ideal: 50)
            TableColumn("Band") { e in Text(e.band) }
                .width(min: 40, ideal: 48)
            TableColumn("Mode") { e in Text(e.mode) }
                .width(min: 36, ideal: 44)
            TableColumn("Sent") { e in Text(e.sent).monospacedDigit() }
                .width(min: 34, ideal: 40)
            TableColumn("Rcvd") { e in Text(e.rcvd).monospacedDigit() }
                .width(min: 34, ideal: 40)
            TableColumn("Distance") { e in Text(e.km.map(LogPage.distance) ?? "—").monospacedDigit() }
                .width(min: 60, ideal: 80)
        }
    }
}

// MARK: - Statistics

struct StatsPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        let st = c.stats
        ScrollView {
            if st.total == 0 {
                ContentUnavailableView("No QSOs Logged", systemImage: "chart.bar.xaxis",
                                       description: Text("Statistics come from your log."))
                    .padding(.top, 80)
            } else {
                VStack(alignment: .leading, spacing: 16) {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), spacing: 12)], spacing: 12) {
                        StatTile(title: "Total QSOs", value: "\(st.total)", detail: "in your logs", symbol: "number")
                        StatTile(title: "Today", value: "\(st.today)", detail: "UTC", symbol: "calendar")
                        StatTile(title: "Last 7 days", value: "\(st.last7)", detail: "QSOs", symbol: "calendar.badge.clock")
                        StatTile(title: "Countries", value: "\(st.entities)", detail: "DXCC entities", symbol: "globe.americas")
                        StatTile(title: "Continents", value: "\(st.continents.count) of 6",
                                 detail: st.continents.map(\.label).prefix(3).joined(separator: ", "), symbol: "globe")
                        StatTile(title: "Grids", value: "\(st.grids)", detail: "4-character squares", symbol: "square.grid.3x3")
                        StatTile(title: "Best DX", value: st.best?.km.map(LogPage.distance) ?? "—",
                                 detail: st.best.map { "\($0.call) · \($0.entity?.name ?? $0.grid)" }, symbol: "location")
                    }

                    Card(title: "QSOs per day", trailing: AnyView(Text("Last \(st.perDay.count) days, UTC").font(.caption).foregroundStyle(.secondary))) {
                        Chart(st.perDay) { d in
                            BarMark(x: .value("Day", d.day, unit: .day), y: .value("QSOs", d.count))
                                .foregroundStyle(Color.accentColor)
                                .cornerRadius(3)
                        }
                        .chartXAxis {
                            AxisMarks(values: .automatic(desiredCount: 6)) { _ in
                                AxisValueLabel(format: .dateTime.month(.abbreviated).day(), centered: true)
                            }
                        }
                        .chartYAxis { AxisMarks { _ in AxisGridLine().foregroundStyle(.separator); AxisValueLabel() } }
                        .frame(height: 170)
                    }

                    HStack(alignment: .top, spacing: 12) {
                        Card(title: "By band") { horizontalBars(st.byBand) }
                        Card(title: "By continent") { horizontalBars(st.continents) }
                    }

                    HStack(alignment: .top, spacing: 12) {
                        Card(title: "Hour of day", trailing: AnyView(Text("UTC").font(.caption).foregroundStyle(.secondary))) {
                            Chart(st.byHour) { h in
                                BarMark(x: .value("Hour", Int(h.label) ?? 0), y: .value("QSOs", h.count), width: .fixed(7))
                                    .foregroundStyle(Color.accentColor)
                                    .cornerRadius(2)
                            }
                            .chartXScale(domain: -0.5...23.5)
                            .chartXAxis {
                                AxisMarks(values: [0, 6, 12, 18, 23]) { v in
                                    AxisValueLabel { Text(String(format: "%02d:00", v.as(Int.self) ?? 0)) }
                                }
                            }
                            .chartYAxis { AxisMarks { _ in AxisGridLine().foregroundStyle(.separator); AxisValueLabel() } }
                            .frame(height: 170)
                        }
                        Card(title: "Top countries") { horizontalBars(st.topCountries) }
                    }

                    session
                }
                .padding(20)
                .frame(maxWidth: 1200)
                .frame(maxWidth: .infinity)
            }
        }
    }

    /// Single-series horizontal bars with direct count labels (one hue, no legend).
    private func horizontalBars(_ data: [Count]) -> some View {
        let top = Double(data.map(\.count).max() ?? 1)
        return VStack(alignment: .leading, spacing: 8) {
            ForEach(data) { d in
                HStack(spacing: 10) {
                    Text(d.label).font(.callout).lineLimit(1).truncationMode(.tail)
                        .frame(width: 130, alignment: .leading)
                    GeometryReader { g in
                        RoundedRectangle(cornerRadius: 3, style: .continuous)
                            .fill(Color.accentColor)
                            .frame(width: max(3, g.size.width * Double(d.count) / top))
                            .frame(maxHeight: .infinity, alignment: .center)
                    }
                    .frame(height: 12)
                    Text("\(d.count)").font(.callout).foregroundStyle(.secondary).monospacedDigit()
                        .frame(width: 36, alignment: .trailing)
                }
            }
        }
    }

    private var session: some View {
        Card(title: "This session") {
            Grid(alignment: .leading, horizontalSpacing: 24, verticalSpacing: 8) {
                row("Started", c.sessionStart.formatted(date: .omitted, time: .shortened))
                row("Running for", Duration.seconds(Date().timeIntervalSince(c.sessionStart))
                        .formatted(.units(allowed: [.hours, .minutes], width: .abbreviated)))
                row("QSOs logged", "\(c.qsos.count)  (\(c.runQSOs) calling CQ, \(c.huntQSOs) hunting, "
                    + "\(c.manualQSOs) by hand)")
                row("Last hour", "\(c.lastHourQSOs) QSOs")
                row("Stations answered", c.answersSent == 0 ? "—"
                    : "\(c.answersSent), \(Int((Double(c.huntQSOs) / Double(c.answersSent) * 100).rounded()))% logged")
            }
            .font(.callout)
        }
    }

    private func row(_ k: String, _ v: String) -> some View {
        GridRow {
            Text(k).foregroundStyle(.secondary)
            Text(v).monospacedDigit()
        }
    }
}

// MARK: - Activity

struct ActivityPage: View {
    @EnvironmentObject var c: Station

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(c.events) { e in
                    HStack(alignment: .firstTextBaseline, spacing: 12) {
                        Text(e.time, format: .dateTime.hour().minute().second())
                            .foregroundStyle(.secondary).monospacedDigit()
                            .frame(width: 90, alignment: .leading)
                        Text(c.redact(e.text)).textSelection(.enabled)
                        Spacer(minLength: 0)
                    }
                    .font(.callout)
                    .padding(.horizontal, 20).padding(.vertical, 5)
                    Divider().padding(.leading, 20)
                }
            }
            .padding(.vertical, 8)
        }
        .toolbar {
            ToolbarItem {
                Button {
                    let text = c.events.reversed().map {
                        "\($0.time.formatted(date: .omitted, time: .standard))  \($0.text)"
                    }.joined(separator: "\n")
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(text, forType: .string)
                } label: { Label("Copy", systemImage: "doc.on.doc") }
                .help("Copy the activity log")
            }
        }
    }
}

// MARK: - Settings


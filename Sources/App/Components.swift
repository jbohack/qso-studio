import SwiftUI

// Building blocks shared with QSO Pilot, so the two apps look the same.

struct RightClick: NSViewRepresentable {
    let action: () -> Void

    final class Catcher: NSView {
        var action: () -> Void = {}
        override func hitTest(_ point: NSPoint) -> NSView? {
            guard let e = NSApp.currentEvent else { return nil }
            let right = e.type == .rightMouseDown || e.type == .rightMouseUp
            let ctrl = (e.type == .leftMouseDown || e.type == .leftMouseUp) && e.modifierFlags.contains(.control)
            return right || ctrl ? super.hitTest(point) : nil
        }
        override func rightMouseDown(with event: NSEvent) { action() }
        override func mouseDown(with event: NSEvent) {
            if event.modifierFlags.contains(.control) { action() }
        }
        override func menu(for event: NSEvent) -> NSMenu? { nil }
    }

    func makeNSView(context: Context) -> Catcher { let v = Catcher(); v.action = action; return v }
    func updateNSView(_ v: Catcher, context: Context) { v.action = action }
}


struct Card<Content: View>: View {
    var title: String? = nil
    var trailing: AnyView? = nil
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if title != nil || trailing != nil {
                HStack {
                    if let title { Text(title).font(.headline) }
                    Spacer()
                    trailing
                }
            }
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(.separator.opacity(0.6)))
    }
}

struct StatTile: View {
    let title: String
    let value: String
    var detail: String? = nil
    var symbol: String? = nil

    var body: some View {
        Card {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 5) {
                    if let symbol { Image(systemName: symbol).foregroundStyle(.secondary) }
                    Text(title).font(.subheadline).foregroundStyle(.secondary)
                }
                Text(value).font(.system(size: 26, weight: .semibold, design: .rounded)).monospacedDigit()
                    .lineLimit(1).minimumScaleFactor(0.6)
                Text(detail ?? " ").font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
        }
    }
}

struct Notice<Actions: View>: View {
    let symbol: String
    let tint: Color
    let title: String
    let text: String
    @ViewBuilder let actions: () -> Actions

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: symbol).font(.title2).foregroundStyle(tint)
            VStack(alignment: .leading, spacing: 4) {
                Text(title).fontWeight(.semibold)
                Text(text).font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 8)
            HStack { actions() }
        }
        .padding(14)
        .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}

enum Hue {
    static let callingMe = Color(red: 0xE0 / 255, green: 0x7C / 255, blue: 0x0A / 255)
    static let cq = Color(red: 0x2F / 255, green: 0xA8 / 255, blue: 0x66 / 255)
    static let other = Color(red: 0x3A / 255, green: 0x86 / 255, blue: 0xFF / 255)

    static func of(_ k: DecodeRow.Kind) -> Color {
        switch k { case .cq: cq; case .toMe: callingMe; case .mine: .accentColor; case .other: other }
    }
}

/// The call sign filter shared by CQs Now, Band Activity and the Call Roster.
struct CallFilterField: View {
    @EnvironmentObject var c: Station
    var width: CGFloat = 130

    var body: some View {
        let on = !c.callFilterKey.isEmpty
        HStack(spacing: 4) {
            Image(systemName: "magnifyingglass").font(.caption).foregroundStyle(on ? Color.accentColor : .secondary)
            TextField("Call sign", text: $c.callFilter).textFieldStyle(.plain).font(.callout).autocorrectionDisabled()
            if on {
                Button { c.callFilter = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).foregroundStyle(.secondary).help("Show everyone")
            }
        }
        .padding(.horizontal, 7).padding(.vertical, 3)
        .frame(width: width)
        .background(Color.secondary.opacity(0.12), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(on ? Color.accentColor.opacity(0.7) : .clear))
        .help("Show only stations whose call contains this (any part: K1ABC, VK, /P). Filters CQs Now, Band Activity and the Call Roster.")
    }
}

/// A rounded panel with a header, for content that runs to its edges (lists, charts, the map).
struct Panel<Content: View>: View {
    let title: String
    var trailing: AnyView? = nil
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(title).font(.headline)
                Spacer()
                trailing
            }
            .padding(.horizontal, 14).padding(.vertical, 9)
            Divider()
            content()
        }
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(.separator.opacity(0.6)))
    }
}

// MARK: - Live page

/// Live dashboard: what WSJT-X hears right now. Numbers, the map, a waterfall-style frequency

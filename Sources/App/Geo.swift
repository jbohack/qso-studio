import Foundation
import CoreLocation

enum Geo {
    static func coordinate(grid: String) -> CLLocationCoordinate2D? {
        guard let c = Maidenhead.coordinate(grid) else { return nil }
        return CLLocationCoordinate2D(latitude: c.lat, longitude: c.lon)
    }

    /// Where to draw a station: its grid's center, nudged by a fixed per-call offset inside a
    /// 4-character square so stations in the same square don't stack. Same call, same spot.
    static func place(call: String, grid: String) -> CLLocationCoordinate2D? {
        guard let c = coordinate(grid: grid) else { return nil }
        guard grid.count == 4 else { return c }
        let h = Calls.clean(call).unicodeScalars.reduce(UInt32(7)) { ($0 &* 31) &+ $1.value }
        let dx = Double(h % 100) / 100 - 0.5, dy = Double((h / 100) % 100) / 100 - 0.5
        return CLLocationCoordinate2D(latitude: c.latitude + dy * 0.8, longitude: c.longitude + dx * 1.6)
    }

    static func isGrid(_ s: String) -> Bool { Locator.isGrid(s) }

    /// Initial great-circle bearing from a to b, degrees from true north.
    static func bearing(_ a: CLLocationCoordinate2D, _ b: CLLocationCoordinate2D) -> Double {
        let r = Double.pi / 180
        let y = sin((b.longitude - a.longitude) * r) * cos(b.latitude * r)
        let x = cos(a.latitude * r) * sin(b.latitude * r)
            - sin(a.latitude * r) * cos(b.latitude * r) * cos((b.longitude - a.longitude) * r)
        return (atan2(y, x) / r + 360).truncatingRemainder(dividingBy: 360)
    }

    static func distanceKm(_ a: CLLocationCoordinate2D, _ b: CLLocationCoordinate2D) -> Double {
        Maidenhead.distanceKm((a.latitude, a.longitude), (b.latitude, b.longitude))
    }

    /// A GridTracker-style path: the great circle from a to b, bowed toward the pole so it reads
    /// as an arc on the map.
    static func arc(_ a: CLLocationCoordinate2D, _ b: CLLocationCoordinate2D,
                    bow: Double = 0.16, steps: Int = 64) -> [CLLocationCoordinate2D] {
        let r = Double.pi / 180
        func vec(_ c: CLLocationCoordinate2D) -> (Double, Double, Double) {
            (cos(c.latitude * r) * cos(c.longitude * r), cos(c.latitude * r) * sin(c.longitude * r), sin(c.latitude * r))
        }
        let p = vec(a)
        var q = vec(b)
        // Antipodes: every great circle joins them and the slerp below divides by ~0 (a zigzag
        // across the map). Moving b by 0.1° picks one.
        if p.0 * q.0 + p.1 * q.1 + p.2 * q.2 < -0.999999 {
            q = vec(CLLocationCoordinate2D(latitude: b.latitude + (b.latitude > 0 ? -0.1 : 0.1), longitude: b.longitude))
        }
        let dot = max(-1, min(1, p.0 * q.0 + p.1 * q.1 + p.2 * q.2))
        let omega = acos(dot)
        // Straight-line length in map degrees (longitude unwrapped), for the size of the bow.
        var dLon = b.longitude - a.longitude
        if dLon > 180 { dLon -= 360 } else if dLon < -180 { dLon += 360 }
        let dLat = b.latitude - a.latitude
        let len = (dLon * dLon + dLat * dLat).squareRoot()
        // Perpendicular, pointing poleward (north in the northern hemisphere).
        var perp = len > 0 ? (-dLat / len, dLon / len) : (0, 0)          // (lon, lat)
        let poleward = (a.latitude + b.latitude) >= 0 ? 1.0 : -1.0
        if perp.1 * poleward < 0 { perp = (-perp.0, -perp.1) }

        var out: [CLLocationCoordinate2D] = []
        var prevLon = a.longitude
        for i in 0...steps {
            let t = Double(i) / Double(steps)
            var x: Double, y: Double, z: Double
            if omega < 1e-9 {
                (x, y, z) = p
            } else {
                let s0 = sin((1 - t) * omega) / sin(omega), s1 = sin(t * omega) / sin(omega)
                (x, y, z) = (s0 * p.0 + s1 * q.0, s0 * p.1 + s1 * q.1, s0 * p.2 + s1 * q.2)
            }
            var lat = atan2(z, (x * x + y * y).squareRoot()) / r
            var lon = atan2(y, x) / r
            // Keep longitude continuous so the line doesn't jump across the map.
            while lon - prevLon > 180 { lon -= 360 }
            while lon - prevLon < -180 { lon += 360 }
            prevLon = lon
            let k = sin(Double.pi * t) * min(len * bow, 6)       // long paths: the great circle already curves
            lon += perp.0 * k
            lat = max(-85, min(85, lat + perp.1 * k))
            out.append(CLLocationCoordinate2D(latitude: lat, longitude: lon))
        }
        return out
    }

    static func compass(_ deg: Double) -> String {
        let names = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"]
        guard deg.isFinite else { return "" }
        return names[(Int((deg.truncatingRemainder(dividingBy: 360) / 22.5).rounded()) + 16) % 16]   // negative too
    }
}


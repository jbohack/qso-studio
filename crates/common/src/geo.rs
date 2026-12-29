//! Maidenhead locators and great-circle geometry.

use crate::Calls;

/// "Oregon" for "OR".
pub fn us_state_name(code: &str) -> Option<&'static str> {
    US_STATES.iter().find(|(k, _)| *k == code).map(|(_, name)| *name)
}

/// With the District of Columbia and Puerto Rico.
pub const US_STATES: [(&str, &str); 52] = [
    ("AL", "Alabama"), ("AK", "Alaska"), ("AZ", "Arizona"), ("AR", "Arkansas"), ("CA", "California"), ("CO", "Colorado"),
    ("CT", "Connecticut"), ("DE", "Delaware"), ("DC", "District of Columbia"), ("FL", "Florida"), ("GA", "Georgia"),
    ("HI", "Hawaii"), ("ID", "Idaho"), ("IL", "Illinois"), ("IN", "Indiana"), ("IA", "Iowa"), ("KS", "Kansas"),
    ("KY", "Kentucky"), ("LA", "Louisiana"), ("ME", "Maine"), ("MD", "Maryland"), ("MA", "Massachusetts"),
    ("MI", "Michigan"), ("MN", "Minnesota"), ("MS", "Mississippi"), ("MO", "Missouri"), ("MT", "Montana"),
    ("NE", "Nebraska"), ("NV", "Nevada"), ("NH", "New Hampshire"), ("NJ", "New Jersey"), ("NM", "New Mexico"),
    ("NY", "New York"), ("NC", "North Carolina"), ("ND", "North Dakota"), ("OH", "Ohio"), ("OK", "Oklahoma"),
    ("OR", "Oregon"), ("PA", "Pennsylvania"), ("RI", "Rhode Island"), ("SC", "South Carolina"), ("SD", "South Dakota"),
    ("TN", "Tennessee"), ("TX", "Texas"), ("UT", "Utah"), ("VT", "Vermont"), ("VA", "Virginia"), ("WA", "Washington"),
    ("WV", "West Virginia"), ("WI", "Wisconsin"), ("WY", "Wyoming"), ("PR", "Puerto Rico"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coord {
    pub lat: f64,
    pub lon: f64,
}

impl Coord {
    pub fn new(lat: f64, lon: f64) -> Coord {
        Coord { lat, lon }
    }
}

pub struct Maidenhead;

impl Maidenhead {
    /// Center of a 4- or 6-character Maidenhead locator, in degrees.
    pub fn coordinate(raw: &str) -> Option<Coord> {
        let g: Vec<u8> = raw.bytes().take(6).collect();
        if g.len() < 4 {
            return None;
        }
        let (f0, f1) = (g[0] & 0xDF, g[1] & 0xDF);
        if !((65..=82).contains(&f0) && (65..=82).contains(&f1) && g[2].is_ascii_digit() && g[3].is_ascii_digit()) {
            return None;
        }
        let (s0, s1) = ((g[2] - 48) as f64, (g[3] - 48) as f64);
        let mut lon = (f0 - 65) as f64 * 20.0 - 180.0 + s0 * 2.0;
        let mut lat = (f1 - 65) as f64 * 10.0 - 90.0 + s1;
        let sub = if g.len() >= 6 { Some((g[4] & 0xDF, g[5] & 0xDF)) } else { None };
        match sub {
            Some((a, b)) if (65..=88).contains(&a) && (65..=88).contains(&b) => {
                lon += (a - 65) as f64 * (5.0 / 60.0) + 2.5 / 60.0;
                lat += (b - 65) as f64 * (2.5 / 60.0) + 1.25 / 60.0;
            }
            _ => {
                lon += 1.0;
                lat += 0.5;
            }
        }
        Some(Coord { lat, lon })
    }

    pub fn distance_km(a: Coord, b: Coord) -> f64 {
        let r = 6371.0;
        let rad = std::f64::consts::PI / 180.0;
        let d_lat = (b.lat - a.lat) * rad;
        let d_lon = (b.lon - a.lon) * rad;
        let h = (d_lat / 2.0).sin().powi(2) + (a.lat * rad).cos() * (b.lat * rad).cos() * (d_lon / 2.0).sin().powi(2);
        2.0 * r * h.sqrt().min(1.0).asin()
    }
}

pub struct Geo;

impl Geo {
    pub fn coordinate(grid: &str) -> Option<Coord> {
        Maidenhead::coordinate(grid)
    }

    /// Where to draw a station: its grid's center, nudged by a fixed per-call offset inside a
    /// 4-character square so stations in the same square don't stack. Same call, same spot.
    pub fn place(call: &str, grid: &str) -> Option<Coord> {
        let c = Self::coordinate(grid)?;
        if grid.chars().count() != 4 {
            return Some(c);
        }
        let h = Calls::clean(call).chars().fold(7u32, |h, ch| h.wrapping_mul(31).wrapping_add(ch as u32));
        let dx = (h % 100) as f64 / 100.0 - 0.5;
        let dy = ((h / 100) % 100) as f64 / 100.0 - 0.5;
        Some(Coord { lat: c.lat + dy * 0.8, lon: c.lon + dx * 1.6 })
    }

    /// Initial great-circle bearing from a to b, degrees from true north.
    pub fn bearing(a: Coord, b: Coord) -> f64 {
        let r = std::f64::consts::PI / 180.0;
        let y = ((b.lon - a.lon) * r).sin() * (b.lat * r).cos();
        let x = (a.lat * r).cos() * (b.lat * r).sin() - (a.lat * r).sin() * (b.lat * r).cos() * ((b.lon - a.lon) * r).cos();
        (y.atan2(x) / r + 360.0) % 360.0
    }

    pub fn distance_km(a: Coord, b: Coord) -> f64 {
        Maidenhead::distance_km(a, b)
    }

    /// A GridTracker-style path: the great circle from a to b, bowed toward the pole so it reads
    /// as an arc on the map.
    pub fn arc(a: Coord, b: Coord, bow: f64, steps: usize) -> Vec<Coord> {
        // Zero steps would divide 0 by 0 below and give NaN points.
        let steps = steps.max(1);
        let r = std::f64::consts::PI / 180.0;
        let vec = |c: Coord| ((c.lat * r).cos() * (c.lon * r).cos(), (c.lat * r).cos() * (c.lon * r).sin(), (c.lat * r).sin());
        let p = vec(a);
        let mut q = vec(b);
        // Antipodes: every great circle joins them. Moving b by 0.1° picks one.
        if p.0 * q.0 + p.1 * q.1 + p.2 * q.2 < -0.999999 {
            q = vec(Coord { lat: b.lat + if b.lat > 0.0 { -0.1 } else { 0.1 }, lon: b.lon });
        }
        let dot = (p.0 * q.0 + p.1 * q.1 + p.2 * q.2).clamp(-1.0, 1.0);
        let omega = dot.acos();
        let mut d_lon = b.lon - a.lon;
        if d_lon > 180.0 {
            d_lon -= 360.0
        } else if d_lon < -180.0 {
            d_lon += 360.0
        }
        let d_lat = b.lat - a.lat;
        let len = (d_lon * d_lon + d_lat * d_lat).sqrt();
        // Perpendicular, pointing poleward. (lon, lat)
        let mut perp = if len > 0.0 { (-d_lat / len, d_lon / len) } else { (0.0, 0.0) };
        let poleward = if a.lat + b.lat >= 0.0 { 1.0 } else { -1.0 };
        if perp.1 * poleward < 0.0 {
            perp = (-perp.0, -perp.1);
        }
        let mut out = Vec::with_capacity(steps + 1);
        let mut prev_lon = a.lon;
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            let (x, y, z) = if omega < 1e-9 {
                p
            } else {
                let s0 = ((1.0 - t) * omega).sin() / omega.sin();
                let s1 = (t * omega).sin() / omega.sin();
                (s0 * p.0 + s1 * q.0, s0 * p.1 + s1 * q.1, s0 * p.2 + s1 * q.2)
            };
            let mut lat = z.atan2((x * x + y * y).sqrt()) / r;
            let mut lon = y.atan2(x) / r;
            while lon - prev_lon > 180.0 {
                lon -= 360.0
            }
            while lon - prev_lon < -180.0 {
                lon += 360.0
            }
            prev_lon = lon;
            let k = (std::f64::consts::PI * t).sin() * (len * bow).min(6.0);
            lon += perp.0 * k;
            lat = (lat + perp.1 * k).clamp(-85.0, 85.0);
            out.push(Coord { lat, lon });
        }
        out
    }

    pub fn compass(deg: f64) -> &'static str {
        const NAMES: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
        if !deg.is_finite() {
            return "";
        }
        let i = ((deg % 360.0) / 22.5).round() as i64;
        NAMES[((i + 16) % 16) as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grids() {
        let c = Maidenhead::coordinate("FN42").unwrap();
        assert!((c.lat - 42.5).abs() < 1e-9 && (c.lon + 71.0).abs() < 1e-9);
        let d = Maidenhead::coordinate("fn42aa").unwrap();
        assert!((d.lat - (42.0 + 1.25 / 60.0)).abs() < 1e-9);
        assert!(Maidenhead::coordinate("ZZ00").is_none());
        let km = Geo::distance_km(Maidenhead::coordinate("FN42").unwrap(), Maidenhead::coordinate("JN58").unwrap());
        assert!((5800.0..6300.0).contains(&km));
        assert_eq!(Geo::compass(359.0), "N");
        assert_eq!(Geo::compass(-90.0), "W");
        assert_eq!(Geo::arc(c, d, 0.16, 64).len(), 65);
        let zero_steps = Geo::arc(c, Maidenhead::coordinate("DM79").unwrap(), 0.16, 0);
        assert_eq!(zero_steps.len(), 2);
        assert!(zero_steps.iter().all(|p| p.lat.is_finite() && p.lon.is_finite()));
    }
}

//! Formatting shared by the web pages (LogPage.distance and the DateFormatters in the Swift app).

use chrono::{Local, TimeZone, Utc};

/// "1,086 mi" (miles, with a thousands separator, as the Swift app shows in en_US).
/// One formatter for every page (the log's, so a QSO reads the same everywhere).
pub fn distance(km: f64) -> String {
    qso_data::util::distance_text(km)
}

pub fn group(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// A UTC time with a chrono format string.
pub fn utc(t: f64, f: &str) -> String {
    Utc.timestamp_opt(t.floor() as i64, 0).single().map(|d| d.format(f).to_string()).unwrap_or_default()
}

/// A local time with a chrono format string.
pub fn local(t: f64, f: &str) -> String {
    Local.timestamp_opt(t.floor() as i64, 0).single().map(|d| d.format(f).to_string()).unwrap_or_default()
}

/// A short local time ("3:07 PM" or "15:07", as the system shows it; 24-hour unless the locale
/// says otherwise is not knowable portably, so 24-hour outside the US).
pub fn short_time(t: f64) -> String {
    local(t, "%H:%M")
}

/// The start of the UTC day containing `t`.
pub fn utc_midnight(t: f64) -> f64 {
    (t / 86_400.0).floor() * 86_400.0
}

/// ISO 8601, UTC ("2026-12-10T03:00:00Z").
pub fn iso(t: f64) -> String {
    utc(t, "%Y-%m-%dT%H:%M:%SZ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats() {
        assert_eq!(super::distance(1747.7), "1,086 mi");
        assert_eq!(super::group(1234567), "1,234,567");
        assert_eq!(super::utc_midnight(86_400.0 * 3.5), 86_400.0 * 3.0);
        assert_eq!(super::iso(0.0), "1970-01-01T00:00:00Z");
    }
}

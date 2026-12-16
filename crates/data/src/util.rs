//! Small shared helpers: HTTP GETs, the date and distance formats the pages show, and JSON numbers
//! (whole values without ".0", NaN and infinity as null).

use chrono::{DateTime, Local, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;

/// The User-Agent of every request: the app's name and version, nothing about the user. Services
/// such as Nominatim ask for an identifiable client, and a version lets them tell releases apart.
pub const USER_AGENT: &str = concat!("QSO Studio/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq)]
pub enum HttpError {
    /// The server answered, with something other than 200.
    Status(u16),
    /// No answer (offline, DNS, TLS, timeout), or the body couldn't be read.
    Transport(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Status(c) => write!(f, "HTTP {c}"),
            HttpError::Transport(e) => f.write_str(e),
        }
    }
}

/// A blocking GET (no caching), its body if the status is 200.
pub fn http_get(url: &str, timeout: Duration) -> Result<Vec<u8>, HttpError> {
    let agent = ureq::AgentBuilder::new().timeout(timeout).user_agent(USER_AGENT).build();
    let resp = match agent.get(url).set("Cache-Control", "no-cache").call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(HttpError::Status(code)),
        Err(e) => return Err(HttpError::Transport(e.to_string())),
    };
    if resp.status() != 200 {
        return Err(HttpError::Status(resp.status()));
    }
    let mut body = Vec::new();
    resp.into_reader()
        .take(64 << 20)
        .read_to_end(&mut body)
        .map_err(|e| HttpError::Transport(e.to_string()))?;
    Ok(body)
}

fn utc(t: f64) -> DateTime<Utc> {
    Utc.timestamp_opt(t.floor() as i64, 0).single().unwrap_or_default()
}

fn local(t: f64) -> DateTime<Local> {
    Local.timestamp_opt(t.floor() as i64, 0).single().unwrap_or_else(|| utc(0.0).with_timezone(&Local))
}

/// Midnight UTC of the day containing `t`.
pub fn start_of_utc_day(t: f64) -> f64 {
    (t / 86_400.0).floor() * 86_400.0
}

/// "2024-05-01 13:45", UTC (the log's times).
pub fn utc_date_time(t: f64) -> String {
    utc(t).format("%Y-%m-%d %H:%M").to_string()
}

/// "2024-05-01", UTC.
pub fn utc_day(t: f64) -> String {
    utc(t).format("%Y-%m-%d").to_string()
}

/// "2024-05-01T13:45:00Z" (ISO8601DateFormatter's default).
pub fn iso8601(t: f64) -> String {
    utc(t).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// "13:45", local time.
pub fn local_hhmm(t: f64) -> String {
    local(t).format("%H:%M").to_string()
}

/// "13:45:07", local time.
pub fn local_hhmmss(t: f64) -> String {
    local(t).format("%H:%M:%S").to_string()
}

/// A short local time, as en_US writes it: "3:45 PM".
pub fn short_time(t: f64) -> String {
    local(t).format("%-I:%M %p").to_string()
}

/// A distance, always in miles: "1,234 mi" (whole miles, rounded half to even, grouped).
pub fn distance_text(km: f64) -> String {
    let mi = (km / 1.609_344).round_ties_even();
    if !mi.is_finite() {
        return "—".into();
    }
    let digits = (mi.abs() as u64).to_string();
    let mut groups: Vec<&str> = Vec::new();
    let mut rest = digits.as_str();
    while rest.len() > 3 {
        let (head, tail) = rest.split_at(rest.len() - 3);
        groups.push(tail);
        rest = head;
    }
    groups.push(rest);
    groups.reverse();
    let grouped = groups.join(",");
    format!("{}{} mi", if mi < 0.0 { "-" } else { "" }, grouped)
}

/// A number for the page's JSON: whole values without ".0", and NaN or infinity as null.
pub fn num(v: f64) -> Value {
    if !v.is_finite() {
        Value::Null
    } else if v.fract() == 0.0 && v.abs() < 9.0e15 {
        Value::from(v as i64)
    } else {
        Value::from(v)
    }
}

/// Each word's first letter upper case, the rest lower case.
pub fn capitalized(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_word = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if in_word {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            in_word = true;
        } else {
            out.push(c);
            in_word = false;
        }
    }
    out
}

/// The first `n` characters.
pub(crate) fn prefix(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// "s" unless there's exactly one.
pub(crate) fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Where the user's own files are (TQSL's settings): HOME, or USERPROFILE on Windows.
pub(crate) fn home_dir() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// What an XML document says, as Foundation's XMLParser told its delegate: an element's start
/// (with its attributes), its text (entities resolved), its end. A self-closing element is a start
/// and an end.
pub(crate) enum XmlEvent<'a> {
    Start(&'a str, &'a HashMap<String, String>),
    Text(&'a str),
    End(&'a str),
}

/// Parses an XML document, `Err` if it isn't well-formed (where XMLParser's `parse()` failed).
pub(crate) fn parse_xml(bytes: &[u8], mut f: impl FnMut(XmlEvent)) -> Result<(), String> {
    use quick_xml::events::Event;
    let text = String::from_utf8_lossy(bytes);
    let mut r = quick_xml::Reader::from_str(&text);
    r.config_mut().trim_text(false);
    let attrs = |e: &quick_xml::events::BytesStart| -> Result<HashMap<String, String>, String> {
        let mut m = HashMap::new();
        for a in e.attributes() {
            let a = a.map_err(|e| e.to_string())?;
            let k = a.key.as_ref().to_string();
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?;
            m.insert(k, v.into_owned());
        }
        Ok(m)
    };
    loop {
        match r.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                f(XmlEvent::Start(&name, &attrs(&e)?));
            }
            Event::Empty(e) => {
                let name = e.name().as_ref().to_string();
                f(XmlEvent::Start(&name, &attrs(&e)?));
                f(XmlEvent::End(&name));
            }
            Event::End(e) => {
                let name = e.name().as_ref().to_string();
                f(XmlEvent::End(&name));
            }
            Event::Text(t) => f(XmlEvent::Text(&t.xml_content(quick_xml::XmlVersion::Implicit1_0))),
            Event::CData(t) => f(XmlEvent::Text(&t.into_inner())),
            Event::GeneralRef(g) => {
                let resolved: String = if g.is_char_ref() {
                    g.resolve_char_ref().map_err(|e| e.to_string())?.map(String::from).unwrap_or_default()
                } else {
                    let name = g.as_ref().to_string();
                    match quick_xml::escape::resolve_predefined_entity(&name) {
                        Some(s) => s.to_string(),
                        None => return Err(format!("unknown entity &{name};")),
                    }
                };
                f(XmlEvent::Text(&resolved));
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(distance_text(1.609_344 * 1234.4), "1,234 mi");
        assert_eq!(distance_text(1.609_344 * 2.5), "2 mi");
        assert_eq!(distance_text(1.609_344 * 1_000_000.0), "1,000,000 mi");
        assert_eq!(distance_text(10.0), "6 mi");
        assert_eq!(num(3600.0), Value::from(3600));
        assert_eq!(num(1.5), Value::from(1.5));
        assert_eq!(num(f64::NAN), Value::Null);
        assert_eq!(capitalized("MINOR STORM"), "Minor Storm");
        assert_eq!(capitalized("quiet"), "Quiet");
        assert_eq!(utc_date_time(1_714_571_100.0), "2024-05-01 13:45");
        assert_eq!(iso8601(1_714_571_100.0), "2024-05-01T13:45:00Z");
        assert_eq!(start_of_utc_day(1_714_571_100.0), 1_714_521_600.0);
        assert_eq!(prefix("ABCDEFGH", 6), "ABCDEF");
        assert_eq!(prefix("AB", 6), "AB");
        assert!(USER_AGENT.starts_with("QSO Studio/") && !USER_AGENT.contains('@'));
    }
}

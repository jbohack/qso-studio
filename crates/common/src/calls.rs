//! Call signs, locators, signal reports and CQ messages.

pub struct Calls;

#[derive(PartialEq)]
enum Place<'a> {
    // Letters alone can mean different places on opposite sides of the call.
    Prefix(&'a str),
    Suffix(&'a str),
}

impl Calls {
    /// The call sign filter as typed: upper case, letters, digits and "/" only.
    pub fn filter_key(typed: &str) -> String {
        typed
            .to_uppercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '/')
            .collect()
    }

    /// A station matches the filter when any part of its call, or of a call in its message,
    /// contains it (K1, VK, /P). Grids and reports in the message don't count.
    pub fn matches(key: &str, call: &str, message: &str) -> bool {
        if key.is_empty() || call.to_uppercase().contains(key) {
            return true;
        }
        message.to_uppercase().split(' ').filter(|t| !t.is_empty()).any(|t| {
            t.chars().count() >= 3
                && t.contains(key)
                && t.chars().any(|c| c.is_numeric())
                && t.chars().any(|c| c.is_alphabetic())
                && !Self::is_grid4_upper(t)
                && !t.starts_with('+')
                && !t.starts_with('-')
                && !t.starts_with("R+")
                && !t.starts_with("R-")
                && t != "RR73"
        })
    }

    fn is_grid4_upper(t: &str) -> bool {
        let c = t.as_bytes();
        c.len() == 4
            && (65..=82).contains(&c[0])
            && (65..=82).contains(&c[1])
            && c[2].is_ascii_digit()
            && c[3].is_ascii_digit()
    }

    /// Upper case, without the "<>" of a hashed call.
    pub fn clean(s: &str) -> String {
        if s.bytes().all(|b| b < 0x80 && b != b'<' && b != b'>' && !b.is_ascii_lowercase()) {
            return s.to_string();
        }
        s.to_uppercase().trim_matches(|c| c == '<' || c == '>').to_string()
    }

    /// Base callsign (drops /P, VE3/ etc.): the longest "/"-separated part shaped like a call.
    pub fn base(s: &str) -> String {
        Self::base_of_clean(&Self::clean(s)).to_owned()
    }

    fn base_of_clean(c: &str) -> &str {
        // The last of equal lengths wins (VP2V/K1AB).
        c.split('/').max_by_key(|p| (Self::is_whole(p), p.len())).unwrap_or(c)
    }

    /// Whether a part of a clean call is a call by itself: letters after its number, and a letter
    /// before (K1ABC, W9A, 9A1AA). VE3, 7OR, QRP and ANT aren't.
    pub fn is_whole(part: &str) -> bool {
        let number = part.trim_end_matches(|c: char| c.is_ascii_uppercase());
        number.len() < part.len() && number.bytes().any(|b| b.is_ascii_uppercase())
    }

    /// US-issued base calls, including those of Alaska, Hawaii and the territories.
    pub fn is_american(call: &str) -> bool {
        matches!(call.as_bytes(), [b'K' | b'N' | b'W', ..] | [b'A', b'A'..=b'L', ..])
    }

    /// A state signed after a US call, with or without its area digit.
    pub fn state_suffix<'a>(base: &str, part: &'a str) -> Option<(&'a str, &'static str)> {
        if !Self::is_american(base) {
            return None;
        }
        let code = if part == "6" { "CA" } else { part.strip_prefix(|c: char| c.is_ascii_digit()).unwrap_or(part) };
        crate::geo::us_state_name(code).map(|name| (code, name))
    }

    fn place_of_clean<'a>(c: &'a str, base: &str) -> Option<Place<'a>> {
        let mut before = true;
        for part in c.split('/').filter(|p| !p.is_empty()) {
            if part == base {
                before = false;
            } else if part.bytes().any(|b| b.is_ascii_digit()) {
                // VE3/K1ABC and K1ABC/VE3 have the same station key.
                return Some(Place::Suffix(part));
            } else if before {
                return Some(Place::Prefix(part));
            } else if Self::state_suffix(base, part).is_some() {
                return Some(Place::Suffix(part));
            }
        }
        None
    }

    /// What tells one station from another: its base call and the place it signs, if any.
    /// W1AW/7OR and W1AW/4SC are on the air at once; K1ABC and K1ABC/P are one station.
    pub fn station(s: &str) -> String {
        let c = Self::clean(s);
        if !c.contains('/') {
            return c;
        }
        let base = Self::base_of_clean(&c);
        match Self::place_of_clean(&c, base) {
            None => base.to_owned(),
            Some(Place::Prefix(place)) => format!("{place}/{base}"),
            Some(Place::Suffix(place)) => format!("{base}/{place}"),
        }
    }

    /// The same station: equal base calls, unless each signs a different place (W1AW/7OR,
    /// W1AW/4SC). One without a place matches any: some messages leave it out.
    pub fn same(a: &str, b: &str) -> bool {
        let x = Self::clean(a);
        let y = Self::clean(b);
        if x.is_empty() || y.is_empty() {
            return false;
        }
        // An unresolved hashed call ("<...>") names no one: two of them are not the same station.
        if !x.bytes().any(|b| b.is_ascii_alphanumeric()) || !y.bytes().any(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
        if x == y {
            return true;
        }
        if !x.contains('/') && !y.contains('/') {
            return false;
        }
        let base = Self::base_of_clean(&x);
        if base != Self::base_of_clean(&y) {
            return false;
        }
        let (p, q) = (Self::place_of_clean(&x, base), Self::place_of_clean(&y, base));
        p.is_none() || q.is_none() || p == q
    }

    pub fn is_callsign(s: &str) -> bool {
        let u = s.as_bytes();
        if !(3..=12).contains(&u.len()) {
            return false;
        }
        let (mut digit, mut letter) = (false, false);
        for &b in u {
            match b {
                b'0'..=b'9' => digit = true,
                b'A'..=b'Z' => letter = true,
                b'/' => {}
                _ => return false, // only A-Z, 0-9 and "/"
            }
        }
        digit && letter && s != "RR73" && !Locator::is_grid(s)
    }

    pub fn tokens(message: &str) -> Vec<String> {
        message
            .to_uppercase()
            .split(' ')
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect()
    }
}

pub struct Locator;

impl Locator {
    /// A 4- or 6-character Maidenhead locator (either case); "RR73" is a sign-off, not a grid.
    pub fn is_grid(s: &str) -> bool {
        let a = s.as_bytes();
        if a.len() != 4 && a.len() != 6 {
            return false;
        }
        let letter = |b: u8, last: u8| (0x41..=last).contains(&(b & 0xDF));
        if !(letter(a[0], 0x52)
            && letter(a[1], 0x52)
            && a[2].is_ascii_digit()
            && a[3].is_ascii_digit()
            && !(a.len() == 4 && a[0] & 0xDF == b'R' && a[1] & 0xDF == b'R' && a[2] == b'7' && a[3] == b'3'))
        {
            return false;
        }
        a.len() == 4 || (letter(a[4], 0x58) && letter(a[5], 0x58))
    }
}

/// A signal report: "-07", "+05", or "R-07" (acknowledging ours).
pub struct Report;

impl Report {
    pub fn parse(w: &str) -> Option<(i32, bool)> {
        let u = w.to_uppercase();
        let mut s = u.as_str();
        let roger = s.starts_with('R') && s.chars().count() >= 3;
        if roger {
            s = &s[1..];
        }
        let first = s.chars().next()?;
        let n = s.chars().count();
        if !(first == '+' || first == '-') || !(2..=3).contains(&n) {
            return None;
        }
        let v: i32 = s.parse().ok()?;
        Some((v, roger))
    }

    pub fn format(snr: i32) -> String {
        Self::received(snr.max(-30))
    }

    /// Keep the full on-air range in the log even when we limit our own reports to -30.
    pub fn received(snr: i32) -> String {
        let v = snr.clamp(-50, 49);
        format!("{}{:02}", if v < 0 { "-" } else { "+" }, v.abs())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CqInfo {
    pub call: String,
    /// "DX", "POTA", "NA", "TEST"...
    pub directed: Option<String>,
    pub grid: Option<String>,
}

impl CqInfo {
    /// Contest CQs need a contest exchange; never answered automatically.
    pub const CONTEST_WORDS: [&'static str; 9] = ["TEST", "WW", "FD", "RU", "BU", "FT", "PDC", "ARRL", "WPX"];

    pub fn is_contest_word(w: &str) -> bool {
        Self::CONTEST_WORDS.contains(&w)
    }

    pub fn parse(message: &str) -> Option<CqInfo> {
        let t = Calls::tokens(message);
        if t.first().map(String::as_str) != Some("CQ") || t.len() < 2 {
            return None;
        }
        let mut i = 1;
        let mut dir = None;
        if t.len() >= 3 && Self::is_modifier(&t[1]) && !Calls::is_callsign(&t[1]) {
            dir = Some(t[1].clone());
            i = 2;
        }
        let raw = &t[i];
        if raw.starts_with('<') || !Calls::is_callsign(raw) {
            return None; // skip hashed calls
        }
        let grid = if t.len() > i + 1 && Locator::is_grid(&t[i + 1]) { Some(t[i + 1].clone()) } else { None };
        Some(CqInfo { call: raw.clone(), directed: dir, grid })
    }

    fn is_modifier(s: &str) -> bool {
        let n = s.chars().count();
        (n <= 4 && s.chars().all(|c| c.is_alphabetic())) || (n == 3 && s.chars().all(|c| c.is_numeric()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_places_distinguish_stations_even_without_a_digit() {
        for (a, b) in [
            ("K1ABC/OR", "K1ABC/SC"),
            ("K1ABC/HI", "K1ABC/7OR"),
            ("F/K1ABC", "LA/K1ABC"),
            ("OH/K1ABC", "K1ABC/OH"),
        ] {
            assert!(!Calls::same(a, b), "{a} {b}");
            assert_ne!(Calls::station(a), Calls::station(b));
        }
        assert!(Calls::same("K1ABC/OR/P", "<K1ABC/OR>"));
        assert!(Calls::same("K1ABC/P", "K1ABC/OR"));
        assert!(Calls::same("K1ABC", "F/K1ABC"));
        assert_eq!(Calls::station("K1ABC/OR/P"), "K1ABC/OR");
        assert_eq!(Calls::station("F/K1ABC/P"), "F/K1ABC");
    }

    #[test]
    fn calls() {
        assert_eq!(Calls::clean("<k1abc>"), "K1ABC");
        assert_eq!(Calls::base("VE3/K1ABC/P"), "K1ABC");
        // By shape before length.
        for call in ["W9A/KH6", "KH6/W9A", "W9A/7OR", "W9A/ANT", "W9A/MOBILE", "W9A/125", "W9A"] {
            assert_eq!(Calls::base(call), "W9A", "{call}");
        }
        assert_eq!(Calls::base("VP2V/K1AB"), "K1AB");
        assert_eq!(Calls::base("TM2026/P"), "TM2026");
        assert!(Calls::same("K1ABC/P", "k1abc"));
        assert!(!Calls::same("K1ABC", "K1ABD"));
        for (a, b, same) in [
            ("W1AW/7OR", "W1AW/4SC", false), ("W1AW/7OR", "W1AW/KP4", false), ("W1AW/6", "W1AW/7", false),
            ("W1AW/7OR", "<W1AW/7OR>", true), ("W1AW/7OR", "W1AW", true), ("W1AW/7OR/P", "W1AW/7OR", true),
            ("VE3/K1ABC", "K1ABC/VE3", true), ("K1ABC/P", "K1ABC/QRP", true), ("K1ABC/P", "K1ABC/7", true),
            ("W9A/7OR", "W9A", true), ("W9A/7OR", "W9A/4SC", false), ("W9A/7OR", "W9B/7OR", false),
        ] {
            assert_eq!((Calls::same(a, b), Calls::same(b, a)), (same, same), "{a} {b}");
        }
        assert_eq!(Calls::station("<W1AW/7OR>"), "W1AW/7OR");
        assert_eq!(Calls::station("VE3/K1ABC/P"), "K1ABC/VE3");
        assert_eq!(Calls::station("K1ABC/P"), "K1ABC");
        assert!(!Calls::same("<...>", "<...>"));
        assert!(!Calls::same("<...>", "K1ABC"));
        assert!(Calls::same("<K1ABC>", "K1ABC"));
        assert!(Calls::is_callsign("K1ABC"));
        assert!(!Calls::is_callsign("FN42"));
        assert!(!Calls::is_callsign("RR73"));
        assert_eq!(Calls::filter_key("k1-a/b c"), "K1A/BC");
        assert!(Calls::matches("VK", "K1ABC", "K1ABC VK2XYZ -05"));
        assert!(!Calls::matches("FN", "K1ABC", "CQ K1ABC FN42"));
    }

    #[test]
    fn locators_reports() {
        assert!(Locator::is_grid("FN42"));
        assert!(Locator::is_grid("fn42ab"));
        assert!(!Locator::is_grid("RR73"));
        assert!(!Locator::is_grid("FN42AZ"));
        assert_eq!(Report::parse("R-07"), Some((-7, true)));
        assert_eq!(Report::parse("+05"), Some((5, false)));
        assert_eq!(Report::parse("RR73"), None);
        assert_eq!(Report::format(-7), "-07");
        assert_eq!(Report::format(3), "+03");
        assert_eq!(Report::format(-40), "-30");
        assert_eq!(Report::received(-50), "-50");
        assert_eq!(Report::received(-31), "-31");
    }

    #[test]
    fn cq() {
        let c = CqInfo::parse("CQ DX K1ABC FN42").unwrap();
        assert_eq!(c.call, "K1ABC");
        assert_eq!(c.directed.as_deref(), Some("DX"));
        assert_eq!(c.grid.as_deref(), Some("FN42"));
        assert_eq!(CqInfo::parse("CQ K1ABC").unwrap().grid, None);
        assert!(CqInfo::parse("CQ <K1ABC> FN42").is_none());
        assert!(CqInfo::parse("K1ABC W9XYZ -10").is_none());
    }
}

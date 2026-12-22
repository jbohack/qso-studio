//! Call signs, groups and locators as JS8 packs them (JS8Call's varicode.cpp, GPL-3.0).

/// The characters of a packed call sign.
const ALPHABET: &[u8; 39] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ /@";
/// Ordinary call signs take the numbers below this; groups have those after it.
const GROUPS_FROM: u32 = 37 * 36 * 10 * 27 * 27 * 27;
/// In place of a call sign that needs a frame of its own.
pub const ELSEWHERE: &str = "<....>";
const NAMES: [&str; 54] = [
    ELSEWHERE, "@ALLCALL", "@JS8NET", "@DX/NA", "@DX/SA", "@DX/EU", "@DX/AS", "@DX/AF", "@DX/OC", "@DX/AN", "@REGION/1",
    "@REGION/2", "@REGION/3", "@GROUP/0", "@GROUP/1", "@GROUP/2", "@GROUP/3", "@GROUP/4", "@GROUP/5", "@GROUP/6", "@GROUP/7",
    "@GROUP/8", "@GROUP/9", "@COMMAND", "@CONTROL", "@NET", "@NTS", "@RESERVE/0", "@RESERVE/1", "@RESERVE/2", "@RESERVE/3",
    "@RESERVE/4", "@APRSIS", "@RAGCHEW", "@JS8", "@EMCOMM", "@ARES", "@MARS", "@AMRRON", "@RACES", "@RAYNET", "@RADAR",
    "@SKYWARN", "@CQ", "@HB", "@QSO", "@QSOPARTY", "@CONTEST", "@FIELDDAY", "@SOTA", "@IOTA", "@POTA", "@QRP", "@QRO",
];
/// Locators take the numbers below this.
pub(crate) const GRIDS: u16 = 180 * 180;

/// How a call sign or group can be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// In 28 bits: an ordinary call sign, with or without /P, or a well-known group.
    Standard,
    /// In 50 bits, in a frame of its own: a call sign with a prefix or suffix, or any other group.
    Compound,
}

fn position(c: u8) -> Option<u64> {
    ALPHABET.iter().position(|a| *a == c).map(|i| i as u64)
}

fn letter_beside_digit(s: &str) -> bool {
    s.as_bytes().windows(2).any(|w| w[0].is_ascii_digit() && w[1].is_ascii_uppercase() || w[0].is_ascii_uppercase() && w[1].is_ascii_digit())
}

fn ordinary(call: &str) -> bool {
    let base = call.strip_suffix("/P").unwrap_or(call).as_bytes();
    let alnum = |b: &[u8]| b.iter().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    alnum(base)
        && (1..=2).any(|digit| {
            base.len() > digit && base.len() <= digit + 4 && base[digit].is_ascii_digit() && base[digit + 1..].iter().all(u8::is_ascii_uppercase)
        })
}

/// Fits the 50-bit form: three groups of up to three characters, a slash possible between them.
fn fits_compound(call: &str) -> bool {
    let b = call.strip_prefix('@').unwrap_or(call).as_bytes();
    let Some(last) = b.last() else { return false };
    if *last == b'/' || !b.iter().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase() || *c == b'/') {
        return false;
    }
    let slash = |at: usize| usize::from(b.get(at) == Some(&b'/'));
    (1..=3).any(|first| {
        (0..=slash(first)).any(|s1| (0..=3).any(|second| {
            let at = first + s1 + second;
            (0..=slash(at)).any(|s2| (at + s2..=at + s2 + 3).contains(&b.len()))
        }))
    })
}

/// Whether `call` is a call sign or group JS8 can address, and how. Upper case.
pub fn form(call: &str) -> Option<Form> {
    if NAMES.contains(&call) {
        return Some(Form::Standard);
    }
    if ordinary(call) {
        return (call.len() > 2 && letter_beside_digit(call)).then_some(Form::Standard);
    }
    if !fits_compound(call) || call.bytes().filter(|b| *b != b'/').count() > 9 {
        return None;
    }
    let valid = match call.split_once('/') {
        Some((before, _)) => !NAMES.contains(&before),
        None => call.starts_with('@') || call.len() > 2 && letter_beside_digit(call),
    };
    valid.then_some(Form::Compound)
}

/// A call sign or group in 28 bits, and whether it's portable (/P).
pub(crate) fn pack28(call: &str) -> Option<(u32, bool)> {
    if let Some(i) = NAMES.iter().position(|n| *n == call) {
        return Some((GROUPS_FROM + 1 + i as u32, false));
    }
    let (base, portable) = call.strip_suffix("/P").map_or((call, false), |c| (c, true));
    // Eswatini and Guinea don't fit the pattern: sent as prefixes nobody has.
    let base = if let Some(rest) = base.strip_prefix("3DA0") {
        format!("3D0{rest}")
    } else if base.starts_with("3X") && base.as_bytes().get(2).is_some_and(u8::is_ascii_uppercase) {
        format!("Q{}", &base[2..])
    } else {
        base.to_string()
    };
    if !(2..=6).contains(&base.len()) {
        return None;
    }
    // The digit goes third.
    let fits = |s: &str| {
        let b = s.as_bytes();
        let alnum = |c: u8| c.is_ascii_digit() || c.is_ascii_uppercase();
        (alnum(b[0]) || b[0] == b' ') && alnum(b[1]) && b[2].is_ascii_digit() && b[3..].iter().all(|c| c.is_ascii_uppercase() || *c == b' ')
    };
    let padded = [format!("{base:<6}"), format!("{:<6}", format!(" {base}"))].into_iter().find(|s| s.len() == 6 && fits(s))?;
    let digits: Vec<u32> = padded.bytes().map(|c| position(c).unwrap_or(0) as u32).collect();
    let packed = (digits[0] * 36 + digits[1]) * 10 + digits[2];
    Some((digits[3..].iter().fold(packed, |v, d| v * 27 + d - 10), portable))
}

pub(crate) fn unpack28(value: u32, portable: bool) -> Option<String> {
    if value > GROUPS_FROM {
        return NAMES.get((value - GROUPS_FROM - 1) as usize).map(ToString::to_string);
    }
    if value == GROUPS_FROM {
        return None;
    }
    let mut v = value;
    let mut word = [0u8; 6];
    for (i, radix) in [(5, 27), (4, 27), (3, 27), (2, 10), (1, 36), (0, 37)] {
        word[i] = ALPHABET[(v % radix) as usize + if radix == 27 { 10 } else { 0 }];
        v /= radix;
    }
    let mut call: String = word.iter().map(|&b| char::from(b)).collect();
    if let Some(rest) = call.strip_prefix("3D0") {
        call = format!("3DA0{rest}");
    } else if call.starts_with('Q') && call.as_bytes()[1].is_ascii_uppercase() {
        call = format!("3X{}", &call[1..]);
    }
    let call = call.trim();
    Some(if portable { format!("{call}/P") } else { call.to_string() })
}

/// Any call sign or group in 50 bits.
pub(crate) fn pack50(call: &str) -> u64 {
    let mut word: Vec<u8> = call.bytes().filter(|b| position(*b).is_some()).collect();
    for at in [3, 7] {
        if word.len() > at && word[at] != b'/' {
            word.insert(at, b' ');
        }
    }
    word.resize(11, b' ');
    word.iter().enumerate().fold(0, |v, (i, &c)| match i {
        3 | 7 => v * 2 + u64::from(c == b'/'),
        _ => v * 38 + position(c).unwrap_or(36),
    })
}

pub(crate) fn unpack50(value: u64) -> String {
    let mut v = value;
    let mut word = [b' '; 11];
    for i in (0..11).rev() {
        let radix = match i {
            3 | 7 => 2,
            0 => 39,
            _ => 38,
        };
        let digit = (v % radix) as usize;
        v /= radix;
        word[i] = if radix == 2 { b" /"[digit] } else { ALPHABET[digit] };
    }
    word.iter().filter(|b| **b != b' ').map(|&b| char::from(b)).collect()
}

/// Whether `s` starts with a four-character locator.
pub(crate) fn starts_with_grid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 4 && b[..2].iter().all(|c| (b'A'..=b'R').contains(c)) && b[2..4].iter().all(u8::is_ascii_digit)
}

pub(crate) fn pack_grid(grid: &str) -> Option<u16> {
    let b = grid.as_bytes();
    starts_with_grid(grid).then(|| {
        let axis = |letter: u8, digit: u8| u16::from(letter - b'A') * 10 + u16::from(digit - b'0');
        (179 - axis(b[0], b[2])) * 180 + axis(b[1], b[3])
    })
}

pub(crate) fn unpack_grid(value: u16) -> Option<String> {
    (value < GRIDS).then(|| {
        let (lon, lat) = (179 - value / 180, value % 180);
        let letter = |v: u16| char::from(b'A' + (v / 10) as u8);
        format!("{}{}{}{}", letter(lon), letter(lat), lon % 10, lat % 10)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_and_grids_come_back() {
        for call in ["K1ABC", "W9XYZ", "KD0TST", "3DA0AB", "3XA1A", "K1ABC/P", "@ALLCALL", "@HB", "@QRO", "B4"] {
            let (packed, portable) = pack28(call).unwrap_or_else(|| panic!("{call}"));
            assert!(packed < 1 << 28);
            assert_eq!(unpack28(packed, portable).as_deref(), Some(call));
        }
        for call in ["N0CALL", "VE3/K1ABC", "K1ABC/7", "W9XYZ/QRP", "@MYGROUP", "PJ4/K1ABC"] {
            assert_eq!(form(call), Some(Form::Compound), "{call}");
            assert_eq!(unpack50(pack50(call)), call);
        }
        for word in ["HELLO", "CQ", "", "/", "ABCDEFGHIJKLM", "k1abc"] {
            assert_eq!(form(word), None, "{word}");
        }
        for grid in ["FN42", "EN61", "AA00", "RR99", "JJ00", "IO91"] {
            assert_eq!(unpack_grid(pack_grid(grid).unwrap()).as_deref(), Some(grid));
        }
        assert_eq!(pack_grid("HELLO"), None);
    }
}

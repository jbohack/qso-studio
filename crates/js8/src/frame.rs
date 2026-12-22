//! JS8 frames: what 72 bits say, and turning typed text into the frames that send it
//! (JS8Call's varicode.cpp and decodedtext.cpp, GPL-3.0).

use crate::call::{self, Form, ELSEWHERE};
use crate::speed::Speed;
use crate::words;

/// The first frame of a message.
pub const FIRST: u8 = 1;
/// The last frame of a message.
pub const LAST: u8 = 2;
/// All 72 bits are compressed text.
pub const DATA: u8 = 4;

const CHARACTERS: &[u8; 64] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-+";

/// One transmission: 72 bits and a 3-bit type (`FIRST`, `LAST`, `DATA`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    pub bits: u128,
    pub kind: u8,
}

/// What a directed frame asks or says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Command(u8);

/// Every command's text, by number. Free text to a station is the last.
const COMMANDS: [&str; 32] = [
    " SNR?", " DIT DIT", " NACK", " HEARING?", " GRID?", ">", " STATUS?", " STATUS", " HEARING", " MSG", " MSG TO:", " QUERY",
    " QUERY MSGS", " QUERY CALL", " ACK", " GRID", " INFO?", " INFO", " FB", " HW CPY?", " SK", " RR", " QSL?", " QSL", " CMD",
    " SNR", " NO", " YES", " 73", " HEARTBEAT SNR", " AGN?", " ",
];
/// The order JS8Call tries them in, where one starts another.
const WORDS_FIRST: [&str; 31] = [
    "AGN?", "QSL?", "HW CPY?", "MSG TO:", "SNR?", "INFO?", "GRID?", "STATUS?", "QUERY MSGS?", "HEARING?", "STATUS", "HEARING",
    "QUERY CALL", "QUERY MSGS", "QUERY", "CMD", "MSG", "NACK", "ACK", "73", "YES", "NO", "HEARTBEAT SNR", "SNR", "QSL", "RR",
    "SK", "FB", "INFO", "GRID", "DIT DIT",
];

impl Command {
    pub const SNR_QUERY: Command = Command(0);
    pub const HEARING_QUERY: Command = Command(3);
    pub const GRID_QUERY: Command = Command(4);
    pub const RELAY: Command = Command(5);
    pub const STATUS_QUERY: Command = Command(6);
    pub const MSG: Command = Command(9);
    pub const GRID: Command = Command(15);
    pub const INFO_QUERY: Command = Command(16);
    pub const SNR: Command = Command(25);
    pub const HEARTBEAT_SNR: Command = Command(29);
    pub const AGAIN_QUERY: Command = Command(30);
    pub const TEXT: Command = Command(31);

    /// As JS8 shows it, with the space before it. Relaying (`>`) and `?` have none.
    pub fn text(self) -> &'static str {
        COMMANDS[self.0 as usize & 31]
    }

    fn has_report(self) -> bool {
        self == Self::SNR || self == Self::HEARTBEAT_SNR
    }

    /// The text after it ends in a checksum.
    pub(crate) fn has_checksum(self) -> bool {
        matches!(self.0, 5 | 9..=13 | 24)
    }
}

/// A frame's content.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// A heartbeat (`cq` empty) or a CQ, to everybody.
    Beacon { from: String, cq: &'static str, grid: Option<String> },
    /// Who sends the frames that follow, for a call sign that needs all of this one.
    Sender { from: String, grid: Option<String> },
    /// A command; `from` or `to` is `<....>` when another frame says who.
    Directed { from: String, to: String, command: Command, number: Option<i32> },
    /// More of the message's text.
    Text(String),
    /// Nothing JS8 defines.
    Unknown,
}

const CQS: [&str; 8] = ["CQ CQ CQ", "CQ DX", "CQ QRP", "CQ CONTEST", "CQ FIELD", "CQ FD", "CQ CQ", "CQ"];

const HUFFMAN: [(char, &str); 44] = [
    (' ', "01"), ('E', "100"), ('T', "1101"), ('A', "0011"), ('O', "11111"), ('I', "11100"), ('N', "10111"), ('S', "10100"),
    ('H', "00011"), ('R', "00000"), ('D', "111011"), ('L', "110011"), ('C', "110001"), ('U', "101101"), ('M', "101011"),
    ('W', "001011"), ('F', "001001"), ('G', "000101"), ('Y', "000011"), ('P', "1111011"), ('B', "1111001"), ('.', "1110100"),
    ('V', "1100101"), ('K', "1100100"), ('-', "1100001"), ('+', "1100000"), ('?', "1011001"), ('!', "1011000"), ('"', "1010101"),
    ('X', "1010100"), ('0', "0010101"), ('J', "0010100"), ('1', "0010001"), ('Q', "0010000"), ('2', "0001001"), ('Z', "0001000"),
    ('3', "0000101"), ('5', "0000100"), ('4', "11110101"), ('9', "11110100"), ('8', "11110001"), ('6', "11110000"),
    ('7', "11101011"), ('/', "11101010"),
];

/// Frame types with a callsign and an extra number, by their first three bits.
const BEACON: u128 = 0;
const SENDER: u128 = 1;
const COMPOUND_DIRECTED: u128 = 2;
const DIRECTED: u128 = 3;
/// The extra number: a locator below `GRIDS`, a command from here, or nothing.
const COMMANDS_FROM: u16 = call::GRIDS + 10;
const NOTHING: u16 = 0x7fff;

/// A signal report as JS8 writes it: `-07`, `+12`.
pub fn report(snr: i32) -> String {
    format!("{}{:02}", if snr < 0 { '-' } else { '+' }, snr.abs())
}

impl Frame {
    /// The twelve characters JS8Call writes a frame as.
    pub fn code(&self) -> String {
        (0..12).rev().map(|i| char::from(CHARACTERS[(self.bits >> (6 * i)) as usize & 63])).collect()
    }

    pub fn from_code(code: &str, kind: u8) -> Option<Frame> {
        if code.len() != 12 {
            return None;
        }
        let bits = code.bytes().try_fold(0u128, |v, c| Some(v << 6 | CHARACTERS.iter().position(|a| *a == c)? as u128))?;
        Some(Frame { bits, kind })
    }

    pub fn is_first(&self) -> bool {
        self.kind & FIRST != 0
    }

    pub fn is_last(&self) -> bool {
        self.kind & LAST != 0
    }

    fn field(&self, from: u32, len: u32) -> u128 {
        (self.bits >> (72 - from - len)) & ((1 << len) - 1)
    }

    fn unpadded(&self, from: u32) -> Vec<bool> {
        // After the text come a 0 and then ones to the end. All ones is no text at all.
        let ones = self.bits.trailing_ones();
        (from..71u32.saturating_sub(ones)).map(|i| self.field(i, 1) == 1).collect()
    }

    pub fn content(&self) -> Content {
        let text = |t: String| if t.is_empty() { Content::Unknown } else { Content::Text(t) };
        if self.kind & DATA != 0 {
            return text(words::decompress(&self.unpadded(0)));
        }
        if self.field(0, 1) == 1 {
            let bits = self.unpadded(2);
            return text(if self.field(1, 1) == 1 { words::decompress(&bits) } else { unhuffman(&bits) });
        }
        let kind = self.field(0, 3);
        if kind == DIRECTED {
            let number = self.field(66, 6) as i32;
            let (from, to) = (self.field(3, 28) as u32, self.field(31, 28) as u32);
            let command = Command(self.field(59, 5) as u8);
            return match (call::unpack28(from, self.field(64, 1) == 1), call::unpack28(to, self.field(65, 1) == 1)) {
                (Some(from), Some(to)) => Content::Directed { from, to, command, number: (number != 0).then_some(number - 31) },
                _ => Content::Unknown,
            };
        }
        let call = call::unpack50(self.field(3, 50) as u64);
        if call.is_empty() {
            return Content::Unknown;
        }
        let extra = self.field(53, 16) as u16;
        let grid = call::unpack_grid(extra & 0x7fff);
        match kind {
            BEACON => Content::Beacon {
                from: call,
                cq: if extra & 0x8000 != 0 { CQS[self.field(69, 3) as usize] } else { "" },
                grid,
            },
            SENDER => Content::Sender { from: call, grid },
            _ if (COMMANDS_FROM..NOTHING).contains(&extra) => {
                let value = (extra - COMMANDS_FROM) as u8;
                let (command, number) = match value {
                    0x80.. => (if value & 0x40 != 0 { Command::HEARTBEAT_SNR } else { Command::SNR }, Some(i32::from(value & 0x3f) - 31)),
                    0..=31 => (Command(value), None),
                    _ => return Content::Unknown,
                };
                Content::Directed { from: ELSEWHERE.into(), to: call, command, number }
            }
            _ => Content::Unknown,
        }
    }

    fn compound(kind: u128, call: &str, extra: u16, low: u8) -> Frame {
        let bits = kind << 69 | u128::from(call::pack50(call)) << 19 | u128::from(extra) << 3 | u128::from(low);
        Frame { bits, kind: 0 }
    }

    fn padded(bits: &[bool], kind: u8) -> Frame {
        let used = bits.iter().fold(0u128, |v, &b| v << 1 | u128::from(b));
        let pad = 72 - bits.len();
        Frame { bits: used << pad | ((1 << (pad - 1)) - 1), kind }
    }
}

impl Content {
    /// The frame's text as JS8Call shows it.
    pub fn text(&self) -> String {
        match self {
            Content::Beacon { from, cq: "", grid } => format!("{from}: @HB HEARTBEAT {} ", grid.as_deref().unwrap_or("")),
            Content::Beacon { from, cq, grid } => format!("{from}: @ALLCALL {cq} {} ", grid.as_deref().unwrap_or("")),
            Content::Sender { from, .. } => format!("{from}: "),
            Content::Directed { from, to, command, number } => {
                let number = number.map_or(String::new(), |n| format!(" {}", if command.has_report() { report(n) } else { n.to_string() }));
                let to = format!("{to}{}{number} ", command.text());
                if from == ELSEWHERE { to } else { format!("{from}: {to}") }
            }
            Content::Text(text) => text.clone(),
            Content::Unknown => String::new(),
        }
    }
}

fn unhuffman(bits: &[bool]) -> String {
    let mut out = String::new();
    let mut code = String::new();
    for bit in bits {
        code.push(if *bit { '1' } else { '0' });
        if let Some((c, _)) = HUFFMAN.iter().find(|(_, h)| *h == code) {
            out.push(*c);
            code.clear();
        }
    }
    out
}

/// A frame of text and how many characters went into it.
fn text_frame(text: &[u8], speed: Speed) -> (Frame, usize) {
    if speed != Speed::Normal {
        let mut bits = Vec::new();
        let taken = words::compress(text, &mut bits, 72);
        return (Frame::padded(&bits, DATA), taken);
    }
    // Normal speed keeps the first form, which marks a text frame by its first bit, so that every
    // version of JS8Call can read it. Whichever coding holds more text is used.
    let mut packed = vec![true, true];
    let taken = words::compress(text, &mut packed, 72);
    let codes: Option<Vec<&str>> = text.iter().map(|&b| HUFFMAN.iter().find(|(c, _)| *c == char::from(b)).map(|(_, h)| *h)).collect();
    if let Some(codes) = codes {
        let mut bits = vec![true, false];
        let mut count = 0;
        for code in codes {
            if bits.len() + code.len() >= 72 {
                break;
            }
            bits.extend(code.bytes().map(|b| b == b'1'));
            count += 1;
        }
        if count > taken {
            return (Frame::padded(&bits, 0), count);
        }
    }
    (Frame::padded(&packed, 0), taken)
}

/// The length of a number after a report command: a space, a sign and up to two digits (−31 to 31).
fn number_at(s: &str) -> Option<(i32, usize)> {
    let b = s.as_bytes();
    let mut at = usize::from(b.first() == Some(&b' '));
    let sign = matches!(b.get(at), Some(b'+' | b'-')).then(|| b[at]);
    at += usize::from(sign.is_some());
    let digit = |i: usize| b.get(i).filter(|c| c.is_ascii_digit()).map(|c| i32::from(c - b'0'));
    let first = digit(at)?;
    let (value, len) = match digit(at + 1) {
        Some(second) if first * 10 + second <= 31 => (first * 10 + second, 2),
        _ => (first, 1),
    };
    Some((if sign == Some(b'-') { -value } else { value }, at + len))
}

/// A command and its number at the start of `s`, and their length.
fn command_at(s: &str) -> Option<(Command, Option<i32>, usize)> {
    let number = |b: &str| b.bytes().next().is_none_or(|b| b == b' ');
    if let Some(rest) = s.strip_prefix(' ') {
        for word in WORDS_FIRST {
            let whole = word.ends_with(['?', ':']);
            let Some(after) = rest.strip_prefix(word).filter(|after| whole || number(after)) else { continue };
            // "QUERY MSGS?" is "QUERY MSGS".
            let name = if word == "QUERY MSGS?" { "QUERY MSGS" } else { word };
            let command = Command(COMMANDS.iter().position(|c| c.strip_prefix(' ') == Some(name))? as u8);
            let used = 1 + word.len();
            return Some(match number_at(after).filter(|_| command.has_report()) {
                Some((n, len)) => (command, Some(n.max(-30)), used + len),
                None => (command, None, used),
            });
        }
    }
    let (skip, rest) = s.strip_prefix(' ').map_or((0, s), |rest| (1, rest));
    match rest.bytes().next() {
        Some(b'?') => Some((Command::SNR_QUERY, None, skip + 1)),
        Some(b'>') => Some((Command::RELAY, None, skip + 1)),
        Some(b' ') if skip == 1 => Some((Command::TEXT, None, 2)),
        _ if skip == 1 => Some((Command::TEXT, None, 1)),
        _ => None,
    }
}

/// The call sign characters `text` starts with.
fn call_at(text: &str) -> &str {
    let skip = usize::from(text.starts_with('@'));
    let len = text.as_bytes()[skip..].iter().take_while(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || **b == b'/').count();
    if len == 0 { "" } else { &text[..skip + len] }
}

/// A heartbeat or CQ at the start of `text`, and its length.
fn beacon_at(text: &str, my_call: &str) -> Option<(Frame, usize)> {
    let mut rest = text.trim_start();
    if let Some(after) = ["@ALLCALL ", "@HB "].iter().find_map(|group| rest.strip_prefix(group)) {
        rest = after.trim_start();
    }
    let ends = |s: &str| s.bytes().next().is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_');
    ["CQ CQ CQ", "CQ DX", "CQ QRP", "CQ CONTEST", "CQ FIELD", "CQ FD", "CQ CQ", "CQ", "HB", "HEARTBEAT"].into_iter().find_map(|word| {
        let after = rest.strip_prefix(word)?;
        if word == "HEARTBEAT" && after.starts_with(' ') && after.trim_start().starts_with("SNR") {
            return None;
        }
        let grid = after.strip_prefix(' ').filter(|g| call::starts_with_grid(g) && ends(&g[4..]));
        if grid.is_none() && !ends(after) {
            return None;
        }
        let cq = CQS.iter().position(|c| *c == word);
        let extra = grid.and_then(call::pack_grid).unwrap_or(NOTHING) | if cq.is_some() { 0x8000 } else { 0 };
        let used = text.len() - after.len() + if grid.is_some() { 5 } else { 0 };
        Some((Frame::compound(BEACON, my_call, extra, cq.unwrap_or(0) as u8), used))
    })
}

const CHECK: &[u8; 41] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";

/// The three-character checksum (CRC-16/KERMIT) of a stored or relayed message.
pub(crate) fn checksum(text: &str) -> String {
    let crc = text.bytes().fold(0u16, |crc, b| (0..8).fold(crc ^ u16::from(b), |c, _| if c & 1 == 1 { c >> 1 ^ 0x8408 } else { c >> 1 }));
    let crc = usize::from(crc);
    [crc / 1681, crc % 1681 / 41, crc % 41].map(|i| char::from(CHECK[i])).iter().collect()
}

/// Typed text as JS8 can send it: capitals, plain quotes and dashes, and nothing it has no code
/// for.
pub fn clean(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars().flat_map(char::to_uppercase) {
        match c {
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{201c}' | '\u{201d}' => out.push('"'),
            '\u{2013}' | '\u{2014}' => out.push('-'),
            '\u{2026}' => out.push_str("..."),
            '\r' => {}
            '\t' => out.push(' '),
            c if words::sendable(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// Who and where a message is from, and who it's to.
#[derive(Clone, Copy, Debug)]
pub struct Sender<'a> {
    pub call: &'a str,
    pub grid: &'a str,
}

/// The frames that send `text`, as JS8Call builds them. `to` (or nothing) is the station being
/// worked, added when the text doesn't start with a call sign, a group or a CQ. Text to nobody
/// starts with the sender's own call sign. Empty when there's nothing to send.
pub fn frames(sender: Sender, to: &str, text: &str, speed: Speed) -> Vec<Frame> {
    let my_call = sender.call.trim().to_uppercase();
    let my_grid = sender.grid.trim().to_uppercase();
    let to = to.trim().to_uppercase();
    let mut line = clean(text);
    for end in [":", " "] {
        if let Some(rest) = line.strip_prefix(&format!("{my_call}{end}")) {
            line = rest.trim_start().to_string();
            break;
        }
    }
    if line.is_empty() || my_call.is_empty() {
        return Vec::new();
    }
    if !to.is_empty() && !line.starts_with(&to) {
        let first = call_at(&line);
        let addressed = first.len() > 3 && call::form(first).is_some() && !has_grid(first);
        let beacon = line.starts_with("CQ") || line.starts_with("HB") || line.starts_with("@ALLCALL");
        if !addressed && !beacon {
            line = format!("{to} {line}");
        }
    }

    let mut out: Vec<Frame> = Vec::new();
    // Once a station is addressed or text has begun, the rest is text.
    let (mut directed, mut started) = (false, false);
    while !line.is_empty() {
        if !directed && !started {
            if let Some((frame, used)) = beacon_at(&line, &my_call) {
                out.push(frame);
                line.drain(..used);
                continue;
            }
            let addressee = Some(call_at(&line)).filter(|c| *c != my_call).and_then(|c| call::form(c).map(|form| (c.to_string(), form)));
            if let Some((addressee, form)) = &addressee {
                if let Some((command, number, used)) = command_at(&line[addressee.len()..]) {
                    if call::form(&my_call) == Some(Form::Compound) || *form == Form::Compound {
                        // A long call sign takes a frame for each side.
                        let grid = call::pack_grid(&my_grid).unwrap_or(NOTHING);
                        out.push(Frame::compound(SENDER, &my_call, grid, 0));
                        let number = number.map_or(0, |n| n + 31) as u8;
                        let packed = match command {
                            Command::SNR => 0x80 | number,
                            Command::HEARTBEAT_SNR => 0xc0 | number,
                            Command(n) => n,
                        };
                        out.push(Frame::compound(COMPOUND_DIRECTED, addressee, COMMANDS_FROM + u16::from(packed), 0));
                    } else if let (Some(from), Some(to)) = (call::pack28(&my_call), call::pack28(addressee)) {
                        let bits = DIRECTED << 69
                            | u128::from(from.0) << 41
                            | u128::from(to.0) << 13
                            | u128::from(command.0) << 8
                            | u128::from(from.1) << 7
                            | u128::from(to.1) << 6
                            | number.map_or(0, |n| n + 31) as u128;
                        out.push(Frame { bits, kind: 0 });
                    } else {
                        return Vec::new();
                    }
                    let asked = line[addressee.len()..].trim_start().starts_with('?');
                    line.drain(..addressee.len() + used);
                    directed = true;
                    if !asked && !line.is_empty() {
                        line = line.trim_start().to_string();
                        if command.has_checksum() {
                            line = format!("{line} {}", checksum(&line));
                        }
                    }
                    continue;
                }
            }
            if out.is_empty() && to.is_empty() && !line.contains(&my_call) {
                line = format!("{my_call}: {line}");
            }
        }
        // Everything left is one byte a character: Latin-1.
        let bytes: Vec<u8> = line.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect();
        let (frame, taken) = text_frame(&bytes, speed);
        if taken == 0 {
            break;
        }
        out.push(frame);
        started = true;
        line = line.chars().skip(taken).collect();
    }
    if let Some(first) = out.first_mut() {
        first.kind |= FIRST;
    }
    if let Some(last) = out.last_mut() {
        last.kind |= LAST;
    }
    out
}

fn has_grid(call: &str) -> bool {
    call.as_bytes().windows(4).any(|w| w[..2].iter().all(|c| (b'A'..=b'X').contains(c)) && w[2..].iter().all(u8::is_ascii_digit))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Sender = Sender { call: "K1ABC", grid: "FN42" };

    fn sent(sender: Sender, to: &str, text: &str, speed: Speed) -> String {
        let frames = frames(sender, to, text, speed);
        assert!(frames.first().is_some_and(Frame::is_first) && frames.last().is_some_and(Frame::is_last), "{text}");
        frames.iter().map(|f| f.content().text()).collect()
    }

    #[test]
    fn messages_come_back_as_sent() {
        for speed in Speed::ALL {
            assert_eq!(sent(ME, "", "CQ CQ CQ FN42", speed), "K1ABC: @ALLCALL CQ CQ CQ FN42 ");
            assert_eq!(sent(ME, "", "hb fn42", speed), "K1ABC: @HB HEARTBEAT FN42 ");
            assert_eq!(sent(ME, "", "W9XYZ SNR?", speed), "K1ABC: W9XYZ SNR? ");
            assert_eq!(sent(ME, "", "W9XYZ SNR -12", speed), "K1ABC: W9XYZ SNR -12 ");
            assert_eq!(sent(ME, "W9XYZ", "Name is Pat, thanks for the call", speed), "K1ABC: W9XYZ  NAME IS PAT, THANKS FOR THE CALL");
            assert_eq!(sent(ME, "", "Hello all", speed), "K1ABC: HELLO ALL");
            let long = Sender { call: "PJ4/K1ABC", grid: "FK52" };
            assert_eq!(sent(long, "", "W9XYZ/7 SNR +03", speed), "PJ4/K1ABC: W9XYZ/7 SNR +03 ");
            let text = "W9XYZ MSG MEET ON 40M AT 0100";
            assert_eq!(sent(ME, "", text, speed), format!("K1ABC: W9XYZ MSG MEET ON 40M AT 0100 {}", checksum("MEET ON 40M AT 0100")));
        }
    }

    #[test]
    fn only_characters_js8_has_are_sent() {
        assert_eq!(clean(" “Olá” – it’s 5…\u{1f600}\r\n73 a@b "), "\"OLÁ\" - IT'S 5...\n73 A@B");
        assert!(frames(ME, "", " \u{1f600} ", Speed::Fast).is_empty());
        assert!(frames(Sender { call: "", grid: "" }, "", "HELLO", Speed::Fast).is_empty());
    }

    #[test]
    fn any_bits_read_without_a_panic() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for i in 0..20_000u32 {
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            let bits = (u128::from(next()) << 64 | u128::from(next())) & ((1 << 72) - 1);
            let frame = Frame { bits, kind: (i % 8) as u8 };
            let _ = frame.content().text();
            assert_eq!(Frame::from_code(&frame.code(), frame.kind), Some(frame));
        }
        for bits in [0, (1 << 72) - 1, 1, 1 << 71, 3 << 70] {
            for kind in 0..8 {
                let _ = Frame { bits, kind }.content().text();
            }
        }
    }
}

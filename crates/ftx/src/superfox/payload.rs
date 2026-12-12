use super::polar::MESSAGE;
use crate::Raw;
use qso_common::Calls;

const PAYLOAD_SYMBOLS: usize = 47;
const UNUSED_CALL: u128 = 203_514_677;

pub(super) fn checksum_matches(message: &[u8; MESSAGE]) -> bool {
    let sent = message[PAYLOAD_SYMBOLS..]
        .iter()
        .fold(0, |value, &part| (value << 7) | u32::from(part));
    let data: &[u8; PAYLOAD_SYMBOLS] = message[..PAYLOAD_SYMBOLS].try_into().unwrap();
    checksum(data) == sent
}

// Bob Jenkins's public domain lookup3 / hashlittle (2006), also used in the
// WSJT-X WSPR and SuperFox checksum implementation by Joseph Taylor, K1JT
// (copyright 2008–2014, GPL-3.0-or-later).
fn checksum(data: &[u8; PAYLOAD_SYMBOLS]) -> u32 {
    let mut words = [0xdead_beef_u32 + PAYLOAD_SYMBOLS as u32 + 571; 3];
    for (block_index, block) in data.chunks(12).enumerate() {
        for (state, chunk) in words.iter_mut().zip(block.chunks(4)) {
            let mut bytes = [0; 4];
            bytes[..chunk.len()].copy_from_slice(chunk);
            *state = state.wrapping_add(u32::from_le_bytes(bytes));
        }
        if block_index < PAYLOAD_SYMBOLS / 12 {
            for (i, rotation) in [4, 6, 8, 16, 19, 4].into_iter().enumerate() {
                let a = i % 3;
                let b = (i + 1) % 3;
                let c = (i + 2) % 3;
                words[a] = words[a].wrapping_sub(words[c]) ^ words[c].rotate_left(rotation);
                words[c] = words[c].wrapping_add(words[b]);
            }
        }
    }
    for (i, rotation) in [14, 11, 25, 16, 4, 14, 24].into_iter().enumerate() {
        let target = (i + 2) % 3;
        let other = (i + 1) % 3;
        words[target] =
            (words[target] ^ words[other]).wrapping_sub(words[other].rotate_left(rotation));
    }
    words[2] & ((1 << 21) - 1)
}

struct Payload<'a>(&'a [u8; MESSAGE]);

impl Payload<'_> {
    fn bits(&self, start: usize, width: usize) -> u128 {
        (start..start + width).fold(0, |value, index| {
            (value << 1) | u128::from((self.0[index / 7] >> (6 - index % 7)) & 1)
        })
    }

    fn free_text(&self, start: usize) -> Option<String> {
        let first = self.bits(start, 71);
        let second = self.bits(start + 71, 71);
        if (first == 0 && second == 0) || self.bits(start, 32) == UNUSED_CALL {
            return Some(String::new());
        }
        let a = base_n(first, b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?", 13)?;
        let b = base_n(second, b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?", 13)?;
        Some(
            format!("{a}{b}")
                .trim_end_matches(['.', ' '])
                .trim_start()
                .to_owned(),
        )
    }
}

fn base_n(mut value: u128, alphabet: &[u8], width: usize) -> Option<String> {
    let mut bytes = vec![0; width];
    let radix = alphabet.len() as u128;
    for byte in bytes.iter_mut().rev() {
        *byte = alphabet[(value % radix) as usize];
        value /= radix;
    }
    (value == 0).then(|| String::from_utf8(bytes).unwrap())
}

fn standard_call(value: u128) -> Option<String> {
    const STANDARD_START: u128 = 2_063_592 + (1 << 22);
    let mut value = value.checked_sub(STANDARD_START)?;
    let mut bytes = [0; 6];
    for (byte, alphabet) in bytes.iter_mut().rev().zip([
        &b" ABCDEFGHIJKLMNOPQRSTUVWXYZ"[..],
        b" ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        b" ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        b"0123456789",
        b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    ]) {
        let radix = alphabet.len() as u128;
        *byte = alphabet[(value % radix) as usize];
        value /= radix;
    }
    let text = std::str::from_utf8(&bytes).ok()?.trim();
    let expanded = if let Some(suffix) = text.strip_prefix("3D0") {
        format!("3DA0{suffix}")
    } else if let Some(suffix) = text
        .strip_prefix('Q')
        .filter(|suffix| suffix.starts_with(|c: char| c.is_ascii_uppercase()))
    {
        format!("3X{suffix}")
    } else {
        text.to_owned()
    };
    (value == 0 && Calls::is_callsign(&expanded)).then_some(expanded)
}

fn compound_call(value: u128) -> Option<String> {
    let raw = base_n(value, b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/", 11)?;
    let call = raw.trim();
    Calls::is_callsign(call).then(|| call.to_owned())
}

fn locator(value: u128) -> Option<String> {
    if value == 32_401 {
        return Some(String::new());
    }
    if value >= 32_400 {
        return None;
    }
    let (long, lat) = (179 - (value / 180) as u8, (value % 180) as u8);
    let bytes = [
        b'A' + long / 10,
        b'A' + lat / 10,
        b'0' + long % 10,
        b'0' + lat % 10,
    ];
    String::from_utf8(bytes.to_vec()).ok()
}

type Frame = (Vec<Raw>, Option<(String, u32)>);

pub(super) fn unpack(message: &[u8; MESSAGE], snr: i32, dt: f64, freq: i32) -> Option<Frame> {
    let payload = Payload(message);
    let kind = payload.bits(326, 3);
    let fox = match kind {
        0 | 2 => standard_call(payload.bits(0, 28))?,
        1 | 3 => compound_call(payload.bits(0, 58))?,
        _ => return None,
    };
    let code = payload.bits(306, 20) as u32;
    let verification = ((1..=999_999).contains(&code) && identifiable_fox(kind, &fox))
        .then(|| (fox.clone(), code));
    let mut rows = Vec::new();
    let mut push = |text: String| {
        rows.push(Raw {
            text,
            snr,
            dt,
            freq,
            ap: 0,
        })
    };
    if kind == 3 {
        let grid = locator(payload.bits(58, 15))?;
        push(format!("CQ {fox} {grid}").trim_end().to_owned());
        let text = payload.free_text(73)?;
        if !text.is_empty() {
            push(format!("TXT {text}"));
        }
        return Some((rows, verification));
    }

    let (skip, count, fixed_rr73, report) = match kind {
        0 => (28, 9, 5, 280),
        1 => (58, 8, 4, 282),
        2 => (28, 4, 0, 140),
        _ => unreachable!(),
    };
    if payload.bits(
        if kind == 0 { 300 } else { 302 },
        if kind == 0 { 5 } else { 3 },
    ) != 0
    {
        return None;
    }
    if kind == 2 {
        let text = payload.free_text(160)?;
        if !text.is_empty() {
            push(format!("TXT {text}"));
        }
    }

    let mut cq = payload.bits(305, 1) == 1;
    for index in 0..count {
        let packed = payload.bits(skip + index * 28, 28);
        if packed == 2 {
            cq = true;
            continue;
        }
        // A 22-bit hash is ambiguous without a station hash table. Skip
        // unresolved and unused recipient slots.
        if packed == 0 || packed == UNUSED_CALL || (2_063_592..6_257_896).contains(&packed) {
            continue;
        }
        let hound = standard_call(packed)?;
        let report = if index < fixed_rr73 {
            31
        } else {
            payload.bits(report + (index - fixed_rr73) * 5, 5) as i32
        };
        if report == 31 {
            push(format!("{hound} {fox} RR73"));
        } else {
            push(format!("{hound} {fox} {:+03}", report - 18));
        }
    }
    if cq {
        push(format!("CQ {fox}"));
    }
    Some((rows, verification))
}

fn identifiable_fox(kind: u128, fox: &str) -> bool {
    if kind == 0 || kind == 2 {
        return true;
    }
    // The CQ layout can encode a full compound call. Use its verification
    // value only when the supplied characters form a standard callsign.
    if kind != 3 {
        return false;
    }
    let Some(digit) = fox.bytes().rposition(|c| c.is_ascii_digit()) else {
        return false;
    };
    (1..=2).contains(&digit)
        && (1..=3).contains(&(fox.len() - digit - 1))
        && fox[..digit].bytes().all(|c| c.is_ascii_alphanumeric())
        && fox[digit + 1..].bytes().all(|c| c.is_ascii_uppercase())
}

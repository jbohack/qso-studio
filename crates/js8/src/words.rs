//! JS8's word compression: text is sent as numbers in a dictionary of 262,144 words, letters and
//! word fragments, the common ones in fewer bits ((s, c)-dense code). The dictionary is
//! JS8Call's (jsc_map.cpp, GPL-3.0), kept in its order and compressed.

use std::io::Read;
use std::sync::OnceLock;

const WORDS: usize = 262_144;
const LONGEST: usize = 32;
/// Of the sixteen 4-bit digits, the first seven end a word.
const S: u32 = 7;
const C: u32 = 9;

struct Dictionary {
    /// Every word in order, one after another, in Latin-1.
    text: Vec<u8>,
    /// Where each starts, and the end of the last.
    starts: Vec<u32>,
}

impl Dictionary {
    fn word(&self, index: usize) -> &[u8] {
        &self.text[self.starts[index] as usize..self.starts[index + 1] as usize]
    }
}

fn dictionary() -> &'static Dictionary {
    static TABLE: OnceLock<Dictionary> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut raw = Vec::with_capacity(2 << 20);
        flate2::read::ZlibDecoder::new(&include_bytes!("words.z")[..]).read_to_end(&mut raw).expect("the built-in dictionary");
        let mut text = Vec::with_capacity(raw.len());
        let mut starts = Vec::with_capacity(WORDS + 1);
        for word in raw.split(|b| *b == 0) {
            starts.push(text.len() as u32);
            text.extend_from_slice(word);
        }
        assert_eq!(starts.len(), WORDS);
        starts.push(text.len() as u32);
        Dictionary { text, starts }
    })
}

/// The words' numbers in alphabetical order. Only sending needs it.
fn sorted() -> &'static [u32] {
    static ORDER: OnceLock<Vec<u32>> = OnceLock::new();
    ORDER.get_or_init(|| {
        let d = dictionary();
        let mut order: Vec<u32> = (0..WORDS as u32).collect();
        order.sort_unstable_by(|a, b| d.word(*a as usize).cmp(d.word(*b as usize)));
        order
    })
}

/// The longest dictionary word `text` starts with: its number and length.
fn longest(text: &[u8]) -> Option<(u32, usize)> {
    let (d, order) = (dictionary(), sorted());
    (1..=text.len().min(LONGEST)).rev().find_map(|n| {
        order.binary_search_by(|i| d.word(*i as usize).cmp(&text[..n])).ok().map(|at| (order[at], n))
    })
}

/// Appends a word's code: its digits, then a bit saying whether a space follows.
fn push_code(bits: &mut Vec<bool>, index: u32, space: bool) {
    let mut digits = vec![index % S];
    let mut x = index / S;
    while x > 0 {
        x -= 1;
        digits.push(x % C + S);
        x /= C;
    }
    for digit in digits.iter().rev() {
        bits.extend((0..4).rev().map(|i| digit >> i & 1 == 1));
    }
    bits.push(space);
}

/// Adds as much of `text` (Latin-1) to `bits` as fits with fewer than `limit` in all. Returns how
/// many characters went in.
pub(crate) fn compress(text: &[u8], bits: &mut Vec<bool>, limit: usize) -> usize {
    let mut taken = 0;
    while taken < text.len() {
        let rest = &text[taken..];
        let word = &rest[..rest.iter().position(|b| *b == b' ').unwrap_or(rest.len())];
        // A space where a word would be is sent as itself.
        let (word, plain) = if word.is_empty() { (&rest[..1], true) } else { (word, false) };
        let Some((index, len)) = longest(word) else {
            // Not in the dictionary (`clean` keeps such characters out): left out.
            taken += 1;
            continue;
        };
        let space = !plain && len == word.len() && rest.len() > len;
        let before = bits.len();
        push_code(bits, index, space);
        if bits.len() >= limit {
            bits.truncate(before);
            break;
        }
        taken += len + usize::from(space);
    }
    taken
}

/// The text in a compressed frame's bits.
pub(crate) fn decompress(bits: &[bool]) -> String {
    let mut out = String::new();
    let mut at = 0;
    // The word's number so far: the digits before the last, and how many words shorter codes hold.
    let (mut value, mut base, mut count) = (0u64, 0u64, u64::from(S));
    while at + 4 <= bits.len() {
        let digit = bits[at..at + 4].iter().fold(0u32, |v, &b| v << 1 | u32::from(b));
        at += 4;
        if digit >= S {
            value = value * u64::from(C) + u64::from(digit - S);
            base += count;
            count *= u64::from(C);
            if value >= WORDS as u64 {
                break;
            }
            continue;
        }
        let index = value * u64::from(S) + u64::from(digit) + base;
        if index >= WORDS as u64 {
            break;
        }
        out.extend(dictionary().word(index as usize).iter().map(|&b| char::from(b)));
        if bits.get(at) == Some(&true) {
            out.push(' ');
        }
        at += 1;
        (value, base, count) = (0, 0, u64::from(S));
    }
    out
}

/// Whether JS8 can send this character.
pub(crate) fn sendable(c: char) -> bool {
    matches!(c, ' '..='~' | '\n' | '¡' | '¿' | 'À'..='Ö' | 'Ø'..='Þ') && !c.is_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sendable_character_is_in_the_dictionary() {
        for c in ('\0'..='ÿ').filter(|c| sendable(*c)) {
            let mut bits = Vec::new();
            assert_eq!(compress(&[c as u8], &mut bits, 72), 1, "{c:?}");
            assert_eq!(decompress(&bits), c.to_string());
        }
    }

    #[test]
    fn text_comes_back() {
        let text = b"THE QUICK  BROWN FOX, 599 IN @ALLCALL ROSIDS! ";
        let mut bits = Vec::new();
        assert_eq!(compress(text, &mut bits, 10_000), text.len());
        assert_eq!(decompress(&bits).as_bytes(), text);
    }
}

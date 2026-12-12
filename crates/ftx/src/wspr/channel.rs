//! The Type 1 payload and WSPR convolutional code.

// WSPR protocol constants verified against WSJT-X's wsprd (Joe Taylor, K1JT,
// and Steven Franke, K9AN, GPL-3.0-or-later).
use super::{POWERS, SYMBOLS};

pub(super) const SYNC: [u8; SYMBOLS] = [
    1, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1, 0, 1, 1, 1, 1, 0, 0, 0, 0, 0,
    0, 0, 1, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 0, 1, 1, 0, 1, 0,
    0, 0, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0, 0, 1, 0, 1, 1, 0, 0, 0, 1, 1, 0, 1, 0, 1, 0,
    0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 0, 1, 1, 1,
    0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 1, 0, 1, 1, 0, 0, 0, 1, 1, 0,
    0, 0,
];

const LEADING: &[u8; 37] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ ";
const SUFFIX: &[u8; 27] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ ";

pub(super) fn pack(call: &str, grid: &str, dbm: i32) -> Option<u64> {
    let call = call.trim().to_ascii_uppercase();
    let grid = grid.trim().to_ascii_uppercase();
    let locator = grid.as_bytes();
    if !POWERS.contains(&dbm)
        || !matches!(locator.len(), 4 | 6)
        || !matches!(locator[0], b'A'..=b'R')
        || !matches!(locator[1], b'A'..=b'R')
        || !locator[2].is_ascii_digit()
        || !locator[3].is_ascii_digit()
        || (locator.len() == 6
            && (!matches!(locator[4], b'A'..=b'X') || !matches!(locator[5], b'A'..=b'X')))
    {
        return None;
    }

    let call = call.as_bytes();
    let offset = match call {
        [_, _, b'0'..=b'9', _, ..] => 0,
        [_, b'0'..=b'9', _, ..] => 1,
        _ => return None,
    };
    if call.len() + offset > 6
        || !call.iter().all(u8::is_ascii_alphanumeric)
        || !call.last()?.is_ascii_uppercase()
    {
        return None;
    }
    let mut padded = [b' '; 6];
    padded[offset..offset + call.len()].copy_from_slice(call);

    let index = |table: &[u8], byte: u8| {
        table
            .iter()
            .position(|&entry| entry == byte)
            .map(|i| i as u64)
    };
    let mut n = index(LEADING, padded[0])? * 36 + index(&LEADING[..36], padded[1])?;
    n = n * 10 + index(&LEADING[..10], padded[2])?;
    for &byte in &padded[3..] {
        n = n * 27 + index(SUFFIX, byte)?;
    }
    let longitude = u64::from(locator[0] - b'A') * 10 + u64::from(locator[2] - b'0');
    let latitude = u64::from(locator[1] - b'A') * 10 + u64::from(locator[3] - b'0');
    let m = ((179 - longitude) * 180 + latitude) * 128 + (dbm + 64) as u64;
    Some(n << 22 | m)
}

pub(super) fn unpack(payload: u64) -> Option<(String, String, i32)> {
    let mut n = (payload >> 22) as usize;
    let dbm = (payload & 127) as i32 - 64;
    let locator_number = ((payload >> 7) & 32_767) as usize;
    if locator_number >= 32_400 || !POWERS.contains(&dbm) {
        return None;
    }
    let mut call = [b' '; 6];
    for byte in call[3..].iter_mut().rev() {
        *byte = SUFFIX[n % 27];
        n /= 27;
    }
    call[2] = LEADING[n % 10];
    n /= 10;
    call[1] = LEADING[n % 36];
    call[0] = *LEADING.get(n / 36)?;
    let longitude = 179 - locator_number / 180;
    let latitude = locator_number % 180;
    let grid = [
        b'A' + (longitude / 10) as u8,
        b'A' + (latitude / 10) as u8,
        b'0' + (longitude % 10) as u8,
        b'0' + (latitude % 10) as u8,
    ];
    let call = std::str::from_utf8(&call).ok()?.trim().to_owned();
    let grid = std::str::from_utf8(&grid).ok()?.to_owned();
    (pack(&call, &grid, dbm)? == payload).then_some((call, grid, dbm))
}

pub(super) fn pair(state: u32) -> usize {
    (((state & 0xf2d0_5351).count_ones() & 1) * 2 + ((state & 0xe461_3c47).count_ones() & 1))
        as usize
}

pub(super) fn interleave() -> impl Iterator<Item = usize> {
    (0..=u8::MAX)
        .map(|n| usize::from(n.reverse_bits()))
        .filter(|&n| n < SYMBOLS)
}

pub(super) fn symbols(payload: u64) -> [u8; SYMBOLS] {
    let mut result = SYNC;
    let mut positions = interleave();
    let mut state = 0_u32;
    let terminated = u128::from(payload) << 31;
    for bit in (0..81).rev() {
        state = (state << 1) | ((terminated >> bit) as u32 & 1);
        let encoded = pair(state) as u8;
        result[positions.next().unwrap()] += encoded & 2;
        result[positions.next().unwrap()] += (encoded & 1) * 2;
    }
    result
}

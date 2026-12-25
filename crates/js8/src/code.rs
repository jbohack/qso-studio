//! A frame's error-correcting code: 72 message bits and 3 type bits, a 12-bit CRC and an
//! LDPC(174, 87) code, whose parity bits are sent first.

use crate::tables::{CHECKS_OF_BIT, PARITY};
use std::sync::OnceLock;

pub(crate) const BITS: usize = 174;
pub(crate) const INFO: usize = 87;
const CHECKS: usize = BITS - INFO;
const ITERATIONS: usize = 30;

/// JS8's CRC-12 (polynomial 0xC06, the result XORed with 42) of the 75 bits, sent as 11 bytes
/// with zeros where the CRC goes.
fn crc12(bits75: u128) -> u16 {
    // 88 bits: 75 of message and type, then 13 zeros. The register takes in the bits
    // themselves, with no augmentation of its own.
    let message = bits75 << 13;
    let mut crc: u16 = 0;
    for i in (0..88).rev() {
        let top = crc & 0x800 != 0;
        crc = ((crc << 1) | ((message >> i) & 1) as u16) & 0xfff;
        if top {
            crc ^= 0xc06;
        }
    }
    crc ^ 42
}

/// The 87 information bits of a frame, the first the most significant.
fn information(frame: u128, kind: u8) -> u128 {
    let bits75 = (frame << 3) | u128::from(kind & 7);
    (bits75 << 12) | u128::from(crc12(bits75))
}

/// The codeword for a frame: 87 parity bits, then the information bits.
pub(crate) fn encode(frame: u128, kind: u8) -> [bool; BITS] {
    let info = information(frame, kind);
    std::array::from_fn(|i| {
        if i < CHECKS {
            (PARITY[i] & info).count_ones() & 1 == 1
        } else {
            (info >> (BITS - 1 - i)) & 1 == 1
        }
    })
}

/// The bits in each parity check: up to seven.
fn bits_of_check() -> &'static [Vec<(usize, usize)>] {
    static TABLE: OnceLock<Vec<Vec<(usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![Vec::new(); CHECKS];
        for (bit, checks) in CHECKS_OF_BIT.iter().enumerate() {
            for (slot, &check) in checks.iter().enumerate() {
                table[check as usize].push((bit, slot));
            }
        }
        table
    })
}

/// A decoded frame, its type and how many of the received bits were wrong.
pub(crate) struct Corrected {
    pub(crate) frame: u128,
    pub(crate) kind: u8,
    pub(crate) errors: usize,
}

/// Belief propagation from log-likelihood ratios (positive for a 1). `accept` says whether a
/// codeword with that many corrected bits may be believed; its CRC must match too.
pub(crate) fn decode(llr: &[f32; BITS], accept: impl Fn(usize) -> bool) -> Option<Corrected> {
    let table = bits_of_check();
    let mut to_bit = [[0f32; 3]; BITS];
    let (mut stalled, mut last) = (0, 0);
    for iteration in 0..=ITERATIONS {
        let z: [f32; BITS] = std::array::from_fn(|i| llr[i] + to_bit[i].iter().sum::<f32>());
        let unsatisfied = table.iter().filter(|bits| bits.iter().filter(|(b, _)| z[*b] > 0.0).count() % 2 == 1).count();
        if unsatisfied == 0 {
            let errors = (0..BITS).filter(|&i| if z[i] > 0.0 { llr[i] < 0.0 } else { llr[i] > 0.0 }).count();
            let info = z[CHECKS..].iter().fold(0u128, |v, &x| (v << 1) | u128::from(x > 0.0));
            // All zeros satisfies every check and says nothing.
            if z.iter().all(|&x| x <= 0.0) || !accept(errors) {
                return None;
            }
            let (frame, kind) = (info >> 15, ((info >> 12) & 7) as u8);
            return (information(frame, kind) == info).then_some(Corrected { frame, kind, errors });
        }
        if iteration > 0 {
            stalled = if unsatisfied < last { 0 } else { stalled + 1 };
            if stalled >= 5 && iteration >= 10 && unsatisfied > 15 {
                return None;
            }
        }
        last = unsatisfied;
        for bits in table {
            let mut t = [0f32; 8];
            for (t, &(bit, slot)) in t.iter_mut().zip(bits) {
                *t = (-(z[bit] - to_bit[bit][slot]) / 2.0).tanh();
            }
            for (i, &(bit, slot)) in bits.iter().enumerate() {
                let product: f32 = t[..bits.len()].iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x).product();
                // Kept just inside ±1, so certainty stays finite.
                to_bit[bit][slot] = 2.0 * (-product).clamp(-0.999_999_9, 0.999_999_9).atanh();
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codeword_satisfies_every_check_and_survives_errors() {
        let frame = 0x01_2345_6789_abcd_ef01u128;
        let word = encode(frame, 5);
        for bits in bits_of_check() {
            assert_eq!(bits.iter().filter(|(b, _)| word[*b]).count() % 2, 0);
        }
        let mut llr: [f32; BITS] = std::array::from_fn(|i| if word[i] { 2.5 } else { -2.5 });
        for i in (0..BITS).step_by(13) {
            llr[i] = -llr[i] * 0.6;
        }
        let out = decode(&llr, |_| true).unwrap();
        assert_eq!((out.frame, out.kind, out.errors), (frame, 5, 14));
        assert!(decode(&llr, |errors| errors < 14).is_none());
    }

    #[test]
    fn silence_is_not_a_frame() {
        assert!(decode(&[-1.0; BITS], |_| true).is_none());
        assert!(decode(&[0.0; BITS], |_| true).is_none());
    }
}

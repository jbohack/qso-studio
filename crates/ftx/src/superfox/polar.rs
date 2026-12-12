//! Soft-decision successive cancellation of the SuperFox (127, 50) code.
//!
//! References: Nico Palermo, IV3NWV, Microtelecom Srl, Italy (2024),
//! WSJT-X lib/superfox/qpc/np_qpc.c (GPL-3.0-or-later). This implementation
//! uses the Q-ary polar transform over symbols with XOR addition.

pub(super) const Q: usize = 128;
pub(super) const WORD: usize = 128;
pub(super) const MESSAGE: usize = 50;
pub(super) type Distribution = [f32; Q];

// Positions in payload order, recovered from a reference encoder
// transmission with distinguishable input symbols. Prepend the known
// punctured zero and apply the self-inverse XOR butterfly to its 127
// transmitted symbols. The indices of results 1 through 50 give this map.
const PAYLOAD_POSITIONS: [usize; MESSAGE] = [
    27, 44, 96, 49, 69, 42, 80, 23, 67, 41, 28, 38, 15, 72, 26, 37, 48, 25, 68, 35, 22, 66, 21, 40,
    65, 14, 19, 13, 36, 11, 7, 24, 34, 33, 20, 64, 18, 17, 32, 16, 12, 10, 9, 8, 6, 5, 4, 3, 2, 1,
];

const fn information_positions() -> [bool; WORD] {
    let mut result = [false; WORD];
    let mut i = 0;
    while i < MESSAGE {
        result[PAYLOAD_POSITIONS[i]] = true;
        i += 1;
    }
    result
}

const INFORMATION: [bool; WORD] = information_positions();

pub(super) fn likelihoods(powers: &[Distribution], exponent: f32) -> Vec<Distribution> {
    let mut rows = powers.to_vec();
    for row in &mut rows[1..] {
        if exponent == 0.0 {
            continue;
        }
        let peak = row.iter().copied().fold(0.0, f32::max);
        for power in row.iter_mut() {
            // Powers are measured against the median noise floor. The upper
            // bound retains alternatives when a carrier dominates the bin.
            *power = ((*power - peak) * exponent).max(-24.0).exp();
        }
    }
    for row in &mut rows[1..] {
        normalize(row);
    }
    rows[0][0] = 1.0;
    rows
}

fn normalize(row: &mut Distribution) {
    let total: f32 = row.iter().sum();
    if total > f32::MIN_POSITIVE && total.is_finite() {
        let inverse = total.recip();
        for value in row {
            *value *= inverse;
        }
    } else {
        row.fill(1.0 / Q as f32);
    }
}

fn walsh_hadamard(row: &mut Distribution) {
    let mut half = 1;
    while half < Q {
        for block in row.chunks_exact_mut(half * 2) {
            let (lo, hi) = block.split_at_mut(half);
            for (a, b) in lo.iter_mut().zip(hi) {
                let x = *a;
                *a = x + *b;
                *b = x - *b;
            }
        }
        half *= 2;
    }
}

// The distribution of a XOR b is a convolution on the group of 7-bit
// symbols. Its Walsh-Hadamard transform is the product of the transforms.
fn xor_convolution(a: &Distribution, b: &Distribution) -> Distribution {
    let (mut a, mut b) = (*a, *b);
    walsh_hadamard(&mut a);
    walsh_hadamard(&mut b);
    for (x, y) in a.iter_mut().zip(b) {
        *x *= y;
    }
    walsh_hadamard(&mut a);
    for x in &mut a {
        *x = x.max(0.0);
    }
    normalize(&mut a);
    a
}

fn successive_cancel(
    rows: &[Distribution],
    mut first: usize,
    data: &mut [u8; WORD],
    word: &mut [usize],
    scratch: &mut [Distribution],
) {
    let half = rows.len() / 2;
    if half == 0 {
        let symbol = if INFORMATION[first] {
            rows[0]
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.total_cmp(b))
                .unwrap()
                .0
        } else {
            0
        };
        data[first] = symbol as u8;
        word[0] = symbol;
        return;
    }

    let (lo, hi) = rows.split_at(half);
    let (word_lo, word_hi) = word.split_at_mut(half);
    let (merged, sub_scratch) = scratch.split_at_mut(half);

    // The upper half of the input is recovered from the XOR of the
    // encoded halves. Then condition the lower half on those decisions.
    for ((a, b), row) in lo.iter().zip(hi).zip(merged.iter_mut()) {
        *row = xor_convolution(a, b);
    }
    first += half;
    successive_cancel(merged, first, data, word_hi, sub_scratch);

    for (((a, b), &decided), row) in lo.iter().zip(hi).zip(word_hi.iter()).zip(merged.iter_mut()) {
        *row = std::array::from_fn(|i| a[i] * b[i ^ decided]);
        normalize(row);
    }
    successive_cancel(merged, first - half, data, word_lo, sub_scratch);

    for (&a, b) in word_lo.iter().zip(word_hi) {
        *b ^= a;
    }
}

pub(super) fn decode(rows: &[Distribution]) -> ([u8; MESSAGE], [usize; WORD]) {
    let mut data = [0; WORD];
    let mut word = [0; WORD];
    let mut scratch = vec![[0.0; Q]; WORD - 1];
    successive_cancel(rows, 0, &mut data, &mut word, &mut scratch);
    let message = PAYLOAD_POSITIONS.map(|index| data[index]);
    (message, word)
}

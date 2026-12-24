//! Calls sent as a 12-bit hash. Every decoder in a process shares the table of calls heard, and each
//! full decode ages it, so this test has a process to itself: keep it the only one in this file.

mod synthetic;
use synthetic::noisy;

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};

/// WSJT-X's hash of a call (ihashcall), 22 bits.
fn hash22(call: &str) -> u32 {
    const C: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
    let mut n: u64 = 0;
    for i in 0..11 {
        let c = call.as_bytes().get(i).copied().unwrap_or(b' ');
        n = 38 * n + C.iter().position(|&x| x == c).unwrap() as u64;
    }
    (n.wrapping_mul(47_055_833_459) >> 42) as u32
}

/// Portable forms of the test call (A/KD0TST..999/KD0TST, KD0TST/A..KD0TST/ZZZZ) whose 12-bit
/// hash is `target`'s.
fn collisions(target: &str) -> impl Iterator<Item = String> + '_ {
    let n12 = hash22(target) >> 10;
    let word = |alphabet: &'static [u8], len: u32, i: u32| -> String {
        let n = alphabet.len() as u32;
        (0..len).rev().map(|k| alphabet[(i / n.pow(k) % n) as usize] as char).collect()
    };
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let prefixed = (1..=3u32).flat_map(move |len| (0..36u32.pow(len)).map(move |i| format!("{}/KD0TST", word(ALNUM, len, i))));
    let suffixed = (1..=4u32).flat_map(move |len| (0..26u32.pow(len)).map(move |i| format!("KD0TST/{}", word(ALPHA, len, i))));
    prefixed.chain(suffixed).filter(move |c| c != target && hash22(c) >> 10 == n12)
}

/// A 12-bit hash shared by several calls heard reads as the latest of them, and always as our own
/// call when it's ours (as WSJT-X: an RR73 to us never reads as someone else's).
#[test]
fn hash_collisions_prefer_our_call_then_the_latest() {
    FtxEncoder::remember("VP2V/WE9G");
    let mode = FtxMode::Ft8;
    // Two calls that collide, and not with ours.
    let a = "KD0TST/A".to_string();
    assert_ne!(hash22(&a) >> 10, hash22("KD0TST") >> 10);
    let b = collisions(&a).next().unwrap();
    let (tones, norm) = FtxEncoder::tones(&format!("<{a}> VP2V/WE9G RR73"), mode).unwrap();
    assert_eq!(norm, format!("<{a}> VP2V/WE9G RR73"));
    let x = noisy(mode, &[(tones, 1200.0)]);
    let mut dec = FtxDecoder::new(mode);
    FtxEncoder::remember(&b);
    assert!(dec.decode(&x, 2).iter().any(|g| g.text == format!("<{b}> VP2V/WE9G RR73")), "latest: {b}");
    FtxEncoder::remember(&a);
    assert!(dec.decode(&x, 2).iter().any(|g| g.text == format!("<{a}> VP2V/WE9G RR73")), "latest: {a}");

    // A call colliding with ours, heard after our call was sent: the RR73 is still to us.
    let other = collisions("KD0TST").next().unwrap();
    let (tones, _) = FtxEncoder::tones("<KD0TST> VP2V/WE9G RR73", mode).unwrap();
    FtxEncoder::remember(&other);
    dec.set_ap("KD0TST", "", None);
    let got = dec.decode(&noisy(mode, &[(tones, 1200.0)]), 2);
    assert!(got.iter().any(|g| g.text == "<KD0TST> VP2V/WE9G RR73"), "{other}: {got:?}");
}

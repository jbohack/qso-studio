//! The end of a contact: RR73, RRR or 73 from the station being worked, tried as a whole message
//! once one is due.

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};

const DX_HZ: i32 = 1500;

struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
    }
    fn gauss(&mut self) -> f64 {
        (-2.0 * self.uniform().ln()).sqrt() * (std::f64::consts::TAU * self.uniform()).cos()
    }
}

/// Noise with `message` at `snr` dB in 2500 Hz.
fn period(mode: FtxMode, message: &str, hz: f64, snr: f64, seed: u64) -> Vec<f32> {
    let (tones, sent) = FtxEncoder::tones(message, mode).unwrap();
    assert_eq!(sent, message);
    noisy_period(mode, &tones, hz, snr, seed)
}

fn noisy_period(mode: FtxMode, tones: &[u8], hz: f64, snr: f64, seed: u64) -> Vec<f32> {
    let mut rng = Rng(seed);
    let mut x: Vec<f32> = (0..(mode.decode_at() * 12_000.0) as usize).map(|_| 0.03 * rng.gauss() as f32).collect();
    let gain = 0.03 * (2.0 * 2500.0 / 6000.0 * 10f64.powf(snr / 10.0)).sqrt() as f32;
    let start = (mode.tx_start() * 12_000.0) as usize;
    for (y, s) in x[start..].iter_mut().zip(FtxEncoder::audio(tones, mode, hz, 12_000.0)) {
        *y += gain * s;
    }
    x
}

#[test]
fn closing_must_agree_with_the_received_payload() {
    let message = "KD0TST K1ABC RR73";
    for mode in [FtxMode::Ft8, FtxMode::Ft4] {
        let mut decoder = FtxDecoder::new(mode);
        let (mut tones, _) = FtxEncoder::tones(message, mode).unwrap();
        // Invert each complete payload symbol, preserving synchronization, CRC and parity.
        if mode == FtxMode::Ft8 {
            for tone in &mut tones[7..32] {
                *tone = [7, 4, 5, 6, 1, 2, 3, 0][usize::from(*tone)];
            }
        } else {
            for i in (5..34).chain(38..47) {
                tones[i] ^= 2;
            }
        }
        for seed in 1..=4 {
            let samples = noisy_period(mode, &tones, f64::from(DX_HZ), -18.0, seed);
            let plain = decode(&mut decoder, &samples, false);
            let hinted = decode(&mut decoder, &samples, true);
            assert_eq!(hinted, plain, "{mode} seed {seed}: hint invented a closing");
        }
    }
}

/// The rows of one period, with and without a closing expected from K1ABC.
fn decode(decoder: &mut FtxDecoder, samples: &[f32], closing: bool) -> Vec<String> {
    decoder.clear_history();
    decoder.set_ap("KD0TST", "K1ABC", Some(DX_HZ));
    decoder.expect_closing(closing);
    decoder.decode(samples, 2).into_iter().map(|r| r.text).collect()
}

#[test]
fn an_expected_closing_decodes_weaker_signals() {
    for (mode, snr) in [(FtxMode::Ft8, -22.5), (FtxMode::Ft4, -18.5)] {
        let mut decoder = FtxDecoder::new(mode);
        let (mut expected, mut plain) = (0, 0);
        for seed in 0..30 {
            let message = ["KD0TST K1ABC RR73", "KD0TST K1ABC RRR", "KD0TST K1ABC 73"][seed as usize % 3];
            let samples = period(mode, message, f64::from(DX_HZ) + 2.0, snr, seed + 1);
            for (closing, count) in [(true, &mut expected), (false, &mut plain)] {
                let rows = decode(&mut decoder, &samples, closing);
                *count += rows.iter().filter(|r| *r == message).count();
                // Never one closing for another, either.
                assert!(!rows.iter().any(|r| r.starts_with("KD0TST K1ABC") && r != message), "{mode} {seed}: {rows:?}");
            }
        }
        println!("{mode}: {expected} of 30 with a closing expected, {plain} without");
        assert!(expected >= plain + 3, "{mode}: {expected} with, {plain} without");
    }
}

/// A false RR73 would end and log the contact.
#[test]
fn other_messages_never_read_as_the_closing() {
    let messages = ["KD0TST K1ABC R-02", "KD0TST K1ABC -01", "KD0TST/P K1ABC RR73", "CQ K1ABC FN42", "KD0TST K1ABC FN42"];
    for (mode, level) in [(FtxMode::Ft8, -18.0), (FtxMode::Ft4, -14.0)] {
        let mut decoder = FtxDecoder::new(mode);
        for seed in 0..40 {
            let message = messages[seed as usize % messages.len()];
            let snr = level - f64::from(seed as u32 / 5);
            let rows = decode(&mut decoder, &period(mode, message, f64::from(DX_HZ), snr, seed + 100), true);
            assert!(!rows.iter().any(|r| r != message && r.starts_with("KD0TST K1ABC")), "{mode} {message} at {snr} dB: {rows:?}");
        }
    }
}

#[test]
fn closing_window_checks_the_synchronized_frequency() {
    // The coarse bins (1503.125 and 1500 Hz) are inside the window, but
    // synchronization finds the signal on the far side of the 20 Hz limit.
    for (mode, dx, snr, seed, message) in [
        (FtxMode::Ft8, 1523, -22.5, 1, "KD0TST K1ABC RR73"),
        (FtxMode::Ft4, 1480, -18.5, 11, "KD0TST K1ABC RRR"),
    ] {
        let samples = period(mode, message, 1502.0, snr, seed);
        let mut decoder = FtxDecoder::new(mode);
        let mut rows = |closing| {
            decoder.clear_history();
            decoder.set_ap("KD0TST", "K1ABC", Some(dx));
            decoder.expect_closing(closing);
            decoder.decode(&samples, 2)
        };
        assert_eq!(rows(true), rows(false), "{mode}: out-of-window hint");
    }
}

#[test]
fn a_closing_is_tried_only_when_due_and_near_the_station() {
    let mode = FtxMode::Ft8;
    let message = "KD0TST K1ABC RR73";
    let mut decoder = FtxDecoder::new(mode);
    // A period that needs the whole message to be assumed.
    let samples = |seed, hz| period(mode, message, hz, -22.5, seed);
    let seed = (1..60)
        .find(|&s| {
            let x = samples(s, f64::from(DX_HZ));
            !decode(&mut decoder, &x, true).is_empty() && decode(&mut decoder, &x, false).is_empty()
        })
        .expect("no period decoded only with the closing expected");
    // Setting AP again turns it off.
    decoder.set_ap("KD0TST", "K1ABC", Some(DX_HZ));
    decoder.expect_closing(true);
    decoder.set_ap("KD0TST", "K1ABC", Some(DX_HZ));
    decoder.clear_history();
    assert!(decoder.decode(&samples(seed, f64::from(DX_HZ)), 2).is_empty());
    // The same signal, but the station we're working is 50 Hz away.
    decoder.clear_history();
    decoder.set_ap("KD0TST", "K1ABC", Some(DX_HZ - 50));
    decoder.expect_closing(true);
    assert!(decoder.decode(&samples(seed, f64::from(DX_HZ)), 2).is_empty());
}

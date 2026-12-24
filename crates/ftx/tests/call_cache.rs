//! The callsign cache behind `<...>` is shared by everything in the process, and these tests fill
//! and age it, so they're in a binary of their own and take turns.

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};
use std::sync::Mutex;

static TURN: Mutex<()> = Mutex::new(());

/// Portable forms of the test call: K1ABC/AAAA, K1ABC/BAAA... (WSJT-X's hash is often the same for
/// calls that differ by one in the last letter.)
fn call(i: usize) -> String {
    let letter = |k: u32| (b'A' + (i / 26usize.pow(k) % 26) as u8) as char;
    format!("K1ABC/{}{}{}{}", letter(0), letter(1), letter(2), letter(3))
}

/// A period in which KD0TST gets a report from `call`, sent as its 22-bit hash.
fn report_from(call: &str) -> Vec<f32> {
    let mode = FtxMode::Ft8;
    let (tones, _) = FtxEncoder::tones(&format!("KD0TST <{call}> -05"), mode).unwrap();
    let mut samples = vec![0.0; (mode.period() * 12_000.0) as usize];
    let audio = FtxEncoder::audio(&tones, mode, 1200.0, 12_000.0);
    samples[6000..6000 + audio.len()].copy_from_slice(&audio);
    samples
}

/// Whether that period now shows the call. Reads the cache without changing it.
fn known(call: &str, samples: &[f32]) -> bool {
    let rows = FtxDecoder::supplemental(FtxMode::Ft8).decode(samples, 1);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let shown = &rows[0].text;
    assert!(shown == &format!("KD0TST <{call}> -05") || shown == "KD0TST <...> -05", "{call}: {shown}");
    shown.contains(call)
}

#[test]
fn a_full_cache_drops_the_oldest_calls() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    // Making the audio saves the call too, so do it first.
    let probes: Vec<_> = [10, 500, 2500, 4999].map(|i| (call(i), report_from(&call(i)))).into();
    let mut again = 0;
    for i in 0..5000 {
        FtxEncoder::remember(&call(i));
        if i % 1000 == 0 {
            FtxEncoder::remember(&call(10)); // still heard now and then
            again += 1;
        }
    }
    assert_eq!(again, 5);
    let found: Vec<bool> = probes.iter().map(|(c, x)| known(c, x)).collect();
    assert_eq!(found, [true, false, true, true]);
}

#[test]
fn calls_are_kept_ten_minutes_in_either_mode() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    for (n, mode, kept, dropped) in [(6000, FtxMode::Ft8, 39, 43), (6001, FtxMode::Ft4, 79, 83)] {
        let heard = call(n);
        let samples = report_from(&heard);
        let silence = vec![0.0; (mode.decode_at() * 12_000.0) as usize];
        let mut decoder = FtxDecoder::new(mode);
        for slot in 1..=dropped {
            decoder.decode(&silence, 1);
            if slot == kept {
                assert!(known(&heard, &samples), "{mode}: forgotten early");
            }
        }
        assert!(!known(&heard, &samples), "{mode}: kept too long");
    }
}

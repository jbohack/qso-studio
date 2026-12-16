//! FT8 and FT4 timing pinned to WSJT-X 2.7: periods and their even/odd parity, waveform lengths,
//! where a transmission starts and how DT is measured.

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode};

const RATE: f64 = 12_000.0;

/// WSJT-X's "Tx first" test (mainwindow.cpp guiUpdate): the milliseconds since UTC midnight,
/// `t2p = fmod(tsec, 2*TRperiod)`, transmit in the first half.
fn wsjtx_first_half(mode: FtxMode, t: f64) -> bool {
    let ms = (t * 1000.0).round() as i64 % 86_400_000;
    let tsec = 0.001 * ms as f64;
    tsec % (2.0 * mode.period()) < mode.period()
}

#[test]
fn periods_and_parity_match_wsjtx_across_midnight() {
    let periods = [(FtxMode::Ft8, 15.0), (FtxMode::Ft4, 7.5), (FtxMode::Ft2, 3.75)];
    for (mode, period) in periods {
        assert_eq!(mode.period(), period);
        // A day holds a whole number of period pairs, so the parity counted from 1970 is the
        // parity counted from each UTC midnight, as WSJT-X counts it.
        assert_eq!(86_400.0 % (2.0 * period), 0.0, "{mode}");
        let midnight = 1_798_761_600.0; // 2027-01-01 00:00:00 UTC
        let mut t = midnight - 3.0 * period;
        while t < midnight + 3.0 * period {
            for into in [0.001, 0.25 * period, period - 0.001] {
                let at = t + into;
                let slot = mode.slot(at);
                assert_eq!(mode.start_of_slot(slot), t, "{mode} at {at}");
                assert_eq!(slot % 2 == 0, wsjtx_first_half(mode, at), "{mode} at {at}");
            }
            t += period;
        }
    }
}

#[test]
fn waveforms_have_wsjtx_lengths() {
    // helper_functions.cpp tx_duration: 79 x 1920 samples for FT8 and 105 x 576 for FT4 (ramp
    // symbols included), at 12 kHz. WSJT-X adds 1 s to keep its transmit window open.
    for (mode, symbols, samples_per_symbol) in [(FtxMode::Ft8, 79, 1920), (FtxMode::Ft4, 105, 576)] {
        let (tones, _) = FtxEncoder::tones("CQ K1ABC FN42", mode).unwrap();
        assert_eq!(tones.len(), symbols, "{mode}");
        let wave = FtxEncoder::audio(&tones, mode, 1500.0, RATE);
        assert_eq!(wave.len(), symbols * samples_per_symbol, "{mode}");
        assert!((mode.tx_duration() * RATE - wave.len() as f64).abs() < 0.5, "{mode}");
        // The whole frame ends inside the period at DT 0.
        assert!(mode.tx_start() + mode.tx_duration() < mode.period(), "{mode}");
    }
}

#[test]
fn transmissions_start_where_wsjtx_measures_dt_zero() {
    // DT 0 puts the first Costas symbol 0.5 s into the period. FT8's waveform starts with it
    // (gen_ft8wave shapes the first symbol). FT4's starts with a ramp symbol one symbol
    // earlier (ft4sim.f90: `k=nint((xdt+0.5)/dt)-NSPS`).
    assert_eq!(FtxMode::TX_START, 0.5);
    assert_eq!(FtxMode::Ft8.tx_start(), 0.5);
    assert!((FtxMode::Ft4.tx_start() - (0.5 - 576.0 / RATE)).abs() < 1e-9);
    // FT2 follows the same rule with its 24 ms ramp symbol.
    assert!((FtxMode::Ft2.tx_start() - (0.5 - 288.0 / RATE)).abs() < 1e-9);
}

/// One message sent `dt` seconds late, placed as WSJT-X's simulators place it: FT8 from
/// 0.5 s + DT (ft8sim.f90: `cshift(c0,-nint((xdt+0.5)/dt))`), FT4 one ramp symbol earlier.
fn frame(mode: FtxMode, dt: f64) -> Vec<f32> {
    let (tones, _) = FtxEncoder::tones("K1ABC W9XYZ -12", mode).unwrap();
    let ramp = if mode == FtxMode::Ft4 { 576 } else { 0 };
    let start = ((0.5 + dt) * RATE).round() as usize - ramp;
    let mut samples = vec![0.0f32; start];
    samples.extend(FtxEncoder::audio(&tones, mode, 1500.0, RATE).iter().map(|x| 0.1 * x));
    samples.resize((mode.decode_at() * RATE) as usize, 0.0);
    // Faint deterministic noise, so the decoder sees a noise floor.
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    for x in &mut samples {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *x += ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.01;
    }
    samples
}

#[test]
fn native_dt_is_measured_like_wsjtx() {
    for mode in [FtxMode::Ft8, FtxMode::Ft4] {
        for dt in [-0.4, 0.0, 0.2, 0.7] {
            let rows = FtxDecoder::new(mode).decode(&frame(mode, dt), 2);
            let row = rows.iter().find(|r| r.text == "K1ABC W9XYZ -12").unwrap_or_else(|| panic!("{mode} {dt}: {rows:?}"));
            assert!((row.dt - dt).abs() <= 0.01, "{mode}: sent at DT {dt}, measured {}", row.dt);
        }
    }
}

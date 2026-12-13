//! Explicit opt-in only. Point QSO_STUDIO_DATA at a fresh test directory.
use qso_ftx::{FtxEncoder, FtxMode, JtdxDecoder};

#[test]
#[ignore = "requires QSO_STUDIO_JTDX and an isolated QSO_STUDIO_DATA directory"]
fn jtdx_ce_decodes_synthetic_periods() {
    assert!(std::env::var_os("QSO_STUDIO_DATA").is_some());
    let decoder = JtdxDecoder::new().expect("set QSO_STUDIO_JTDX to the absolute jtdxjt9 path");
    for mode in [FtxMode::Ft8, FtxMode::Ft4, FtxMode::Ft2] {
        let (tones, text) = FtxEncoder::tones("CQ KD0TST DM79", mode).unwrap();
        let wave = FtxEncoder::audio(&tones, mode, 1350.0, 12_000.0);
        let mut samples = vec![0.0; (12_000.0 * mode.decode_at()) as usize];
        let offset = (mode.tx_start() * 12_000.0).round() as usize;
        for (sample, value) in samples[offset..].iter_mut().zip(wave) {
            *sample = value * 0.3;
        }
        for depth in [2, 3] {
            let rows = decoder
                .try_decode(&samples, mode, depth, 20.0)
                .expect("incomplete slot");
            assert!(
                rows.iter()
                    .any(|row| row.text == text && row.freq.abs_diff(1350) <= 8),
                "{mode} depth {depth} missed the test message"
            );
        }
    }
}

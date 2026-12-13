//! The 3.75-second FT2 waveform uses the FT4 channel code and tones at twice the symbol rate.

use qso_common::FtxMode;

use crate::{ffi, ftx::NativeDecoder, FtxEncoder, Raw};

const SAMPLE_RATE: usize = 12_000;
const SLOT_SAMPLES: usize = 45_000;
const SYMBOL_SAMPLES: usize = 288;
const FRAME_SAMPLES: usize = 105 * SYMBOL_SAMPLES;
const MIN_HZ: i32 = 100;
const MAX_HZ: i32 = 3100;
const SYMBOL_PERIOD: f64 = SYMBOL_SAMPLES as f64 / SAMPLE_RATE as f64;

/// Decodes 12 kHz, mono, slot-aligned FT2 audio at its native sample rate.
pub struct Ft2Decoder {
    decoder: NativeDecoder,
}

impl Default for Ft2Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Ft2Decoder {
    /// Decodium measures DT from 0.5 s to the first Costas symbol, which follows the ramp.
    pub const NOMINAL_START: f64 = FtxMode::Ft2.tx_start();

    pub fn new() -> Self {
        Self {
            // The waterfall needs room above the highest tone-0 frequency for all four tones.
            decoder: NativeDecoder::new(
                FtxMode::Ft2,
                MIN_HZ as f32 / 2.0,
                (MAX_HZ + 126) as f32 / 2.0,
            ),
        }
    }

    pub fn set_ap(&mut self, my_call: &str, dx_call: &str, dx_freq: Option<i32>) {
        self.decoder
            .set_ap(my_call, dx_call, dx_freq.map(|hz| hz / 2));
    }

    /// `dt` is measured from the nominal FT2 start; frequency is tone 0 in audio Hz.
    pub fn decode(&mut self, samples: &[f32], depth: i32) -> Vec<Raw> {
        let samples = &samples[..samples.len().min(SLOT_SAMPLES)];
        if samples.len() < FRAME_SAMPLES - SAMPLE_RATE / 8 {
            return Vec::new();
        }

        let mut results = self
            .decoder
            .decode_with_frequency_scale(samples, depth, 2.0);
        results.retain(|r| (MIN_HZ..=MAX_HZ).contains(&r.freq));
        for result in &mut results {
            result.dt = (result.dt + 0.5) / 2.0 - Self::NOMINAL_START;
            // The half-rate clock adds 3 dB of bandwidth correction. The legacy estimator's
            // live-audio calibration then reads 5 dB high on FT2 (4.94 dB mean across
            // 48 JTDX reference signals, also verified with known 2500 Hz noise power).
            result.snr = (result.snr + 3 - 5).clamp(-24, 49);
        }
        results
    }
}

pub struct Ft2Encoder;

impl Ft2Encoder {
    /// Encode FT2 channel tones and return the message as it will be received.
    pub fn tones(text: &str) -> Option<(Vec<u8>, String)> {
        FtxEncoder::tones(text, FtxMode::Ft2)
    }

    /// 24 ms GFSK symbols in the requested output sample rate; `base_hz` is tone 0.
    pub fn audio(tones: &[u8], base_hz: f64, sample_rate: f64) -> Vec<f32> {
        FtxEncoder::synthesize(tones, ffi::QS_FT2, SYMBOL_PERIOD, base_hz, sample_rate)
    }
}

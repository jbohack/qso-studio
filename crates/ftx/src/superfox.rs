//! Receive-only SuperFox decoder for 12 kHz station audio.
//!
//! The on-air waveform and payload are documented by the WSJT-X SuperFox
//! protocol, including lib/superfox/superfox_qpc_2.txt. No on-air verification
//! value is exposed through the decode rows.

mod audio;
mod payload;
mod polar;

use crate::Raw;

/// Decode a UTC-aligned even FT8 period. The first 13.9 seconds suffice at
/// nominal timing. The input may include the remainder of the 15-second slot.
pub fn decode(samples: &[f32]) -> Vec<Raw> {
    decode_frame(samples).0
}

/// Decode rows and return a separate verification value, when the complete
/// frame identifies an unambiguous standard call and carries a nonzero
/// six-digit code. Treat the verification value as sensitive.
pub fn decode_frame(samples: &[f32]) -> (Vec<Raw>, Option<(String, u32)>) {
    if !(166_800..=180_000).contains(&samples.len()) || samples.iter().any(|s| !s.is_finite()) {
        return (Vec::new(), None);
    }

    for sync in audio::synchronize(samples) {
        for offset in [0, -48, 48, -96, 96, -144, 144] {
            let start = sync.start.saturating_add_signed(offset);
            let Some(powers) = audio::symbol_powers(samples, start, sync.frequency) else {
                continue;
            };
            for exponent in [0.0, 0.65, 1.0, 0.4] {
                let likelihoods = polar::likelihoods(&powers, exponent);
                let (message, symbols) = polar::decode(&likelihoods);
                if !payload::checksum_matches(&message) {
                    continue;
                }
                let snr = audio::estimate_snr(&powers, &symbols);
                if !snr.is_finite() || snr < -16.5 {
                    continue;
                }
                let dt = (start as f32 / audio::SAMPLE_RATE - 0.5) * 10.0;
                if let Some(frame) = payload::unpack(
                    &message,
                    snr.round() as i32,
                    f64::from(dt.round()) / 10.0,
                    sync.frequency.round() as i32,
                ) {
                    return frame;
                }
            }
        }
    }

    (Vec::new(), None)
}

#[cfg(test)]
mod tests;

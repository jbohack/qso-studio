//! Radio audio, ported from Sources/App/Audio.swift: device listing and matching
//! ([`AudioDevices`]), receive ([`RxAudio`]: 12 kHz ring by UTC, level, waterfall and the web
//! page's waterfall JSON) and transmit ([`TxAudio`]: plays at an exact UTC time).
//!
//! Audio goes through cpal (Core Audio on macOS, WASAPI on Windows, ALSA on Linux; JACK with the
//! `jack` feature). `RxAudio` and `TxAudio` are `Send + Sync`, meant to be shared in an `Arc`;
//! their cpal streams live on threads of their own.

pub mod devices;
pub mod resample;
pub mod rx;
pub mod tx;
pub mod waterfall;

use std::sync::Arc;

pub use devices::{AudioDevices, DeviceInfo};
pub use resample::Resampler;
pub use rx::{RxAudio, RxState, RxStatus};
pub use tx::{PlayReport, TxAudio, TxStatus};

/// Told that a status `version` bumped. Called on an audio thread with no lock held.
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;
/// Given a line for the station's log. Called on an audio thread with no lock held.
pub type LogCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn shareable() {
        assert_send_sync::<RxAudio>();
        assert_send_sync::<TxAudio>();
        assert_send_sync::<Arc<RxAudio>>();
    }
}

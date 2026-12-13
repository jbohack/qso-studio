//! Native WSPR-2 Type 1 modulation and offline spot decoding.

mod channel;
mod receiver;

/// Permitted WSPR power levels in dBm.
pub const POWERS: [i32; 19] = [
    0, 3, 7, 10, 13, 17, 20, 23, 27, 30, 33, 37, 40, 43, 47, 50, 53, 57, 60,
];

const SYMBOLS: usize = 162;
const SYMBOL_RATE: f64 = 12_000.0 / 8_192.0;

/// One decoded Type 1 beacon. Frequency is the midpoint of the four audio
/// tones at mid-frame, and drift is the signed frequency change over the frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub call: String,
    pub grid: String,
    pub dbm: i32,
    /// Estimated SNR in a 2,500 Hz reference bandwidth.
    pub snr: i32,
    /// Start time in seconds relative to the nominal UTC slot start plus 1 s.
    pub dt: f64,
    pub hz: f64,
    pub drift: i32,
}

/// Whether these fields can be sent in a standard Type 1 frame.
/// A six-character Maidenhead locator uses its first four characters on the air.
pub fn valid_message(call: &str, grid: &str, dbm: i32) -> bool {
    channel::pack(call, grid, dbm).is_some()
}

/// Synthesize the 162 symbols of a Type 1 beacon, without slot padding.
/// Frequency is the midpoint of the four audio tones.
pub fn encode(call: &str, grid: &str, dbm: i32, hz: f64, sample_rate: f64) -> Option<Vec<f32>> {
    let payload = channel::pack(call, grid, dbm)?;
    if !sample_rate.is_finite()
        || !(1.0..=384_000.0).contains(&sample_rate)
        || !hz.is_finite()
        || hz <= 1.5 * SYMBOL_RATE
        || hz + 1.5 * SYMBOL_RATE >= sample_rate / 2.0
    {
        return None;
    }

    let samples_per_symbol = sample_rate / SYMBOL_RATE;
    let mut output = Vec::with_capacity((SYMBOLS as f64 * samples_per_symbol).round() as usize);
    let mut phase: f64 = 0.0;
    for (index, tone) in channel::symbols(payload).into_iter().enumerate() {
        let end = ((index + 1) as f64 * samples_per_symbol).round() as usize;
        let advance =
            std::f64::consts::TAU * (hz + (f64::from(tone) - 1.5) * SYMBOL_RATE) / sample_rate;
        while output.len() < end {
            output.push((0.8 * phase.sin()) as f32);
            phase += advance;
            if phase >= std::f64::consts::TAU {
                phase -= std::f64::consts::TAU;
            }
        }
    }
    // A raised-cosine ramp of 10 ms at each end: a step there would splatter (key clicks).
    let ramp = ((RAMP_SECONDS * sample_rate).round() as usize).min(output.len() / 2);
    let len = output.len();
    for i in 0..ramp {
        let gain = (0.5 - 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / ramp as f64).cos()) as f32;
        output[i] *= gain;
        output[len - 1 - i] *= gain;
    }
    Some(output)
}

/// The length of the raised-cosine ramp at each end of a transmission.
const RAMP_SECONDS: f64 = 0.010;

/// Decode an aligned 120-second slot of 12 kHz mono audio in the standard
/// 200 Hz WSPR sub-band centered at 1,500 Hz. All processing is local.
pub fn decode(samples: &[f32]) -> Vec<Spot> {
    receiver::decode(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receives_a_beacon_with_linear_frequency_drift() {
        let hz = 1598.25;
        let drift = -3.5;
        let time = 0.25;
        let payload = channel::pack("9A1ABC", "JN85", 23).unwrap();
        let start = (time * 12000.0) as usize;
        let mut audio = vec![0.0; 120 * 12000];
        let mut phase: f64 = 0.0;
        let tones = channel::symbols(payload);
        let length = SYMBOLS * 8192;
        for (i, sample) in audio[start..start + length].iter_mut().enumerate() {
            *sample = (0.35 * phase.sin()) as f32;
            let instantaneous = hz
                + (f64::from(tones[i / 8192]) - 1.5) * SYMBOL_RATE
                + drift * (i as f64 / length as f64 - 0.5);
            phase += std::f64::consts::TAU * instantaneous / 12_000.0;
        }
        let spots = decode(&audio);
        assert_eq!(spots.len(), 1, "{spots:?}");
        let spot = &spots[0];
        assert_eq!(
            (&spot.call[..], &spot.grid[..], spot.dbm),
            ("9A1ABC", "JN85", 23)
        );
        assert!((spot.hz - hz).abs() < 0.2, "{spot:?}");
        assert!((spot.dt - (time - 1.0)).abs() < 0.15, "{spot:?}");
        assert!((f64::from(spot.drift) - drift).abs() < 0.6, "{spot:?}");
    }
}

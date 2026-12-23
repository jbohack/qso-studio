//! A frame's tones and the audio a transmitter plays.

use crate::code;
use crate::speed::{Speed, SYMBOLS};
use crate::Frame;

/// The tone's peak level, as FT8's and WSPR's: the output attenuation sets the drive.
const LEVEL: f64 = 0.8;
/// A raised-cosine ramp at each end: a step would splatter (key clicks).
const RAMP_SECONDS: f64 = 0.005;

/// The 79 tones (0–7) of a frame.
pub fn tones(frame: &Frame, speed: Speed) -> [u8; SYMBOLS] {
    let word = code::encode(frame.bits, frame.kind);
    let costas = speed.costas();
    let data = |i: usize| word[3 * i..3 * i + 3].iter().fold(0, |v, &b| (v << 1) | u8::from(b));
    std::array::from_fn(|i| match i % 36 {
        n if n < 7 => costas[i / 36][n],
        // 29 symbols of parity, then 29 of message.
        n => data(i / 36 * 29 + n - 7),
    })
}

/// The audio of one frame at `rate`, its lowest tone at `hz`: continuous-phase tones scaled by
/// `gain`.
pub fn audio(frame: &Frame, speed: Speed, hz: f64, rate: f64, gain: f32) -> Vec<f32> {
    let symbol = speed.symbol() as f64 / crate::RATE as f64 * rate;
    let len = (symbol * SYMBOLS as f64).round() as usize;
    let ramp = ((RAMP_SECONDS * rate).round() as usize).min(len / 2);
    let tones = tones(frame, speed);
    let mut phase = 0f64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let tone = tones[((i as f64 / symbol) as usize).min(SYMBOLS - 1)];
        let edge = i.min(len - 1 - i);
        let shape = if edge < ramp { 0.5 - 0.5 * (std::f64::consts::PI * (edge as f64 + 0.5) / ramp as f64).cos() } else { 1.0 };
        out.push((LEVEL * shape * phase.sin()) as f32 * gain);
        phase = (phase + std::f64::consts::TAU * (hz + f64::from(tone) * speed.spacing()) / rate) % std::f64::consts::TAU;
    }
    out
}

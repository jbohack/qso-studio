//! A phase-continuous SSTV encoder: the transmitter's audio, and the tests' and simulated station's signals.

use crate::mode::{rgb_to_yuv, Mode, Plane, What, BLACK_HZ, SYNC_HZ, WHITE_HZ};

const LEADER_HZ: f64 = 1900.0;

/// Tones in order: (Hz, seconds).
fn tones(mode: Mode, rgb: &[u8]) -> Vec<(f64, f64)> {
    let (w, h) = (mode.width(), mode.height());
    assert_eq!(rgb.len(), w * h * 3, "image size must match the mode");
    let mut out = vec![(LEADER_HZ, 0.300), (SYNC_HZ, 0.010), (LEADER_HZ, 0.300), (SYNC_HZ, 0.030)];
    let code = mode.vis();
    let mut ones = 0;
    for bit in 0..7 {
        let one = code >> bit & 1 == 1;
        ones += one as u32;
        out.push((if one { 1100.0 } else { 1300.0 }, 0.030));
    }
    out.push((if ones % 2 == 1 { 1100.0 } else { 1300.0 }, 0.030));
    out.push((SYNC_HZ, 0.030));
    let layout = mode.layout();
    if layout.lead_in > 0.0 {
        out.push((SYNC_HZ, layout.lead_in));
    }
    let pixel = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    let hz = |v: f64| BLACK_HZ + (WHITE_HZ - BLACK_HZ) * v.clamp(0.0, 255.0) / 255.0;
    for k in 0..layout.periods {
        let row = k * layout.rows_per_period;
        for s in &layout.segments {
            match s.what {
                What::Sync => out.push((SYNC_HZ, s.len)),
                What::Tone(f) => out.push((f, s.len)),
                What::RobotSeparator => out.push((if k % 2 == 0 { BLACK_HZ } else { WHITE_HZ }, s.len)),
                What::Pixels(plane) => {
                    let each = s.len / w as f64;
                    for x in 0..w {
                        let value = match plane {
                            Plane::R => pixel(x, row)[0] as f64,
                            Plane::G => pixel(x, row)[1] as f64,
                            Plane::B => pixel(x, row)[2] as f64,
                            Plane::Y0 => rgb_to_yuv(pixel(x, row))[0],
                            Plane::Y1 => rgb_to_yuv(pixel(x, row + 1))[0],
                            // Chroma is shared by two rows: send their average.
                            Plane::U | Plane::V => {
                                let c = if plane == Plane::U { 1 } else { 2 };
                                let next = if layout.rows_per_period == 2 { row + 1 } else { row };
                                (rgb_to_yuv(pixel(x, row))[c] + rgb_to_yuv(pixel(x, next))[c]) / 2.0
                            }
                            Plane::Chroma => {
                                // Even lines carry R-Y, odd ones B-Y, each for its pair of lines.
                                let pair = row - row % 2;
                                let c = if k % 2 == 0 { 2 } else { 1 };
                                (rgb_to_yuv(pixel(x, pair))[c] + rgb_to_yuv(pixel(x, pair + 1))[c]) / 2.0
                            }
                        };
                        out.push((hz(value), each));
                    }
                }
            }
        }
    }
    out
}

/// The audio of `mode` sending `rgb` (row-major, 3 bytes a pixel, the mode's size) at `rate`
/// samples a second, preceded by the leader and VIS code. A rate a little off 12 kHz models
/// a transmitter whose sound card clock is off.
pub fn encode(mode: Mode, rgb: &[u8], rate: f64) -> Vec<f32> {
    encode_mapped(mode, rgb, rate, |hz| hz)
}

/// `encode` with every tone moved by `map`: `|f| f + 50.0` for a mistuned receiver, or
/// `|f| MIRROR_HZ - f` for a lower-sideband signal heard on a USB dial.
pub fn encode_mapped(mode: Mode, rgb: &[u8], rate: f64, map: impl Fn(f64) -> f64) -> Vec<f32> {
    let tones = tones(mode, rgb);
    let total: f64 = tones.iter().map(|t| t.1).sum();
    let mut out = Vec::with_capacity((total * rate) as usize + 1);
    let (mut phase, mut t, mut end) = (0.0f64, 0.0f64, 0.0f64);
    for (hz, len) in tones {
        let hz = map(hz);
        end += len;
        // Each sample takes the tone sounding at its time, keeping the phase continuous.
        while t < end {
            out.push((phase.sin() * 0.5) as f32);
            phase = (phase + std::f64::consts::TAU * hz / rate) % std::f64::consts::TAU;
            t = out.len() as f64 / rate;
        }
    }
    out
}

/// A colour-bar test card with a grey ramp and a frame, at the mode's size.
pub fn test_card(mode: Mode) -> Vec<u8> {
    let (w, h) = (mode.width(), mode.height());
    const BARS: [[u8; 3]; 8] = [
        [255, 255, 255],
        [255, 255, 0],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [0, 0, 255],
        [0, 0, 0],
    ];
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let px = if x < 4 || y < 4 || x >= w - 4 || y >= h - 4 {
                [255, 255, 255]
            } else if y < h * 2 / 3 {
                BARS[x * BARS.len() / w]
            } else {
                let v = (x * 255 / (w - 1)) as u8;
                [v, v, v]
            };
            rgb.extend_from_slice(&px);
        }
    }
    rgb
}

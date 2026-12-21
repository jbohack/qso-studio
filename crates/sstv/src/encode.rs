//! A phase-continuous SSTV encoder: the transmitter's audio, and the tests' and simulated station's signals.

use crate::mode::{rgb_to_yuv, Mode, Plane, What, BLACK_HZ, SYNC_HZ, WHITE_HZ};

const LEADER_HZ: f64 = 1900.0;
/// Leader, break, leader and the 10 VIS bit slots.
const VIS_SECONDS: f64 = 0.910;

/// Audio being built: the samples so far and the oscillator's phase, which carries across tone
/// changes so there are no clicks.
struct Tones<F> {
    out: Vec<f32>,
    phase: f64,
    rate: f64,
    map: F,
}

impl<F: Fn(f64) -> f64> Tones<F> {
    /// Sounds `hz` (before `map`) up to the sample nearest `until` seconds. Boundaries are
    /// placed from absolute times, so rounding never accumulates over the picture.
    fn tone(&mut self, hz: f64, until: f64) {
        let end = (until * self.rate).round() as usize;
        let step = std::f64::consts::TAU * (self.map)(hz) / self.rate;
        let mut phase = self.phase;
        self.out.reserve(end.saturating_sub(self.out.len()));
        while self.out.len() < end {
            self.out.push((phase.sin() * 0.5) as f32);
            phase += step;
            if !(0.0..std::f64::consts::TAU).contains(&phase) {
                phase = phase.rem_euclid(std::f64::consts::TAU);
            }
        }
        self.phase = phase;
    }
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
    let (w, h) = (mode.width(), mode.height());
    assert_eq!(rgb.len(), w * h * 3, "image size must match the mode");
    let layout = mode.layout();
    let total = VIS_SECONDS + mode.duration();
    let mut t = Tones { out: Vec::with_capacity((total * rate) as usize + 1), phase: 0.0, rate, map };

    // Leader, break, leader, then the VIS code: start bit, 7 data bits LSB first (1100 Hz is a
    // one, 1300 Hz a zero), even parity, stop bit.
    let mut at = 0.0;
    macro_rules! send {
        ($hz:expr, $len:expr) => {{
            let len: f64 = $len;
            at += len;
            t.tone($hz, at);
        }};
    }
    send!(LEADER_HZ, 0.300);
    send!(SYNC_HZ, 0.010);
    send!(LEADER_HZ, 0.300);
    send!(SYNC_HZ, 0.030);
    let code = mode.vis();
    for bit in 0..7 {
        send!(if code >> bit & 1 == 1 { 1100.0 } else { 1300.0 }, 0.030);
    }
    send!(if code.count_ones() % 2 == 1 { 1100.0 } else { 1300.0 }, 0.030);
    send!(SYNC_HZ, 0.030);
    debug_assert!((at - VIS_SECONDS).abs() < 1e-9);
    if layout.lead_in > 0.0 {
        send!(SYNC_HZ, layout.lead_in);
    }

    let pixel = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    let hz = |v: f64| BLACK_HZ + (WHITE_HZ - BLACK_HZ) * v.clamp(0.0, 255.0) / 255.0;
    for k in 0..layout.periods {
        let row = k * layout.rows_per_period;
        let base = at + k as f64 * layout.period;
        for s in &layout.segments {
            let start = base + s.start;
            match s.what {
                What::Sync => t.tone(SYNC_HZ, start + s.len),
                What::Tone(f) => t.tone(f, start + s.len),
                What::RobotSeparator => t.tone(if k % 2 == 0 { BLACK_HZ } else { WHITE_HZ }, start + s.len),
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
                        t.tone(hz(value), start + (x + 1) as f64 * each);
                    }
                }
            }
        }
    }
    t.out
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

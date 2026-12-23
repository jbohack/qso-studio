//! The analog SSTV modes heard on HF, with their VIS codes and line timing. Timing is that of
//! the published mode specifications (as used by MMSSTV, QSSTV and slowrx).

/// One SSTV mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    MartinM1,
    MartinM2,
    ScottieS1,
    ScottieS2,
    ScottieDx,
    Robot36,
    Robot72,
    Pd50,
    Pd90,
    Pd120,
    Pd160,
    Pd180,
    Pd240,
    Pd290,
    Wraase180,
}

/// A colour plane carried by part of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plane {
    R,
    G,
    B,
    /// Luminance of the period's first (or only) row.
    Y0,
    /// Luminance of a PD period's second row.
    Y1,
    /// B-Y.
    U,
    /// R-Y.
    V,
    /// Robot 36: R-Y on even lines, B-Y on odd ones.
    Chroma,
}

/// What one part of a line period sends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum What {
    Sync,
    Tone(f64),
    /// Robot 36's separator: 1500 Hz before R-Y (even lines), 2300 Hz before B-Y (odd lines).
    RobotSeparator,
    Pixels(Plane),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Segment {
    /// Seconds from the start of the period.
    pub start: f64,
    pub len: f64,
    pub what: What,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Colour {
    Rgb,
    Yuv,
}

/// A mode's line period: what it sends, when, and how often.
#[derive(Clone, Debug)]
pub(crate) struct Layout {
    /// Seconds per period (one image row, or two in the PD modes).
    pub period: f64,
    pub segments: Vec<Segment>,
    /// Number of periods in the image.
    pub periods: usize,
    pub rows_per_period: usize,
    /// Seconds from the end of the VIS code to the start of period 0.
    pub lead_in: f64,
    pub colour: Colour,
}

impl Layout {
    pub fn sync(&self) -> Segment {
        *self.segments.iter().find(|s| s.what == What::Sync).expect("every mode has a sync pulse")
    }

    /// Seconds of 1500 Hz porch right after the sync pulse.
    pub fn porch(&self) -> f64 {
        let i = self.segments.iter().position(|s| s.what == What::Sync).expect("every mode has a sync pulse");
        let next = self.segments[i + 1];
        debug_assert_eq!(next.what, What::Tone(BLACK_HZ));
        next.len
    }
}

pub(crate) const SYNC_HZ: f64 = 1200.0;
pub(crate) const BLACK_HZ: f64 = 1500.0;
pub(crate) const WHITE_HZ: f64 = 2300.0;

const ALL: [Mode; 15] = [
    Mode::MartinM1,
    Mode::MartinM2,
    Mode::ScottieS1,
    Mode::ScottieS2,
    Mode::ScottieDx,
    Mode::Robot36,
    Mode::Robot72,
    Mode::Pd50,
    Mode::Pd90,
    Mode::Pd120,
    Mode::Pd160,
    Mode::Pd180,
    Mode::Pd240,
    Mode::Pd290,
    Mode::Wraase180,
];

impl Mode {
    pub fn all() -> &'static [Mode] {
        &ALL
    }

    /// The mode a 7-bit VIS code announces.
    pub fn from_vis(code: u8) -> Option<Mode> {
        ALL.iter().copied().find(|m| m.vis() == code)
    }

    pub fn vis(self) -> u8 {
        match self {
            Mode::MartinM1 => 44,
            Mode::MartinM2 => 40,
            Mode::ScottieS1 => 60,
            Mode::ScottieS2 => 56,
            Mode::ScottieDx => 76,
            Mode::Robot36 => 8,
            Mode::Robot72 => 12,
            Mode::Pd50 => 93,
            Mode::Pd90 => 99,
            Mode::Pd120 => 95,
            Mode::Pd160 => 98,
            Mode::Pd180 => 96,
            Mode::Pd240 => 97,
            Mode::Pd290 => 94,
            Mode::Wraase180 => 55,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::MartinM1 => "Martin M1",
            Mode::MartinM2 => "Martin M2",
            Mode::ScottieS1 => "Scottie S1",
            Mode::ScottieS2 => "Scottie S2",
            Mode::ScottieDx => "Scottie DX",
            Mode::Robot36 => "Robot 36",
            Mode::Robot72 => "Robot 72",
            Mode::Pd50 => "PD50",
            Mode::Pd90 => "PD90",
            Mode::Pd120 => "PD120",
            Mode::Pd160 => "PD160",
            Mode::Pd180 => "PD180",
            Mode::Pd240 => "PD240",
            Mode::Pd290 => "PD290",
            Mode::Wraase180 => "Wraase SC2-180",
        }
    }

    /// The name without spaces or punctuation, for file names: "MartinM1", "PD120".
    pub fn slug(self) -> String {
        self.name().chars().filter(char::is_ascii_alphanumeric).collect()
    }

    pub fn from_slug(slug: &str) -> Option<Mode> {
        ALL.iter().copied().find(|m| m.slug() == slug)
    }

    pub fn width(self) -> usize {
        match self {
            Mode::Pd120 | Mode::Pd180 | Mode::Pd240 => 640,
            Mode::Pd160 => 512,
            Mode::Pd290 => 800,
            _ => 320,
        }
    }

    pub fn height(self) -> usize {
        match self {
            Mode::Robot36 | Mode::Robot72 => 240,
            Mode::Pd120 | Mode::Pd180 | Mode::Pd240 => 496,
            Mode::Pd160 => 400,
            Mode::Pd290 => 616,
            _ => 256,
        }
    }

    /// Seconds the image takes to send, after the VIS code.
    pub fn duration(self) -> f64 {
        let l = self.layout();
        l.lead_in + l.period * l.periods as f64
    }

    pub(crate) fn layout(self) -> Layout {
        let w = self.width() as f64;
        let ms = 1e-3;
        let seg = |start: f64, len: f64, what| Segment { start: start * ms, len: len * ms, what };
        let mut lead_in = 0.0;
        let (period, segments, rows, colour) = match self {
            Mode::MartinM1 | Mode::MartinM2 => {
                let px = if self == Mode::MartinM1 { 0.4576 } else { 0.2288 };
                let (sync, porch, sep, c) = (4.862, 0.572, 0.572, px * w);
                let g = sync + porch;
                let b = g + c + sep;
                let r = b + c + sep;
                let segments = vec![
                    seg(0.0, sync, What::Sync),
                    seg(sync, porch, What::Tone(BLACK_HZ)),
                    seg(g, c, What::Pixels(Plane::G)),
                    seg(g + c, sep, What::Tone(BLACK_HZ)),
                    seg(b, c, What::Pixels(Plane::B)),
                    seg(b + c, sep, What::Tone(BLACK_HZ)),
                    seg(r, c, What::Pixels(Plane::R)),
                    seg(r + c, sep, What::Tone(BLACK_HZ)),
                ];
                (r + c + sep, segments, 1, Colour::Rgb)
            }
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => {
                let px = match self {
                    Mode::ScottieS1 => 0.432,
                    Mode::ScottieS2 => 0.2752,
                    _ => 1.08,
                };
                let (sep, sync, c) = (1.5, 9.0, px * w);
                let g = sep;
                let b = g + c + sep;
                let s = b + c;
                let r = s + sync + sep;
                let segments = vec![
                    seg(0.0, sep, What::Tone(BLACK_HZ)),
                    seg(g, c, What::Pixels(Plane::G)),
                    seg(g + c, sep, What::Tone(BLACK_HZ)),
                    seg(b, c, What::Pixels(Plane::B)),
                    seg(s, sync, What::Sync),
                    seg(s + sync, sep, What::Tone(BLACK_HZ)),
                    seg(r, c, What::Pixels(Plane::R)),
                ];
                // A sync pulse follows the VIS code before the first line.
                lead_in = sync * ms;
                (r + c, segments, 1, Colour::Rgb)
            }
            Mode::Robot36 => {
                let segments = vec![
                    seg(0.0, 9.0, What::Sync),
                    seg(9.0, 3.0, What::Tone(BLACK_HZ)),
                    seg(12.0, 88.0, What::Pixels(Plane::Y0)),
                    seg(100.0, 4.5, What::RobotSeparator),
                    seg(104.5, 1.5, What::Tone(1900.0)),
                    seg(106.0, 44.0, What::Pixels(Plane::Chroma)),
                ];
                (150.0, segments, 1, Colour::Yuv)
            }
            Mode::Robot72 => {
                let segments = vec![
                    seg(0.0, 9.0, What::Sync),
                    seg(9.0, 3.0, What::Tone(BLACK_HZ)),
                    seg(12.0, 138.0, What::Pixels(Plane::Y0)),
                    seg(150.0, 4.5, What::Tone(BLACK_HZ)),
                    seg(154.5, 1.5, What::Tone(1900.0)),
                    seg(156.0, 69.0, What::Pixels(Plane::V)),
                    seg(225.0, 4.5, What::Tone(WHITE_HZ)),
                    seg(229.5, 1.5, What::Tone(1900.0)),
                    seg(231.0, 69.0, What::Pixels(Plane::U)),
                ];
                (300.0, segments, 1, Colour::Yuv)
            }
            Mode::Pd50 | Mode::Pd90 | Mode::Pd120 | Mode::Pd160 | Mode::Pd180 | Mode::Pd240 | Mode::Pd290 => {
                let px = match self {
                    Mode::Pd50 | Mode::Pd180 | Mode::Pd290 => 0.286,
                    Mode::Pd90 => 0.532,
                    Mode::Pd120 => 0.19,
                    _ => 0.382,
                };
                let (sync, porch, c) = (20.0, 2.08, px * w);
                let y0 = sync + porch;
                let segments = vec![
                    seg(0.0, sync, What::Sync),
                    seg(sync, porch, What::Tone(BLACK_HZ)),
                    seg(y0, c, What::Pixels(Plane::Y0)),
                    seg(y0 + c, c, What::Pixels(Plane::V)),
                    seg(y0 + 2.0 * c, c, What::Pixels(Plane::U)),
                    seg(y0 + 3.0 * c, c, What::Pixels(Plane::Y1)),
                ];
                (y0 + 4.0 * c, segments, 2, Colour::Yuv)
            }
            Mode::Wraase180 => {
                let (sync, porch, c) = (5.5225, 0.5, 235.0);
                let r = sync + porch;
                let segments = vec![
                    seg(0.0, sync, What::Sync),
                    seg(sync, porch, What::Tone(BLACK_HZ)),
                    seg(r, c, What::Pixels(Plane::R)),
                    seg(r + c, c, What::Pixels(Plane::G)),
                    seg(r + 2.0 * c, c, What::Pixels(Plane::B)),
                ];
                (r + 3.0 * c, segments, 1, Colour::Rgb)
            }
        };
        Layout {
            period: period * ms,
            segments,
            periods: self.height() / rows,
            rows_per_period: rows,
            lead_in,
            colour,
        }
    }
}

/// YUV (as Robot and PD send it, 0-255) to RGB: the studio-range ITU-R BT.601 of the Robot
/// specification, as MMSSTV and the Robot36 app read and send it (Y 16-235, chroma about 128).
pub(crate) fn yuv_to_rgb(y: f64, u: f64, v: f64) -> [u8; 3] {
    let clip = |x: f64| x.round().clamp(0.0, 255.0) as u8;
    let (y, ry, by) = (1.164457 * (y - 16.0), v - 128.0, u - 128.0);
    [clip(y + 1.596128 * ry), clip(y - 0.813022 * ry - 0.391786 * by), clip(y + 2.017364 * by)]
}

/// RGB to the YUV that `yuv_to_rgb` inverts.
pub(crate) fn rgb_to_yuv(rgb: [u8; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(f64::from);
    let y = 16.0 + 0.256773 * r + 0.504097 * g + 0.097900 * b;
    let v = 128.0 + 0.439187 * r - 0.367766 * g - 0.071421 * b;
    let u = 128.0 - 0.148213 * r - 0.290974 * g + 0.439187 * b;
    [y, u, v]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_times_match_the_specifications() {
        // Published line times, in ms (PD: per pair of rows).
        let expected = [
            (Mode::MartinM1, 446.446),
            (Mode::MartinM2, 226.7986),
            (Mode::ScottieS1, 428.22),
            (Mode::ScottieS2, 277.692),
            (Mode::ScottieDx, 1050.3),
            (Mode::Robot36, 150.0),
            (Mode::Robot72, 300.0),
            (Mode::Pd50, 388.16),
            (Mode::Pd90, 703.04),
            (Mode::Pd120, 508.48),
            (Mode::Pd160, 804.416),
            (Mode::Pd180, 754.24),
            (Mode::Pd240, 1000.0),
            (Mode::Pd290, 937.28),
            (Mode::Wraase180, 711.0225),
        ];
        for (mode, ms) in expected {
            let l = mode.layout();
            assert!((l.period * 1e3 - ms).abs() < 1e-3, "{}: {} ms", mode.name(), l.period * 1e3);
            // Segments tile the period without gaps or overlaps.
            let mut at = 0.0;
            for s in &l.segments {
                assert!((s.start - at).abs() < 1e-9, "{} gap at {}", mode.name(), s.start);
                at = s.start + s.len;
            }
            assert!((at - l.period).abs() < 1e-9, "{}", mode.name());
            assert_eq!(l.periods * l.rows_per_period, mode.height());
        }
    }

    #[test]
    fn vis_codes_are_unique_and_round_trip() {
        for &m in Mode::all() {
            assert_eq!(Mode::from_vis(m.vis()), Some(m));
        }
        assert_eq!(Mode::from_vis(0), None);
        for &m in Mode::all() {
            assert_eq!(Mode::from_slug(&m.slug()), Some(m));
        }
        assert_eq!(Mode::Wraase180.slug(), "WraaseSC2180");
    }

    #[test]
    fn colour_conversion_round_trips() {
        for rgb in [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [30, 140, 200]] {
            let [y, u, v] = rgb_to_yuv(rgb);
            let back = yuv_to_rgb(y, u, v);
            for c in 0..3 {
                assert!((back[c] as i32 - rgb[c] as i32).abs() <= 3, "{rgb:?} -> {back:?}");
            }
        }
    }
}

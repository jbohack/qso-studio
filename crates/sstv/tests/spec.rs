//! Measures the encoder's audio against the published mode specifications (J. Barber, "Proposal
//! for SSTV Mode Specifications", as used by MMSSTV, QSSTV and slowrx). The tables here are written
//! out independently of the crate's own, so a slip in either shows up.

use qso_sstv::{encode, Mode};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Plane {
    R,
    G,
    B,
    Y0,
    Y1,
    U,
    V,
    /// Robot 36: R-Y on even lines, B-Y on odd.
    Chroma,
}

#[derive(Clone, Copy, Debug)]
enum Tone {
    Hz(f64),
    Pixels(Plane),
}

const SYNC: Tone = Tone::Hz(1200.0);
const BLACK: Tone = Tone::Hz(1500.0);
const WHITE: Tone = Tone::Hz(2300.0);
const PORCH19: Tone = Tone::Hz(1900.0);

/// (VIS code, width, height, rows per period, initial sync in ms, line period in ms, segments).
struct Spec {
    mode: Mode,
    vis: u8,
    width: usize,
    height: usize,
    rows: usize,
    first_sync: f64,
    period: f64,
    segments: Vec<(Tone, f64)>,
}

fn specs() -> Vec<Spec> {
    use Plane::*;
    use Tone::Pixels as P;
    let martin = |mode, vis, scan| Spec {
        mode,
        vis,
        width: 320,
        height: 256,
        rows: 1,
        first_sync: 0.0,
        period: 4.862 + 0.572 + 3.0 * (scan + 0.572),
        segments: vec![
            (SYNC, 4.862),
            (BLACK, 0.572),
            (P(G), scan),
            (BLACK, 0.572),
            (P(B), scan),
            (BLACK, 0.572),
            (P(R), scan),
            (BLACK, 0.572),
        ],
    };
    let scottie = |mode, vis, scan| Spec {
        mode,
        vis,
        width: 320,
        height: 256,
        rows: 1,
        first_sync: 9.0,
        period: 9.0 + 3.0 * 1.5 + 3.0 * scan,
        segments: vec![
            (BLACK, 1.5),
            (P(G), scan),
            (BLACK, 1.5),
            (P(B), scan),
            (SYNC, 9.0),
            (BLACK, 1.5),
            (P(R), scan),
        ],
    };
    let pd = |mode, vis, width, height, scan| Spec {
        mode,
        vis,
        width,
        height,
        rows: 2,
        first_sync: 0.0,
        period: 20.0 + 2.08 + 4.0 * scan,
        segments: vec![
            (SYNC, 20.0),
            (BLACK, 2.08),
            (P(Y0), scan),
            (P(V), scan),
            (P(U), scan),
            (P(Y1), scan),
        ],
    };
    vec![
        martin(Mode::MartinM1, 44, 146.432),
        martin(Mode::MartinM2, 40, 73.216),
        scottie(Mode::ScottieS1, 60, 138.24),
        scottie(Mode::ScottieS2, 56, 88.064),
        scottie(Mode::ScottieDx, 76, 345.6),
        Spec {
            mode: Mode::Robot36,
            vis: 8,
            width: 320,
            height: 240,
            rows: 1,
            first_sync: 0.0,
            period: 150.0,
            segments: vec![
                (SYNC, 9.0),
                (BLACK, 3.0),
                (P(Y0), 88.0),
                // 1500 Hz before R-Y (even lines), 2300 Hz before B-Y (odd): patched per line below.
                (BLACK, 4.5),
                (PORCH19, 1.5),
                (P(Chroma), 44.0),
            ],
        },
        Spec {
            mode: Mode::Robot72,
            vis: 12,
            width: 320,
            height: 240,
            rows: 1,
            first_sync: 0.0,
            period: 300.0,
            segments: vec![
                (SYNC, 9.0),
                (BLACK, 3.0),
                (P(Y0), 138.0),
                (BLACK, 4.5),
                (PORCH19, 1.5),
                (P(V), 69.0),
                (WHITE, 4.5),
                (PORCH19, 1.5),
                (P(U), 69.0),
            ],
        },
        pd(Mode::Pd50, 93, 320, 256, 91.52),
        pd(Mode::Pd90, 99, 320, 256, 170.24),
        pd(Mode::Pd120, 95, 640, 496, 121.6),
        pd(Mode::Pd160, 98, 512, 400, 195.584),
        pd(Mode::Pd180, 96, 640, 496, 183.04),
        pd(Mode::Pd240, 97, 640, 496, 244.48),
        pd(Mode::Pd290, 94, 800, 616, 228.8),
        Spec {
            mode: Mode::Wraase180,
            vis: 55,
            width: 320,
            height: 256,
            rows: 1,
            first_sync: 0.0,
            period: 5.5225 + 0.5 + 3.0 * 235.0,
            segments: vec![(SYNC, 5.5225), (BLACK, 0.5), (P(R), 235.0), (P(G), 235.0), (P(B), 235.0)],
        },
    ]
}

/// A flat colour, and a grey whose level changes row by row.
#[derive(Clone, Copy, PartialEq)]
enum Image {
    Colour,
    Rows,
}

const COLOUR: [u8; 3] = [200, 100, 40];

fn grey(row: usize) -> u8 {
    (row * 37 + 11) as u8
}

fn picture(image: Image, w: usize, h: usize) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for _ in 0..w {
            rgb.extend_from_slice(&match image {
                Image::Colour => COLOUR,
                Image::Rows => [grey(y); 3],
            });
        }
    }
    rgb
}

/// The value (0-255) a plane carries, with the studio-range BT.601 YUV of MMSSTV and the Robot36 app.
fn value(image: Image, plane: Plane, row: usize, k: usize) -> f64 {
    let rgb = match image {
        Image::Colour => COLOUR,
        Image::Rows => [grey(row); 3],
    };
    let [r, g, b] = rgb.map(f64::from);
    let y = 16.0 + 0.256773 * r + 0.504097 * g + 0.097900 * b;
    let v = 128.0 + 0.439187 * r - 0.367766 * g - 0.071421 * b;
    let u = 128.0 - 0.148213 * r - 0.290974 * g + 0.439187 * b;
    match plane {
        Plane::R => r,
        Plane::G => g,
        Plane::B => b,
        Plane::Y0 => y,
        Plane::Y1 => {
            let rgb = match image {
                Image::Colour => COLOUR,
                Image::Rows => [grey(row + 1); 3],
            };
            16.0 + 0.256773 * f64::from(rgb[0]) + 0.504097 * f64::from(rgb[1]) + 0.097900 * f64::from(rgb[2])
        }
        Plane::U => u,
        Plane::V => v,
        Plane::Chroma => {
            if k.is_multiple_of(2) {
                v
            } else {
                u
            }
        }
    }
}

fn hz(value: f64) -> f64 {
    1500.0 + 800.0 * value.clamp(0.0, 255.0) / 255.0
}

/// The frequency of a pure tone over samples `a..b`, from x[n+1] + x[n-1] = 2 cos(w) x[n].
fn measure(x: &[f32], a: usize, b: usize, rate: f64) -> f64 {
    let (mut num, mut den) = (0.0f64, 0.0f64);
    for n in a.max(1)..b.min(x.len() - 1) {
        let c = f64::from(x[n]);
        num += c * (f64::from(x[n + 1]) + f64::from(x[n - 1]));
        den += 2.0 * c * c;
    }
    assert!(den > 0.0, "no signal in window");
    (num / den).clamp(-1.0, 1.0).acos() * rate / std::f64::consts::TAU
}

/// Checks that the audio over `t0..t0 + ms` is a steady `want` Hz tone.
fn check(x: &[f32], rate: f64, t0: f64, ms: f64, want: f64, what: &str) {
    let a = (t0 * rate).ceil() as usize + 2;
    let b = ((t0 + ms * 1e-3) * rate).ceil() as usize - 1;
    assert!(b > a, "{what}: segment too short to measure");
    let got = measure(x, a, b, rate);
    assert!((got - want).abs() < 2.0, "{what} at {t0:.4}s: {got:.2} Hz, want {want:.2}");
}

const RATES: [f64; 3] = [48_000.0, 44_100.0, 12_000.0];

fn check_vis(x: &[f32], rate: f64, vis: u8, name: &str) {
    // Leader 300 ms 1900, break 10 ms 1200, leader 300 ms 1900, then 30 ms bits.
    let mut t = 0.0;
    for (hz, ms) in [(1900.0, 300.0), (1200.0, 10.0), (1900.0, 300.0), (1200.0, 30.0)] {
        check(x, rate, t, ms, hz, &format!("{name} VIS lead-in"));
        t += ms * 1e-3;
    }
    let mut ones = 0;
    for bit in 0..7 {
        let one = vis >> bit & 1;
        ones += one;
        check(x, rate, t, 30.0, if one == 1 { 1100.0 } else { 1300.0 }, &format!("{name} VIS bit {bit}"));
        t += 0.030;
    }
    // Even parity: the parity bit makes the count of ones even.
    check(x, rate, t, 30.0, if ones % 2 == 1 { 1100.0 } else { 1300.0 }, &format!("{name} VIS parity"));
    check(x, rate, t + 0.030, 30.0, 1200.0, &format!("{name} VIS stop"));
}

#[test]
fn the_mode_tables_match_the_specifications() {
    let specs = specs();
    assert_eq!(specs.len(), Mode::all().len());
    for s in &specs {
        let m = s.mode;
        assert_eq!(m.vis(), s.vis, "{}", m.name());
        assert_eq!((m.width(), m.height()), (s.width, s.height), "{}", m.name());
        // The segments of the spec tile its line time.
        let sum: f64 = s.segments.iter().map(|x| x.1).sum();
        assert!((sum - s.period).abs() < 1e-6, "{}: {sum} vs {}", m.name(), s.period);
        let periods = s.height / s.rows;
        let total = (s.first_sync + s.period * periods as f64) * 1e-3;
        assert!((m.duration() - total).abs() < 1e-6, "{}: {} vs {total}", m.name(), m.duration());
    }
}

/// Every mode, at three rates: VIS framing, each segment of the first and last lines, and the
/// total length to within a sample.
#[test]
fn every_mode_sounds_as_specified_at_each_rate() {
    for s in specs() {
        for image in [Image::Colour, Image::Rows] {
            let rgb = picture(image, s.width, s.height);
            for rate in RATES {
                // The long modes at the slow rates only: the pattern is the same at any rate.
                if image == Image::Rows && rate != 44_100.0 {
                    continue;
                }
                let x = encode(s.mode, &rgb, rate);
                let name = format!("{} @ {rate}", s.mode.name());
                check_vis(&x, rate, s.vis, &name);

                let periods = s.height / s.rows;
                let start = 0.910 + s.first_sync * 1e-3;
                if s.first_sync > 0.0 {
                    check(&x, rate, 0.910, s.first_sync, 1200.0, &format!("{name} initial sync"));
                }
                let total = start + s.period * 1e-3 * periods as f64;
                let drift = x.len() as f64 - total * rate;
                assert!(drift.abs() <= 0.5 + 1e-6, "{name}: {} samples, want {:.3}", x.len(), total * rate);

                for k in [0, 1, 2, periods / 2, periods - 2, periods - 1] {
                    let mut t = start + s.period * 1e-3 * k as f64;
                    for &(tone, ms) in &s.segments {
                        let mut want = match tone {
                            Tone::Hz(f) => f,
                            Tone::Pixels(p) => hz(value(image, p, k * s.rows, k)),
                        };
                        // Robot 36's separator follows the line's parity.
                        if s.mode == Mode::Robot36 && ms == 4.5 {
                            want = if k.is_multiple_of(2) { 1500.0 } else { 2300.0 };
                        }
                        check(&x, rate, t, ms, want, &format!("{name} line {k} {tone:?}"));
                        t += ms * 1e-3;
                    }
                }
            }
        }
    }
}

#[test]
fn the_signal_is_phase_continuous_and_has_no_dc() {
    let mode = Mode::Pd50;
    let rgb = picture(Image::Rows, 320, 256);
    for rate in [48_000.0, 12_000.0] {
        let x = encode(mode, &rgb, rate);
        let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((0.49..=0.5).contains(&peak), "peak {peak}");
        // Without a phase jump no step can exceed the highest tone's phase advance.
        let max_step = 0.5 * 2.0 * (std::f64::consts::PI * 2400.0 / rate).sin() + 1e-4;
        for w in x.windows(2) {
            assert!(f64::from((w[1] - w[0]).abs()) <= max_step, "click at {rate} Hz");
        }
        let mean: f64 = x.iter().map(|&v| f64::from(v)).sum::<f64>() / x.len() as f64;
        assert!(mean.abs() < 0.01, "DC {mean}");
    }
}

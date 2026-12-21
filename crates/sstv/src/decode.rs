//! The receiver. Audio is mixed down to complex baseband and low-pass filtered, and kept.
//!
//! Pixels: the frequency over a pixel is the angle of the sum of its samples' phase steps
//! (z[n]·conj z[n-1]). That weighs strong samples over weak ones and never wraps.
//!
//! Detection: phase steps lean towards the middle of the band in noise, so the VIS code and
//! the sync pulses are found by matching tones instead (the energy at a frequency over a
//! span, against all the energy there), which noise doesn't bias.
//!
//! A VIS code starts an image. Its leader gives the tuning error. A picture whose VIS code was
//! missed (noise, a fade, or tuning in partway) starts too, once its sync pulses have come at
//! one mode's line rate a few times in a row: it's drawn from the first of them, and tuned on
//! them. Each line's sync pulse is then searched for near where it should be, and a robust
//! straight-line fit through the pulses found gives the true line rate: that removes the slant
//! a transmitter's sound card clock causes, and places lines whose pulse was lost to noise.
//!
//! Every step looks only at audio that has arrived, and they're taken in the order of the audio
//! they need, so the pictures don't depend on how the audio is split up as it's pushed.

use crate::mode::{yuv_to_rgb, Colour, Layout, Mode, Plane, What, BLACK_HZ, SYNC_HZ, WHITE_HZ};
use std::f64::consts::TAU;

/// Samples a second the decoder takes.
pub const RATE: f64 = 12_000.0;
/// For a lower-sideband signal heard through an upper-sideband receiver: the USB dial is set
/// this far below the LSB frequency, and audio at `f` carries the SSTV tone `MIRROR_HZ - f`.
pub const MIRROR_HZ: f64 = 3_500.0;
/// Samples at each end of a pixel segment that the filter blurs with the tone beside it (its
/// impulse response's main lobe is about ±6 samples). Pixels that close to an end take the
/// nearest clean reading instead: a few columns repeat, rather than being tinted.
const EDGE_GUARD: f64 = 8.0;

const CENTER_HZ: f64 = 1_700.0;
const TAPS: usize = 63;
const CUTOFF_HZ: f64 = 1_000.0;
/// Samples in one cycle of the mixing oscillator: 1700 Hz (and 1800 Hz, mirrored) at 12 kHz
/// repeat exactly every 120.
const CYCLE: usize = 120;
/// Zeros a gap pushes first: the filter's delay (half its taps), and a little over for the
/// fitted end of a picture, so one whose audio ends with its last line still completes.
const FLUSH: usize = 60;
/// Input past this (180 dB over full scale) is clipped, so nothing squared overflows.
const LOUDEST: f32 = 1e9;
/// The VIS leader may be this far off 1900 Hz (a mistuned receiver).
const MAX_OFFSET_HZ: f64 = 250.0;
/// No sync pulse found for this long ends an image.
const LOST_AFTER: f64 = 4.0;
/// A picture with less than this share of its rows isn't kept.
const MIN_SHARE: f64 = 0.15;
/// Sync pulses kept while no image is open: enough for a picture's rhythm to be recognised by
/// its last few (five Scottie DX lines) and the line before the first of them.
const SEARCH_KEEP: f64 = 6.5;
/// A picture recognised by its rhythm is drawn from its lines this far back, if they go back
/// that far: the audio kept while no image is open.
const LOOK_BACK: f64 = 11.5;
/// Sync pulses in a row at a mode's line rate that recognise a picture without its VIS code
/// (one of them may be lost to noise).
const RHYTHM: usize = 5;
/// The tuning errors tried for a sync pulse when there's no VIS leader to measure it.
const PULSE_OFFSETS: [f64; 9] = [-100.0, -75.0, -50.0, -25.0, 0.0, 25.0, 50.0, 75.0, 100.0];
/// Listening runs this far behind the audio: whatever a pulse it hears leads `confirm` to look at
/// (the porch after a 20 ms PD pulse, searched 2 ms either side) has arrived.
const LISTEN_LAG: f64 = 30.0;
/// A picture recognised by its rhythm is tuned again once this many sync pulses are found.
const RETUNE_AT: usize = 24;
/// The VIS scan's look at its leader is summed whole again after this many slides along.
const RESUM: u32 = 64;

/// A received (or still arriving) picture.
#[derive(Clone, Debug)]
pub struct Picture {
    pub mode: Mode,
    pub width: usize,
    pub height: usize,
    /// Row-major RGB, 3 bytes a pixel. Rows not received are black.
    pub rgb: Vec<u8>,
    /// Rows received.
    pub rows: usize,
    /// The whole image arrived.
    pub complete: bool,
    /// The receiver's tuning error found from the VIS leader and the sync pulses, in Hz.
    pub offset_hz: f64,
    /// The transmitter's line-rate error the slant correction applied, in parts per million.
    pub slant_ppm: f64,
}

impl Picture {
    pub fn png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let written = enc.write_header().and_then(|mut w| w.write_image_data(&self.rgb));
            debug_assert!(written.is_ok());
        }
        out
    }
}

#[derive(Debug)]
pub enum Event {
    /// An image in this mode is starting: its VIS code was received, or its line rhythm
    /// recognised (`Decoder::joined`).
    Started(Mode),
    /// The image ended, complete or (signal lost, or a new image began) with enough rows to keep.
    Finished(Picture),
    /// The image ended too early to keep (or the VIS code was false).
    Discarded(Mode),
}

struct Image {
    mode: Mode,
    layout: Layout,
    offset: f64,
    /// Nominal sample position of period 0's start.
    start: f64,
    /// Where its VIS code's start bit was found (or, recognised by its line rhythm, its first
    /// sync pulse).
    vis: f64,
    /// Recognised by its line rhythm, partway through (its VIS code wasn't heard).
    joined: bool,
    /// Sync pulse start found in each period searched (sample position).
    syncs: Vec<Option<f64>>,
    /// Periods since the last pulse on the fitted line.
    misses: usize,
    /// Pulses on the line in a row.
    streak: usize,
    /// The last period whose pulse was on the line: the picture is good up to there.
    last_good: Option<usize>,
    fit: Option<(f64, f64)>,
    /// The periods as the live view last drew them.
    drawn: Vec<Drawn>,
}

/// A period as drawn: where it started, its time scale and the tuning error then, its planes
/// (R, G, B or Y, U, V, and a PD period's second Y), and in Robot 36 whether its chroma is R-Y.
struct Drawn {
    from: (f64, f64, f64),
    planes: [Vec<f64>; 4],
    red: bool,
}

impl Image {
    fn period(&self) -> f64 {
        self.layout.period * RATE
    }

    fn sync_at(&self) -> f64 {
        self.layout.sync().start * RATE
    }

    /// (sync start of period 0, samples per period).
    fn line(&self) -> (f64, f64) {
        self.fit.unwrap_or((self.start + self.sync_at(), self.period()))
    }

    fn found(&self) -> usize {
        self.syncs.iter().flatten().count()
    }

    fn refit(&mut self) {
        let points: Vec<(f64, f64)> =
            self.syncs.iter().enumerate().filter_map(|(k, s)| s.map(|x| (k as f64, x))).collect();
        self.fit = fit(&points, self.period());
    }

    /// Where period `k` starts, and the time scale (true samples per nominal sample).
    fn period_start(&self, k: usize) -> (f64, f64) {
        let (a, b) = self.line();
        let scale = b / self.period();
        (a + b * k as f64 - self.sync_at() * scale, scale)
    }

    /// The audio the next step needs, up to sample position `need`: the sync search for the next
    /// period around `expect`, `window` either side, or (every period searched) the image's end.
    fn next(&self) -> (f64, f64, f64) {
        let k = self.syncs.len();
        if k >= self.layout.periods {
            return (self.period_start(self.layout.periods).0, 0.0, 0.0);
        }
        let (a, b) = self.line();
        let expect = a + b * k as f64;
        // Wide until the line rate is known, then close to it.
        let window = match self.found() {
            0..4 => 15.0,
            4..8 => 4.0,
            _ => 1.5,
        } * RATE
            / 1000.0;
        let need = expect + window + (self.layout.sync().len + self.layout.porch()) * RATE + 4.0;
        (need, expect, window)
    }

    fn rows(&self) -> usize {
        let last = self.last_good.map_or(0, |k| k + 1);
        (last * self.layout.rows_per_period).min(self.mode.height())
    }
}

/// A robust straight line through (period, sync position), the periods in order. Until pulses
/// over enough lines measure the line rate, it's the nominal one through their median: a sound
/// card's clock error moves a line by a fraction of a millisecond over a few lines, while a pulse
/// misplaced in noise (or the VIS stop bit, the same tone, running into the first pulse) can be
/// 10 ms off and would tilt a fitted line enough to lose every pulse after it. Then: least squares
/// through the pulses on the line (re-chosen each round), within 1% of the nominal rate.
fn fit(points: &[(f64, f64)], period: f64) -> Option<(f64, f64)> {
    let (first, last) = (points.first()?, points.last()?);
    let through = |pts: &[(f64, f64)], b: f64| {
        let mut a: Vec<f64> = pts.iter().map(|&(k, x)| x - b * k).collect();
        (median(&mut a), b)
    };
    let (mut a, mut b) = through(points, period);
    if points.len() < 6 || last.0 - first.0 < 8.0 {
        return Some((a, b));
    }
    let mut used = 0;
    for _ in 0..4 {
        let mut res: Vec<f64> = points.iter().map(|&(k, x)| (x - a - b * k).abs()).collect();
        let limit = (3.0 * 1.4826 * median(&mut res)).max(0.0015 * RATE);
        let kept: Vec<(f64, f64)> = points.iter().copied().filter(|&(k, x)| (x - a - b * k).abs() <= limit).collect();
        if kept.len() < 4 || kept.len() == used {
            break;
        }
        used = kept.len();
        let n = kept.len() as f64;
        let (sk, sx) = kept.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.1));
        let (mk, mx) = (sk / n, sx / n);
        let (num, den) = kept.iter().fold((0.0, 0.0), |s, p| (s.0 + (p.0 - mk) * (p.1 - mx), s.1 + (p.0 - mk).powi(2)));
        (a, b) = if den > 0.0 && (num / den / period - 1.0).abs() <= 0.01 { (mx - num / den * mk, num / den) } else { through(&kept, period) };
    }
    Some((a, b))
}

/// The frequency and how tone-like it is (see `Decoder::hz`) from a sum of phase steps.
fn tuned((re, im, mag): (f64, f64, f64)) -> Option<(f64, f64)> {
    (mag > 0.0).then(|| (CENTER_HZ + im.atan2(re) * RATE / TAU, (re * re + im * im).sqrt() / mag))
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// The SSTV receiver. Feed it audio at `RATE` with `push`; it reports images as they start and
/// end. `picture` renders the one arriving.
pub struct Decoder {
    mirror: bool,
    /// The mixing oscillator (cos, sin) over a cycle, and where in it the next sample falls.
    osc: [(f32, f32); CYCLE],
    tick: usize,
    taps: [f32; TAPS],
    /// The mixed samples (re, then im) the filter is working on: the latest `TAPS - 1` from
    /// before, then those pushed.
    mixed: [Vec<f32>; 2],
    /// The filter's output being made (re, then im).
    out: [Vec<f32>; 2],
    /// The filter's noise correlation from one sample to the next (white noise in).
    rho1: f64,
    /// Filtered baseband audio (re, im) from sample position `base` on.
    z: Vec<(f32, f32)>,
    base: u64,
    /// The next VIS start-bit position to test.
    scanned: f64,
    leader: Option<Leader>,
    image: Option<Image>,
    /// While no image is open: where the next sync-pulse window starts, the pulse being heard
    /// (start, windows, sum of their offsets), and the pulses heard lately.
    beat: f64,
    run: Option<(f64, usize, f64)>,
    pulses: Vec<Pulse>,
    /// The latest 1 ms blocks listened to, by their first sample's position.
    heard: Vec<(u64, Block)>,
    /// For each tuning error tried, the sync tone's turn over each sample of a block and over a
    /// block and two: e^(iwn) for n in 0..12, then n = 12 and 24.
    turns: [[(f64, f64); 14]; PULSE_OFFSETS.len()],
    /// Each mode's line period and sync pulse, shortest period first.
    rhythms: Vec<Rhythm>,
}

/// The phase steps summed over the VIS leader window last looked at.
#[derive(Clone, Copy)]
struct Leader {
    /// Its sample positions [from, to).
    from: u64,
    to: u64,
    /// Slides along since it was summed whole.
    slides: u32,
    /// (re, im, sum of magnitudes).
    sum: (f64, f64, f64),
}

/// 1 ms of baseband, summed turned by the sync tone at each tuning error tried (phase 0 at its
/// first sample), and its power.
#[derive(Clone, Copy)]
struct Block {
    sums: [(f64, f64); PULSE_OFFSETS.len()],
    power: f64,
}

/// Samples in a `Block`.
const BLOCK: usize = 12;

/// A sync-like pulse heard while no image was open.
#[derive(Clone, Copy, Debug)]
struct Pulse {
    at: f64,
    /// Milliseconds.
    len: f64,
    offset: f64,
}

struct Rhythm {
    mode: Mode,
    /// Samples.
    period: f64,
    /// Milliseconds.
    sync_len: f64,
}

impl Decoder {
    /// `mirror`: the audio is a lower-sideband signal heard on a USB dial `MIRROR_HZ` below it.
    pub fn new(mirror: bool) -> Self {
        let mut taps = [0f32; TAPS];
        let m = (TAPS - 1) as f64 / 2.0;
        let fc = CUTOFF_HZ / RATE;
        let mut sum = 0.0;
        for (k, t) in taps.iter_mut().enumerate() {
            let x = k as f64 - m;
            let sinc = if x == 0.0 { 2.0 * fc } else { (TAU * fc * x).sin() / (std::f64::consts::PI * x) };
            let window = 0.54 - 0.46 * (TAU * k as f64 / (TAPS - 1) as f64).cos();
            *t = (sinc * window) as f32;
            sum += *t as f64;
        }
        for t in &mut taps {
            *t /= sum as f32;
        }
        let energy: f64 = taps.iter().map(|&t| (t as f64).powi(2)).sum();
        let rho1 = taps.windows(2).map(|w| w[0] as f64 * w[1] as f64).sum::<f64>() / energy;
        let mix = if mirror { MIRROR_HZ - CENTER_HZ } else { CENTER_HZ };
        debug_assert_eq!((mix * CYCLE as f64 / RATE).fract(), 0.0, "a whole number of cycles");
        let osc = std::array::from_fn(|n| {
            let (s, c) = (TAU * mix * n as f64 / RATE).sin_cos();
            (c as f32, s as f32)
        });
        let turns = std::array::from_fn(|o| {
            let w = -TAU * (SYNC_HZ + PULSE_OFFSETS[o] - CENTER_HZ) / RATE;
            std::array::from_fn(|n| {
                let n = match n {
                    BLOCK => BLOCK,
                    n if n > BLOCK => 2 * BLOCK,
                    n => n,
                };
                let (s, c) = (w * n as f64).sin_cos();
                (c, s)
            })
        });
        Decoder {
            mirror,
            osc,
            tick: 0,
            taps,
            mixed: [vec![0.0; TAPS - 1], vec![0.0; TAPS - 1]],
            out: Default::default(),
            rho1,
            z: Vec::new(),
            base: 0,
            scanned: 0.0,
            leader: None,
            image: None,
            beat: 0.0,
            run: None,
            pulses: Vec::new(),
            heard: Vec::new(),
            turns,
            rhythms: {
                let mut r: Vec<Rhythm> = Mode::all()
                    .iter()
                    .map(|&mode| {
                        let l = mode.layout();
                        Rhythm { mode, period: l.period * RATE, sync_len: l.sync().len * 1e3 }
                    })
                    .collect();
                r.sort_by(|a, b| a.period.total_cmp(&b.period));
                r
            },
        }
    }

    pub fn mirrored(&self) -> bool {
        self.mirror
    }

    /// The mode being received, if an image is arriving.
    pub fn receiving(&self) -> Option<Mode> {
        self.image.as_ref().map(|i| i.mode)
    }

    /// The image arriving was recognised by its line rhythm, its VIS code not heard: drawn from
    /// the first line heard, which may not be the picture's first.
    pub fn joined(&self) -> bool {
        self.image.as_ref().is_some_and(|i| i.joined)
    }

    fn end(&self) -> f64 {
        (self.base + self.z.len() as u64) as f64
    }

    /// A gap in the audio: an image arriving ends with what it has. The audio up to the gap is
    /// taken as if silence followed it, so a picture that ends with it still completes.
    pub fn gap(&mut self) -> Vec<Event> {
        let mut events = self.push(&[0.0; FLUSH]);
        let end = self.end();
        if self.image.is_some() {
            events.push(self.close(false, end));
        }
        self.base += self.z.len() as u64;
        self.z.clear();
        self.scanned = end;
        self.leader = None;
        self.forget_pulses(end);
        self.mixed = [vec![0.0; TAPS - 1], vec![0.0; TAPS - 1]];
        events
    }

    /// Listening starts again from sample position `at`.
    fn forget_pulses(&mut self, at: f64) {
        self.beat = at.ceil();
        self.run = None;
        self.pulses.clear();
        self.heard.clear();
    }

    /// Takes the next audio (at `RATE`), and reports what it started and ended.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Event> {
        // A few thousand at a time: the filter's work stays in the cache.
        for samples in samples.chunks(4096) {
            let [re, im] = &mut self.mixed;
            for &x in samples {
                let x = if x.is_finite() { x.clamp(-LOUDEST, LOUDEST) } else { 0.0 };
                let (c, s) = self.osc[self.tick];
                self.tick = (self.tick + 1) % CYCLE;
                re.push(x * c);
                im.push(-x * s);
            }
            // Tap by tap over every output: each output's sum is still taken in tap order, and the
            // work runs in vector lanes.
            let n = samples.len();
            for (out, mixed) in self.out.iter_mut().zip(&self.mixed) {
                out.clear();
                out.resize(n, 0.0);
                for (k, &t) in self.taps.iter().enumerate() {
                    for (o, &x) in out.iter_mut().zip(&mixed[k..k + n]) {
                        *o += t * x;
                    }
                }
            }
            let sign = if self.mirror { -1.0 } else { 1.0 };
            self.z.extend(self.out[0].iter().zip(&self.out[1]).map(|(&re, &im)| (re, sign * im)));
            for mixed in &mut self.mixed {
                mixed.drain(..n);
            }
        }
        let mut events = Vec::new();
        self.work(&mut events);
        self.trim();
        events
    }

    /// Buffer indices for sample positions [a, b), at least one sample, within the buffer.
    fn span(&self, a: f64, b: f64) -> Option<(usize, usize)> {
        let len = self.z.len() as i64;
        let i0 = (a.round() as i64 - self.base as i64).max(1);
        let i1 = ((b.round() as i64 - self.base as i64).max(i0 + 1)).min(len);
        (i0 < i1).then_some((i0 as usize, i1 as usize))
    }

    /// The phase steps into buffer samples [i0, i1) (i0 at least 1): z[n]·conj z[n-1].
    fn steps(&self, i0: usize, i1: usize) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.z[i0 - 1..i1].windows(2).map(|w| {
            let ((pr, pi), (r, i)) = (w[0], w[1]);
            ((r * pr + i * pi) as f64, (i * pr - r * pi) as f64)
        })
    }

    /// Sum of the phase steps into buffer samples [i0, i1): (re, im, sum of magnitudes).
    fn sum_steps(&self, i0: usize, i1: usize) -> (f64, f64, f64) {
        self.steps(i0, i1).fold((0.0, 0.0, 0.0), |(re, im, mag), (r, i)| (re + r, im + i, mag + (r * r + i * i).sqrt()))
    }

    /// Sum of the phase steps over sample positions [a, b): (re, im, sum of magnitudes).
    fn sum(&self, a: f64, b: f64) -> Option<(f64, f64, f64)> {
        let (i0, i1) = self.span(a, b)?;
        Some(self.sum_steps(i0, i1))
    }

    /// The noise power in [a, b), from its moments (SSTV's envelope is constant, so whatever
    /// makes |z|² vary is noise: the M2M4 estimator), and the share of the power it is.
    fn noise(&self, a: f64, b: f64) -> (f64, f64) {
        let Some((i0, i1)) = self.span(a, b) else { return (0.0, 0.0) };
        let (mut m2, mut m4) = (0f64, 0f64);
        for &(r, i) in &self.z[i0..i1] {
            let p = (r * r + i * i) as f64;
            m2 += p;
            m4 += p * p;
        }
        let n = (i1 - i0) as f64;
        let (m2, m4) = (m2 / n, m4 / n);
        let signal = (2.0 * m2 * m2 - m4).max(0.0).sqrt();
        let noise = (m2 - signal).max(0.0);
        (noise, if m2 > 0.0 { noise / m2 } else { 0.0 })
    }

    /// A pixel's frequency over [a, b), less the pull towards the middle of the band that
    /// `noise` (power) gives the phase steps.
    fn pixel_hz(&self, a: f64, b: f64, noise: f64) -> Option<f64> {
        let (i0, i1) = self.span(a, b)?;
        let (re, im) = self.steps(i0, i1).fold((0.0, 0.0), |(re, im), (r, i)| (re + r, im + i));
        let re = re - noise * self.rho1 * (i1 - i0) as f64;
        Some(CENTER_HZ + im.atan2(re) * RATE / TAU)
    }

    /// How much of the energy over [a, b) is a tone at `hz`: 1 for that tone alone, about
    /// 1/(samples) for noise.
    fn tone(&self, hz: f64, a: f64, b: f64) -> f64 {
        let Some((i0, i1)) = self.span(a, b) else { return 0.0 };
        let w = -TAU * (hz - CENTER_HZ) / RATE;
        // Four samples at a time, each lane's turn stepping four samples on, so that no sum waits
        // on the one before.
        let (step_s, step_c) = (4.0 * w).sin_cos();
        let mut c: [f64; 4] = std::array::from_fn(|j| (w * j as f64).cos());
        let mut s: [f64; 4] = std::array::from_fn(|j| (w * j as f64).sin());
        let (mut re, mut im, mut power) = ([0f64; 4], [0f64; 4], [0f64; 4]);
        let (fours, rest) = self.z[i0..i1].as_chunks::<4>();
        for four in fours {
            for j in 0..4 {
                let (zr, zi) = (four[j].0 as f64, four[j].1 as f64);
                re[j] += zr * c[j] - zi * s[j];
                im[j] += zr * s[j] + zi * c[j];
                power[j] += zr * zr + zi * zi;
                (c[j], s[j]) = (c[j] * step_c - s[j] * step_s, s[j] * step_c + c[j] * step_s);
            }
        }
        for (j, &(zr, zi)) in rest.iter().enumerate() {
            let (zr, zi) = (zr as f64, zi as f64);
            re[j] += zr * c[j] - zi * s[j];
            im[j] += zr * s[j] + zi * c[j];
            power[j] += zr * zr + zi * zi;
        }
        let [re, im, power] = [re, im, power].map(|v| v.iter().sum::<f64>());
        if power <= 0.0 {
            return 0.0;
        }
        (re * re + im * im) / ((i1 - i0) as f64 * power)
    }

    /// The frequency over [a, b) and how tone-like it is there (1: a clean tone; ~0: noise).
    fn hz(&self, a: f64, b: f64) -> Option<(f64, f64)> {
        tuned(self.sum(a, b)?)
    }

    /// `hz` over the VIS leader window [a, b), slid along from the last one looked at: the scan
    /// looks at one each millisecond.
    fn leader_hz(&mut self, a: f64, b: f64) -> Option<(f64, f64)> {
        let (i0, i1) = self.span(a, b)?;
        let (base, p0, p1) = (self.base, self.base + i0 as u64, self.base + i1 as u64);
        let (slides, sum) = match self.leader {
            Some(Leader { from: q0, to: q1, slides, sum: (mut re, mut im, mut mag) })
                if slides < RESUM && q0 > base && q0 <= p0 && p0 - q0 == p1 - q1 && p0 < q1 =>
            {
                for (sign, from, to) in [(-1.0, q0, p0), (1.0, q1, p1)] {
                    for (r, i) in self.steps((from - base) as usize, (to - base) as usize) {
                        re += sign * r;
                        im += sign * i;
                        mag += sign * (r * r + i * i).sqrt();
                    }
                }
                (slides + 1, (re, im, mag))
            }
            _ => (0, self.sum_steps(i0, i1)),
        };
        self.leader = Some(Leader { from: p0, to: p1, slides, sum });
        tuned(sum)
    }

    /// Takes the next step of whichever part is furthest behind, by the audio the step needs:
    /// the sync search, the VIS scan, then listening, at a tie. Each step sees the same audio
    /// and state however the audio arrives, so the pictures don't depend on its chunking.
    fn work(&mut self, events: &mut Vec<Event>) {
        let ms = RATE / 1000.0;
        loop {
            let base = self.base as f64;
            let track = self.image.as_ref().map(|i| i.next().0);
            let searching = self.image.as_ref().is_none_or(|i| i.misses as f64 * i.layout.period >= 2.0);
            // Leader and code need 300 ms before and after the start bit; the edge search 15 ms more.
            let scan = searching.then(|| self.scanned.max(base + 310.0 * ms) + 320.0 * ms);
            let listen = self.image.is_none().then(|| self.beat.max(base + 1.0) + (3.0 + LISTEN_LAG) * ms);
            let next = [track, scan, listen].into_iter().enumerate().filter_map(|(i, n)| Some((i, n?))).min_by(|a, b| a.1.total_cmp(&b.1));
            match next {
                Some((part, need)) if need <= self.end() => match part {
                    0 => self.track(events),
                    1 => self.scan(events),
                    _ => self.listen(events),
                },
                _ => break,
            }
        }
    }

    /// Tests the next VIS start-bit position, and starts an image if a VIS code begins there.
    fn scan(&mut self, events: &mut Vec<Event>) {
        let ms = RATE / 1000.0;
        self.scanned = self.scanned.max(self.base as f64 + 310.0 * ms);
        let t0 = self.scanned;
        self.scanned += ms;
        // A quick look first: a leader is one steady tone.
        let Some(leader) = self.leader_hz(t0 - 250.0 * ms, t0 - 20.0 * ms) else { return };
        let Some((mode, offset)) = self.vis_at(t0, leader) else { return };
        let edge = self.edge(t0, offset);
        if self.image.is_some() {
            events.push(self.close(false, t0 + 320.0 * ms));
        }
        let layout = mode.layout();
        let start = edge + (300e-3 + layout.lead_in) * RATE;
        self.image = Some(Image {
            mode,
            start,
            vis: t0,
            joined: false,
            offset,
            syncs: Vec::with_capacity(layout.periods),
            misses: 0,
            streak: 0,
            last_good: None,
            fit: None,
            drawn: Vec::new(),
            layout,
        });
        self.scanned = start;
        self.forget_pulses(start);
        events.push(Event::Started(mode));
    }

    /// One 1 ms block of baseband from sample position `at`, for `listen`.
    fn block(&self, at: u64) -> Block {
        let i = (at - self.base) as usize;
        let z = &self.z[i..i + BLOCK];
        let mut sums = [(0.0, 0.0); PULSE_OFFSETS.len()];
        for (sum, turns) in sums.iter_mut().zip(&self.turns) {
            for (&(zr, zi), &(c, s)) in z.iter().zip(turns) {
                let (zr, zi) = (zr as f64, zi as f64);
                *sum = (sum.0 + zr * c - zi * s, sum.1 + zr * s + zi * c);
            }
        }
        Block { sums, power: z.iter().map(|&(r, i)| (r as f64).powi(2) + (i as f64).powi(2)).sum() }
    }

    /// The sync tone's share of the energy over the 3 ms from sample position `at`, at the
    /// likeliest tuning error (as `tone` gives it), from the three 1 ms blocks there.
    fn sync_share(&mut self, at: u64) -> (f64, f64) {
        self.heard.retain(|h| h.0 >= at && h.0 < at + 3 * BLOCK as u64);
        for j in 0..3 {
            let from = at + (j * BLOCK) as u64;
            if !self.heard.iter().any(|h| h.0 == from) {
                let block = self.block(from);
                self.heard.push((from, block));
            }
        }
        self.heard.sort_by_key(|h| h.0);
        let [(_, b0), (_, b1), (_, b2)] = [self.heard[0], self.heard[1], self.heard[2]];
        let power = b0.power + b1.power + b2.power;
        if power <= 0.0 {
            return (0.0, PULSE_OFFSETS[PULSE_OFFSETS.len() - 1]);
        }
        let mut best = (f64::MIN, 0.0);
        for (o, turns) in self.turns.iter().enumerate() {
            let turn = |(r, i): (f64, f64), (c, s): (f64, f64)| (r * c - i * s, r * s + i * c);
            let (r1, i1) = turn(b1.sums[o], turns[BLOCK]);
            let (r2, i2) = turn(b2.sums[o], turns[BLOCK + 1]);
            let (re, im) = (b0.sums[o].0 + r1 + r2, b0.sums[o].1 + i1 + i2);
            let share = (re * re + im * im) / ((3 * BLOCK) as f64 * power);
            if share >= best.0 {
                best = (share, PULSE_OFFSETS[o]);
            }
        }
        best
    }

    /// Listens to the next 3 ms for a sync pulse while no image is open, and starts an image when
    /// the pulses heard come at one mode's line rate.
    fn listen(&mut self, events: &mut Vec<Event>) {
        let ms = RATE / 1000.0;
        self.beat = self.beat.max(self.base as f64 + 1.0);
        let t = self.beat;
        self.beat += ms;
        let (share, offset) = self.sync_share(t as u64);
        match self.run.as_mut() {
            // Into a pulse at a clear majority, out of it below a third: noise in the middle of
            // a long pulse doesn't split it.
            Some(run) if share > 0.33 => {
                run.1 += 1;
                run.2 += offset;
            }
            None if share > 0.5 => self.run = Some((t, 1, offset)),
            Some(_) => {
                let (at, n, sum) = self.run.take().expect("a pulse");
                self.pulses.retain(|p| p.at >= t - SEARCH_KEEP * RATE);
                // A window counts while most of it is in the pulse: about one per ms of it.
                self.pulses.push(Pulse { at: at + 0.9 * ms, len: n as f64, offset: sum / n as f64 });
                let Some((rhythm, first, offset)) = self.rhythm() else { return };
                let mode = self.rhythms[rhythm].mode;
                let layout = mode.layout();
                let start = first - layout.sync().start * RATE;
                if start >= self.base as f64 + 1.0 {
                    self.image = Some(Image {
                        mode,
                        start,
                        vis: first,
                        joined: true,
                        offset,
                        syncs: Vec::with_capacity(layout.periods),
                        misses: 0,
                        streak: 0,
                        last_good: None,
                        fit: None,
                        drawn: Vec::new(),
                        layout,
                    });
                    self.forget_pulses(start);
                    events.push(Event::Started(mode));
                }
            }
            None => {}
        }
    }

    /// The mode (shortest line period first) whose line rate the latest pulses keep, the first of
    /// them, and the tuning error measured on them.
    fn rhythm(&self) -> Option<(usize, f64, f64)> {
        let ms = RATE / 1000.0;
        let last = *self.pulses.last()?;
        for (i, r) in self.rhythms.iter().enumerate() {
            let fits = |p: &Pulse| (p.len - r.sync_len).abs() <= (0.35 * r.sync_len).max(2.5);
            if !fits(&last) {
                continue;
            }
            let mut hits = vec![last];
            for j in 1..RHYTHM {
                // Each line to a millisecond and a half, more for a sender's clock error.
                let want = last.at - j as f64 * r.period;
                let within = 1.5 * ms + j as f64 * r.period * 5e-4;
                if let Some(p) = self.pulses.iter().find(|p| (p.at - want).abs() <= within && fits(p)) {
                    hits.push(*p);
                }
            }
            if hits.len() + 1 < RHYTHM {
                continue;
            }
            // The tuning error: the strongest sync tone over the pulses, to a hertz.
            let rough = hits.iter().map(|p| p.offset).sum::<f64>() / hits.len() as f64;
            let len = r.sync_len * ms;
            let energy = |o: f64| hits.iter().map(|p| self.tone(SYNC_HZ + o, p.at + 0.15 * len, p.at + 0.85 * len)).sum::<f64>();
            let offset = (-15..=15)
                .map(|d| rough + d as f64)
                .max_by(|a, b| energy(*a).total_cmp(&energy(*b)))
                .unwrap_or(rough);
            if let Some((first, offset)) = self.confirm(r, last.at, offset) {
                return Some((i, first, offset));
            }
        }
        None
    }

    /// Noise makes short pulses now and then, and by chance a few at a line's spacing: a rhythm
    /// is a picture only if the whole pulse (and the porch after it) is found where each of the
    /// last `RHYTHM` lines puts it, all on one line to a fraction of a millisecond, and the audio
    /// between them is one steady tone, as SSTV is, not noise. The first pulse's position and the
    /// tuning error, if so.
    fn confirm(&self, r: &Rhythm, last: f64, offset: f64) -> Option<(f64, f64)> {
        let ms = RATE / 1000.0;
        let layout = r.mode.layout();
        let (len, porch) = (layout.sync().len * RATE, layout.porch() * RATE);
        let found: Vec<(f64, f64)> = (0..RHYTHM)
            .filter_map(|j| {
                let want = last - j as f64 * r.period;
                self.find_sync(want - 2.0 * ms, want + 2.0 * ms, len, porch, offset).map(|x| (-(j as f64), x))
            })
            .collect();
        if found.len() + 1 < RHYTHM {
            return None;
        }
        let mut a: Vec<f64> = found.iter().map(|&(k, x)| x - k * r.period).collect();
        let a = median(&mut a);
        let on_line: Vec<f64> = found.iter().filter(|&&(k, x)| (x - a - k * r.period).abs() <= 0.6 * ms).map(|&(k, _)| k).collect();
        if on_line.len() + 1 < RHYTHM {
            return None;
        }
        // The sync tone's frequency over the middle of each pulse (where the tones beside it don't
        // reach), less noise's pull: noise alone puts it far off, towards the middle of the band.
        let middles: Vec<(f64, f64)> = on_line.iter().map(|&k| a + k * r.period).map(|x| (x + 0.2 * len, x + 0.8 * len)).collect();
        let mut tuned: Vec<f64> = middles.iter().filter_map(|&(from, to)| self.pixel_hz(from, to, self.noise(from, to).0).map(|f| f - SYNC_HZ)).collect();
        let limit = PULSE_OFFSETS[PULSE_OFFSETS.len() - 1] + 25.0;
        if !tuned.is_empty() && median(&mut tuned).abs() > limit {
            return None;
        }
        let offset = self.sync_tuning(&middles, -limit, limit);
        // From the earliest pulse found: the one before may be the line the audio began in.
        let earliest = on_line.iter().copied().fold(0.0, f64::min);
        let mut first = a + earliest * r.period;
        let (_, noise) = self.noise(first, a + len);
        if noise >= 0.5 {
            return None;
        }
        // A sync pulse is the lowest tone in its line: picture never goes below black. Content
        // that does (bright parts of a picture on the wrong sideband, say) only looks like sync.
        let span = len.max(3.0 * ms);
        let mut t = a - r.period + len + porch + ms;
        while t + span <= a - ms {
            if self.tone(SYNC_HZ + offset, t, t + span) > 0.5 {
                return None;
            }
            t += span / 2.0;
        }
        // The lines before: back to the picture's first line, or as far as the audio kept while
        // listening goes (one line lost to noise is passed over).
        let (sync_at, lines) = (layout.sync().start * RATE, layout.periods);
        let kept = (last - LOOK_BACK * RATE).max(self.base as f64 + 1.0);
        let mut k = 1 + (-earliest) as usize;
        let mut missed = 0;
        while k < lines && missed < 2 {
            let want = a - k as f64 * r.period;
            if want - sync_at - 2.0 * ms < kept {
                break;
            }
            match self.find_sync(want - ms, want + ms, len, porch, offset) {
                Some(x) if (x - want).abs() <= 0.6 * ms => {
                    first = want;
                    missed = 0;
                }
                _ => missed += 1,
            }
            k += 1;
        }
        Some((first, offset))
    }

    /// The tuning error between `from` and `to` Hz, to a hertz, at which the sync tone is
    /// strongest over the spans given (the middles of sync pulses). Noise pulls that far less
    /// than it does their frequency.
    fn sync_tuning(&self, middles: &[(f64, f64)], from: f64, to: f64) -> f64 {
        let energy = |o: f64| middles.iter().map(|&(a, b)| self.tone(SYNC_HZ + o, a, b)).sum::<f64>();
        let peak = |from: f64, step: f64, n: usize| {
            (0..=n).map(|i| from + step * i as f64).map(|o| (energy(o), o)).max_by(|a, b| a.0.total_cmp(&b.0)).map_or(from, |p| p.1)
        };
        peak(peak(from, 5.0, ((to - from) / 5.0) as usize) - 4.0, 1.0, 8)
    }

    /// The mode and tuning error if a VIS code's start bit begins at `t0`, given `hz` over the
    /// leader before it.
    fn vis_at(&self, t0: f64, (rough, steady): (f64, f64)) -> Option<(Mode, f64)> {
        let ms = RATE / 1000.0;
        let (lead_from, lead_to) = (t0 - 250.0 * ms, t0 - 20.0 * ms);
        if steady < 0.25 || (rough - 1900.0).abs() > MAX_OFFSET_HZ + 100.0 {
            return None;
        }
        // The start bit must follow at once: 1200 Hz, below a 1900 Hz leader's offset.
        let ahead = rough - 1900.0;
        let start_bit = |offset: f64| self.tone(SYNC_HZ + offset, t0 + 5.0 * ms, t0 + 25.0 * ms);
        if start_bit(ahead) < 0.15 && start_bit(ahead - 60.0) < 0.15 && start_bit(ahead + 60.0) < 0.15 {
            return None;
        }
        // The leader's true frequency: the strongest tone near the rough one.
        let mut best = (0.0, rough);
        for step in -30..=30 {
            let f = rough + 5.0 * step as f64;
            let e = self.tone(f, lead_from, lead_to);
            if e > best.0 {
                best = (e, f);
            }
        }
        let offset = best.1 - 1900.0;
        if best.0 < 0.3 || offset.abs() > MAX_OFFSET_HZ {
            return None;
        }
        // Steady all through, not a sweep or a picture that averages to 1900 Hz.
        let quarter = (lead_to - lead_from) / 4.0;
        if (0..4).any(|q| self.tone(best.1, lead_from + quarter * q as f64, lead_from + quarter * (q + 1) as f64) < 0.25) {
            return None;
        }
        // Each 30 ms bit, judged on its middle 20 ms: which tone it is, by energy.
        let bit = |n: f64| {
            let (a, b) = (t0 + (5.0 + 30.0 * n) * ms, t0 + (25.0 + 30.0 * n) * ms);
            let e = |hz: f64| self.tone(hz + offset, a, b);
            (e(1100.0), e(SYNC_HZ), e(1300.0), e(1900.0))
        };
        // A bit's tone must clearly win: a span straddling two bits splits between them.
        let clear = |tone: f64, others: [f64; 3]| tone > 0.15 && others.iter().all(|&o| tone > 2.0 * o);
        let sync = |(lo, mid, hi, lead): (f64, f64, f64, f64)| clear(mid, [lo, hi, lead]);
        if !sync(bit(0.0)) || !sync(bit(9.0)) {
            return None;
        }
        let mut code = 0u8;
        let mut ones = 0;
        for n in 0..8 {
            let (lo, mid, hi, lead) = bit(1.0 + n as f64);
            let one = lo > hi;
            let (tone, other) = if one { (lo, hi) } else { (hi, lo) };
            if !clear(tone, [mid, other, lead]) {
                return None;
            }
            ones += one as u32;
            if n < 7 && one {
                code |= 1 << n;
            }
        }
        // Even parity over the seven data bits and the parity bit.
        if ones % 2 != 0 {
            return None;
        }
        Mode::from_vis(code).map(|m| (m, offset))
    }

    /// The leader-to-start-bit edge near `t0`, to a fraction of a millisecond.
    fn edge(&self, t0: f64, offset: f64) -> f64 {
        let ms = RATE / 1000.0;
        let mut best = (f64::MIN, t0);
        let mut t = t0 - 12.0 * ms;
        while t <= t0 + 12.0 * ms {
            // Leader (1900) just before, start bit (1200) just after.
            let score = self.tone(1900.0 + offset, t - 3.0 * ms, t) + self.tone(SYNC_HZ + offset, t, t + 3.0 * ms);
            if score > best.0 {
                best = (score, t);
            }
            t += 1.0;
        }
        best.1
    }

    /// Searches the next period for its sync pulse, or ends the image: complete, or the
    /// signal lost.
    fn track(&mut self, events: &mut Vec<Event>) {
        let Some(image) = self.image.as_ref() else { return };
        let (need, expect, window) = image.next();
        let k = image.syncs.len();
        if k >= image.layout.periods {
            events.push(self.close(true, need));
            return;
        }
        let settled = image.found() >= 8;
        let len = image.layout.sync().len * RATE;
        let porch = image.layout.porch() * RATE;
        let found = self.find_sync(expect - window, expect + window, len, porch, image.offset);
        let image = self.image.as_mut().expect("checked above");
        image.syncs.push(found);
        // Noise passes for a pulse now and then, but anywhere in the window; a real one
        // lands on the line within a fraction of a millisecond.
        let good = found.is_some_and(|x| !settled || (x - expect).abs() <= 0.6e-3 * RATE);
        if found.is_some() {
            image.refit();
            if image.joined && image.found() == RETUNE_AT {
                self.retune();
            }
        }
        let image = self.image.as_mut().expect("checked above");
        if good && image.misses >= 3 && image.streak == 0 {
            // After a run of misses, one pulse on the line may be noise: it counts once the
            // next is on the line too (the signal back after a fade), and keeps it from ending.
            image.streak = 1;
            image.misses += 1;
        } else if good {
            image.misses = 0;
            image.streak += 1;
            image.last_good = Some(k);
        } else {
            image.misses += 1;
            image.streak = 0;
        }
        let lost = image.misses as f64 * image.layout.period >= LOST_AFTER.max(6.0 * image.layout.period);
        let never = image.found() == 0 && image.syncs.len() as f64 * image.layout.period >= 3.0;
        if never {
            // A false VIS code: look again just after it, where the real one may be.
            let vis = image.vis;
            events.push(self.close(false, need));
            self.scanned = vis + RATE / 1000.0;
        } else if lost {
            events.push(self.close(false, need));
        }
    }

    /// The best sync pulse start in [from, to], if there's a pulse there: where the audio best
    /// matches the pulse running on, phase-continuous, into the porch after it. The pulse's
    /// start can't fix its place (after a VIS code the stop bit runs straight into the first
    /// pulse), but that edge does, whatever the picture.
    fn find_sync(&self, from: f64, to: f64, len: f64, porch: f64, offset: f64) -> Option<f64> {
        let l = len.round().max(2.0) as usize;
        let g = porch.round().max(2.0) as usize;
        let (i0, _) = self.span(from, from + 1.0)?;
        let (i1, _) = self.span(to, to + 1.0)?;
        if i1 + l + g > self.z.len() {
            return None;
        }
        // Prefix sums of the samples turned down by the sync and the porch tone, and of power.
        let w1 = -TAU * (SYNC_HZ + offset - CENTER_HZ) / RATE;
        let w2 = -TAU * (BLACK_HZ + offset - CENTER_HZ) / RATE;
        let n = i1 + l + g - i0;
        let mut a = Vec::with_capacity(n + 1);
        let mut b = Vec::with_capacity(n + 1);
        let mut p = Vec::with_capacity(n + 1);
        let (mut sa, mut sb, mut sp) = ((0f64, 0f64), (0f64, 0f64), 0f64);
        a.push(sa);
        b.push(sb);
        p.push(sp);
        for (k, &(zr, zi)) in (i0..).zip(&self.z[i0..i1 + l + g]) {
            let (zr, zi) = (zr as f64, zi as f64);
            let (s1, c1) = (w1 * k as f64).sin_cos();
            let (s2, c2) = (w2 * k as f64).sin_cos();
            sa = (sa.0 + zr * c1 - zi * s1, sa.1 + zr * s1 + zi * c1);
            sb = (sb.0 + zr * c2 - zi * s2, sb.1 + zr * s2 + zi * c2);
            sp += zr * zr + zi * zi;
            a.push(sa);
            b.push(sb);
            p.push(sp);
        }
        let diff = |v: &[(f64, f64)], from: usize, n: usize| (v[from + n].0 - v[from].0, v[from + n].1 - v[from].1);
        let score = |j: usize| {
            let k = (i0 + j) as f64;
            let (ar, ai) = diff(&a, j, l);
            let (br, bi) = diff(&b, j + l, g);
            // The template's phase: w1 from the pulse start, then w2 from the porch start.
            let (s1, c1) = (-w1 * k).sin_cos();
            let (s2, c2) = (w1 * l as f64 - w2 * (k + l as f64)).sin_cos();
            let re = ar * c1 - ai * s1 + br * c2 - bi * s2;
            let im = ar * s1 + ai * c1 + br * s2 + bi * c2;
            let power = p[j + l + g] - p[j];
            if power > 0.0 { (re * re + im * im) / ((l + g) as f64 * power) } else { 0.0 }
        };
        let scores: Vec<f64> = (0..=i1 - i0).map(score).collect();
        let (j, &best) = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
        if best < 0.4 {
            return None;
        }
        // Between samples: the peak of a parabola through the best and its neighbours.
        let shift = match (j.checked_sub(1).map(|i| scores[i]), scores.get(j + 1)) {
            (Some(a), Some(&c)) if a + c < 2.0 * best => 0.5 * (a - c) / (a - 2.0 * best + c),
            _ => 0.0,
        };
        Some((self.base + (i0 + j) as u64) as f64 + shift.clamp(-0.5, 0.5))
    }

    /// A picture recognised by its rhythm was tuned on its first few sync pulses: once more are
    /// found on the line, they tune it closer.
    fn retune(&mut self) {
        let Some(image) = self.image.as_ref() else { return };
        let (a, b) = image.line();
        let len = image.layout.sync().len * RATE;
        let middles: Vec<(f64, f64)> = (image.syncs.iter().enumerate())
            .filter_map(|(k, x)| x.filter(|x| (x - a - b * k as f64).abs() <= 0.6e-3 * RATE))
            .map(|x| (x + 0.2 * len, x + 0.8 * len))
            .collect();
        let offset = self.sync_tuning(&middles, image.offset - 30.0, image.offset + 30.0);
        self.image.as_mut().expect("checked above").offset = offset;
    }

    /// Ends the image arriving, decided on the audio up to sample position `at`.
    fn close(&mut self, complete: bool, at: f64) -> Event {
        let picture = self.render(!complete, at, &mut Vec::new());
        let image = self.image.take().expect("an image is open");
        self.scanned = self.scanned.max(at - 0.7 * RATE);
        self.forget_pulses(at);
        match picture {
            Some(mut p) if complete || p.rows as f64 >= MIN_SHARE * p.height as f64 => {
                p.complete = complete;
                Event::Finished(p)
            }
            _ => Event::Discarded(image.mode),
        }
    }

    /// The image arriving, as far as it has arrived. Periods drawn for the last call are kept
    /// while their place on the fitted line holds (to a twentieth of a sample), so a live view
    /// redraws only what's new.
    pub fn picture(&mut self) -> Option<Picture> {
        let mut drawn = std::mem::take(&mut self.image.as_mut()?.drawn);
        let picture = self.render(false, self.end(), &mut drawn);
        if let Some(image) = self.image.as_mut() {
            image.drawn = drawn;
        }
        picture
    }

    /// The image arriving, from the audio up to sample position `end`, keeping the periods in
    /// `drawn` that still hold.
    fn render(&self, truncate: bool, end: f64, drawn: &mut Vec<Drawn>) -> Option<Picture> {
        let image = self.image.as_ref()?;
        let mode = image.mode;
        let layout = &image.layout;
        let (w, h) = (mode.width(), mode.height());
        let offset = image.offset;
        // Whole periods only; for an image cut short, up to the last sync pulse found.
        let mut periods = 0;
        while periods < layout.periods && image.period_start(periods + 1).0 <= end {
            periods += 1;
        }
        if truncate {
            periods = periods.min(image.rows() / layout.rows_per_period);
        }
        for k in 0..periods {
            let (s, scale) = image.period_start(k);
            let held = drawn.get(k).is_some_and(|d| (d.from.0 - s).abs() <= 0.05 && (d.from.1 - scale).abs() <= 1e-6 && d.from.2 == offset);
            if !held {
                let period = self.draw(layout, w, (s, scale, offset));
                match drawn.get_mut(k) {
                    Some(d) => *d = period,
                    None => drawn.push(period),
                }
            }
        }
        let drawn = &drawn[..periods];
        let mut rgb = vec![0u8; w * h * 3];
        let mut put = |row: usize, x: usize, px: [u8; 3]| {
            let i = (row * w + x) * 3;
            rgb[i..i + 3].copy_from_slice(&px);
        };
        let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        for (k, Drawn { planes: pl, .. }) in drawn.iter().enumerate() {
            for x in 0..w {
                match (mode, layout.colour) {
                    (_, Colour::Rgb) => put(k, x, [byte(pl[0][x]), byte(pl[1][x]), byte(pl[2][x])]),
                    (Mode::Robot36, _) => {
                        // This line's chroma and the other kind from a neighbour.
                        let own = pl[1][x];
                        let red = drawn[k].red;
                        let other = [k + 1, k.wrapping_sub(1)]
                            .into_iter()
                            .find(|&j| j < drawn.len() && drawn[j].red != red)
                            .map_or(128.0, |j| drawn[j].planes[1][x]);
                        let (u, v) = if red { (other, own) } else { (own, other) };
                        put(k, x, yuv_to_rgb(pl[0][x], u, v));
                    }
                    _ => {
                        let (u, v) = (pl[1][x], pl[2][x]);
                        put(k * layout.rows_per_period, x, yuv_to_rgb(pl[0][x], u, v));
                        if layout.rows_per_period == 2 {
                            put(k * 2 + 1, x, yuv_to_rgb(pl[3][x], u, v));
                        }
                    }
                }
            }
        }
        let (_, b) = image.line();
        Some(Picture {
            mode,
            width: w,
            height: h,
            rgb,
            rows: (periods * layout.rows_per_period).min(h),
            complete: false,
            offset_hz: offset,
            slant_ppm: (b / image.period() - 1.0) * 1e6,
        })
    }

    /// A period starting at sample position `s`, at time scale `scale`, tuned `offset` off.
    fn draw(&self, layout: &Layout, w: usize, (s, scale, offset): (f64, f64, f64)) -> Drawn {
        let value = |a: f64, b: f64, noise: f64| {
            // Some headroom past black and white: clipping each pixel to the range would push a
            // noisy one's average away from the extremes, and YUV is clipped after conversion.
            self.pixel_hz(a, b, noise).map_or(0.0, |f| ((f - offset - BLACK_HZ) / (WHITE_HZ - BLACK_HZ) * 255.0).clamp(-64.0, 319.0))
        };
        let (noise, share) = self.noise(s, s + layout.period * RATE * scale);
        // Average over more samples as noise grows: a little sharpness for much less grain.
        let least = (2.0 + 12.0 * share).min(10.0);
        let mut out = Drawn { from: (s, scale, offset), planes: Default::default(), red: false };
        for seg in &layout.segments {
            let start = s + seg.start * RATE * scale;
            match seg.what {
                What::Pixels(plane) => {
                    let len = seg.len * RATE * scale;
                    let d = len / w as f64;
                    let half = (d.max(least) / 2.0).min(len / 4.0);
                    let guard = EDGE_GUARD;
                    // Each window stays inside the segment, clear of its ends: past them are
                    // the porch and the next sync, which would tint the edge columns.
                    let row: Vec<f64> = (0..w)
                        .map(|x| {
                            let m = (start + (x as f64 + 0.5) * d).clamp(start + half + guard, start + len - half - guard);
                            value(m - half, m + half, noise)
                        })
                        .collect();
                    let slot = match plane {
                        Plane::R | Plane::Y0 => 0,
                        Plane::G | Plane::U | Plane::Chroma => 1,
                        Plane::B | Plane::V => 2,
                        Plane::Y1 => 3,
                    };
                    out.planes[slot] = row;
                }
                What::RobotSeparator => {
                    let f = self.hz(start, start + seg.len * RATE * scale).map_or(BLACK_HZ, |(f, _)| f - offset);
                    out.red = f < (BLACK_HZ + WHITE_HZ) / 2.0;
                }
                _ => {}
            }
        }
        out
    }

    /// Drops audio no longer needed: all but the last `LOOK_BACK` (and a second) while no image
    /// is open, and nothing of an image arriving.
    fn trim(&mut self) {
        let keep_from = match &self.image {
            Some(image) => image.start - RATE,
            None => self.end() - LOOK_BACK * RATE - RATE,
        };
        let drop = (keep_from - self.base as f64).floor();
        // Drop in large steps: moving the buffer is the cost.
        if drop > 4.0 * RATE {
            let n = (drop as usize).min(self.z.len());
            self.z.drain(..n);
            self.base += n as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{encode, test_card};

    /// Repeatable white noise, `rms` loud.
    fn noise(n: usize, rms: f32) -> Vec<f32> {
        let mut x = 0x5eed_u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * rms * 12f32.sqrt()
            })
            .collect()
    }

    #[test]
    fn what_is_kept_stays_bounded() {
        let mut d = Decoder::new(false);
        let limit = ((LOOK_BACK + 1.0 + 4.0) * RATE) as usize + 3000;
        for chunk in noise(300 * RATE as usize, 0.3).chunks(3000) {
            assert!(d.push(chunk).is_empty());
            assert!(d.z.len() <= limit && d.pulses.len() < 2000 && d.heard.len() <= 3, "{} {}", d.z.len(), d.pulses.len());
        }
        // A picture is kept whole while it arrives, and let go once it's done.
        let mode = Mode::ScottieDx;
        let audio = encode(mode, &test_card(mode), RATE);
        let mut most = 0;
        let mut done = false;
        for chunk in audio.iter().copied().chain(noise(20 * RATE as usize, 0.01)).collect::<Vec<_>>().chunks(3000) {
            done |= d.push(chunk).iter().any(|e| matches!(e, Event::Finished(p) if p.complete));
            most = most.max(d.z.len());
            assert!(d.image.as_ref().is_none_or(|i| i.syncs.len() <= i.layout.periods));
        }
        assert!(done && d.image.is_none());
        assert!(most <= audio.len() + 3 * RATE as usize && d.z.len() <= limit, "{most} {}", d.z.len());
    }

    #[test]
    fn a_picture_decodes_the_same_after_years_of_audio() {
        // Sample positions far past 2^32, about three years in at 12 kHz.
        let mode = Mode::ScottieS1;
        let audio: Vec<f32> = encode(mode, &test_card(mode), RATE * (1.0 + 100e-6)).iter().zip(noise(200 * RATE as usize, 0.1)).map(|(x, n)| x + n).collect();
        let decode = |at: u64| {
            let mut d = Decoder::new(false);
            (d.base, d.scanned, d.beat) = (at, at as f64, at as f64);
            let mut events: Vec<Event> = audio.chunks(3000).flat_map(|c| d.push(c)).collect();
            events.extend(d.gap());
            let pictures: Vec<Picture> = events.into_iter().filter_map(|e| if let Event::Finished(p) = e { Some(p) } else { None }).collect();
            assert_eq!(pictures.len(), 1);
            pictures.into_iter().next().expect("a picture")
        };
        let (now, later) = (decode(0), decode(1 << 40));
        assert!(now.complete && later.complete && (now.offset_hz - later.offset_hz).abs() < 0.01 && (now.slant_ppm - later.slant_ppm).abs() < 0.1);
        let diff = now.rgb.iter().zip(&later.rgb).map(|(&a, &b)| a.abs_diff(b) as f64).sum::<f64>() / now.rgb.len() as f64;
        assert!(diff < 0.1, "mean difference {diff}");
    }
}

//! The receiver. Audio is mixed down to complex baseband and low-pass filtered, and kept.
//!
//! Pixels: the frequency over a pixel is the angle of the sum of its samples' phase steps
//! (z[n]·conj z[n-1]). That weighs strong samples over weak ones and never wraps.
//!
//! Detection: phase steps lean towards the middle of the band in noise, so the VIS code and
//! the sync pulses are found by matching tones instead (the energy at a frequency over a
//! span, against all the energy there), which noise doesn't bias.
//!
//! A VIS code starts an image. Its leader gives the tuning error. Each line's sync pulse is
//! then searched for near where it should be, and a robust straight-line fit through the
//! pulses found gives the true line rate: that removes the slant a transmitter's sound card
//! clock causes, and places lines whose pulse was lost to noise.

use crate::mode::{yuv_to_rgb, Colour, Layout, Mode, Plane, What, BLACK_HZ, SYNC_HZ, WHITE_HZ};
use std::f64::consts::TAU;

/// Samples a second the decoder takes.
pub const RATE: f64 = 12_000.0;
/// For a lower-sideband signal heard through an upper-sideband receiver: the USB dial is set
/// this far below the LSB frequency, and audio at `f` carries the SSTV tone `MIRROR_HZ - f`.
/// Samples at each end of a pixel segment that the filter blurs with the tone beside it (its
/// impulse response's main lobe is about ±6 samples). Pixels that close to an end take the
/// nearest clean reading instead: a few columns repeat, rather than being tinted.
const EDGE_GUARD: f64 = 8.0;
pub const MIRROR_HZ: f64 = 3_500.0;

const CENTER_HZ: f64 = 1_700.0;
const TAPS: usize = 63;
const CUTOFF_HZ: f64 = 1_000.0;
/// The VIS leader may be this far off 1900 Hz (a mistuned receiver).
const MAX_OFFSET_HZ: f64 = 250.0;
/// No sync pulse found for this long ends an image.
const LOST_AFTER: f64 = 4.0;
/// A picture with less than this share of its rows isn't kept.
const MIN_SHARE: f64 = 0.15;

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
    /// A VIS code was received: an image in this mode is starting.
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
    /// Where its VIS code's start bit was found.
    vis: f64,
    /// Sync pulse start found in each period searched (sample position).
    syncs: Vec<Option<f64>>,
    /// Periods since the last pulse on the fitted line.
    misses: usize,
    /// The last period whose pulse was on the line: the picture is good up to there.
    last_good: Option<usize>,
    fit: Option<(f64, f64)>,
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

    fn rows(&self) -> usize {
        let last = self.last_good.map_or(0, |k| k + 1);
        (last * self.layout.rows_per_period).min(self.mode.height())
    }
}

/// A robust straight line through (period, sync position): least squares, dropping points
/// far off it, within 1% of the nominal rate.
fn fit(points: &[(f64, f64)], period: f64) -> Option<(f64, f64)> {
    if points.is_empty() {
        return None;
    }
    let through = |pts: &[(f64, f64)], b: f64| {
        let mut a: Vec<f64> = pts.iter().map(|&(k, x)| x - b * k).collect();
        (median(&mut a), b)
    };
    if points.len() < 4 {
        return Some(through(points, period));
    }
    let mut kept: Vec<(f64, f64)> = points.to_vec();
    let (mut a, mut b) = through(&kept, period);
    for _ in 0..4 {
        let n = kept.len() as f64;
        let (sk, sx) = kept.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.1));
        let (mk, mx) = (sk / n, sx / n);
        let (num, den) = kept.iter().fold((0.0, 0.0), |s, p| (s.0 + (p.0 - mk) * (p.1 - mx), s.1 + (p.0 - mk).powi(2)));
        if den > 0.0 {
            b = num / den;
            a = mx - b * mk;
        }
        if (b / period - 1.0).abs() > 0.01 {
            (a, b) = through(&kept, period);
        }
        let mut res: Vec<f64> = points.iter().map(|&(k, x)| (x - a - b * k).abs()).collect();
        let limit = (3.0 * 1.4826 * median(&mut res)).max(0.0015 * RATE);
        let next: Vec<(f64, f64)> = points.iter().copied().filter(|&(k, x)| (x - a - b * k).abs() <= limit).collect();
        if next.len() < 4 || next.len() == kept.len() {
            break;
        }
        kept = next;
    }
    Some((a, b))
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
    phase: f64,
    taps: [f32; TAPS],
    hist: [(f32, f32); TAPS],
    at: usize,
    /// The filter's noise correlation from one sample to the next (white noise in).
    rho1: f64,
    /// Filtered baseband audio (re, im) from sample position `base` on.
    z: Vec<(f32, f32)>,
    base: u64,
    /// The next VIS start-bit position to test.
    scanned: f64,
    image: Option<Image>,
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
        Decoder {
            mirror,
            phase: 0.0,
            taps,
            hist: [(0.0, 0.0); TAPS],
            at: 0,
            rho1,
            z: Vec::new(),
            base: 0,
            scanned: 0.0,
            image: None,
        }
    }

    pub fn mirrored(&self) -> bool {
        self.mirror
    }

    /// The mode being received, if an image is arriving.
    pub fn receiving(&self) -> Option<Mode> {
        self.image.as_ref().map(|i| i.mode)
    }

    fn end(&self) -> f64 {
        (self.base + self.z.len() as u64) as f64
    }

    /// A gap in the audio: an image arriving ends with what it has.
    pub fn gap(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        if self.image.is_some() {
            events.push(self.close(false));
        }
        self.base += self.z.len() as u64;
        self.z.clear();
        self.scanned = self.end();
        self.hist = [(0.0, 0.0); TAPS];
        events
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<Event> {
        let step = TAU * if self.mirror { MIRROR_HZ - CENTER_HZ } else { CENTER_HZ } / RATE;
        self.z.reserve(samples.len());
        for &x in samples {
            let x = if x.is_finite() { x } else { 0.0 };
            let (s, c) = self.phase.sin_cos();
            self.phase = (self.phase + step) % TAU;
            self.hist[self.at] = (x * c as f32, -x * s as f32);
            self.at = (self.at + 1) % TAPS;
            let (mut re, mut im) = (0f32, 0f32);
            for (k, t) in self.taps.iter().enumerate() {
                let h = self.hist[(self.at + k) % TAPS];
                re += h.0 * t;
                im += h.1 * t;
            }
            if self.mirror {
                im = -im;
            }
            self.z.push((re, im));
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

    /// Sum of the phase steps over sample positions [a, b): (re, im, sum of magnitudes).
    fn sum(&self, a: f64, b: f64) -> Option<(f64, f64, f64)> {
        let (i0, i1) = self.span(a, b)?;
        let (mut re, mut im, mut mag) = (0f64, 0f64, 0f64);
        for n in i0..i1 {
            let ((r, i), (pr, pi)) = (self.z[n], self.z[n - 1]);
            let (r, i) = ((r * pr + i * pi) as f64, (i * pr - r * pi) as f64);
            re += r;
            im += i;
            mag += (r * r + i * i).sqrt();
        }
        Some((re, im, mag))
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
        let (re, im, _) = self.sum(a, b)?;
        let re = re - noise * self.rho1 * (i1 - i0) as f64;
        Some(CENTER_HZ + im.atan2(re) * RATE / TAU)
    }

    /// How much of the energy over [a, b) is a tone at `hz`: 1 for that tone alone, about
    /// 1/(samples) for noise.
    fn tone(&self, hz: f64, a: f64, b: f64) -> f64 {
        let Some((i0, i1)) = self.span(a, b) else { return 0.0 };
        let w = -TAU * (hz - CENTER_HZ) / RATE;
        let (step_s, step_c) = w.sin_cos();
        let (mut s, mut c) = (w * i0 as f64).sin_cos();
        let (mut re, mut im, mut power) = (0f64, 0f64, 0f64);
        for &(zr, zi) in &self.z[i0..i1] {
            let (zr, zi) = (zr as f64, zi as f64);
            re += zr * c - zi * s;
            im += zr * s + zi * c;
            power += zr * zr + zi * zi;
            (c, s) = (c * step_c - s * step_s, s * step_c + c * step_s);
        }
        if power <= 0.0 {
            return 0.0;
        }
        (re * re + im * im) / ((i1 - i0) as f64 * power)
    }

    /// The frequency over [a, b) and how tone-like it is there (1: a clean tone; ~0: noise).
    fn hz(&self, a: f64, b: f64) -> Option<(f64, f64)> {
        let (re, im, mag) = self.sum(a, b)?;
        if mag <= 0.0 {
            return None;
        }
        Some((CENTER_HZ + im.atan2(re) * RATE / TAU, (re * re + im * im).sqrt() / mag))
    }

    fn work(&mut self, events: &mut Vec<Event>) {
        loop {
            let progressed = if self.image.is_some() { self.track(events) } else { false };
            let searching = self.image.as_ref().is_none_or(|i| i.misses as f64 * i.layout.period >= 2.0);
            let found = searching && self.scan(events);
            if !progressed && !found {
                break;
            }
        }
    }

    /// Looks for a VIS code. True when one was found (and an image started).
    fn scan(&mut self, events: &mut Vec<Event>) -> bool {
        let ms = RATE / 1000.0;
        let end = self.end();
        // Leader and code need 300 ms before and after the start bit; the edge search 15 ms more.
        self.scanned = self.scanned.max(self.base as f64 + 310.0 * ms);
        while self.scanned + 320.0 * ms <= end {
            let t0 = self.scanned;
            self.scanned += ms;
            let Some((mode, offset)) = self.vis_at(t0) else { continue };
            let edge = self.edge(t0, offset);
            if self.image.is_some() {
                events.push(self.close(false));
            }
            let layout = mode.layout();
            let start = edge + (300e-3 + layout.lead_in) * RATE;
            self.image = Some(Image {
                mode,
                start,
                vis: t0,
                offset,
                syncs: Vec::with_capacity(layout.periods),
                misses: 0,
                last_good: None,
                fit: None,
                layout,
            });
            self.scanned = start;
            events.push(Event::Started(mode));
            return true;
        }
        false
    }

    /// The mode and tuning error if a VIS code's start bit begins at `t0`.
    fn vis_at(&self, t0: f64) -> Option<(Mode, f64)> {
        let ms = RATE / 1000.0;
        let (lead_from, lead_to) = (t0 - 250.0 * ms, t0 - 20.0 * ms);
        // A quick look first: a leader is one steady tone.
        let (rough, steady) = self.hz(lead_from, lead_to)?;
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

    /// Searches every period whose sync pulse has fully arrived, and ends the image when it's
    /// complete or the signal is lost. True if anything changed.
    fn track(&mut self, events: &mut Vec<Event>) -> bool {
        let end = self.end();
        let mut changed = false;
        loop {
            let Some(image) = self.image.as_ref() else { return changed };
            let k = image.syncs.len();
            if k >= image.layout.periods {
                let (last, _) = image.period_start(image.layout.periods);
                if end >= last {
                    events.push(self.close(true));
                    return true;
                }
                return changed;
            }
            let (a, b) = image.line();
            let expect = a + b * k as f64;
            // Wide until the line rate is known, then close to it.
            let settled = image.found() >= 8;
            let window = match image.found() {
                0..4 => 15.0,
                4..8 => 4.0,
                _ => 1.5,
            } * RATE / 1000.0;
            let len = image.layout.sync().len * RATE;
            let porch = image.layout.porch() * RATE;
            if expect + window + len + porch + 4.0 > end {
                return changed;
            }
            let found = self.find_sync(expect - window, expect + window, len, porch, image.offset);
            let image = self.image.as_mut().expect("checked above");
            image.syncs.push(found);
            changed = true;
            // Noise passes for a pulse now and then, but anywhere in the window; a real one
            // lands on the line within a fraction of a millisecond.
            let good = found.is_some_and(|x| !settled || (x - expect).abs() <= 0.6e-3 * RATE);
            if found.is_some() {
                image.refit();
            }
            if good {
                image.misses = 0;
                image.last_good = Some(k);
            } else {
                image.misses += 1;
            }
            let lost = image.misses as f64 * image.layout.period >= LOST_AFTER.max(6.0 * image.layout.period);
            let never = image.found() == 0 && image.syncs.len() as f64 * image.layout.period >= 3.0;
            if never {
                // A false VIS code: look again just after it, where the real one may be.
                let vis = image.vis;
                events.push(self.close(false));
                self.scanned = vis + RATE / 1000.0;
                return true;
            }
            if lost {
                events.push(self.close(false));
                return true;
            }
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
        Some((self.base as usize + i0 + j) as f64 + shift.clamp(-0.5, 0.5))
    }

    fn close(&mut self, complete: bool) -> Event {
        let picture = self.render(!complete);
        let image = self.image.take().expect("an image is open");
        self.scanned = self.scanned.max(self.end() - 0.7 * RATE);
        match picture {
            Some(mut p) if complete || p.rows as f64 >= MIN_SHARE * p.height as f64 => {
                p.complete = complete;
                Event::Finished(p)
            }
            _ => Event::Discarded(image.mode),
        }
    }

    /// The image arriving, as far as it has arrived.
    pub fn picture(&self) -> Option<Picture> {
        self.render(false)
    }

    fn render(&self, truncate: bool) -> Option<Picture> {
        let image = self.image.as_ref()?;
        let mode = image.mode;
        let layout = &image.layout;
        let (w, h) = (mode.width(), mode.height());
        let offset = image.offset;
        let end = self.end();
        // Whole periods only; for an image cut short, up to the last sync pulse found.
        let mut periods = 0;
        while periods < layout.periods && image.period_start(periods + 1).0 <= end {
            periods += 1;
        }
        if truncate {
            periods = periods.min(image.rows() / layout.rows_per_period);
        }
        let value = |a: f64, b: f64, noise: f64| {
            // Some headroom past black and white: clipping each pixel to the range would push a
            // noisy one's average away from the extremes, and YUV is clipped after conversion.
            self.pixel_hz(a, b, noise).map_or(0.0, |f| ((f - offset - BLACK_HZ) / (WHITE_HZ - BLACK_HZ) * 255.0).clamp(-64.0, 319.0))
        };
        let mut rgb = vec![0u8; w * h * 3];
        let mut planes: Vec<[Vec<f64>; 4]> = Vec::with_capacity(periods);
        // Robot 36: whether each line's chroma is R-Y (true) or B-Y.
        let mut red = Vec::with_capacity(periods);
        for k in 0..periods {
            let (s, scale) = image.period_start(k);
            let (noise, share) = self.noise(s, s + layout.period * RATE * scale);
            // Average over more samples as noise grows: a little sharpness for much less grain.
            let least = (2.0 + 12.0 * share).min(10.0);
            let mut out: [Vec<f64>; 4] = Default::default();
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
                        out[slot] = row;
                    }
                    What::RobotSeparator => {
                        let f = self.hz(start, start + seg.len * RATE * scale).map_or(BLACK_HZ, |(f, _)| f - offset);
                        red.push(f < (BLACK_HZ + WHITE_HZ) / 2.0);
                    }
                    _ => {}
                }
            }
            planes.push(out);
        }
        let mut put = |row: usize, x: usize, px: [u8; 3]| {
            let i = (row * w + x) * 3;
            rgb[i..i + 3].copy_from_slice(&px);
        };
        let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        for (k, pl) in planes.iter().enumerate() {
            for x in 0..w {
                match (mode, layout.colour) {
                    (_, Colour::Rgb) => put(k, x, [byte(pl[0][x]), byte(pl[1][x]), byte(pl[2][x])]),
                    (Mode::Robot36, _) => {
                        // This line's chroma and the other kind from a neighbour.
                        let own = pl[1][x];
                        let other = [k + 1, k.wrapping_sub(1)]
                            .into_iter()
                            .find(|&j| j < planes.len() && red[j] != red[k])
                            .map_or(127.5, |j| planes[j][1][x]);
                        let (u, v) = if red[k] { (other, own) } else { (own, other) };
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

    /// Drops audio no longer needed: all but the last second while waiting for a VIS code,
    /// and nothing of an image arriving.
    fn trim(&mut self) {
        let keep_from = match &self.image {
            Some(image) => image.start - RATE,
            None => self.end() - RATE,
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

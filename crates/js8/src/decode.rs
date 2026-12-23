//! The JS8 decoder: finds every signal of one speed in a period of audio, and copies them.
//!
//! The method is JS8Call's (JS8.cpp, GPL-3.0, after WSJT-X's first FT8 decoder). A spectrogram
//! with quarter-symbol steps is searched for the synchronization tones. Each candidate is mixed
//! down to a narrow baseband, aligned in time and frequency, and its tones' strengths go to the
//! error-correcting code. A decoded signal is subtracted, and the period is searched again for
//! weaker ones underneath.

use crate::code::{self, BITS};
use crate::encode::tones;
use crate::speed::{Speed, RATE, SYMBOLS};
use crate::Frame;
use realfft::{RealFftPlanner, RealToComplex};
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::f64::consts::{PI, TAU};
use std::sync::Arc;

const ZERO: Complex32 = Complex32::new(0.0, 0.0);
/// The weakest synchronization worth a try, relative to the noise.
const MIN_SYNC: f32 = 1.5;
const MAX_CANDIDATES: usize = 300;
/// Taps of the filter that follows a signal's amplitude and phase when subtracting it.
const TRACK: usize = 1400;
/// Where the receiver's passband is taken to be flat enough to measure the noise, Hz.
const NOISE_RANGE: (f64, f64) = (500.0, 2500.0);
/// Synchronization symbols, of 21, that show a signal is really there.
const CLEAR: usize = 9;
/// The most wrong bits, of 174, in a frame that's believed, and in one found off to the side of
/// where its synchronization is best.
const ERRORS: usize = 60;
const ERRORS_ASIDE: usize = 40;
/// Below this a decode is doubtful.
const SUSPECT: f32 = 0.17;

/// A frame copied from the air.
#[derive(Clone, Debug, PartialEq)]
pub struct Decode {
    pub frame: Frame,
    /// The lowest tone's audio frequency.
    pub hz: f32,
    /// dB in 2500 Hz.
    pub snr: i32,
    /// Seconds late (or early) against the period's nominal start.
    pub dt: f32,
    /// 1 when no bit needed correcting.
    pub quality: f32,
}

impl Decode {
    pub fn suspect(&self) -> bool {
        self.quality < SUSPECT
    }
}

struct Shape {
    /// Samples per symbol in the baseband.
    down: usize,
    /// Symbols of audio in the long transform.
    long: usize,
    /// How far from the nominal start a signal is looked for, in quarter symbols.
    search: i32,
    /// How close two candidates may be, in tones.
    apart: f64,
    /// Relates the baseline's scale to the symbols' (dB).
    offset: f64,
}

fn shape(speed: Speed) -> Shape {
    match speed {
        Speed::Slow => Shape { down: 32, long: 94, search: 32, apart: 0.64, offset: 42.0 },
        Speed::Normal => Shape { down: 32, long: 100, search: 62, apart: 0.64, offset: 40.0 },
        Speed::Fast => Shape { down: 20, long: 100, search: 144, apart: 0.8, offset: 39.0 },
        Speed::Turbo => Shape { down: 12, long: 120, search: 172, apart: 0.6, offset: 38.0 },
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    hz: f64,
    /// Seconds after the nominal start.
    dt: f64,
    sync: f32,
}

pub struct Decoder {
    speed: Speed,
    shape: Shape,
    /// Samples in a period.
    period: usize,
    window: Vec<f32>,
    spectrum: Arc<dyn RealToComplex<f32>>,
    baseband: Arc<dyn RealToComplex<f32>>,
    down: Arc<dyn Fft<f32>>,
    symbol: Arc<dyn Fft<f32>>,
    track: Arc<dyn Fft<f32>>,
    untrack: Arc<dyn Fft<f32>>,
    /// The tracking filter's response.
    filter: Vec<Complex32>,
    /// The synchronization tones, conjugated, in the baseband.
    pattern: Vec<Complex32>,
}

impl Decoder {
    pub fn new(speed: Speed) -> Self {
        let shape = shape(speed);
        let nsps = speed.symbol();
        let period = speed.period() * RATE;
        let mut real = RealFftPlanner::<f32>::new();
        let mut complex = FftPlanner::<f32>::new();

        let n = 2 * nsps;
        let nuttall: Vec<f64> = (0..n)
            .map(|i| {
                let x = TAU * i as f64 / n as f64;
                0.363_581_9 - 0.489_177_5 * x.cos() + 0.136_599_5 * (2.0 * x).cos() - 0.010_641_1 * (3.0 * x).cos()
            })
            .collect();
        let sum: f64 = nuttall.iter().sum();
        let window = nuttall.iter().map(|w| (w / sum * n as f64 / 300.0) as f32).collect();

        // A cosine-squared low-pass, centred on zero delay.
        let track = complex.plan_fft_forward(period);
        let taps: Vec<f64> = (0..=TRACK).map(|i| (PI * (i as f64 - TRACK as f64 / 2.0) / TRACK as f64).cos().powi(2)).collect();
        let sum: f64 = taps.iter().sum();
        let mut filter = vec![ZERO; period];
        for (i, tap) in taps.iter().enumerate() {
            filter[(i + period - TRACK / 2) % period].re = (tap / sum / period as f64) as f32;
        }
        track.process(&mut filter);

        let pattern = speed
            .costas()
            .iter()
            .flatten()
            .flat_map(|&tone| {
                (0..shape.down).map(move |i| Complex32::from_polar(1.0, (-TAU * f64::from(tone) * i as f64 / shape.down as f64) as f32))
            })
            .collect();

        Self {
            speed,
            period,
            window,
            spectrum: real.plan_fft_forward(n),
            baseband: real.plan_fft_forward(nsps * shape.long),
            down: complex.plan_fft_inverse(shape.long * shape.down),
            symbol: complex.plan_fft_forward(shape.down),
            untrack: complex.plan_fft_inverse(period),
            track,
            filter,
            pattern,
            shape,
        }
    }

    pub fn speed(&self) -> Speed {
        self.speed
    }

    /// Every frame between `low` and `high` Hz in audio (at `RATE`) that starts on a period
    /// boundary. Audio past the end of the period is ignored; a shorter piece is a period whose
    /// end hasn't arrived.
    pub fn decode(&self, audio: &[f32], low: f64, high: f64) -> Vec<Decode> {
        let mut found: Vec<Decode> = Vec::new();
        let mut dd = vec![0f32; self.period];
        for (d, a) in dd.iter_mut().zip(audio) {
            // As 16-bit samples: well clear of the smallest numbers a float holds.
            *d = if a.is_finite() { a * 32_768.0 } else { 0.0 };
        }
        if dd.iter().all(|x| *x == 0.0) {
            return found;
        }
        for pass in 0..3 {
            let Some((candidates, noise)) = self.search(&dd, low, high) else { break };
            let long = self.transform(&dd);
            let mut improved = false;
            for candidate in candidates {
                let Some((decode, start)) = self.copy(&long, &noise, candidate) else { continue };
                if pass < 2 {
                    self.subtract(&mut dd, &decode, start);
                }
                match found.iter_mut().find(|d| d.frame == decode.frame) {
                    Some(old) if old.snr >= decode.snr => {}
                    Some(old) => {
                        *old = decode;
                        improved = true;
                    }
                    None => {
                        found.push(decode);
                        improved = true;
                    }
                }
            }
            if !improved {
                break;
            }
        }
        found
    }

    /// Hz per bin of the search spectrogram: half a tone.
    fn bin(&self) -> f64 {
        self.speed.spacing() / 2.0
    }

    /// Candidate signals, strongest first, and the noise level (dB) in each bin.
    fn search(&self, dd: &[f32], low: f64, high: f64) -> Option<(Vec<Candidate>, Vec<f64>)> {
        let nsps = self.speed.symbol();
        let step = nsps / 4;
        let rows = self.period / step - 7;
        let bins = nsps;
        let mut power = vec![0f32; rows * bins];
        let mut average = vec![0f64; bins];
        let mut input = self.spectrum.make_input_vec();
        let mut output = self.spectrum.make_output_vec();
        let mut scratch = self.spectrum.make_scratch_vec();
        for (j, row) in power.chunks_exact_mut(bins).enumerate() {
            for ((x, d), w) in input.iter_mut().zip(&dd[j * step..]).zip(&self.window) {
                *x = d * w;
            }
            self.spectrum.process_with_scratch(&mut input, &mut output, &mut scratch).ok()?;
            for ((p, a), z) in row.iter_mut().zip(&mut average).zip(&output) {
                *p = z.norm_sqr();
                *a += f64::from(*p);
            }
        }
        let first = (low.max(100.0) / self.bin()).round() as usize;
        let last = ((high.min(4900.0) / self.bin()).round() as usize).min(bins - 15);
        if first >= last {
            return None;
        }
        let noise = self.noise(&average);

        // Synchronization: the power on the expected tones against that on the other six.
        let nominal = (self.speed.start() / (step as f64 / RATE as f64)) as i32;
        let costas = self.speed.costas();
        let band = last - first + 1;
        let lags = (2 * self.shape.search + 1) as usize;
        let mut syncs = vec![0f32; lags * band];
        // The power in the seven tones above each bin, at each step.
        let mut seven = vec![0f32; rows * band];
        for (row, sums) in power.chunks_exact(bins).zip(seven.chunks_exact_mut(band)) {
            for (k, sum) in sums.iter_mut().enumerate() {
                *sum = (0..7).map(|t| row[first + k + 2 * t]).sum();
            }
        }
        let mut on = vec![[0f32; 3]; band];
        let mut all = vec![[0f32; 3]; band];
        for (lag, syncs) in (-self.shape.search..).zip(syncs.chunks_exact_mut(band)) {
            on.fill([0.0; 3]);
            all.fill([0.0; 3]);
            for (block, tones) in costas.iter().enumerate() {
                for (n, &tone) in tones.iter().enumerate() {
                    let at = lag + nominal + 4 * (n as i32 + 36 * block as i32);
                    if at < 0 || at >= rows as i32 {
                        continue;
                    }
                    let at = at as usize;
                    let hot = &power[at * bins + first + 2 * tone as usize..][..band];
                    let sums = &seven[at * band..][..band];
                    for k in 0..band {
                        on[k][block] += hot[k];
                        all[k][block] += sums[k];
                    }
                }
            }
            for ((on, all), sync) in on.iter().zip(&all).zip(syncs) {
                let ratio = |on: f32, all: f32| on / ((all - on) / 6.0);
                // The whole frame, or without its last or first block: one may have faded.
                *sync = ratio(on[0] + on[1] + on[2], all[0] + all[1] + all[2])
                    .max(ratio(on[0] + on[1], all[0] + all[1]))
                    .max(ratio(on[1] + on[2], all[1] + all[2]));
            }
        }
        // The best time at each frequency, and the best that isn't next to it: the first may be
        // chance, or another station.
        let best = |k: usize, but: Option<i32>| {
            (-self.shape.search..)
                .zip(syncs[k..].iter().step_by(band))
                .filter(|(lag, sync)| sync.is_finite() && but.is_none_or(|b| (lag - b).abs() > 4))
                .fold((f32::NEG_INFINITY, 0), |best, (lag, &sync)| if sync > best.0 { (sync, lag) } else { best })
        };
        let first_choice: Vec<(f32, i32)> = (0..band).map(|k| best(k, None)).collect();
        let second_choice: Vec<(f32, i32)> = first_choice.iter().enumerate().map(|(k, b)| best(k, Some(b.1))).collect();
        let mut ranked: Vec<f32> = first_choice.iter().map(|b| b.0).filter(|s| s.is_finite()).collect();
        if ranked.is_empty() {
            return None;
        }
        let middle = ranked.len() * 4 / 10;
        let reference = *ranked.select_nth_unstable_by(middle, f32::total_cmp).1;
        if reference.is_nan() || reference <= 0.0 {
            return None;
        }
        let apart = self.shape.apart * self.speed.spacing();
        let mut kept: Vec<Candidate> = Vec::new();
        for choice in [&first_choice, &second_choice] {
            let mut all: Vec<Candidate> = choice
                .iter()
                .enumerate()
                .map(|(k, &(sync, lag))| Candidate {
                    hz: (first + k) as f64 * self.bin(),
                    dt: (f64::from(lag) + 0.5) * step as f64 / RATE as f64,
                    sync: sync / reference,
                })
                .filter(|c| c.sync.is_finite() && c.sync >= MIN_SYNC)
                .collect();
            all.sort_by(|a, b| b.sync.total_cmp(&a.sync));
            let from = kept.len();
            for c in all {
                if kept.len() - from == MAX_CANDIDATES {
                    break;
                }
                if kept[from..].iter().all(|k| (k.hz - c.hz).abs() > apart) {
                    kept.push(c);
                }
            }
        }
        (!kept.is_empty()).then_some((kept, noise))
    }

    /// The noise level in each bin (dB): a smooth curve through the quiet parts of the spectrum
    /// where receivers pass audio, level beyond it.
    fn noise(&self, average: &[f64]) -> Vec<f64> {
        const POINTS: usize = 6;
        let from = (NOISE_RANGE.0 / self.bin()).round() as usize;
        let to = (NOISE_RANGE.1 / self.bin()).round() as usize;
        let size = to - from + 1;
        let arm = size / (2 * POINTS);
        let nodes: [(f64, f64); POINTS] = std::array::from_fn(|i| {
            // Chebyshev nodes, so the polynomial through them doesn't ring.
            let x = 0.5 * (1.0 - (PI / (2 * POINTS) as f64 * (2 * i + 1) as f64).cos()) * size as f64;
            let centre = from + x.round() as usize;
            let mut span: Vec<f64> =
                average[(centre.saturating_sub(arm)).max(from)..(centre + arm).min(to + 1)].iter().map(|p| 10.0 * p.max(1e-30).log10()).collect();
            let n = span.len() / 10;
            (x, *span.select_nth_unstable_by(n, f64::total_cmp).1)
        });
        (0..average.len())
            .map(|i| {
                let x = (i.clamp(from, to) - from) as f64;
                let curve: f64 = nodes
                    .iter()
                    .enumerate()
                    .map(|(j, &(xj, yj))| nodes.iter().enumerate().filter(|(m, _)| *m != j).fold(yj, |v, (_, &(xm, _))| v * (x - xm) / (xj - xm)))
                    .sum();
                curve + 0.65
            })
            .collect()
    }

    /// The spectrum of the whole period.
    fn transform(&self, dd: &[f32]) -> Vec<Complex32> {
        let mut input = self.baseband.make_input_vec();
        let n = input.len().min(dd.len());
        input[..n].copy_from_slice(&dd[..n]);
        let mut output = self.baseband.make_output_vec();
        let _ = self.baseband.process(&mut input, &mut output);
        output
    }

    /// The signal around `hz` as a baseband of `down` samples per symbol, its lowest tone at 0.
    fn narrow(&self, long: &[Complex32], hz: f64) -> Vec<Complex32> {
        let n = self.shape.long * self.shape.down;
        let size = self.speed.symbol() * self.shape.long;
        let df = RATE as f64 / size as f64;
        let bin = |f: f64| (f / df).round() as i64;
        let centre = bin(hz);
        let from = bin(hz - 1.5 * self.speed.spacing()).max(0);
        let to = bin(hz + 8.5 * self.speed.spacing()).min(size as i64 / 2);
        let count = (to - from + 1) as usize;
        let taper = self.shape.long;
        let mut out = vec![ZERO; n];
        for (i, z) in long[from as usize..=to as usize].iter().enumerate() {
            let edge = i.min(count - 1 - i);
            let gain = if edge < taper { 0.5 - 0.5 * (PI * edge as f64 / taper as f64).cos() } else { 1.0 };
            out[(from + i as i64 - centre).rem_euclid(n as i64) as usize] = z * gain as f32;
        }
        self.down.process(&mut out);
        let scale = 1.0 / (size as f32 * n as f32).sqrt();
        for z in &mut out {
            *z *= scale;
        }
        out
    }

    /// The total power of the synchronization tones in `pattern` with the frame starting at `start`.
    fn sync(&self, signal: &[Complex32], start: i64, pattern: &[Complex32]) -> f32 {
        let down = self.shape.down;
        let mut total = 0.0;
        for (i, tone) in pattern.chunks_exact(down).enumerate() {
            let at = start + ((i / 7 * 36 + i % 7) * down) as i64;
            if at < 0 || at as usize + down > signal.len() {
                continue;
            }
            let (mut re, mut im) = ([0f32; 4], [0f32; 4]);
            for (z, t) in signal[at as usize..][..down].as_chunks::<4>().0.iter().zip(tone.as_chunks::<4>().0) {
                for k in 0..4 {
                    re[k] += z[k].re * t[k].re - z[k].im * t[k].im;
                    im[k] += z[k].re * t[k].im + z[k].im * t[k].re;
                }
            }
            total += re.iter().sum::<f32>().powi(2) + im.iter().sum::<f32>().powi(2);
        }
        total
    }

    /// Copies one candidate. Also returns when the frame starts, in seconds.
    fn copy(&self, long: &[Complex32], noise: &[f64], candidate: Candidate) -> Option<(Decode, f64)> {
        let down = self.shape.down as i64;
        let rate = self.speed.spacing() * down as f64;
        let mut signal = self.narrow(long, candidate.hz);
        let near = ((candidate.dt + self.speed.start()) * rate).round() as i64;
        // Time and frequency together: apart, the first settles wrongly when the signal lies
        // between two of the search's bins.
        let fine = 0.08 * self.speed.spacing();
        let reach = 3 * down / 8;
        let mut best = (0.0f32, near, 0.0f64);
        for i in -6..=6 {
            let offset = f64::from(i) * fine;
            let tones = self.pattern_at(offset);
            for at in near - reach..=near + reach {
                let sync = self.sync(&signal, at, &tones);
                if sync > best.0 {
                    best = (sync, at, offset);
                }
            }
        }
        let (_, start, offset) = best;
        let turn = |signal: &mut [Complex32], hz: f64| {
            for (i, z) in signal.iter_mut().enumerate() {
                *z *= Complex32::from_polar(1.0, (-TAU * hz * i as f64 / rate) as f32);
            }
        };
        turn(&mut signal, offset);
        let hz = candidate.hz + offset;
        let (decode, hits) = self.symbols(&signal, noise, candidate, hz, start, ERRORS);
        if decode.is_some() || hits < CLEAR {
            return decode;
        }
        // Fading, drift and interference put the data's best alignment slightly off the
        // synchronization's: a signal that is clearly there gets tries all around it.
        let (near, far) = ((down / 16).max(1), (3 * down / 32).max(2));
        [0.0, fine, -fine, 2.0 * fine, -2.0 * fine].into_iter().find_map(|hop| {
            let mut moved = signal.clone();
            turn(&mut moved, hop);
            // The more tries, the less a doubtful copy is to be believed.
            let most = if hop == 0.0 { ERRORS } else { ERRORS_ASIDE };
            [0, near, -near, far, -far]
                .into_iter()
                .filter(|&shift| (hop, shift) != (0.0, 0))
                .find_map(|shift| self.symbols(&moved, noise, candidate, hz + hop, start + shift, most).0)
        })
    }

    /// The synchronization tones, `offset` Hz up.
    fn pattern_at(&self, offset: f64) -> Vec<Complex32> {
        let down = self.shape.down;
        let step = -TAU * offset / (self.speed.spacing() * down as f64);
        let turns: Vec<Complex32> = (0..down).map(|i| Complex32::from_polar(1.0, (step * i as f64) as f32)).collect();
        self.pattern.iter().zip(turns.iter().cycle()).map(|(p, t)| p * t).collect()
    }

    /// Reads the frame starting at `start` in an aligned baseband, and how many of the 21
    /// synchronization symbols came through.
    fn symbols(&self, signal: &[Complex32], noise: &[f64], candidate: Candidate, hz: f64, start: i64, most: usize) -> (Option<(Decode, f64)>, usize) {
        let down = self.shape.down as i64;
        let rate = self.speed.spacing() * down as f64;

        // Each symbol's strength on each of the eight tones.
        let mut strength = [[0f32; 8]; SYMBOLS];
        let mut buffer = vec![ZERO; down as usize];
        let mut scratch = vec![ZERO; self.symbol.get_inplace_scratch_len()];
        for (k, strength) in strength.iter_mut().enumerate() {
            let at = start + k as i64 * down;
            if at < 0 || (at + down) as usize > signal.len() {
                continue;
            }
            buffer.copy_from_slice(&signal[at as usize..(at + down) as usize]);
            self.symbol.process_with_scratch(&mut buffer, &mut scratch);
            for (s, z) in strength.iter_mut().zip(&buffer) {
                *s = z.norm() / 1000.0;
            }
        }
        let costas = self.speed.costas();
        let hits = costas
            .iter()
            .enumerate()
            .flat_map(|(block, tones)| tones.iter().enumerate().map(move |(n, &tone)| (36 * block + n, tone)))
            .filter(|&(k, tone)| {
                let s = &strength[k];
                s[tone as usize] > 0.0 && s.iter().all(|x| *x <= s[tone as usize])
            })
            .count();
        if hits <= 6 {
            return (None, hits);
        }

        let mut linear = [0f32; BITS];
        let mut log = [0f32; BITS];
        for (j, s) in strength[7..36].iter().chain(&strength[43..72]).enumerate() {
            let l = s.map(|x| (x + 1e-32).ln());
            for bit in 0..3 {
                let one = |tone: usize| tone >> (2 - bit) & 1 == 1;
                let metric = |s: &[f32; 8]| {
                    let max = |want: bool| (0..8).filter(|&t| one(t) == want).map(|t| s[t]).fold(f32::NEG_INFINITY, f32::max);
                    max(true) - max(false)
                };
                linear[3 * j + bit] = metric(s);
                log[3 * j + bit] = metric(&l);
            }
        }
        normalize(&mut linear);
        normalize(&mut log);
        let sync = self.sync(signal, start, &self.pattern);
        let corrected = (0..4).find_map(|pass| {
            match pass {
                // Without the first symbols, then the next: either may have been trampled.
                2 => linear[..24].fill(0.0),
                3 => linear[24..48].fill(0.0),
                _ => {}
            }
            code::decode(if pass == 1 { &log } else { &linear }, |errors| {
                errors < most && !(sync < 2.0 && errors > 35) && !(pass > 1 && errors > 39) && !(pass == 3 && errors > 30)
            })
        });
        let Some(corrected) = corrected else { return (None, hits) };
        let frame = Frame { bits: corrected.frame, kind: corrected.kind };
        let signal: f32 = tones(&frame, self.speed).iter().zip(&strength).map(|(&t, s)| s[t as usize].powi(2)).sum();
        let bin = ((candidate.hz / self.bin()).round() as usize).min(noise.len() - 1);
        let floor = 10f64.powf(0.1 * (noise[bin] - self.shape.offset));
        let snr = 10.0 * (f64::from(signal) / floor - 1.0).max(1.259e-10).log10() - 32.0;
        let seconds = start as f64 / rate;
        let decode = Decode {
            frame,
            hz: hz as f32,
            snr: snr.clamp(-60.0, 99.0).round() as i32,
            dt: (seconds - self.speed.start()) as f32,
            quality: 1.0 - corrected.errors as f32 / 60.0,
        };
        (Some((decode, seconds)), hits)
    }

    /// Takes a decoded signal out of the audio, following its amplitude and phase.
    fn subtract(&self, dd: &mut [f32], decode: &Decode, start: f64) {
        let nsps = self.speed.symbol();
        let from = (start * RATE as f64) as i64;
        let mut reference = Vec::with_capacity(SYMBOLS * nsps);
        let mut phase = 0f64;
        for tone in tones(&decode.frame, self.speed) {
            let step = TAU * (f64::from(decode.hz) + f64::from(tone) * self.speed.spacing()) / RATE as f64;
            for _ in 0..nsps {
                reference.push(Complex32::from_polar(1.0, phase as f32));
                phase = (phase + step) % TAU;
            }
        }
        let skip = (-from).max(0) as usize;
        let at = from.max(0) as usize;
        let mut mixed = vec![ZERO; self.period];
        for ((m, d), r) in mixed.iter_mut().zip(&dd[at..]).zip(&reference[skip..]) {
            *m = r.conj() * *d;
        }
        let mut scratch = vec![ZERO; self.track.get_inplace_scratch_len().max(self.untrack.get_inplace_scratch_len())];
        self.track.process_with_scratch(&mut mixed, &mut scratch);
        for (m, f) in mixed.iter_mut().zip(&self.filter) {
            *m *= f;
        }
        self.untrack.process_with_scratch(&mut mixed, &mut scratch);
        for ((d, m), r) in dd[at..].iter_mut().zip(&mixed).zip(&reference[skip..]) {
            *d -= 2.0 * (m * r).re;
        }
    }
}

fn normalize(llr: &mut [f32; BITS]) {
    let n = BITS as f32;
    let mean = llr.iter().sum::<f32>() / n;
    let square = llr.iter().map(|x| x * x).sum::<f32>() / n;
    let variance = square - mean * mean;
    let sigma = if variance > 0.0 { variance } else { square }.sqrt();
    if sigma > 0.0 {
        for x in llr {
            *x *= 2.83 / sigma;
        }
    }
}

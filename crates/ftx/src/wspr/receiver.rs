use super::{channel, Spot, SYMBOLS, SYMBOL_RATE};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::f32::consts::TAU;

const DECIMATION: usize = 32;
const RATE: f32 = 375.0;
const CENTER: f64 = 1500.0;
const SYMBOL_SAMPLES: usize = 256;
const HOP: usize = 32;
const FFT_SIZE: usize = 512;
const BIN_HZ: f32 = RATE / FFT_SIZE as f32;
const FRAME_SAMPLES: usize = SYMBOLS * SYMBOL_SAMPLES;
const TIME_PAD: usize = 576;
const TOTAL_SAMPLES: usize = 120 * 12_000;
const MIN_SYNC: f32 = 4.3;
const MAX_CANDIDATES: usize = 48;

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    fn at(phase: f32) -> Self {
        let (im, re) = phase.sin_cos();
        Self { re, im }
    }

    fn scaled(self, scale: f32) -> Self {
        Self {
            re: self.re * scale,
            im: self.im * scale,
        }
    }

    fn sum(self, rhs: Self) -> Self {
        Self {
            re: self.re + rhs.re,
            im: self.im + rhs.im,
        }
    }

    fn product(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }

    fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

/// Translate 1500 Hz to DC and low-pass filter before reducing to 375 Hz.
/// The oscillator repeats every eight samples, so it is folded into the FIR.
fn baseband(samples: &[f32]) -> Vec<Complex> {
    const HALF: isize = 192;
    let taps: Vec<_> = (-HALF..=HALF)
        .map(|tap| {
            let t = tap as f32;
            let x = TAU * (135.0 / 12_000.0) * t;
            let sinc = if tap == 0 {
                270.0 / 12_000.0
            } else {
                x.sin() / (TAU * 0.5 * t)
            };
            let window = 0.5 + 0.5 * (TAU * 0.5 * t / HALF as f32).cos();
            Complex::at(-TAU * (tap.rem_euclid(8) as f32 / 8.0)).scaled(sinc * window)
        })
        .collect();

    let mut padded = vec![0.0; samples.len() + 2 * HALF as usize];
    for (dest, &src) in padded[HALF as usize..].iter_mut().zip(samples) {
        *dest = if src.is_finite() {
            src.clamp(-16.0, 16.0)
        } else {
            0.0
        };
    }
    let mut output = vec![Complex::default(); TIME_PAD];
    output.reserve(samples.len() / DECIMATION);
    for frame in padded
        .windows(taps.len())
        .take(samples.len())
        .step_by(DECIMATION)
    {
        let sample = frame
            .iter()
            .zip(&taps)
            .fold(Complex::default(), |sum, (&x, &tap)| sum.sum(tap.scaled(x)));
        output.push(sample);
    }
    output
}

/// One-symbol rectangular FFT windows, oversampled in both time and frequency.
fn spectrogram(samples: &[Complex]) -> Vec<[f32; FFT_SIZE]> {
    let twiddles: Vec<_> = (0..FFT_SIZE / 2)
        .map(|i| Complex::at(-TAU * i as f32 / FFT_SIZE as f32))
        .collect();
    let order: Vec<_> = (0..FFT_SIZE)
        .map(|i| i.reverse_bits() >> (usize::BITS - FFT_SIZE.ilog2()))
        .collect();
    let mut spectra = Vec::with_capacity(samples.len() / HOP);
    for window in samples.windows(SYMBOL_SAMPLES).step_by(HOP) {
        let mut fft = [Complex::default(); FFT_SIZE];
        for (&index, &value) in order.iter().zip(window) {
            fft[index] = value;
        }
        let mut width = 2;
        while width <= FFT_SIZE {
            let half = width / 2;
            let stride = FFT_SIZE / width;
            for block in fft.chunks_exact_mut(width) {
                let (lower, upper) = block.split_at_mut(half);
                for (i, (a, b)) in lower.iter_mut().zip(upper).enumerate() {
                    let product = b.product(twiddles[i * stride]);
                    *b = a.sum(product.scaled(-1.0));
                    *a = a.sum(product);
                }
            }
            width *= 2;
        }
        let mut power = [0.0; FFT_SIZE];
        for (dest, bin) in power.iter_mut().zip(fft.iter().cycle().skip(FFT_SIZE / 2)) {
            *dest = bin.power();
        }
        spectra.push(power);
    }
    spectra
}

#[derive(Clone, Copy)]
struct Candidate {
    start: usize,
    center: f32,
    drift: f32,
    score: f32,
}

#[derive(Default)]
struct Correlation {
    sum: f32,
    squares: f32,
}

impl Correlation {
    fn add(&mut self, difference: f32, sync: f32) {
        self.sum += difference * sync;
        self.squares += difference * difference;
    }

    fn score(&self) -> f32 {
        self.sum / self.squares.sqrt().max(1.0e-20)
    }
}

fn sync_weights() -> [f32; SYMBOLS] {
    let mean = channel::SYNC.iter().map(|&s| f32::from(s)).sum::<f32>() / SYMBOLS as f32;
    let scale = (mean * (1.0 - mean)).sqrt();
    channel::SYNC.map(|s| (mean - f32::from(s)) / scale)
}

fn candidates(spectra: &[[f32; FFT_SIZE]], sync: &[f32; SYMBOLS]) -> Vec<Candidate> {
    const SYMBOL_HOPS: usize = SYMBOL_SAMPLES / HOP;
    let mut selected = Vec::new();
    let first_bin = FFT_SIZE / 2 - (100.0 / BIN_HZ) as usize - 3;
    let last_bin = FFT_SIZE / 2 + (100.0 / BIN_HZ) as usize - 3;
    // The first-tone FFT bin is integral. The corresponding center has
    // another three FFT bins (one and a half symbols of tone spacing).
    for bin in first_bin..=last_bin {
        let mut strongest = Candidate {
            start: 0,
            center: 0.0,
            drift: 0.0,
            score: 0.0,
        };
        for drift_bins in -8..=8 {
            let track: [usize; SYMBOLS] = std::array::from_fn(|symbol| {
                let fraction = (symbol as f32 / (SYMBOLS - 1) as f32) - 0.5;
                (bin as isize + (fraction * drift_bins as f32).round() as isize) as usize
            });
            // UTC starts from -1.5 to about +5 s are examined.
            for start_hop in (0..=76).step_by(2) {
                let mut metric = Correlation::default();
                for (symbol, &base) in track.iter().enumerate() {
                    let row = &spectra[start_hop + symbol * SYMBOL_HOPS];
                    metric.add(
                        row[base] - row[base + 2] + row[base + 4] - row[base + 6],
                        sync[symbol],
                    );
                }
                let score = metric.score();
                if score > strongest.score {
                    strongest = Candidate {
                        start: start_hop * HOP,
                        center: (bin as f32 + 3.0 - (FFT_SIZE / 2) as f32) * BIN_HZ,
                        drift: drift_bins as f32 * BIN_HZ,
                        score,
                    };
                }
            }
        }
        if strongest.score > MIN_SYNC - 0.7 {
            selected.push(strongest);
        }
    }
    selected.sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
    selected
}

fn correlate_tone(samples: &[Complex], advance: Complex) -> Complex {
    let mut oscillator = Complex { re: 1.0, im: 0.0 };
    let mut sum = Complex::default();
    for &sample in samples {
        sum = sum.sum(sample.product(oscillator));
        oscillator = oscillator.product(advance);
    }
    sum
}

type Energies = [[f32; 4]; SYMBOLS];

fn energies(samples: &[Complex], candidate: Candidate) -> Energies {
    std::array::from_fn(|symbol| {
        let offset = symbol as f32 / (SYMBOLS - 1) as f32 - 0.5;
        let center = candidate.center + offset * candidate.drift;
        let start = candidate.start + symbol * SYMBOL_SAMPLES;
        std::array::from_fn(|tone| {
            let hz = center + (tone as f32 - 1.5) * SYMBOL_RATE as f32;
            correlate_tone(
                &samples[start..start + SYMBOL_SAMPLES],
                Complex::at(-TAU * hz / RATE),
            )
            .power()
        })
    })
}

fn correlation(powers: &Energies, sync: &[f32; SYMBOLS]) -> f32 {
    let mut metric = Correlation::default();
    for (row, &weight) in powers.iter().zip(sync) {
        metric.add(row[0] - row[1] + row[2] - row[3], weight);
    }
    metric.score()
}

fn refine(
    samples: &[Complex],
    coarse: Candidate,
    measure: impl Fn(&Energies) -> f32,
) -> (Candidate, Energies) {
    let mut best = coarse;
    let mut powers = energies(samples, best);
    best.score = measure(&powers);
    // Coordinate search avoids the expense of coherently demodulating every
    // combination of fractional frequency, frame timing, and linear drift.
    for (time_step, freq_step, drift_step) in [(24, 0.26, 0.55), (12, 0.13, 0.28), (6, 0.065, 0.14)]
    {
        for (dt, df, dd) in [
            (time_step, 0.0, 0.0),
            (-time_step, 0.0, 0.0),
            (0, freq_step, 0.0),
            (0, -freq_step, 0.0),
            (0, 0.0, drift_step),
            (0, 0.0, -drift_step),
        ] {
            let mut trial = Candidate {
                start: best.start.saturating_add_signed(dt),
                center: best.center + df,
                drift: best.drift + dd,
                score: 0.0,
            };
            let received = energies(samples, trial);
            trial.score = measure(&received);
            if trial.score > best.score {
                best = trial;
                powers = received;
            }
        }
    }
    (best, powers)
}

/// log I0(x), where I0 is the modified Bessel function in the likelihood
/// of noncoherent matched-filter tone energy in complex Gaussian noise.
fn log_i0(x: f32) -> f32 {
    if x < 3.75 {
        let y = (x / 3.75).powi(2);
        (1.0 + y
            * (3.515_623
                + y * (3.089_943
                    + y * (1.206_749 + y * (0.265_973 + y * (0.036_076_8 + y * 0.004_581_3))))))
            .ln()
    } else {
        let y = x.recip();
        let asymptotic = y * (0.125 + y * (0.070_312_5 + y * 0.073_242_19));
        x - (TAU * x).ln() * 0.5 + asymptotic.ln_1p()
    }
}

#[derive(Clone, Copy)]
struct Path {
    score: f32,
    state: u32,
    payload: u64,
    depth: usize,
}

impl PartialEq for Path {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Path {}

impl PartialOrd for Path {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Path {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then(self.depth.cmp(&other.depth))
    }
}

/// A bounded best-first search of the convolutional code tree. The branch
/// metric is the log likelihood relative to an equiprobable bit, with a
/// per-step bias that prevents lucky short paths from dominating the queue.
fn decode_payload(soft: &[f32; SYMBOLS]) -> Option<u64> {
    const MAX_PATHS: usize = 18_000;
    const BIAS: f32 = 0.44;
    let mut likelihood = [[0.0; 4]; SYMBOLS / 2];
    let inverse_interleave: Vec<_> = channel::interleave().collect();
    for (pair, branch) in inverse_interleave
        .as_chunks::<2>()
        .0
        .iter()
        .zip(&mut likelihood)
    {
        let a = soft[pair[0]];
        let b = soft[pair[1]];
        let normalizer =
            |llr: f32| std::f32::consts::LN_2 - (-llr.abs()).exp().ln_1p() - llr.max(0.0);
        let common = normalizer(a) + normalizer(b) - BIAS;
        *branch = [common, common + b, common + a, common + a + b];
    }
    let mut paths = BinaryHeap::with_capacity(256);
    paths.push(Path {
        score: 0.0,
        state: 0,
        payload: 0,
        depth: 0,
    });
    for _ in 0..MAX_PATHS {
        let path = paths.pop()?;
        if path.depth == likelihood.len() {
            return Some(path.payload);
        }
        let data = path.depth < 50;
        for bit in 0..=u32::from(data) {
            let state = path.state << 1 | bit;
            paths.push(Path {
                score: path.score + likelihood[path.depth][channel::pair(state)],
                state,
                payload: if data {
                    path.payload << 1 | u64::from(bit)
                } else {
                    path.payload
                },
                depth: path.depth + 1,
            });
        }
    }
    None
}

fn demodulate(powers: &Energies) -> Option<u64> {
    let mut expected = 0.0;
    let mut alternate = 0.0;
    for (row, &s) in powers.iter().zip(&channel::SYNC) {
        let s = usize::from(s);
        expected += row[s] + row[s + 2];
        alternate += row[1 - s] + row[3 - s];
    }
    let noise = (alternate / (2 * SYMBOLS) as f32).max(1.0e-20);
    let signal = (expected - alternate) / SYMBOLS as f32;
    let ratio = signal / noise;
    if ratio < 0.35 {
        return None;
    }
    let soft = std::array::from_fn(|i| {
        let s = usize::from(channel::SYNC[i]);
        let ll = |tone: usize| log_i0(2.0 * (ratio * powers[i][tone] / noise).sqrt());
        (ll(s + 2) - ll(s)).clamp(-24.0, 24.0)
    });
    let payload = decode_payload(&soft)?;
    let symbols = channel::symbols(payload);
    let agreement = symbols
        .iter()
        .zip(soft)
        .filter(|&(tone, llr)| (*tone >= 2) == (llr >= 0.0))
        .count();
    if agreement < 114 {
        return None;
    }
    Some(payload)
}

/// Remove the matched component of each known tone before a second search.
/// Estimating its complex amplitude independently per symbol tolerates QSB,
/// frequency jitter, and the changing phase of imperfectly aligned signals.
fn subtract_beacon(samples: &mut [Complex], track: Candidate, payload: u64) {
    for (symbol, tone) in channel::symbols(payload).into_iter().enumerate() {
        let offset = symbol as f32 / (SYMBOLS - 1) as f32 - 0.5;
        let hz = track.center + offset * track.drift + (f32::from(tone) - 1.5) * SYMBOL_RATE as f32;
        let phase = TAU * hz / RATE;
        let start = track.start + symbol * SYMBOL_SAMPLES;
        let window = &mut samples[start..start + SYMBOL_SAMPLES];
        let fitted =
            correlate_tone(window, Complex::at(-phase)).scaled(-1.0 / SYMBOL_SAMPLES as f32);
        let advance = Complex::at(phase);
        let mut tone = fitted;
        for sample in window {
            *sample = sample.sum(tone);
            tone = tone.product(advance);
        }
    }
}

pub(super) fn decode(samples: &[f32]) -> Vec<Spot> {
    if samples.len() != TOTAL_SAMPLES || !samples.iter().any(|&x| x.is_finite() && x != 0.0) {
        return Vec::new();
    }
    let mut samples = baseband(samples);
    debug_assert!(samples.len() >= FRAME_SAMPLES + 80 * HOP);
    let sync = sync_weights();
    let mut spots = Vec::new();
    let first = search(&samples, &sync, &mut spots);
    if !first.is_empty() {
        for (track, payload) in first {
            subtract_beacon(&mut samples, track, payload);
        }
        search(&samples, &sync, &mut spots);
    }
    spots.sort_unstable_by(|a, b| a.hz.total_cmp(&b.hz));
    spots
}

/// Off-channel median power is less sensitive to energy leaked by strong or
/// fading beacons than the unused tones at the candidate's frequency.
fn noise_floor(spectra: &[[f32; FFT_SIZE]], track: Candidate) -> f32 {
    let center = (FFT_SIZE as f32 * 0.5 + track.center / BIN_HZ).round() as usize;
    let first_row = track.start.div_ceil(HOP);
    let mut bins = Vec::with_capacity(SYMBOLS * 32);
    for symbol in 0..SYMBOLS {
        let row = &spectra[first_row + symbol * (SYMBOL_SAMPLES / HOP)];
        bins.extend_from_slice(&row[center - 26..center - 10]);
        bins.extend_from_slice(&row[center + 11..center + 27]);
    }
    let middle = bins.len() / 2;
    let (_, median, _) = bins.select_nth_unstable_by(middle, f32::total_cmp);
    *median / std::f32::consts::LN_2
}

fn search(
    samples: &[Complex],
    sync: &[f32; SYMBOLS],
    spots: &mut Vec<Spot>,
) -> Vec<(Candidate, u64)> {
    let spectra = spectrogram(samples);
    let mut tracks = Vec::new();
    for coarse in candidates(&spectra, sync).into_iter().take(MAX_CANDIDATES) {
        if spots
            .iter()
            .any(|spot| (spot.hz - CENTER - f64::from(coarse.center)).abs() < 0.65)
        {
            continue;
        }
        let (best, powers) = refine(samples, coarse, |energies| correlation(energies, sync));
        if best.score < MIN_SYNC {
            continue;
        }
        let Some(payload) = demodulate(&powers) else {
            continue;
        };
        let Some((call, grid, dbm)) = channel::unpack(payload) else {
            continue;
        };
        let tones = channel::symbols(payload);
        let matched_power = |powers: &Energies| {
            powers
                .iter()
                .zip(tones)
                .map(|(row, tone)| row[usize::from(tone)])
                .sum::<f32>()
        };
        let (best, powers) = refine(samples, best, matched_power);
        let expected = matched_power(&powers) / SYMBOLS as f32;
        let noise = noise_floor(&spectra, best).max(1.0e-20);
        let ratio = ((expected - noise) / noise).max(1.0e-20);
        let snr = (10.0 * (ratio * SYMBOL_RATE as f32 / 2_500.0).log10())
            .round()
            .clamp(-60.0, 50.0) as i32;
        let hz = CENTER + f64::from(best.center);
        if spots
            .iter()
            .any(|spot| spot.call == call && (spot.hz - hz).abs() < 4.0)
        {
            continue;
        }
        spots.push(Spot {
            call,
            grid,
            dbm,
            snr,
            dt: (best.start as f64 - TIME_PAD as f64) / f64::from(RATE) - 1.0,
            hz,
            drift: best.drift.round() as i32,
        });
        tracks.push((best, payload));
    }
    tracks
}

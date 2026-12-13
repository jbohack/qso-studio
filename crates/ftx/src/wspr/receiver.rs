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
const QUICK_PATHS: usize = 18_000;
const RECOVERY_PATHS: usize = 220_000;
const MIN_RECOVERY_SYNC: f32 = 6.0;
const MAX_RECOVERY_CANDIDATES: usize = 3;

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
    const START_STEP: usize = 2;
    // UTC starts from -1.5 to about +5 s are examined in two-hop steps.
    const STARTS: usize = 76 / START_STEP + 1;
    const SYMBOL_STEP: usize = SYMBOL_SAMPLES / HOP / START_STEP;
    const ROWS: usize = (SYMBOLS - 1) * SYMBOL_STEP + STARTS;
    const MAX_DRIFT_BINS: isize = 8;

    // The first-tone FFT bin is integral. The corresponding center has
    // another three FFT bins (one and a half symbols of tone spacing).
    let first_bin = FFT_SIZE / 2 - (100.0 / BIN_HZ) as usize - 3;
    let last_bin = FFT_SIZE / 2 + (100.0 / BIN_HZ) as usize - 3;
    let half_drift = MAX_DRIFT_BINS as usize / 2;
    let first_track_bin = first_bin - half_drift;
    let last_track_bin = last_bin + half_drift;

    // A contrast is shared by all hypotheses that visit the same time and
    // frequency. Store it by frequency so adjacent start times are contiguous.
    let mut contrasts = Vec::with_capacity((last_track_bin - first_track_bin + 1) * ROWS);
    for bin in first_track_bin..=last_track_bin {
        contrasts.extend(
            spectra
                .iter()
                .step_by(START_STEP)
                .take(ROWS)
                .map(|row| row[bin] - row[bin + 2] + row[bin + 4] - row[bin + 6]),
        );
    }

    let tracks: Vec<[isize; SYMBOLS]> = (-MAX_DRIFT_BINS..=MAX_DRIFT_BINS)
        .map(|drift_bins| {
            std::array::from_fn(|symbol| {
                let fraction = symbol as f32 / (SYMBOLS - 1) as f32 - 0.5;
                (fraction * drift_bins as f32).round() as isize
            })
        })
        .collect();
    let mut selected = Vec::new();
    for bin in first_bin..=last_bin {
        let mut strongest = Candidate {
            start: 0,
            center: 0.0,
            drift: 0.0,
            score: 0.0,
        };
        for (drift_bins, track) in (-MAX_DRIFT_BINS..=MAX_DRIFT_BINS).zip(&tracks) {
            let mut sums = [0.0; STARTS];
            let mut squares = [0.0; STARTS];
            for (symbol, (&offset, &weight)) in track.iter().zip(sync).enumerate() {
                let track_bin = (bin - first_track_bin).saturating_add_signed(offset);
                let row = track_bin * ROWS + symbol * SYMBOL_STEP;
                for ((sum, square), &difference) in sums
                    .iter_mut()
                    .zip(&mut squares)
                    .zip(&contrasts[row..row + STARTS])
                {
                    *sum += difference * weight;
                    *square += difference * difference;
                }
            }
            for (start, (sum, squares)) in sums.into_iter().zip(squares).enumerate() {
                let score = Correlation { sum, squares }.score();
                if score > strongest.score {
                    strongest = Candidate {
                        start: start * START_STEP * HOP,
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

fn symbol_center(track: Candidate, symbol: usize) -> f32 {
    let offset = symbol as f32 / (SYMBOLS - 1) as f32 - 0.5;
    track.center + offset * track.drift
}

fn symbol_window(samples: &[Complex], track: Candidate, symbol: usize) -> &[Complex] {
    let start = track.start + symbol * SYMBOL_SAMPLES;
    &samples[start..start + SYMBOL_SAMPLES]
}

fn tone_advance(center: f32, tone: usize) -> Complex {
    let hz = center + (tone as f32 - 1.5) * SYMBOL_RATE as f32;
    Complex::at(-TAU * hz / RATE)
}

fn energies(samples: &[Complex], candidate: Candidate) -> Energies {
    std::array::from_fn(|symbol| {
        let center = symbol_center(candidate, symbol);
        let advances: [Complex; 4] = std::array::from_fn(|tone| tone_advance(center, tone));
        let advance_re = advances.map(|advance| advance.re);
        let advance_im = advances.map(|advance| advance.im);
        let mut osc_re = [1.0; 4];
        let mut osc_im = [0.0; 4];
        let mut sum_re = [0.0; 4];
        let mut sum_im = [0.0; 4];
        // Independent tone lanes let the compiler vectorize the inner loop
        // without reordering samples within any one tone correlation.
        for sample in symbol_window(samples, candidate, symbol) {
            for tone in 0..4 {
                let re = osc_re[tone];
                let im = osc_im[tone];
                sum_re[tone] += sample.re * re - sample.im * im;
                sum_im[tone] += sample.re * im + sample.im * re;
                osc_re[tone] = re * advance_re[tone] - im * advance_im[tone];
                osc_im[tone] = re * advance_im[tone] + im * advance_re[tone];
            }
        }
        std::array::from_fn(|tone| sum_re[tone] * sum_re[tone] + sum_im[tone] * sum_im[tone])
    })
}

fn matched_power(samples: &[Complex], track: Candidate, tones: &[u8; SYMBOLS]) -> f32 {
    tones
        .iter()
        .enumerate()
        .map(|(symbol, &tone)| {
            correlate_tone(
                symbol_window(samples, track, symbol),
                tone_advance(symbol_center(track, symbol), usize::from(tone)),
            )
            .power()
        })
        .sum()
}

fn correlation(powers: &Energies, sync: &[f32; SYMBOLS]) -> f32 {
    let mut metric = Correlation::default();
    for (row, &weight) in powers.iter().zip(sync) {
        metric.add(row[0] - row[1] + row[2] - row[3], weight);
    }
    metric.score()
}

fn refine<T>(coarse: Candidate, measure: impl Fn(Candidate) -> (f32, T)) -> (Candidate, T) {
    let mut best = coarse;
    let (score, mut result) = measure(best);
    best.score = score;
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
            let (score, measured) = measure(trial);
            trial.score = score;
            if trial.score > best.score {
                best = trial;
                result = measured;
            }
        }
    }
    (best, result)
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
fn decode_payload(soft: &[f32; SYMBOLS], max_paths: usize) -> Option<u64> {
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
    for _ in 0..max_paths {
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

fn demodulate(powers: &Energies, max_paths: usize) -> Option<u64> {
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
    let payload = decode_payload(&soft, max_paths)?;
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
    let first = search(&samples, &sync, &mut spots, false);
    if !first.is_empty() {
        for (track, payload) in first {
            subtract_beacon(&mut samples, track, payload);
        }
        search(&samples, &sync, &mut spots, true);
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
    cancelled: bool,
) -> Vec<(Candidate, u64)> {
    let spectra = spectrogram(samples);
    let mut tracks = Vec::new();
    let mut recovery = Vec::new();
    for coarse in candidates(&spectra, sync).into_iter().take(MAX_CANDIDATES) {
        if already_received(coarse, spots) {
            continue;
        }
        let (best, powers) = refine(coarse, |track| {
            let powers = energies(samples, track);
            (correlation(&powers, sync), powers)
        });
        if best.score < MIN_SYNC {
            continue;
        }
        if let Some(payload) = demodulate(&powers, QUICK_PATHS) {
            if let Some(track) = record_spot(samples, &spectra, spots, best, payload) {
                tracks.push((track, payload));
            }
        } else if best.score >= MIN_RECOVERY_SYNC {
            recovery.push((best, powers));
        }
    }

    // A weak beacon can have reliable synchronization yet still exhaust the
    // convolutional search. Spend more effort on the best such candidates.
    // If we have signals to subtract, defer retries to the cleaner pass.
    if cancelled || tracks.is_empty() {
        // Residual energy in an already decoded beacon's tone band can
        // synchronize at an adjacent tone. Try distinct tracks first.
        let near_received = |track: Candidate| {
            let dt = time_offset(track);
            let hz = CENTER + f64::from(track.center);
            spots.iter().any(|spot| {
                (spot.dt - dt).abs() <= 2.0 * HOP as f64 / f64::from(RATE)
                    && (spot.hz - hz).abs() <= 1.5 * SYMBOL_RATE
            })
        };
        recovery.sort_unstable_by(|a, b| {
            near_received(a.0)
                .cmp(&near_received(b.0))
                .then_with(|| b.0.score.total_cmp(&a.0.score))
        });
        let mut remaining = MAX_RECOVERY_CANDIDATES;
        for (best, powers) in recovery {
            if already_received(best, spots) {
                continue;
            }
            if remaining == 0 {
                break;
            }
            remaining -= 1;
            if let Some(payload) = demodulate(&powers, RECOVERY_PATHS) {
                if let Some(track) = record_spot(samples, &spectra, spots, best, payload) {
                    tracks.push((track, payload));
                }
            }
        }
    }
    tracks
}

fn already_received(track: Candidate, spots: &[Spot]) -> bool {
    spots
        .iter()
        .any(|spot| (spot.hz - CENTER - f64::from(track.center)).abs() < 0.65)
}

fn time_offset(track: Candidate) -> f64 {
    (track.start as f64 - TIME_PAD as f64) / f64::from(RATE) - 1.0
}

fn record_spot(
    samples: &[Complex],
    spectra: &[[f32; FFT_SIZE]],
    spots: &mut Vec<Spot>,
    track: Candidate,
    payload: u64,
) -> Option<Candidate> {
    let (call, grid, dbm) = channel::unpack(payload)?;
    let tones = channel::symbols(payload);
    let (best, ()) = refine(track, |track| (matched_power(samples, track, &tones), ()));
    let hz = CENTER + f64::from(best.center);
    if spots
        .iter()
        .any(|spot| spot.call == call && (spot.hz - hz).abs() < 4.0)
    {
        return None;
    }
    let expected = best.score / SYMBOLS as f32;
    let noise = noise_floor(spectra, best).max(1.0e-20);
    let ratio = ((expected - noise) / noise).max(1.0e-20);
    let snr = (10.0 * (ratio * SYMBOL_RATE as f32 / 2_500.0).log10())
        .round()
        .clamp(-60.0, 50.0) as i32;
    spots.push(Spot {
        call,
        grid,
        dbm,
        snr,
        dt: time_offset(best),
        hz,
        drift: best.drift.round() as i32,
    });
    Some(best)
}

use super::polar::{Distribution, Q, WORD};
use std::f32::consts::TAU;

pub(super) const SAMPLE_RATE: f32 = 12_000.0;
const SAMPLES_PER_SYMBOL: usize = 1024;
const BAUD: f32 = SAMPLE_RATE / SAMPLES_PER_SYMBOL as f32;
const SYNC: [usize; 24] = [
    0, 1, 3, 6, 10, 15, 21, 28, 36, 38, 41, 42, 44, 47, 51, 56, 62, 69, 77, 79, 82, 83, 85, 88,
];
const CHANNEL_SYMBOLS: usize = WORD - 1 + SYNC.len();

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    fn phasor(angle: f32) -> Self {
        let (im, re) = angle.sin_cos();
        Self { re, im }
    }

    fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }

    fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

pub(super) struct Sync {
    pub start: usize,
    pub frequency: f32,
    score: f32,
}

const SYNC_STEP: usize = 32;
const STEP_PER_SYMBOL: usize = SAMPLES_PER_SYMBOL / SYNC_STEP;
const MAX_START: usize = 18_000;

// Integrate the frequency-translated audio once. Subtracting cumulative sums
// then gives the complex correlation for any symbol window on the time grid.
fn prefix(samples: &[f32], frequency: f32) -> Vec<Complex> {
    let step = Complex::phasor(-TAU * frequency / SAMPLE_RATE);
    let mut phase = Complex { re: 1.0, im: 0.0 };
    let mut sum = Complex::default();
    let mut result = vec![sum];
    let n = 91 * SAMPLES_PER_SYMBOL + MAX_START;
    for (index, block) in samples[..n].as_chunks::<SYNC_STEP>().0.iter().enumerate() {
        if index % 16 == 0 {
            let cycles = -(frequency as f64) * (index * SYNC_STEP) as f64 / SAMPLE_RATE as f64;
            phase = Complex::phasor(TAU * cycles.fract() as f32);
        }
        for &sample in block {
            sum.re += sample * phase.re;
            sum.im += sample * phase.im;
            phase = phase.mul(step);
        }
        result.push(sum);
    }
    result
}

fn sync_score(prefix: &[Complex], start_step: usize) -> f32 {
    let power = |symbol: usize| {
        let mid = start_step + symbol * STEP_PER_SYMBOL + STEP_PER_SYMBOL / 2;
        // Discard the Gaussian tone transitions when acquiring sync.
        let a = prefix[mid - 12];
        let b = prefix[mid + 12];
        Complex {
            re: b.re - a.re,
            im: b.im - a.im,
        }
        .power()
    };
    let sync: f32 = SYNC.iter().copied().map(power).sum();
    const CONTROL: [usize; 24] = [
        2, 4, 5, 8, 11, 16, 22, 27, 35, 37, 40, 43, 46, 49, 53, 55, 61, 68, 76, 80, 81, 87, 89, 90,
    ];
    let comparison: f32 = CONTROL.iter().copied().map(power).sum();
    sync - comparison
}

pub(super) fn synchronize(samples: &[f32]) -> Vec<Sync> {
    // A full-amplitude receiver can contain persistent narrow carriers. Using
    // the contrast with nearby non-sync symbol windows suppresses those peaks.
    let energy = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    if energy <= f32::MIN_POSITIVE || !energy.is_finite() {
        return Vec::new();
    }
    let minimum = energy * (SAMPLES_PER_SYMBOL * SYNC.len()) as f32 * 0.8;
    let mut candidates = Vec::new();
    for frequency in (700..=800).step_by(2).map(|f| f as f32) {
        let integrated = prefix(samples, frequency);
        let mut best = Sync {
            start: 0,
            frequency,
            score: minimum,
        };
        for start_step in 0..=MAX_START / SYNC_STEP {
            let score = sync_score(&integrated, start_step);
            if score > best.score {
                best.start = start_step * SYNC_STEP;
                best.score = score;
            }
        }
        if best.score > minimum {
            candidates.push(best);
        }
    }
    candidates.sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
    let mut selected: Vec<Sync> = Vec::new();
    for mut peak in candidates {
        if selected
            .iter()
            .any(|other| (peak.frequency - other.frequency).abs() < 7.0)
        {
            continue;
        }
        let coarse = peak.frequency;
        let step = peak.start / SYNC_STEP;
        for frequency in [coarse - 1.0, coarse - 0.5, coarse + 0.5, coarse + 1.0] {
            if !(700.0..=800.0).contains(&frequency) {
                continue;
            }
            let integrated = prefix(samples, frequency);
            for start_step in step.saturating_sub(5)..=(step + 5).min(MAX_START / SYNC_STEP) {
                let score = sync_score(&integrated, start_step);
                if score > peak.score {
                    peak = Sync {
                        start: start_step * SYNC_STEP,
                        frequency,
                        score,
                    };
                }
            }
        }
        selected.push(peak);
        if selected.len() == 3 {
            break;
        }
    }
    selected
}

fn fft(data: &mut [Complex; SAMPLES_PER_SYMBOL], twiddles: &[Complex; SAMPLES_PER_SYMBOL / 2]) {
    let mut width = 2;
    while width <= SAMPLES_PER_SYMBOL {
        let half = width / 2;
        let stride = SAMPLES_PER_SYMBOL / width;
        for block in data.chunks_exact_mut(width) {
            let (lo, hi) = block.split_at_mut(half);
            for (i, (a, b)) in lo.iter_mut().zip(hi).enumerate() {
                let v = b.mul(twiddles[i * stride]);
                *b = Complex {
                    re: a.re - v.re,
                    im: a.im - v.im,
                };
                *a = Complex {
                    re: a.re + v.re,
                    im: a.im + v.im,
                };
            }
        }
        width *= 2;
    }
}

pub(super) fn symbol_powers(
    samples: &[f32],
    start: usize,
    frequency: f32,
) -> Option<Vec<Distribution>> {
    // Move tone 0 to FFT bin 64, keeping both the shifted negative
    // frequencies and the data tones on opposite sides of the spectrum.
    const SYNC_BIN: usize = 64;
    let shift = TAU * (SYNC_BIN as f32 * BAUD - frequency) / SAMPLE_RATE;
    let mix: [Complex; SAMPLES_PER_SYMBOL] =
        std::array::from_fn(|i| Complex::phasor(shift * i as f32));
    let twiddles =
        std::array::from_fn(|i| Complex::phasor(-TAU * i as f32 / SAMPLES_PER_SYMBOL as f32));
    let mut data = [Complex::default(); SAMPLES_PER_SYMBOL];
    let mut powers = Vec::with_capacity(WORD);
    powers.push([0.0; Q]); // Output symbol 0 was punctured and is known to be zero.

    for index in 0..CHANNEL_SYMBOLS {
        if SYNC.contains(&index) {
            continue;
        }
        let position = start + index * SAMPLES_PER_SYMBOL;
        if position >= samples.len() {
            powers.push([0.0; Q]);
            continue;
        }
        for (i, phase) in mix.iter().enumerate() {
            let sample = samples.get(position + i).copied().unwrap_or(0.0);
            let reversed = i.reverse_bits() >> (usize::BITS - SAMPLES_PER_SYMBOL.ilog2());
            data[reversed] = Complex {
                re: phase.re * sample,
                im: phase.im * sample,
            };
        }
        fft(&mut data, &twiddles);
        powers.push(std::array::from_fn(|tone| {
            data[SYNC_BIN + 1 + tone].power()
        }));
    }

    // Estimate the underlying noise separately in each bin to suppress strong
    // narrowband interference from other stations and receiver birdies.
    let mut scratch = [0.0; WORD - 1];
    let mut baseline = [0.0; Q];
    for (tone, noise) in baseline.iter_mut().enumerate() {
        for (row, power) in scratch.iter_mut().zip(&powers[1..]) {
            *row = power[tone];
        }
        *noise = *scratch.select_nth_unstable_by(WORD / 2, f32::total_cmp).1;
    }
    let mut sorted = baseline;
    let base = *sorted.select_nth_unstable_by(Q / 2, f32::total_cmp).1;
    if !base.is_finite() || base <= f32::MIN_POSITIVE {
        return None;
    }

    for row in &mut powers[1..] {
        for (power, noise) in row.iter_mut().zip(baseline) {
            // The lower limit prevents a quiet edge bin from dominating.
            *power /= noise.max(base * 0.25);
        }
    }
    Some(powers)
}

pub(super) fn estimate_snr(powers: &[Distribution], symbols: &[usize; WORD]) -> f32 {
    let mut signal = 0.0;
    let mut noise = 0.0;
    for (row, &symbol) in powers.iter().zip(symbols).skip(1) {
        let peak = row[symbol];
        // Bound the influence of impulsive noise and isolated interference.
        let background = (row.iter().sum::<f32>() - peak) / (Q - 1) as f32;
        signal += (peak - background).clamp(0.0, 1000.0);
        noise += background.min(100.0);
    }
    let ref_ratio = BAUD / 2500.0;
    (10.0 * (signal / noise * ref_ratio).log10()).clamp(-99.0, 99.0)
}

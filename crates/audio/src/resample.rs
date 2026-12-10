//! Streaming sample-rate conversion: the part of `RxAudio.captureOutput` in
//! Sources/App/Audio.swift that `AVAudioConverter` did (the device's rate, 44.1/48/96 kHz or
//! whatever it runs at, to 12 kHz mono).
//!
//! A rational polyphase windowed-sinc (Kaiser) filter: exact for any pair of integer rates (the
//! ratio is reduced with their gcd), about 90 dB of alias rejection, flat to 0.4 x the lower
//! rate (4.8 kHz at 12 kHz: FT8/FT4 and the waterfall use 0 to 3 kHz). Unlike the Swift's
//! `primeMethod = .none` converter it compensates its own delay: output sample `k` is the signal
//! at input time `k * in_rate / out_rate` exactly, so the receive ring's UTC stamps stay true.

/// Converts a mono stream from `in_rate` to `out_rate`, a chunk at a time.
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    /// Interpolation and decimation factors (out/in = l/m, reduced).
    l: u64,
    m: u64,
    /// Taps per phase (input samples each output sample is made from).
    taps: usize,
    /// Half the prototype filter's length, in input samples: its delay, compensated.
    half: u64,
    /// `phases[p][j]` multiplies `x[base - j]` for an output on phase `p`.
    phases: Vec<Vec<f32>>,
    /// Input history: `buf[0]` is absolute input sample `buf_start` (negative before the stream's
    /// first sample: leading zeros).
    buf: Vec<f32>,
    buf_start: i64,
    /// Absolute input samples received so far.
    received: i64,
    /// Upsampled position (units of 1/l input sample) of the next output, delay included.
    pos: u64,
}

/// Stopband attenuation of the anti-alias filter, dB.
const ATTEN_DB: f64 = 90.0;
/// Phases above this (rates with a tiny gcd, none in practice) use an approximated ratio.
const MAX_PHASES: u64 = 4096;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Zeroth-order modified Bessel function of the first kind (for the Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..200 {
        term *= q / (k as f64 * k as f64);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        assert!(in_rate > 0 && out_rate > 0, "sample rates must be positive");
        let g = gcd(in_rate as u64, out_rate as u64);
        let (mut l, mut m) = (out_rate as u64 / g, in_rate as u64 / g);
        if l > MAX_PHASES {
            // An odd rate: get within 1 ppm of it with a bounded number of phases.
            let ratio = out_rate as f64 / in_rate as f64;
            l = MAX_PHASES;
            m = ((MAX_PHASES as f64) / ratio).round().max(1.0) as u64;
        }
        let fin = in_rate as f64;
        let lower = (in_rate.min(out_rate)) as f64;
        // Cut-off (-6 dB) at 0.45 of the lower rate, transition 0.4 to 0.5 of it: the band
        // folding back onto the output's 0 to Nyquist is down ATTEN_DB from its Nyquist up.
        let fc = 0.45 * lower;
        let df = 0.1 * lower;
        let beta = 0.1102 * (ATTEN_DB - 8.7);
        // Kaiser's length estimate, in input samples (the filter runs at the input rate).
        let n_in = (ATTEN_DB - 8.0) / (2.285 * 2.0 * std::f64::consts::PI * df / fin);
        let half = ((n_in / 2.0).ceil() as u64).max(2);
        // Prototype at l * fin: length 2*half*l + 1, centred on d = half*l.
        let d = half * l;
        let len = 2 * d + 1;
        let i0b = bessel_i0(beta);
        let w = 2.0 * fc / fin; // normalised cut-off at the input rate
        let taps = (2 * half + 1) as usize;
        let mut phases = vec![vec![0f32; taps]; l as usize];
        for (p, phase) in phases.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            let mut co = vec![0f64; taps];
            for (j, c) in co.iter_mut().enumerate() {
                let n = p as u64 + j as u64 * l;
                if n >= len {
                    continue;
                }
                let t = (n as f64 - d as f64) / l as f64; // in input samples
                let x = w * t;
                let sinc = if x.abs() < 1e-12 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let r = (n as f64 - d as f64) / d as f64;
                let win = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0b;
                *c = w * sinc * win;
                sum += *c;
            }
            // Each phase passes DC at exactly unity: no ripple at the phase rate.
            for (dst, c) in phase.iter_mut().zip(&co) {
                *dst = if sum.abs() > 1e-12 { (c / sum) as f32 } else { 0.0 };
            }
        }
        let lead = taps as i64 - 1;
        Resampler {
            in_rate,
            out_rate,
            l,
            m,
            taps,
            half,
            phases,
            buf: vec![0.0; lead as usize],
            buf_start: -lead,
            received: 0,
            pos: d,
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// The filter's look-ahead, seconds: how far the newest output trails the newest input.
    pub fn delay_seconds(&self) -> f64 {
        self.half as f64 / self.in_rate as f64
    }

    /// Absolute input-sample time (from the stream's first sample, 0) of the next output sample.
    pub fn next_output_time(&self) -> f64 {
        (self.pos as f64 - (self.half * self.l) as f64) / self.l as f64
    }

    /// Absolute input samples received so far.
    pub fn received(&self) -> i64 {
        self.received
    }

    /// Converts `input`, appending to `out` every output sample it completes.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.received += input.len() as i64;
        let newest = self.received - 1; // absolute index of the newest input
        loop {
            let base = (self.pos / self.l) as i64;
            if base > newest {
                break;
            }
            let p = (self.pos % self.l) as usize;
            let coef = &self.phases[p];
            // x[base - j] for j in 0..taps: buf index base - j - buf_start.
            let hi = (base - self.buf_start) as usize;
            let mut acc = 0f32;
            let lo = hi + 1 - self.taps;
            let xs = &self.buf[lo..=hi];
            // xs[taps-1-j] = x[base-j]
            for (c, x) in coef.iter().zip(xs.iter().rev()) {
                acc += c * x;
            }
            out.push(acc);
            self.pos += self.m;
        }
        // Keep only the history the next output needs.
        let next_base = (self.pos / self.l) as i64;
        let keep_from = next_base - (self.taps as i64 - 1);
        if keep_from > self.buf_start {
            let drop = ((keep_from - self.buf_start) as usize).min(self.buf.len());
            self.buf.drain(..drop);
            self.buf_start += drop as i64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, secs: f64, amp: f32) -> Vec<f32> {
        let n = (rate as f64 * secs) as usize;
        (0..n)
            .map(|i| amp * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    /// Amplitude and phase-free power of `x` at `hz` (single-bin DFT, Hann-free over whole cycles).
    fn amplitude_at(x: &[f32], rate: f64, hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let a = 2.0 * std::f64::consts::PI * hz * i as f64 / rate;
            re += *v as f64 * a.cos();
            im += *v as f64 * a.sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f64
    }

    fn convert_in_chunks(r: &mut Resampler, x: &[f32], chunk: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for c in x.chunks(chunk) {
            r.process(c, &mut out);
        }
        out
    }

    #[test]
    fn tone_48k_to_12k_keeps_frequency_and_level() {
        let x = tone(48_000, 1000.0, 2.0, 0.5);
        let mut r = Resampler::new(48_000, 12_000);
        let y = convert_in_chunks(&mut r, &x, 441);
        // 2 s in, minus the filter's look-ahead.
        let expect = 24_000 - (r.delay_seconds() * 12_000.0).ceil() as usize;
        assert!((y.len() as i64 - expect as i64).abs() <= 1, "{} vs {}", y.len(), expect);
        // Skip the start-up transient; one second of whole 1 kHz cycles.
        let seg = &y[2_000..14_000];
        let a = amplitude_at(seg, 12_000.0, 1000.0);
        assert!((a - 0.5).abs() < 0.005, "amplitude {a}");
        // Nothing elsewhere.
        assert!(amplitude_at(seg, 12_000.0, 1100.0) < 1e-3);
        // Zero crossings: 1000 cycles in 1 s.
        let crossings = seg.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((999..=1001).contains(&crossings), "{crossings}");
    }

    #[test]
    fn output_is_time_aligned() {
        // Output k is the input at k * 4: the delay is compensated.
        let x = tone(48_000, 700.0, 1.0, 0.8);
        let mut r = Resampler::new(48_000, 12_000);
        let y = convert_in_chunks(&mut r, &x, 1000);
        for k in (3_000..9_000).step_by(97) {
            assert!((y[k] - x[4 * k]).abs() < 2e-3, "k={k}: {} vs {}", y[k], x[4 * k]);
        }
    }

    #[test]
    fn aliases_suppressed() {
        // 11 kHz and 7.5 kHz at 48 kHz would fold to 1 kHz and 4.5 kHz at 12 kHz.
        for (hz, alias) in [(11_000.0, 1000.0), (7_500.0, 4_500.0), (13_000.0, 1_000.0)] {
            let x = tone(48_000, hz, 2.0, 1.0);
            let mut r = Resampler::new(48_000, 12_000);
            let y = convert_in_chunks(&mut r, &x, 512);
            let a = amplitude_at(&y[2_000..14_000], 12_000.0, alias);
            let db = 20.0 * a.max(1e-12).log10();
            assert!(db < -80.0, "{hz} Hz leaks {db:.1} dB at {alias} Hz");
        }
    }

    #[test]
    fn other_rates() {
        for rate in [44_100u32, 96_000, 16_000, 8_000, 22_050, 192_000] {
            let x = tone(rate, 1500.0, 1.5, 0.3);
            let mut r = Resampler::new(rate, 12_000);
            let y = convert_in_chunks(&mut r, &x, 333);
            let expect = 18_000.0 - r.delay_seconds() * 12_000.0;
            assert!((y.len() as f64 - expect).abs() <= 2.0, "{rate}: {} vs {expect}", y.len());
            let a = amplitude_at(&y[3_000..15_000], 12_000.0, 1500.0);
            assert!((a - 0.3).abs() < 0.004, "{rate}: amplitude {a}");
        }
    }

    #[test]
    fn upsampling_for_tx() {
        // 12 kHz to 48 kHz (the Tx direction), level kept, no image at 12 kHz - 1 kHz.
        let x = tone(12_000, 1000.0, 1.0, 0.5);
        let mut r = Resampler::new(12_000, 48_000);
        let y = convert_in_chunks(&mut r, &x, 100);
        let seg = &y[4_000..40_000];
        assert!((amplitude_at(seg, 48_000.0, 1000.0) - 0.5).abs() < 0.005);
        assert!(amplitude_at(seg, 48_000.0, 11_000.0) < 1e-4);
    }

    #[test]
    fn chunking_does_not_matter() {
        let x = tone(44_100, 1234.0, 0.5, 0.7);
        let mut a = Resampler::new(44_100, 12_000);
        let mut b = Resampler::new(44_100, 12_000);
        let ya = convert_in_chunks(&mut a, &x, 1);
        let yb = convert_in_chunks(&mut b, &x, 4096);
        assert_eq!(ya.len(), yb.len());
        for (p, q) in ya.iter().zip(&yb) {
            assert!((p - q).abs() < 1e-6);
        }
    }
}

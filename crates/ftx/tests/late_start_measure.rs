//! Measurement (ignored): how late can an FT8 or FT4 reply start and still be decoded by the station
//! that called CQ? A late start keeps the message's timing and drops its first symbols.
//! Run: cargo test --release -p qso-ftx --test late_start_measure -- --ignored --nocapture
//! MODE=FT4 measures FT4. CUTS, SNRS and REPS change the grid; DECODERS
//! picks from 0 (built-in), 2 (jt9 Normal) and 3 (jt9 Deep). Runs can share the work in parallel.

use qso_ftx::{FtxDecoder, FtxEncoder, FtxMode, JT9Context, JT9Decoder};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.next().max(1e-300), self.next());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

const CALLERS: [&str; 8] = ["W1AW", "W2XYZ", "N3ABC", "K4DEF", "W5GHI", "N6JKL", "K7MNO", "W8PQR"];
const GRIDS: [&str; 8] = ["FN31", "FN20", "FM19", "EM73", "EM12", "DM04", "DN07", "EN82"];

/// One period: the 8 callers answer K1ABC at `snr` dB (2500 Hz), the first `cut` s missing.
fn period(rng: &mut Rng, mode: FtxMode, snr: f64, cut: f64) -> Vec<f32> {
    let sr = 12_000.0;
    let n = (mode.period() * sr) as usize;
    let amp = 0.01f64;
    // Signal power amp^2/2 against noise N0 * 2500 Hz, N0 = sigma^2 / (sr / 2).
    let sigma = ((amp * amp / 2.0) / (2500.0 * 10f64.powf(snr / 10.0)) * (sr / 2.0)).sqrt();
    let mut x: Vec<f64> = (0..n).map(|_| sigma * rng.gauss()).collect();
    for (i, call) in CALLERS.iter().enumerate() {
        let msg = format!("K1ABC {call} {}", GRIDS[i]);
        let (tones, _) = FtxEncoder::tones(&msg, mode).expect("message");
        let audio = FtxEncoder::audio(&tones, mode, 400.0 + 250.0 * i as f64, sr);
        let start = (mode.tx_start() * sr) as usize;
        let skip = (cut * sr) as usize;
        let peak = audio.iter().fold(0f32, |m, a| m.max(a.abs())) as f64;
        for (k, s) in audio.iter().enumerate().skip(skip) {
            if let Some(v) = x.get_mut(start + k) {
                *v += amp / peak * *s as f64;
            }
        }
    }
    x.into_iter().map(|v| v as f32).collect()
}

fn found(texts: &[String]) -> usize {
    CALLERS.iter().enumerate().filter(|(i, c)| texts.iter().any(|t| t == &format!("K1ABC {c} {}", GRIDS[*i]))).count()
}

#[test]
#[ignore = "measurement"]
fn late_start_decode_rates() {
    let jt9 = JT9Decoder::new().filter(|_| std::env::var("NO_JT9").is_err());
    let ctx = JT9Context { my_call: "K1ABC".into(), my_grid: "FN42".into(), ..Default::default() };
    let reps: usize = std::env::var("REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let list = |k: &str, d: &[f64]| -> Vec<f64> {
        std::env::var(k).ok().map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect()).unwrap_or_else(|| d.to_vec())
    };
    let mode: FtxMode = std::env::var("MODE").ok().map_or(FtxMode::Ft8, |v| v.parse().expect("MODE"));
    let cuts = list("CUTS", if mode == FtxMode::Ft4 { &[0.0, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0] } else { &[0.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0] });
    let snrs = list("SNRS", &[-20.0, -18.0, -16.0, -14.0, -12.0, -10.0, -5.0, 0.0, 10.0]);
    let decoders = list("DECODERS", &[0.0, 2.0, 3.0]);
    println!("{mode}: decoded of {} per cell; rows: cut s, columns: SNR dB {:?}", 8 * reps, snrs);
    for (name, which) in [("built-in Normal", 0), ("WSJT-X jt9 Normal, AP for K1ABC", 2), ("WSJT-X jt9 Deep, AP for K1ABC", 3)] {
        if (which > 0 && jt9.is_none()) || !decoders.contains(&(which as f64)) {
            continue;
        }
        println!("== {name}");
        for &cut in &cuts {
            let mut line = format!("cut {cut:>3.1}:");
            for &snr in &snrs {
                let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((snr * 10.0) as i64 as u64) ^ ((cut * 100.0) as u64) << 20);
                let mut hits = 0;
                for _ in 0..reps {
                    let x = period(&mut rng, mode, snr, cut);
                    let texts: Vec<String> = if which == 0 {
                        FtxDecoder::new(mode).decode(&x[..(mode.decode_at() * 12_000.0) as usize], 2).into_iter().map(|r| r.text).collect()
                    } else {
                        jt9.as_ref().unwrap().decode(&x, mode, which, &ctx, 30.0).unwrap_or_default().into_iter().map(|r| r.text).collect()
                    };
                    hits += found(&texts);
                }
                line += &format!(" {hits:>3}");
            }
            println!("{line}");
        }
    }
}

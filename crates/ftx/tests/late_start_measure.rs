//! Measurement (ignored): how late can an FT8 reply start and still be decoded by the station
//! that called CQ? A late start keeps the message's timing and drops its first symbols.
//! Run: cargo test --release -p qso-ftx --test late_start_measure -- --ignored --nocapture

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

/// One 15 s period: the 8 callers answer K1ABC at `snr` dB (2500 Hz), the first `cut` s missing.
fn period(rng: &mut Rng, snr: f64, cut: f64) -> Vec<f32> {
    let sr = 12_000.0;
    let n = (15.0 * sr) as usize;
    let amp = 0.01f64;
    // Signal power amp^2/2 against noise N0 * 2500 Hz, N0 = sigma^2 / (sr / 2).
    let sigma = ((amp * amp / 2.0) / (2500.0 * 10f64.powf(snr / 10.0)) * (sr / 2.0)).sqrt();
    let mut x: Vec<f64> = (0..n).map(|_| sigma * rng.gauss()).collect();
    for (i, call) in CALLERS.iter().enumerate() {
        let msg = format!("K1ABC {call} {}", GRIDS[i]);
        let (tones, _) = FtxEncoder::tones(&msg, FtxMode::Ft8).expect("message");
        let audio = FtxEncoder::audio(&tones, FtxMode::Ft8, 400.0 + 250.0 * i as f64, sr);
        let start = (0.5 * sr) as usize;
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
    let cuts = list("CUTS", &[0.0, 2.5, 3.5, 4.5, 5.5, 6.5]);
    let snrs = list("SNRS", &[-22.0, -20.0, -18.0, -16.0, -14.0, -12.0, -10.0, -8.0]);
    println!("decoded of {} per cell; rows: cut s, columns: SNR dB {:?}", 8 * reps, snrs);
    for (name, which) in [("built-in Normal", 0), ("WSJT-X jt9 Normal, AP for K1ABC", 2), ("WSJT-X jt9 Deep, AP for K1ABC", 3)] {
        if which > 0 && jt9.is_none() {
            continue;
        }
        println!("== {name}");
        for &cut in &cuts {
            let mut line = format!("cut {cut:>3.1}:");
            for &snr in &snrs {
                let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((snr * 10.0) as i64 as u64) ^ ((cut * 100.0) as u64) << 20);
                let mut hits = 0;
                for _ in 0..reps {
                    let x = period(&mut rng, snr, cut);
                    let texts: Vec<String> = if which == 0 {
                        FtxDecoder::new(FtxMode::Ft8).decode(&x[..(13.9 * 12_000.0) as usize], 2).into_iter().map(|r| r.text).collect()
                    } else {
                        jt9.as_ref().unwrap().decode(&x, FtxMode::Ft8, which, &ctx, 30.0).unwrap_or_default().into_iter().map(|r| r.text).collect()
                    };
                    hits += found(&texts);
                }
                line += &format!(" {hits:>3}");
            }
            println!("{line}");
        }
    }
}

//! Checks against JS8Call itself: messages and tones its own code (a7ff1be) produced.

use qso_js8::{audio, frames, tones, Decoder, Frame, Sender, Speed, RATE};

/// `call|grid|to|speed|text|frames`, each frame its twelve characters and type.
#[test]
fn messages_are_built_exactly_as_js8call_builds_them() {
    let mut count = 0;
    for line in include_str!("messages.txt").lines() {
        let f: Vec<&str> = line.split('|').collect();
        let speed = [Speed::Normal, Speed::Fast, Speed::Turbo][f[3].parse::<usize>().unwrap()];
        let built = frames(Sender { call: f[0], grid: f[1] }, f[2], f[4], speed);
        let built: Vec<String> = built.iter().map(|b| format!("{}:{}", b.code(), b.kind)).collect();
        assert_eq!(built.join(","), f[5], "{line}");
        count += 1;
    }
    assert_eq!(count, 160);
}

#[test]
fn tones_are_js8calls() {
    let digits = |speed, code, kind| tones(&Frame::from_code(code, kind).unwrap(), speed).map(|t| t.to_string()).concat();
    let normal = "4256130037433265366571033141722652654256130000102030405060710114445576324256130";
    assert_eq!(digits(Speed::Normal, "0123456789ab", 5), normal);
    let modified = "0623541354477474307661325722210354331502364437576771100124514471651316322506413";
    for speed in [Speed::Slow, Speed::Fast, Speed::Turbo] {
        assert_eq!(digits(speed, "Zz-+90AbCdEf", 3), modified);
    }
}

/// Gaussian noise, the same every time.
struct Noise(u64);

impl Noise {
    fn uniform(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn next(&mut self) -> f64 {
        (-2.0 * (1.0 - self.uniform()).ln()).sqrt() * (std::f64::consts::TAU * self.uniform()).cos()
    }
}

/// Signals in noise: `snr` in 2500 Hz, each at (Hz, seconds late).
fn band(speed: Speed, signals: &[(Frame, f64, f64)], snr: f64, seed: u64) -> Vec<f32> {
    const SIGMA: f64 = 0.02;
    let mut noise = Noise(seed);
    let mut out: Vec<f64> = (0..speed.period() * RATE).map(|_| noise.next() * SIGMA).collect();
    let level = (2.0 * SIGMA * SIGMA * 2500.0 / 6000.0 * 10f64.powf(snr / 10.0)).sqrt() / 0.8;
    for (frame, hz, late) in signals {
        let at = ((speed.start() + late) * RATE as f64) as usize;
        for (o, s) in out[at..].iter_mut().zip(audio(frame, speed, *hz, RATE as f64, 1.0)) {
            *o += f64::from(s) * level;
        }
    }
    out.iter().map(|x| *x as f32).collect()
}

#[test]
fn weak_signals_are_copied_at_every_speed() {
    let me = Sender { call: "K1ABC", grid: "FN42" };
    for (speed, snr) in [(Speed::Slow, -20.0), (Speed::Normal, -17.0), (Speed::Fast, -14.5), (Speed::Turbo, -11.5)] {
        let texts = ["CQ CQ CQ FN42", "W9XYZ SNR?", "W9XYZ SNR -12", "HB FN42", "W9XYZ 73"];
        let signals: Vec<_> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| (frames(me, "", text, speed)[0], 600.0 + 350.0 * i as f64 + 3.3 * i as f64, 0.13 * i as f64))
            .collect();
        let got = Decoder::new(speed).decode(&band(speed, &signals, snr, 1), 200.0, 4000.0);
        assert_eq!(got.len(), signals.len(), "{speed:?}: {got:?}");
        for (frame, hz, late) in &signals {
            let d = got.iter().find(|d| d.frame == *frame).unwrap_or_else(|| panic!("{speed:?} {hz}"));
            assert!((f64::from(d.hz) - hz).abs() < speed.spacing() / 4.0, "{speed:?} {hz}: {d:?}");
            assert!((f64::from(d.dt) - late).abs() < 0.02 + 0.3 / speed.spacing(), "{speed:?} {late}: {d:?}");
            assert!(!d.suspect());
        }
    }
}

#[test]
fn a_weak_signal_under_a_strong_one_is_copied() {
    let me = Sender { call: "K1ABC", grid: "FN42" };
    let (strong, weak) = (frames(me, "", "CQ CQ CQ FN42", Speed::Normal)[0], frames(me, "", "W9XYZ SNR?", Speed::Normal)[0]);
    let mut audio = band(Speed::Normal, &[(strong, 1000.0, 0.0)], 5.0, 2);
    for (a, b) in audio.iter_mut().zip(band(Speed::Normal, &[(weak, 1020.0, 0.4)], -8.0, 3)) {
        *a += b;
    }
    let got = Decoder::new(Speed::Normal).decode(&audio, 200.0, 4000.0);
    assert!(got.len() == 2 && got.iter().any(|d| d.frame == weak), "{got:?}");
    assert!(got.iter().find(|d| d.frame == strong).unwrap().snr > got.iter().find(|d| d.frame == weak).unwrap().snr + 8);
}

#[test]
fn noise_silence_and_scraps_are_not_messages() {
    for speed in Speed::ALL {
        let decoder = Decoder::new(speed);
        for seed in 10..15 {
            assert!(decoder.decode(&band(speed, &[], 0.0, seed), 200.0, 4000.0).is_empty());
        }
        assert!(decoder.decode(&[], 200.0, 4000.0).is_empty());
        assert!(decoder.decode(&vec![0.0; speed.period() * RATE], 200.0, 4000.0).is_empty());
        assert!(decoder.decode(&vec![f32::NAN; 5000], 200.0, 4000.0).is_empty());
        assert!(decoder.decode(&vec![1.0; 90_000], 200.0, 4000.0).is_empty());
        assert!(decoder.decode(&band(speed, &[], 0.0, 9), 3000.0, 200.0).is_empty());
    }
}

/// The frame can be read as soon as it ends, before the rest of its period arrives.
#[test]
fn a_frame_is_read_before_its_period_ends() {
    let frame = frames(Sender { call: "K1ABC", grid: "FN42" }, "", "W9XYZ SNR?", Speed::Fast)[0];
    let audio = band(Speed::Fast, &[(frame, 1500.0, 0.1)], 0.0, 4);
    let end = ((Speed::Fast.start() + Speed::Fast.duration() + 0.3) * RATE as f64) as usize;
    assert_eq!(Decoder::new(Speed::Fast).decode(&audio[..end], 200.0, 4000.0)[0].frame, frame);
}

/// Played at the sound card's rate and heard at the decoder's.
#[test]
fn audio_is_the_same_at_any_rate() {
    let frame = frames(Sender { call: "K1ABC", grid: "FN42" }, "", "W9XYZ 73", Speed::Turbo)[0];
    for rate in [44_100.0, 48_000.0] {
        let played = audio(&frame, Speed::Turbo, 1500.0, rate, 1.0);
        assert!((played.len() as f64 / rate - Speed::Turbo.duration()).abs() < 1e-4);
        assert!(played.iter().all(|x| x.abs() <= 0.8) && played[0].abs() < 0.01 && played[played.len() - 1].abs() < 0.01);
        let heard: Vec<f32> = (0..(played.len() as f64 / rate * RATE as f64) as usize).map(|i| played[(i as f64 * rate / RATE as f64) as usize]).collect();
        let got = Decoder::new(Speed::Turbo).decode(&heard, 200.0, 4000.0);
        assert_eq!(got.iter().map(|d| d.frame).collect::<Vec<_>>(), [frame], "{rate}");
    }
}

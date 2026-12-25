use qso_sstv::{encode, encode_mapped, test_card, Decoder, Event, Mode, Picture, MIRROR_HZ, RATE};

/// A repeatable noise source (xorshift, Box-Muller).
struct Noise(u64);
impl Noise {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f32 {
        let (a, b) = (self.uniform().max(1e-12), self.uniform());
        ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32
    }
}

/// Runs `audio`, with a second of quiet noise either side, through a decoder in 100 ms chunks.
fn run(audio: &[f32], mirror: bool, noise_rms: f32) -> Vec<Event> {
    run_seeded(audio, mirror, noise_rms, 0x5eed)
}

fn run_seeded(audio: &[f32], mirror: bool, noise_rms: f32, seed: u64) -> Vec<Event> {
    let mut noise = Noise(seed);
    let pad = vec![0f32; RATE as usize];
    let mut all: Vec<f32> = pad.iter().chain(audio).chain(&pad).copied().collect();
    for x in &mut all {
        *x += noise_rms.max(1e-4) * noise.gauss();
    }
    let mut d = Decoder::new(mirror);
    let mut events = Vec::new();
    for chunk in all.chunks(1200) {
        events.extend(d.push(chunk));
    }
    events
}

fn finished(events: &[Event]) -> Vec<&Picture> {
    events.iter().filter_map(|e| if let Event::Finished(p) = e { Some(p) } else { None }).collect()
}

/// Mean absolute difference per byte over rows that should have arrived, ignoring a margin at
/// the left and right edges (filter settling), and the share of bytes more than 48 off.
fn error(p: &Picture, want: &[u8], rows: usize) -> (f64, f64) {
    let w = p.width;
    let margin = w / 40;
    let (mut sum, mut bad, mut n) = (0.0, 0.0, 0.0);
    for y in 0..rows {
        for x in margin..w - margin {
            for c in 0..3 {
                let i = (y * w + x) * 3 + c;
                let d = (p.rgb[i] as f64 - want[i] as f64).abs();
                sum += d;
                bad += (d > 48.0) as u32 as f64;
                n += 1.0;
            }
        }
    }
    (sum / n, bad / n)
}

fn check(mode: Mode, events: &[Event], max_mean: f64) -> Picture {
    assert!(matches!(events.first(), Some(Event::Started(m)) if *m == mode), "{}: {events:?}", mode.name());
    let pics = finished(events);
    assert_eq!(pics.len(), 1, "{}: {} pictures", mode.name(), pics.len());
    let p = pics[0].clone();
    assert!(p.complete, "{} incomplete: {} rows", mode.name(), p.rows);
    assert_eq!((p.width, p.height, p.rows), (mode.width(), mode.height(), mode.height()));
    let (mean, bad) = error(&p, &test_card(mode), p.rows);
    assert!(mean < max_mean && bad < 0.05, "{}: mean error {mean:.1}, {:.1}% bad", mode.name(), bad * 100.0);
    p
}

#[test]
fn every_mode_round_trips() {
    for &mode in Mode::all() {
        let audio = encode(mode, &test_card(mode), RATE);
        let p = check(mode, &run(&audio, false, 0.0), 8.0);
        assert!(p.offset_hz.abs() < 5.0, "{}: offset {}", mode.name(), p.offset_hz);
        assert!(p.slant_ppm.abs() < 100.0, "{}: slant {}", mode.name(), p.slant_ppm);
    }
}

#[test]
fn a_lower_sideband_signal_decodes_on_a_usb_dial() {
    for mode in [Mode::MartinM1, Mode::ScottieS1, Mode::Pd120] {
        let audio = encode_mapped(mode, &test_card(mode), RATE, |f| MIRROR_HZ - f);
        check(mode, &run(&audio, true, 0.0), 8.0);
        // The same audio, taken as upper sideband, is no picture at all.
        assert!(finished(&run(&audio, false, 0.0)).is_empty(), "{}", mode.name());
    }
}

#[test]
fn a_mistuned_signal_is_corrected() {
    for shift in [-150.0, 90.0, 200.0] {
        let mode = Mode::MartinM1;
        let audio = encode_mapped(mode, &test_card(mode), RATE, |f| f + shift);
        let p = check(mode, &run(&audio, false, 0.0), 8.0);
        assert!((p.offset_hz - shift).abs() < 8.0, "shift {shift}: found {}", p.offset_hz);
    }
}

#[test]
fn a_transmitter_clock_error_is_straightened() {
    // 300 ppm fast or slow skews a Martin M1 picture by about 35 ms (75 pixels) by its last line.
    for ppm in [-300.0, 300.0] {
        for mode in [Mode::MartinM1, Mode::ScottieS1, Mode::Robot36, Mode::Pd90] {
            let audio = encode(mode, &test_card(mode), RATE * (1.0 + ppm * 1e-6));
            let p = check(mode, &run(&audio, false, 0.0), 10.0);
            // A transmitter whose clock runs slow (fewer samples a second) sends longer lines.
            assert!((p.slant_ppm - ppm).abs() < 40.0, "{} at {ppm} ppm: corrected {}", mode.name(), p.slant_ppm);
        }
    }
}

/// Mean absolute difference of 8x8 block averages (colour right on average; grain ignored),
/// away from the frame and the bar edges' blur.
fn block_error(p: &Picture, want: &[u8]) -> f64 {
    let (w, h) = (p.width, p.height);
    let (mut sum, mut n) = (0.0, 0.0);
    for by in (8..h - 16).step_by(8) {
        for bx in (16..w - 24).step_by(8) {
            for c in 0..3 {
                let (mut a, mut b) = (0.0, 0.0);
                for y in by..by + 8 {
                    for x in bx..bx + 8 {
                        let i = (y * w + x) * 3 + c;
                        a += p.rgb[i] as f64;
                        b += want[i] as f64;
                    }
                }
                sum += (a - b).abs() / 64.0;
                n += 1.0;
            }
        }
    }
    sum / n
}

#[test]
fn a_noisy_signal_still_decodes() {
    // The signal's amplitude is 0.5 (rms 0.35). Noise rms 0.35 over 6 kHz is about 4 dB SNR in
    // a 2.5 kHz receiver, 0.2 about 9 dB: grainy but plainly readable HF pictures. The fast
    // YUV modes have under 3 samples a pixel, and colour conversion doubles their noise.
    for (mode, noise, limit) in [(Mode::MartinM1, 0.35, 25.0), (Mode::ScottieS2, 0.35, 30.0), (Mode::Pd120, 0.2, 28.0), (Mode::Robot36, 0.2, 28.0)] {
        let audio = encode(mode, &test_card(mode), RATE * (1.0 + 120e-6));
        let events = run(&audio, false, noise);
        let pics = finished(&events);
        assert_eq!(pics.len(), 1, "{}: {events:?}", mode.name());
        let p = pics[0];
        assert!(p.complete && p.rows == mode.height(), "{}: {} rows", mode.name(), p.rows);
        assert!((p.slant_ppm - 120.0).abs() < 40.0 && p.offset_hz.abs() < 10.0, "{}: {} ppm {} Hz", mode.name(), p.slant_ppm, p.offset_hz);
        let e = block_error(p, &test_card(mode));
        assert!(e < limit, "{}: block error {e:.1}", mode.name());
    }
}

#[test]
fn a_noisy_martin_picture_keeps_every_line() {
    // Martin's short sync pulse runs straight on from the VIS stop bit (the same tone), so in
    // noise the first is easily placed 10 ms early: that must not tilt the line timing and lose
    // the pulses after it. Noise rms 0.2: about 9 dB SNR in a 2.5 kHz receiver.
    let mode = Mode::MartinM1;
    let audio = encode(mode, &test_card(mode), RATE);
    for seed in 1..=8u64 {
        let events = run_seeded(&audio, false, 0.2, seed * 7919);
        let pics = finished(&events);
        assert_eq!(pics.len(), 1, "seed {seed}: {events:?}");
        assert!(pics[0].complete && pics[0].rows == mode.height(), "seed {seed}: {} rows", pics[0].rows);
    }
}

/// Mean error of `p`'s rows (but its first and last) against `want`'s from `shift` on: the best
/// of shifts within a row of `near`.
fn aligned_error(p: &Picture, want: &[u8], near: usize) -> (usize, f64) {
    let w = p.width;
    let margin = w / 40;
    (near.saturating_sub(1)..=near + 1)
        .filter(|s| s + p.rows <= p.height)
        .map(|s| {
            let (mut sum, mut n) = (0.0, 0.0);
            for y in 1..p.rows.saturating_sub(1) {
                for x in margin..w - margin {
                    for c in 0..3 {
                        sum += (p.rgb[(y * w + x) * 3 + c] as f64 - want[((y + s) * w + x) * 3 + c] as f64).abs();
                        n += 1.0;
                    }
                }
            }
            (s, sum / n)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("a shift to try")
}

/// The test card sent whole with its VIS code, through the noise the tests below use.
fn with_vis(mode: Mode) -> Picture {
    finished(&run(&encode(mode, &test_card(mode), RATE), false, 0.05))[0].clone()
}

#[test]
fn a_picture_whose_vis_code_is_lost_still_decodes_whole() {
    // Interference over the leader and VIS code (the first 0.91 s): the line rhythm recognises
    // the mode, and the lines already heard are drawn from the picture's first.
    for mode in [Mode::MartinM1, Mode::ScottieS1, Mode::Robot36, Mode::Pd120, Mode::Wraase180] {
        let mut audio = encode(mode, &test_card(mode), RATE);
        audio[..(0.91 * RATE) as usize].fill(0.0);
        let events = run(&audio, false, 0.05);
        assert!(matches!(events.first(), Some(Event::Started(m)) if *m == mode), "{}: {events:?}", mode.name());
        let pics = finished(&events);
        assert_eq!(pics.len(), 1, "{}: {events:?}", mode.name());
        let p = pics[0];
        assert!(p.complete && p.rows == mode.height(), "{}: {} rows", mode.name(), p.rows);
        // As good as the same picture decoded from its VIS code, in the same noise.
        let (shift, mean) = aligned_error(p, &test_card(mode), 0);
        let (_, usual) = aligned_error(&with_vis(mode), &test_card(mode), 0);
        assert!(shift == 0 && mean < usual + 1.5, "{}: shift {shift}, mean error {mean:.1} ({usual:.1} with VIS)", mode.name());
        assert!(p.offset_hz.abs() < 6.0, "{}: offset {:.1}", mode.name(), p.offset_hz);
    }
}

#[test]
fn a_picture_joined_partway_is_drawn_from_its_rhythm() {
    // Tuned in 40% of the way through: drawn from the next whole line, each line in its place.
    for mode in Mode::all().iter().copied() {
        let audio = encode(mode, &test_card(mode), RATE);
        let joined: Vec<f32> = audio[audio.len() * 2 / 5..].iter().copied().chain(vec![0.0; 8 * RATE as usize]).collect();
        let events = run(&joined, false, 0.05);
        assert!(matches!(events.first(), Some(Event::Started(m)) if *m == mode), "{}: {events:?}", mode.name());
        let pics = finished(&events);
        assert_eq!(pics.len(), 1, "{}: {events:?}", mode.name());
        let p = pics[0];
        let left = mode.height() * 3 / 5;
        assert!(!p.complete && p.rows.abs_diff(left) <= 6, "{}: {} rows, {left} left", mode.name(), p.rows);
        let (_, mean) = aligned_error(p, &test_card(mode), mode.height() - p.rows);
        let (_, usual) = aligned_error(&with_vis(mode), &test_card(mode), 0);
        assert!(mean < usual + 2.0, "{}: mean error {mean:.1} ({usual:.1} with VIS)", mode.name());
    }
}

#[test]
fn a_signal_that_fades_keeps_what_arrived() {
    let mode = Mode::MartinM1;
    let mut audio = encode(mode, &test_card(mode), RATE);
    // Gone after about 60% of the image (0.6 s of leader and VIS, then 0.446 s a line).
    let cut = ((0.61 + 150.0 * 0.446446) * RATE) as usize;
    audio.truncate(cut);
    audio.extend(vec![0.0; 12 * RATE as usize]);
    let events = run(&audio, false, 0.02);
    let pics = finished(&events);
    assert_eq!(pics.len(), 1, "{events:?}");
    let p = pics[0];
    assert!(!p.complete);
    assert!((145..=151).contains(&p.rows), "rows {}", p.rows);
    let (mean, _) = error(p, &test_card(mode), 140);
    assert!(mean < 8.0, "mean {mean}");
}

#[test]
fn two_pictures_in_a_row_both_decode() {
    let mode = Mode::Robot36;
    let one = encode(mode, &test_card(mode), RATE);
    let audio: Vec<f32> = one.iter().chain(&vec![0.0; RATE as usize / 2]).chain(&one).copied().collect();
    let events = run(&audio, false, 0.01);
    assert_eq!(finished(&events).len(), 2, "{events:?}");
}

#[test]
fn noise_and_other_signals_make_no_picture() {
    let mut events = run(&vec![0.0; 120 * RATE as usize], false, 0.3);
    // A steady 1900 Hz carrier looks like a VIS leader that never ends.
    let tone: Vec<f32> = (0..30 * RATE as usize).map(|n| (0.5 * (std::f64::consts::TAU * 1900.0 * n as f64 / RATE).sin()) as f32).collect();
    events.extend(run(&tone, false, 0.05));
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_gap_in_the_audio_ends_the_picture() {
    let mode = Mode::ScottieS1;
    let audio = encode(mode, &test_card(mode), RATE);
    let mut d = Decoder::new(false);
    let mut events = d.push(&audio[..audio.len() / 2]);
    assert!(d.receiving() == Some(mode));
    events.extend(d.gap());
    assert!(d.receiving().is_none());
    let pics = finished(&events);
    assert_eq!(pics.len(), 1);
    assert!(!pics[0].complete && pics[0].rows > 100);
    // The live view shows rows as they arrive.
    let mut d = Decoder::new(false);
    d.push(&audio[..audio.len() / 3]);
    let live = d.picture().expect("an image is arriving");
    assert!(live.rows > 60 && live.rows < 100, "rows {}", live.rows);
}

#[test]
fn png_is_written() {
    let mode = Mode::Robot36;
    let p = Picture { mode, width: 320, height: 240, rgb: test_card(mode), rows: 240, complete: true, offset_hz: 0.0, slant_ppm: 0.0 };
    let png = p.png();
    assert_eq!(&png[1..4], b"PNG");
    assert!(png.len() > 100);
}

#[test]
fn the_edge_columns_keep_their_colour() {
    // Beside the pixels are the porch, separators and the next sync: the filter blurs them into
    // the first and last columns, which would tint the picture's edges (most in the Robot modes,
    // whose chroma pixels last under 2 samples).
    for &mode in Mode::all() {
        let (w, h) = (mode.width(), mode.height());
        let image: Vec<u8> = (0..w * h).flat_map(|i| [90 + (i / w * 100 / h) as u8, 140, 220]).collect();
        let events = run(&encode(mode, &image, RATE), false, 0.0);
        let pics = finished(&events);
        assert_eq!(pics.len(), 1, "{}", mode.name());
        let p = &pics[0];
        for x in [0, 1, 2, w - 3, w - 2, w - 1] {
            for c in 0..3 {
                let bias = (4..h - 4).map(|y| p.rgb[(y * w + x) * 3 + c] as f64 - image[(y * w + x) * 3 + c] as f64).sum::<f64>()
                    / (h - 8) as f64;
                assert!(bias.abs() < 16.0, "{}: column {x} channel {c} off by {bias:.1}", mode.name());
            }
        }
    }
}


#[test]
fn the_picture_does_not_depend_on_how_the_audio_is_chunked() {
    // From its VIS code, and joined partway (drawn from what the buffer still holds), in noise.
    let mode = Mode::MartinM2;
    let audio = encode(mode, &test_card(mode), RATE * (1.0 + 80e-6));
    let joined: Vec<f32> = audio[audio.len() / 3..].to_vec();
    for audio in [&audio[..], &joined[..]] {
        let mut noise = Noise(0x5eed);
        let all: Vec<f32> = vec![0f32; RATE as usize].iter().chain(audio).chain(&vec![0f32; 3 * RATE as usize]).map(|x| x + 0.15 * noise.gauss()).collect();
        let decode = |chunk: usize| {
            let mut d = Decoder::new(false);
            let mut events = Vec::new();
            for c in all.chunks(chunk) {
                events.extend(d.push(c));
            }
            events.extend(d.gap());
            let pics: Vec<Picture> = finished(&events).into_iter().cloned().collect();
            assert_eq!(pics.len(), 1, "chunks of {chunk}: {events:?}");
            pics.into_iter().next().expect("a picture")
        };
        let want = decode(3000);
        for chunk in [1, 97, 12000] {
            let p = decode(chunk);
            assert_eq!((p.rows, p.complete), (want.rows, want.complete), "chunks of {chunk}");
            assert!(p.offset_hz == want.offset_hz && p.slant_ppm == want.slant_ppm, "chunks of {chunk}: {} Hz {} ppm", p.offset_hz, p.slant_ppm);
            assert!(p.rgb == want.rgb, "chunks of {chunk}: the picture differs");
        }
    }
}

#[test]
fn a_picture_that_ends_with_the_audio_completes() {
    // No silence after the last line: the gap at the end of the audio flushes the filter.
    for mode in [Mode::MartinM1, Mode::Robot36, Mode::Pd120] {
        let audio = encode(mode, &test_card(mode), RATE);
        let mut d = Decoder::new(false);
        let mut events = Vec::new();
        for c in audio.chunks(3000) {
            events.extend(d.push(c));
        }
        events.extend(d.gap());
        check(mode, &events, 8.0);
    }
}

#[test]
fn a_new_vis_code_partway_through_a_picture_starts_the_new_one() {
    // The sender stops a Martin M1 picture 40% of the way through and sends a Scottie S1 one.
    let (first, second) = (Mode::MartinM1, Mode::ScottieS1);
    let mut audio = encode(first, &test_card(first), RATE);
    audio.truncate(((0.61 + 102.0 * 0.446446) * RATE) as usize);
    audio.extend(encode(second, &test_card(second), RATE));
    let events = run(&audio, false, 0.05);
    let pics = finished(&events);
    assert!(matches!(events.first(), Some(Event::Started(m)) if *m == first), "{events:?}");
    assert_eq!(pics.len(), 2, "{events:?}");
    assert!(pics[0].mode == first && !pics[0].complete && pics[0].rows.abs_diff(102) <= 3, "{} rows", pics[0].rows);
    let (mean, _) = error(pics[0], &test_card(first), 95);
    assert!(mean < 8.0, "mean {mean}");
    assert!(pics[1].mode == second && pics[1].complete, "{events:?}");
    check(second, &events[events.len() - 2..], 8.0);
}

#[test]
fn loud_and_broken_audio_is_taken_in_stride() {
    let mode = Mode::Robot36;
    let audio = encode(mode, &test_card(mode), RATE);
    // Far over full scale: frequency is all that matters.
    for gain in [1e3f32, 1e9] {
        let loud: Vec<f32> = audio.iter().map(|x| x * gain).collect();
        check(mode, &run(&loud, false, 0.0), 8.0);
    }
    // Past any real level it's clipped (and distorted), but nothing overflows.
    let absurd: Vec<f32> = audio.iter().map(|x| x * 1e30).collect();
    assert!(finished(&run(&absurd, false, 0.0)).iter().all(|p| p.mode == mode));
    // Non-finite and empty input neither panics nor makes a picture.
    let mut d = Decoder::new(false);
    let mut events = d.push(&[]);
    for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, f32::MIN_POSITIVE] {
        events.extend(d.push(&vec![x; 3 * RATE as usize]));
        events.extend(d.push(&[]));
    }
    events.extend(d.gap());
    events.extend(d.gap());
    assert!(events.is_empty(), "{events:?}");
    // And a picture right after decodes.
    let mut events = d.push(&audio);
    events.extend(d.push(&vec![0.0; RATE as usize]));
    check(mode, &events, 8.0);
}

#[test]
fn a_picture_joined_in_noise_is_tuned_on_its_sync_pulses() {
    // In noise the frequency over a sync pulse is pulled towards the middle of the band (tens of
    // hertz at about 5 dB SNR, for Martin's short pulses): where the sync tone is strongest isn't.
    for mode in [Mode::MartinM1, Mode::ScottieS1, Mode::Robot36, Mode::Pd120] {
        let audio = encode_mapped(mode, &test_card(mode), RATE, |f| f + 20.0);
        let joined: Vec<f32> = audio[audio.len() * 3 / 10..].iter().copied().chain(vec![0.0; 8 * RATE as usize]).collect();
        for seed in 1..=4u64 {
            let events = run_seeded(&joined, false, 0.3, seed * 7919);
            let pics = finished(&events);
            assert_eq!(pics.len(), 1, "{} seed {seed}: {events:?}", mode.name());
            let p = pics[0];
            assert!(p.rows.abs_diff(mode.height() * 7 / 10) <= 6, "{} seed {seed}: {} rows", mode.name(), p.rows);
            assert!((p.offset_hz - 20.0).abs() < 12.0, "{} seed {seed}: tuned {:.1} Hz off", mode.name(), p.offset_hz - 20.0);
        }
    }
}

use qso_ftx::wspr::{decode, encode, valid_message};
use std::time::Instant;

const RATE: usize = 12_000;
const SLOT: usize = RATE * 120;
const WAVE: usize = 162 * 8192;

fn white_noise(seed: u32, rms: f32) -> Vec<f32> {
    let mut state = seed;
    (0..SLOT)
        .map(|_| {
            // The sum of 12 independent uniforms approximates a normal variate.
            let mut total = -6.0;
            for _ in 0..12 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                total += (state >> 8) as f32 / 16_777_216.0;
            }
            total * rms
        })
        .collect()
}

#[test]
fn validates_type_one_station_fields() {
    for call in ["K1ABC", "W9X", "VA3ABC", "9A1ABC"] {
        assert!(valid_message(call, "FN42", 37), "{call}");
    }
    assert!(valid_message(" k1abc ", " fn42aa ", 0));
    assert!(!valid_message("K1ABC/P", "FN42", 37));
    assert!(!valid_message("K1AB1", "FN42", 37));
    assert!(!valid_message("K1ABC", "FN42", 1));
    assert!(!valid_message("K1ABC", "FN42YY", 37));
    assert!(!valid_message("K1ABC", "SN42", 37));
    assert!(!valid_message("K1ABC", "", 37));
    assert!(encode("K1ABC", "FN42", 37, 1500.0, f64::NAN).is_none());
    assert!(encode("K1ABC", "FN42", 37, 6000.0, RATE as f64).is_none());
    assert_eq!(
        encode("K1ABC", "FN42", 37, 1500.0, RATE as f64)
            .unwrap()
            .len(),
        WAVE
    );
    assert_eq!(
        encode("K1ABC", "FN42", 37, 1500.0, 48_000.0).unwrap().len(),
        4 * WAVE
    );
}

/// The beacon fades in and out over 10 ms (a raised cosine): no step at either end.
#[test]
fn beacon_ramps_up_and_down() {
    let a = encode("K1ABC", "FN42", 37, 1500.0, RATE as f64).unwrap();
    let ramp = RATE / 100;
    let peak = |s: &[f32]| s.iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!(a[0].abs() < 0.001 && a[a.len() - 1].abs() < 0.001);
    assert!(peak(&a[..ramp / 10]) < 0.03, "{}", peak(&a[..ramp / 10]));
    assert!(peak(&a[a.len() - ramp / 10..]) < 0.03);
    assert!(peak(&a[ramp..2 * ramp]) > 0.75, "full amplitude after the ramp");
}

fn mix(slot: &mut [f32], call: &str, grid: &str, dbm: i32, hz: f64, start: f64, gain: f32) {
    let audio = encode(call, grid, dbm, hz, RATE as f64).unwrap();
    let start = (start * RATE as f64).round() as usize;
    for (dst, src) in slot[start..].iter_mut().zip(audio) {
        *dst += src * gain;
    }
}

#[test]
fn receives_two_beacons_in_one_noisy_slot() {
    let mut slot = white_noise(0x291d, 0.12);
    mix(&mut slot, "K1ABC", "FN42aa", 37, 1458.97, 1.07, 0.052);
    mix(&mut slot, "VA3XYZ", "EN92", 13, 1572.2, 1.92, 0.0054);
    let start = Instant::now();
    let spots = decode(&slot);
    eprintln!("{:?} in {:?}", spots, start.elapsed());
    assert_eq!(spots.len(), 2, "{spots:?}");
    assert_eq!(
        (&spots[0].call[..], &spots[0].grid[..], spots[0].dbm),
        ("K1ABC", "FN42", 37)
    );
    assert_eq!(
        (&spots[1].call[..], &spots[1].grid[..], spots[1].dbm),
        ("VA3XYZ", "EN92", 13)
    );
    assert!((spots[0].hz - 1458.97).abs() < 0.2, "{spots:?}");
    assert!((spots[1].hz - 1572.2).abs() < 0.2, "{spots:?}");
    assert!((spots[0].dt - 0.07).abs() < 0.2, "{spots:?}");
    assert!((spots[1].dt - 0.92).abs() < 0.2, "{spots:?}");
}

#[test]
fn rejects_incomplete_silent_and_noise_only_slots() {
    assert!(decode(&[]).is_empty());
    assert!(decode(&vec![0.0; SLOT]).is_empty());
    for seed in [42, 95, 981] {
        assert!(decode(&white_noise(seed, 0.12)).is_empty(), "seed {seed}");
    }
}

#[test]
#[ignore = "requires standalone WSJT-X wsprd via QSO_STUDIO_WSPRD"]
fn wsprd_decodes_native_waveform() {
    let program = std::env::var_os("QSO_STUDIO_WSPRD").expect("path to wsprd");
    let temp = std::env::temp_dir().join(format!("qso-wsprd-{}", std::process::id()));
    std::fs::create_dir(&temp).unwrap();
    let filename = "260101_1200.wav";
    let mut slot = white_noise(0x291d, 0.12);
    mix(&mut slot, "K1ABC", "FN42aa", 37, 1458.97, 1.07, 0.052);
    mix(&mut slot, "VA3XYZ", "EN92", 13, 1572.2, 1.92, 0.0054);
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + 2 * SLOT as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend(1_u16.to_le_bytes());
    wav.extend(1_u16.to_le_bytes());
    wav.extend((RATE as u32).to_le_bytes());
    wav.extend((2 * RATE as u32).to_le_bytes());
    wav.extend(2_u16.to_le_bytes());
    wav.extend(16_u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((2 * SLOT as u32).to_le_bytes());
    for x in slot {
        wav.extend(((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(temp.join(filename), wav).unwrap();
    let output = std::process::Command::new(program)
        .current_dir(&temp)
        .arg(filename)
        .output();
    std::fs::remove_dir_all(&temp).unwrap();
    let output = output.unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("{stdout}{stderr}");
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("K1ABC FN42 37"), "{stdout}");
    assert!(stdout.contains("VA3XYZ EN92 13"), "{stdout}");
}

#[test]
#[ignore = "requires the official WSJT-X WSPR example via QSO_STUDIO_WSPR_SAMPLE"]
fn receives_wsjt_x_wspr_example() {
    // https://sourceforge.net/projects/wsjt/files/samples/WSPR/150426_0918.wav/
    let path = std::env::var_os("QSO_STUDIO_WSPR_SAMPLE").expect("path to 150426_0918.wav");
    let wave = std::fs::read(path).unwrap();
    assert_eq!(wave.len(), 44 + 2 * SLOT);
    assert_eq!(&wave[0..4], b"RIFF");
    assert_eq!(&wave[8..16], b"WAVEfmt ");
    assert_eq!(
        &wave[20..36],
        &[1, 0, 1, 0, 224, 46, 0, 0, 192, 93, 0, 0, 2, 0, 16, 0]
    );
    assert_eq!(&wave[36..40], b"data");
    let samples: Vec<_> = wave[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&bytes| f32::from(i16::from_le_bytes(bytes)) / 32768.0)
        .collect();
    let start = Instant::now();
    let decoded = decode(&samples);
    eprintln!("{decoded:?} in {:?}", start.elapsed());
    // Seven of these are recovered in the initial search. W3BI is recovered
    // after subtracting other beacons. The reference decoder also finds G8VDQ.
    for (call, grid, dbm) in [
        ("ND6P", "DM04", 30),
        ("W5BIT", "EL09", 17),
        ("WD4LHT", "EL89", 30),
        ("NM7J", "DM26", 30),
        ("KI7CI", "DM09", 37),
        ("DJ6OL", "JO52", 37),
        ("W3HH", "EL89", 30),
        ("W3BI", "FN20", 30),
    ] {
        assert!(
            decoded
                .iter()
                .any(|s| s.call == call && s.grid == grid && s.dbm == dbm),
            "{call} absent"
        );
    }
}

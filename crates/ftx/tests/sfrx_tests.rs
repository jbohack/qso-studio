//! Optional interoperability test using the standalone WSJT-X programs.
//! Generate with sfoxsim 775 0.2 AW K1JT 2 2 1 0 1 -8, set QSO_STUDIO_SFRX_WAV
//! to the resulting PCM WAV and QSOSTUDIO_SFRX to the absolute decoder path.
use qso_ftx::sfrx::Sfrx;
use std::{env, fs, path::PathBuf};

#[test]
#[ignore = "requires the external WSJT-X sfrx program and sfoxsim recording"]
fn decodes_superfox_from_a_normal_ft8_capture_and_removes_scratch() {
    let file = fs::read(env::var_os("QSO_STUDIO_SFRX_WAV").unwrap()).unwrap();
    assert_eq!(file.len(), 360_044);
    let samples: Vec<_> = file[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .take(166_800)
        .map(|b| i16::from_le_bytes(*b) as f32 / 32767.0)
        .collect();
    let parent = env::temp_dir().join(format!("qso-sfrx-test-{}", std::process::id()));
    fs::create_dir(&parent).unwrap();
    let exe = PathBuf::from(env::var_os("QSOSTUDIO_SFRX").unwrap());
    let decoder = Sfrx::new(&exe, parent.clone()).unwrap();
    assert!(decoder.decode("261212_120015", &samples).is_none());
    let rows = decoder.decode("261212_120000", &samples);
    fs::remove_dir(parent).expect("empty directory after decoding");
    let rows = rows.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        [
            "W0AAA K1JT RR73",
            "W1BBB K1JT RR73",
            "W5FFF K1JT -18",
            "W6GGG K1JT -15",
            "CQ K1JT",
        ]
    );
    assert!(rows.iter().all(|r| (r.freq - 775).abs() <= 2));
}

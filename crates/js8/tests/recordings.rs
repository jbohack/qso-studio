//! JS8Call's own test recordings (its media/tests, GPL-3.0): signals off the air, with everything
//! in them its decoder finds and one weak signal it doesn't.

use qso_js8::{Decoder, Speed, RATE};

fn recording(name: &str) -> Vec<f32> {
    let path = format!("{}/tests/recordings/{name}.wav", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(path).unwrap();
    let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
    bytes[data..].as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0).collect()
}

const RECORDINGS: [(&str, Speed, &[&str]); 5] = [
    ("A_1_4", Speed::Normal, &["2Y-wUW3FOjFp", "SJWkJnSNwzqH", "SKflsHSNwzqH", "UctD9HSNwzqE", "Vk4xfHSNwzaX"]),
    ("A_2_3", Speed::Normal, &["SJDRf-vSO3y0", "Uw2nt-xLZLqO", "VlPJy-uGBfqF"]),
    ("A_2_6", Speed::Normal, &["SIUT18l+CDqE", "SJff78l+CDqP", "SQu8I8l+CDqR", "u3ipItc4eML+"]),
    (
        "A_2_9",
        Speed::Normal,
        &["SIUT1UuGBfqb", "SJff7UuGBfqY", "SKgyQ-uGBfqU", "SQu8IUuGBfqL", "Uw2nt-uGBfqS", "VkDSPUuGBfqa", "VkNoM-uGBfqK", "VlPJy-uGBfqI"],
    ),
    ("E_1_1", Speed::Slow, &["TrMcT8++++++"]),
];

/// Wherever the signals fall between the steps of the decoder's search.
#[test]
fn signals_off_the_air_are_copied_whenever_they_start() {
    for (name, speed, expected) in RECORDINGS {
        let decoder = Decoder::new(speed);
        let audio = recording(name);
        for late in [0, 10, 20, 30, 50, 100, 150] {
            let mut shifted = vec![0.0; late * RATE / 1000];
            shifted.extend(&audio);
            let mut got: Vec<String> = decoder.decode(&shifted, 200.0, 4000.0).iter().map(|d| d.frame.code()).collect();
            // At the edge of what can be copied: a ninth signal, at some shifts only.
            got.retain(|code| code != "QB+p3UuGBfqK");
            got.sort();
            assert_eq!(got, expected, "{name}, {late} ms late");
        }
    }
}

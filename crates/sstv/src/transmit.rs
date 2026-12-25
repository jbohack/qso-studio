//! Reading the picture to send, and the audio a transmitter plays.

use crate::encode::{encode, encode_mapped};
use crate::mode::Mode;
use crate::MIRROR_HZ;

/// The tones' peak level, as FT8's and WSPR's: the output attenuation sets the drive.
const LEVEL: f32 = 0.8;
/// A raised-cosine ramp at each end, as for FT8 and WSPR: a step would splatter (key clicks).
const RAMP_SECONDS: f64 = 0.010;

/// An 8-bit RGB picture of exactly `width` × `height` from PNG bytes (any PNG colour type; alpha
/// is composited onto black). None for anything else, without allocating for a wrong size.
pub fn read_png(bytes: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width as usize != width || info.height as usize != height || info.is_animated() {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    if frame.bit_depth != png::BitDepth::Eight || frame.width as usize != width || frame.height as usize != height {
        return None;
    }
    let channels = match frame.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let row = &buf[y * frame.line_size..][..width * channels];
        for px in row.chunks_exact(channels) {
            let (colour, alpha) = match channels {
                1 => ([px[0]; 3], 255),
                2 => ([px[0]; 3], px[1]),
                3 => ([px[0], px[1], px[2]], 255),
                _ => ([px[0], px[1], px[2]], px[3]),
            };
            rgb.extend(colour.map(|c| ((c as u32 * alpha as u32 + 127) / 255) as u8));
        }
    }
    Some(rgb)
}

/// The audio for sending `rgb` in `mode` at `rate`, scaled by `gain`, with ramped ends. `mirror`:
/// for a lower-sideband frequency sent on a USB dial `MIRROR_HZ` below it.
pub fn transmission(mode: Mode, rgb: &[u8], rate: f64, mirror: bool, gain: f32) -> Vec<f32> {
    let mut audio = if mirror {
        encode_mapped(mode, rgb, rate, |f| MIRROR_HZ - f)
    } else {
        encode(mode, rgb, rate)
    };
    // The encoder's peak is 0.5.
    let scale = 2.0 * LEVEL * gain;
    for x in &mut audio {
        *x *= scale;
    }
    let ramp = ((RAMP_SECONDS * rate).round() as usize).min(audio.len() / 2);
    let len = audio.len();
    for i in 0..ramp {
        let g = (0.5 - 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / ramp as f64).cos()) as f32;
        audio[i] *= g;
        audio[len - 1 - i] *= g;
    }
    audio
}

/// How long sending a picture in `mode` keys the transmitter: the VIS code (0.91 s) and the
/// picture.
pub fn seconds(mode: Mode) -> f64 {
    0.910 + mode.duration()
}

/// The highest audio tone a transmission uses: white (2300 Hz), or the VIS code's 1100 Hz
/// mirrored (2400 Hz) for lower sideband.
pub fn highest_tone(mirror: bool) -> f64 {
    if mirror {
        MIRROR_HZ - 1100.0
    } else {
        2300.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_card, Decoder, Event};

    fn png(width: usize, height: usize, colour: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width as u32, height as u32);
        enc.set_color(colour);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    #[test]
    fn pngs_are_read_at_the_exact_size_only() {
        let rgba: Vec<u8> = (0..4 * 3).flat_map(|i| [i as u8 * 10, 100, 200, 255]).collect();
        let rgb = read_png(&png(4, 3, png::ColorType::Rgba, &rgba), 4, 3).unwrap();
        assert_eq!(&rgb[..6], &[0, 100, 200, 10, 100, 200]);
        assert!(read_png(&png(4, 3, png::ColorType::Rgba, &rgba), 4, 4).is_none());
        assert!(read_png(b"not a png", 4, 3).is_none());
        // Transparent pixels are black; grey is spread to all three channels.
        let half = read_png(&png(1, 1, png::ColorType::Rgba, &[200, 200, 200, 0]), 1, 1).unwrap();
        assert_eq!(half, [0, 0, 0]);
        let grey = read_png(&png(2, 1, png::ColorType::Grayscale, &[7, 9]), 2, 1).unwrap();
        assert_eq!(grey, [7, 7, 7, 9, 9, 9]);
    }

    #[test]
    fn a_transmission_is_bounded_ramped_and_decodes_on_either_sideband() {
        let mode = Mode::Robot36;
        for mirror in [false, true] {
            let audio = transmission(mode, &test_card(mode), 48_000.0, mirror, 1.0);
            assert!((audio.len() as f64 / 48_000.0 - seconds(mode)).abs() < 0.01);
            let peak = audio.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!(peak <= LEVEL + 1e-4 && peak > LEVEL - 0.01, "{peak}");
            assert!(audio[0].abs() < 0.01 && audio[audio.len() - 1].abs() < 0.01, "ramped ends");
            // Played at 48 kHz, heard at 12 kHz.
            let heard: Vec<f32> = audio.as_chunks::<4>().0.iter().map(|c| c.iter().sum::<f32>() / 4.0).collect();
            let mut decoder = Decoder::new(mirror);
            let mut events = decoder.push(&vec![0.0; 12_000]);
            events.extend(decoder.push(&heard));
            events.extend(decoder.push(&vec![0.0; 24_000]));
            assert!(events.iter().any(|e| matches!(e, Event::Finished(p) if p.complete && p.mode == mode)), "{mirror}: {events:?}");
        }
    }
}

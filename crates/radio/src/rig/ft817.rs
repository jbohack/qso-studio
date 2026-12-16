//! Yaesu FT-817, FT-818, FT-857 and FT-897: five-byte binary commands (four parameter bytes,
//! then the command), answers of a fixed length with no end marker.
//!
//! The dial has 10 Hz steps. DIG mode is used for data (menu DIG MODE: USER-U).

use super::{Meters, Port, Protocol};
use std::time::Duration;

const WAIT: Duration = Duration::from_millis(400);

pub struct Ft817;

fn cmd(p: [u8; 4], c: u8) -> Vec<u8> {
    vec![p[0], p[1], p[2], p[3], c]
}

/// Asks and returns exactly `n` bytes (None if fewer came).
fn read(p: &mut dyn Port, c: Vec<u8>, n: usize) -> Option<Vec<u8>> {
    let out = p.ask(&c, WAIT, &move |b: &[u8]| b.len() >= n)?;
    (out.len() >= n).then(|| out[out.len() - n..].to_vec())
}

/// Frequency as 4 BCD bytes, most significant first, in 10 Hz units.
pub fn freq_bcd(hz: u64) -> [u8; 4] {
    let mut n = hz / 10;
    let mut b = [0u8; 4];
    for i in (0..4).rev() {
        let lo = (n % 10) as u8;
        let hi = ((n / 10) % 10) as u8;
        b[i] = hi << 4 | lo;
        n /= 100;
    }
    b
}

pub fn bcd_hz(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, &x| n * 100 + ((x >> 4) as u64) * 10 + (x & 0x0F) as u64) * 10
}

pub fn identify(p: &mut dyn Port) -> Option<(Ft817, String)> {
    let f = Ft817;
    f.read_freq(p)?;
    Some((f, "FT-817/818/857/897".to_string()))
}

impl Protocol for Ft817 {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        // Eight BCD digits of 10 Hz steps reach 999.99 MHz; above that the digits would wrap to
        // another frequency. Nothing is sent instead (the radio tops out at 470 MHz anyway).
        if hz > 999_999_990 {
            return Vec::new();
        }
        cmd(freq_bcd(hz), 0x01)
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        cmd([0; 4], if on { 0x08 } else { 0x88 })
    }

    /// 03: 4 bytes of frequency, then the mode.
    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        let b = read(p, cmd([0; 4], 0x03), 5)?;
        let hz = bcd_hz(&b[..4]);
        (hz > 0 && b[..4].iter().all(|x| x >> 4 <= 9 && x & 0x0F <= 9)).then_some(hz)
    }

    fn set_data_mode(&self, p: &mut dyn Port) {
        p.send(&cmd([0x0A, 0, 0, 0], 0x07)); // DIG
    }

    /// F7, transmit status: bit 7 clear while transmitting, bits 0-3 the power meter (0-15).
    fn read_meters(&self, p: &mut dyn Port) -> Meters {
        match read(p, cmd([0; 4], 0xF7), 1) {
            Some(b) if b[0] & 0x80 == 0 => Meters { po: Some(((b[0] & 0x0F) as i32) * 100 / 15), ..Meters::default() },
            _ => Meters::default(),
        }
    }

    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        read(p, cmd([0; 4], 0xF7), 1).map(|b| b[0] & 0x80 == 0)
    }

    fn reads_own_tx(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::testport::Scripted;
    use super::*;

    #[test]
    fn talks_like_an_ft817() {
        let mut p = Scripted::new(|c| match c {
            [0, 0, 0, 0, 0x03] => vec![0x01, 0x40, 0x74, 0x00, 0x0A],
            [0, 0, 0, 0, 0xF7] => vec![0x0F],
            _ => vec![0x00],
        });
        let (f, name) = identify(&mut p).unwrap();
        assert_eq!(name, "FT-817/818/857/897");
        assert_eq!(f.read_freq(&mut p), Some(14_074_000));
        assert_eq!(f.read_own_tx(&mut p), Some(true));
        assert_eq!(f.read_meters(&mut p).po, Some(100));
        assert_eq!(f.set_freq(14_074_000), vec![0x01, 0x40, 0x74, 0x00, 0x01]);
        assert_eq!(f.set_freq(7_074_500), vec![0x00, 0x70, 0x74, 0x50, 0x01]);
        assert!(f.set_freq(1_296_000_000).is_empty());
        assert_eq!(f.ptt(true), vec![0, 0, 0, 0, 0x08]);
        assert_eq!(f.ptt(false), vec![0, 0, 0, 0, 0x88]);
    }

    #[test]
    fn silence_is_no_radio() {
        let mut p = Scripted::new(|_| Vec::new());
        assert!(identify(&mut p).is_none());
        let mut p = Scripted::new(|_| b"?;?;?;".to_vec()); // not BCD
        assert!(identify(&mut p).is_none());
    }
}

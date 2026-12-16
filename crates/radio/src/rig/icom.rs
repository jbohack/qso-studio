//! Icom CI-V (binary frames: FE FE <to> <from> <command> [sub-command] [data] FD): IC-7300,
//! IC-7610, IC-705, IC-9700, IC-905, IC-7100, IC-7851, IC-7600, IC-7410, IC-9100, IC-7200,
//! IC-7000, IC-718, IC-746/756…. (Xiegu radios speak a CI-V of their own: Hamlib knows it.)
//!
//! QSO Studio is controller E0. Each radio has an address (the IC-7300's is 94); left blank, it's
//! found by asking the bus (address 00) for the radio's ID.
//!
//! On a CI-V jack every frame sent is heard back (echo): frames from E0 are skipped, and only
//! frames addressed to E0 from the radio count. Frames a radio sends by itself (CI-V Transceive)
//! go to address 00 and are skipped too.

use super::{Meters, Port, Protocol, TuneStart, Tuner};
use std::time::Duration;

const ME: u8 = 0xE0;
const BROADCAST: u8 = 0x00;
const ACK: u8 = 0xFB;
const NAK: u8 = 0xFA;
/// The jam code a device puts on the bus when two frames collide: nothing it spoiled is valid.
const JAM: u8 = 0xFC;
const WAIT: Duration = Duration::from_millis(400);

pub struct Icom {
    pub addr: u8,
    pub name: String,
    max_watts: f64,
}

/// Default CI-V addresses (as each radio ships), with the model and its full power.
const MODELS: &[(u8, &str, f64)] = &[
    (0x48, "IC-706", 100.0),
    (0x4E, "IC-706MKII", 100.0),
    (0x56, "IC-746", 100.0),
    (0x58, "IC-706MKIIG", 100.0),
    (0x5C, "IC-756PRO", 100.0),
    (0x5E, "IC-718", 100.0),
    (0x64, "IC-756PROII", 100.0),
    (0x66, "IC-746PRO", 100.0),
    (0x68, "IC-703", 10.0),
    (0x6A, "IC-7800", 200.0),
    (0x6E, "IC-756PROIII", 100.0),
    (0x70, "IC-7000", 100.0),
    (0x74, "IC-7700", 200.0),
    (0x76, "IC-7200", 100.0),
    (0x7A, "IC-7600", 100.0),
    (0x7C, "IC-9100", 100.0),
    (0x80, "IC-7410", 100.0),
    (0x88, "IC-7100", 100.0),
    (0x8E, "IC-7851", 200.0),
    (0x94, "IC-7300", 100.0),
    (0x98, "IC-7610", 100.0),
    (0xA2, "IC-9700", 100.0),
    (0xA4, "IC-705", 10.0),
    (0xAC, "IC-905", 10.0),
];

/// QSO Studio knows this model (Hamlib's name, "IC-7300") and speaks CI-V to it directly.
pub fn is_known(model: &str) -> bool {
    MODELS.iter().any(|m| m.1.eq_ignore_ascii_case(model))
}

impl Icom {
    pub fn new(addr: u8) -> Icom {
        let (name, max_watts) = MODELS
            .iter()
            .find(|m| m.0 == addr)
            .map(|m| (m.1.to_string(), m.2))
            .unwrap_or_else(|| (format!("Icom (CI-V {addr:02X})"), 100.0));
        Icom { addr, name, max_watts }
    }

    fn frame(&self, body: &[u8]) -> Vec<u8> {
        frame(self.addr, body)
    }

    /// Asks `body` (command, sub-command…) and returns the answer's data after `strip` bytes
    /// (the echoed command and sub-command). None: no answer, or refused (NAK). A frame spoiled
    /// by a collision on the bus (the jam code FC) is asked again once.
    fn query(&self, p: &mut dyn Port, body: &[u8], strip: usize) -> Option<Vec<u8>> {
        let (addr, want) = (self.addr, body[..strip].to_vec());
        for _ in 0..2 {
            let w = want.clone();
            let done = move |buf: &[u8]| reply(buf, Some(addr), &w).is_some() || collided(buf);
            let out = p.ask(&self.frame(body), WAIT, &done)?;
            match reply(&out, Some(self.addr), &body[..strip]) {
                Some(Answer::Data(d)) => return Some(d),
                Some(_) => return None,
                None if collided(&out) => continue,
                None => return None,
            }
        }
        None
    }

    /// Sends a setting and waits for the radio's OK. False if it refused or didn't answer. A
    /// frame spoiled by a collision on the bus is sent again once.
    fn set(&self, p: &mut dyn Port, body: &[u8]) -> bool {
        let addr = self.addr;
        for _ in 0..2 {
            let done = move |buf: &[u8]| matches!(reply(buf, Some(addr), &[]), Some(Answer::Ack | Answer::Nak)) || collided(buf);
            let Some(out) = p.ask(&self.frame(body), WAIT, &done) else { return false };
            match reply(&out, Some(self.addr), &[]) {
                Some(a) => return a == Answer::Ack,
                None if collided(&out) => continue,
                None => return false,
            }
        }
        false
    }

    /// A 0-255 level or meter, as 2 BCD bytes ("02 55").
    fn level(&self, p: &mut dyn Port, cmd: u8, sub: u8) -> Option<u32> {
        let d = self.query(p, &[cmd, sub], 2)?;
        (d.len() >= 2).then(|| bcd_be(&d[..2]))
    }
}

/// Whether a collision's jam code is in what came back (outside the frames' own preamble).
fn collided(buf: &[u8]) -> bool {
    buf.contains(&JAM)
}

pub fn frame(to: u8, body: &[u8]) -> Vec<u8> {
    let mut f = vec![0xFE, 0xFE, to, ME];
    f.extend_from_slice(body);
    f.push(0xFD);
    f
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The data after the echoed command bytes.
    Data(Vec<u8>),
    Ack,
    Nak,
}

/// The radio's answer in `buf`: a frame to E0 from `from` (any radio when None) whose command
/// starts with `cmd` (or an OK / refusal when `cmd` is empty, or a refusal to anything), and the
/// radio's address.
pub fn reply(buf: &[u8], from: Option<u8>, cmd: &[u8]) -> Option<Answer> {
    reply_from(buf, from, cmd).map(|(a, _)| a)
}

fn reply_from(buf: &[u8], from: Option<u8>, cmd: &[u8]) -> Option<(Answer, u8)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] != 0xFE || buf[i + 1] != 0xFE {
            i += 1;
            continue;
        }
        // Skip extra preamble bytes, then read up to FD.
        let mut s = i + 2;
        while s < buf.len() && buf[s] == 0xFE {
            s += 1;
        }
        let len = buf[s..].iter().position(|&b| matches!(b, 0xFD | JAM))?;
        if buf[s + len] == JAM {
            i = s + len + 1;
            continue;
        }
        let f = &buf[s..s + len];
        i = s + len + 1;
        if f.len() < 3 || f[0] != ME || f[1] == ME || from.is_some_and(|a| a != f[1]) {
            continue; // not for us, our own echo, or another radio
        }
        let body = &f[2..];
        match body[0] {
            ACK if cmd.is_empty() => return Some((Answer::Ack, f[1])),
            NAK => return Some((Answer::Nak, f[1])),
            _ if !cmd.is_empty() && body.starts_with(cmd) => return Some((Answer::Data(body[cmd.len()..].to_vec()), f[1])),
            _ => {}
        }
    }
    None
}

/// BCD, least significant byte first (frequencies): [00 40 07 14 00] -> 14074000.
pub fn bcd_le(b: &[u8]) -> u64 {
    b.iter().rev().fold(0, |n, &x| n * 100 + ((x >> 4) as u64) * 10 + (x & 0x0F) as u64)
}

/// BCD, most significant byte first (levels and meters): [02 55] -> 255.
pub fn bcd_be(b: &[u8]) -> u32 {
    b.iter().fold(0, |n, &x| n * 100 + ((x >> 4) as u32) * 10 + (x & 0x0F) as u32)
}

pub fn freq_bcd(hz: u64) -> Vec<u8> {
    let bytes = if hz >= 10_000_000_000 { 6 } else { 5 };
    let mut v = Vec::with_capacity(bytes);
    let mut n = hz;
    for _ in 0..bytes {
        let lo = (n % 10) as u8;
        let hi = ((n / 10) % 10) as u8;
        v.push(hi << 4 | lo);
        n /= 100;
    }
    v
}

/// Straight lines between (meter reading, value) points.
fn scale(v: u32, points: &[(u32, f64)]) -> f64 {
    let v = v as f64;
    for w in points.windows(2) {
        let ((x0, y0), (x1, y1)) = ((w[0].0 as f64, w[0].1), (w[1].0 as f64, w[1].1));
        if v <= x1 {
            return y0 + (v - x0).max(0.0) * (y1 - y0) / (x1 - x0);
        }
    }
    points.last().map(|p| p.1).unwrap_or(0.0)
}

/// The SWR meter (IC-7300 scale: 0 = 1.0, 48 = 1.5, 80 = 2.0, 120 = 3.0).
pub fn swr(v: u32) -> f64 {
    scale(v, &[(0, 1.0), (48, 1.5), (80, 2.0), (120, 3.0), (255, 9.9)])
}

/// The power meter as % of full power (0 = 0, 143 = 50 %, 213 = 100 %).
pub fn po_percent(v: u32) -> i32 {
    scale(v, &[(0, 0.0), (143, 50.0), (213, 100.0), (255, 120.0)]).round().min(100.0) as i32
}

pub fn identify(p: &mut dyn Port, addr: Option<u8>) -> Option<(Icom, String)> {
    let addr = match addr {
        Some(a) => a,
        None => find_address(p)?,
    };
    let rig = Icom::new(addr);
    rig.read_freq(p)?;
    let name = rig.name.clone();
    Some((rig, name))
}

/// Asks the bus for the radio's ID (19 00), then its dial (03), and takes the address it answers from.
fn find_address(p: &mut dyn Port) -> Option<u8> {
    for body in [&[0x19u8, 0x00][..], &[0x03][..]] {
        let want = body.to_vec();
        let done = move |buf: &[u8]| reply(buf, None, &want).is_some();
        let out = p.ask(&frame(BROADCAST, body), WAIT, &done)?;
        if let Some((Answer::Data(_), from)) = reply_from(&out, None, body) {
            return Some(from);
        }
    }
    None
}

impl Protocol for Icom {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        let mut body = vec![0x05];
        body.extend(freq_bcd(hz));
        self.frame(&body)
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        self.frame(&[0x1C, 0x00, on as u8])
    }

    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        let d = self.query(p, &[0x03], 1)?;
        (d.len() >= 5).then(|| bcd_le(&d))
    }

    /// USB with DATA on, filter 1 (the widest): one command (26) on newer radios; mode (06)
    /// then DATA (1A 06) on older ones; plain USB on radios without a data mode.
    fn set_data_mode(&self, p: &mut dyn Port) {
        // The dial frame sent just before (no answer awaited) is answered OK too. Taken first:
        // left for 26 to find, an older radio's refusal of 26 would pass for its OK and the
        // fallback be skipped.
        let addr = self.addr;
        p.listen(WAIT, &move |buf: &[u8]| matches!(reply(buf, Some(addr), &[]), Some(Answer::Ack | Answer::Nak)));
        if self.set(p, &[0x26, 0x00, 0x01, 0x01, 0x01]) {
            return;
        }
        self.set(p, &[0x06, 0x01, 0x01]);
        self.set(p, &[0x1A, 0x06, 0x01, 0x01]);
    }

    fn read_power(&self, p: &mut dyn Port) -> Option<i32> {
        let v = self.level(p, 0x14, 0x0A)?;
        Some((v as f64 / 255.0 * self.max_watts).round() as i32)
    }

    fn read_meters(&self, p: &mut dyn Port) -> Meters {
        let swr = self.level(p, 0x15, 0x12).map(swr);
        let po = self.level(p, 0x15, 0x11).map(po_percent);
        let alc = self.level(p, 0x15, 0x13).map(|v| (v * 100 / 255) as i32);
        Meters { po, alc, swr }
    }

    /// 1C 01: 00 off, 01 on, 02 tuning.
    fn read_tuner(&self, p: &mut dyn Port) -> Option<Tuner> {
        let d = self.query(p, &[0x1C, 0x01], 2)?;
        Some(match d.first()? {
            0 => Tuner::Off,
            2 => Tuner::Tuning,
            _ => Tuner::On,
        })
    }

    fn reads_tuner(&self) -> bool {
        true
    }

    fn start_tune(&self, p: &mut dyn Port) -> TuneStart {
        if self.set(p, &[0x1C, 0x01, 0x02]) {
            TuneStart::Started
        } else {
            TuneStart::Refused
        }
    }

    /// 1C 00: 00 receiving, 01 transmitting.
    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        let d = self.query(p, &[0x1C, 0x00], 2)?;
        match d.first()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn reads_own_tx(&self) -> bool {
        true
    }

    fn resends_lost_unkey(&self) -> bool {
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::testport::Scripted;
    use super::*;

    /// An IC-7300 at 94 on 14.074 MHz, echoing everything as a CI-V jack does.
    pub fn ic7300(cmd: &[u8]) -> Vec<u8> {
        let mut out = cmd.to_vec(); // the echo
        if cmd.len() < 6 || cmd[..2] != [0xFE, 0xFE] || cmd[3] != ME || (cmd[2] != 0x94 && cmd[2] != BROADCAST) {
            return Vec::new(); // not CI-V ("ID;"): ignored
        }
        let body = &cmd[4..cmd.len() - 1];
        let answer: Vec<u8> = match body {
            [0x19, 0x00] => vec![0x19, 0x00, 0x94],
            [0x03] => vec![0x03, 0x00, 0x40, 0x07, 0x14, 0x00],
            [0x14, 0x0A] => vec![0x14, 0x0A, 0x01, 0x28],
            [0x15, 0x12] => vec![0x15, 0x12, 0x00, 0x48],
            [0x15, 0x11] => vec![0x15, 0x11, 0x02, 0x13],
            [0x15, 0x13] => vec![0x15, 0x13, 0x00, 0x51],
            [0x1C, 0x01] => vec![0x1C, 0x01, 0x01],
            [0x1C, 0x00] => vec![0x1C, 0x00, 0x00],
            [0x26, ..] => vec![ACK],
            [0x1C, 0x01, 0x02] => vec![ACK],
            _ => vec![NAK],
        };
        // A report of its own to everyone (CI-V Transceive), which must be skipped.
        out.extend([0xFE, 0xFE, 0x00, 0x94, 0x00, 0x00, 0x40, 0x07, 0x14, 0x00, 0xFD]);
        out.extend([0xFE, 0xFE, ME, 0x94]);
        out.extend(answer);
        out.push(0xFD);
        out
    }

    #[test]
    fn bcd() {
        assert_eq!(freq_bcd(14_074_000), vec![0x00, 0x40, 0x07, 0x14, 0x00]);
        assert_eq!(bcd_le(&[0x00, 0x40, 0x07, 0x14, 0x00]), 14_074_000);
        assert_eq!(freq_bcd(1_296_174_000), vec![0x00, 0x40, 0x17, 0x96, 0x12]);
        assert_eq!(bcd_le(&freq_bcd(10_368_174_000)), 10_368_174_000);
        assert_eq!(bcd_be(&[0x02, 0x55]), 255);
    }

    /// A radio speaking a smaller CI-V (Xiegu G7250 at A0): no ID (19 00), no data-mode command
    /// (26), no echo. It's still found, from its dial, and put in plain USB.
    #[test]
    fn finds_a_radio_that_wont_say_its_id() {
        let mut p = Scripted::new(|cmd: &[u8]| {
            if cmd.len() < 6 || (cmd[2] != 0xA0 && cmd[2] != BROADCAST) {
                return Vec::new();
            }
            let answer: Vec<u8> = match &cmd[4..cmd.len() - 1] {
                [0x19, 0x00] => return Vec::new(),
                [0x03] => vec![0x03, 0x00, 0x40, 0x07, 0x14, 0x00],
                [0x06, 0x01, 0x01] => vec![ACK],
                _ => vec![NAK],
            };
            let mut out = vec![0xFE, 0xFE, ME, 0xA0];
            out.extend(answer);
            out.push(0xFD);
            out
        });
        let (i, name) = identify(&mut p, None).unwrap();
        assert_eq!((name.as_str(), i.addr), ("Icom (CI-V A0)", 0xA0));
        p.sent.clear();
        i.set_data_mode(&mut p);
        let bodies: Vec<&[u8]> = p.sent.iter().map(|c| &c[4..c.len() - 1]).collect();
        assert_eq!(bodies[..2], [&[0x26, 0x00, 0x01, 0x01, 0x01][..], &[0x06, 0x01, 0x01][..]]);
    }

    #[test]
    fn talks_to_an_ic7300() {
        let mut p = Scripted::new(ic7300);
        let (i, name) = identify(&mut p, None).unwrap();
        assert_eq!((name.as_str(), i.addr), ("IC-7300", 0x94));
        assert_eq!(i.read_freq(&mut p), Some(14_074_000));
        assert_eq!(i.read_power(&mut p), Some(50));
        let m = i.read_meters(&mut p);
        assert_eq!(m.swr, Some(1.5));
        assert_eq!(m.po, Some(100));
        assert_eq!(m.alc, Some(20));
        assert_eq!(i.read_tuner(&mut p), Some(Tuner::On));
        assert_eq!(i.read_own_tx(&mut p), Some(false));
        assert_eq!(i.start_tune(&mut p), TuneStart::Started);
        assert_eq!(i.set_freq(7_074_000), vec![0xFE, 0xFE, 0x94, 0xE0, 0x05, 0x00, 0x40, 0x07, 0x07, 0x00, 0xFD]);
        assert_eq!(i.ptt(true), vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x01, 0xFD]);
        assert_eq!(i.ptt(false), vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x00, 0xFD]);
    }

    /// A collision spoils the first answer (jam code FC): the question is asked again.
    #[test]
    fn a_collision_is_asked_again() {
        let mut jammed = false;
        let mut p = Scripted::new(move |cmd| {
            if !jammed && cmd.len() > 5 && cmd[4] == 0x03 {
                jammed = true;
                return vec![0xFE, 0xFE, 0xFC, 0xFC];
            }
            ic7300(cmd)
        });
        let i = Icom::new(0x94);
        assert_eq!(i.read_freq(&mut p), Some(14_074_000));
        assert_eq!(p.sent.iter().filter(|c| c[4] == 0x03).count(), 2);
        // Even a frame with the right command and leading data isn't usable if jammed.
        assert_eq!(reply(&[0xFE, 0xFE, ME, 0x94, 0x1C, 0, 0, JAM, 0xFD], Some(0x94), &[0x1C, 0]), None);
        // Not an endless loop: asked again once, then given up on.
        let mut p = Scripted::new(|_| vec![0xFC, 0xFC]);
        assert_eq!(i.read_freq(&mut p), None);
        assert_eq!(p.sent.len(), 2);
    }

    #[test]
    fn data_mode_falls_back_on_older_radios() {
        let mut p = Scripted::new(|cmd| {
            let body = &cmd[4..cmd.len() - 1];
            let a = if body[0] == 0x26 { NAK } else { ACK };
            vec![0xFE, 0xFE, ME, 0x88, a, 0xFD]
        });
        Icom::new(0x88).set_data_mode(&mut p);
        let bodies: Vec<Vec<u8>> = p.sent.iter().map(|c| c[4..c.len() - 1].to_vec()).collect();
        assert_eq!(bodies, vec![vec![0x26, 0x00, 0x01, 0x01, 0x01], vec![0x06, 0x01, 0x01], vec![0x1A, 0x06, 0x01, 0x01]]);
    }

    #[test]
    fn a_given_address_and_unknown_models() {
        let mut p = Scripted::new(ic7300);
        assert_eq!(identify(&mut p, Some(0x94)).unwrap().1, "IC-7300");
        assert!(p.sent.iter().all(|c| c[2] == 0x94)); // never asked the bus
        let mut p = Scripted::new(ic7300);
        assert!(identify(&mut p, Some(0x98)).is_none()); // nothing at 98
        assert_eq!(Icom::new(0x42).name, "Icom (CI-V 42)");
    }

    #[test]
    fn meters() {
        assert_eq!(swr(0), 1.0);
        assert_eq!(swr(80), 2.0);
        assert_eq!(swr(120), 3.0);
        assert_eq!(po_percent(0), 0);
        assert_eq!(po_percent(143), 50);
        assert_eq!(po_percent(255), 100);
    }
}

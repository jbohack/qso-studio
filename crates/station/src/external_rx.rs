//! Passive WSJT-X UDP reception. These rows only feed Band Activity.

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

use serde::Serialize;

pub(crate) const PORT_ENV: &str = "QSOSTUDIO_WSJTX_UDP_PORT";
const MAGIC: u32 = 0xadbccbda;
const MAX_ROWS: usize = 200;
const MAX_SENDERS: usize = 8;

#[derive(PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reception {
    mode: &'static str,
    source: String,
    utc_ms: u32,
    snr: i32,
    dt: f64,
    freq: u32,
    dial_hz: Option<u64>,
    message: String,
    low_confidence: bool,
    off_air: bool,
}

enum Message<'a> {
    Status {
        id: &'a str,
        dial_hz: u64,
        mode: &'a str,
    },
    Decode(Reception),
    Close {
        id: &'a str,
    },
}

struct Sender {
    addr: SocketAddr,
    id: String,
    dial_hz: u64,
}

pub(crate) struct ExternalRx {
    socket: UdpSocket,
    pub(crate) port: u16,
    pub(crate) version: u64,
    pub(crate) rows: VecDeque<Reception>,
    senders: VecDeque<Sender>,
}

impl ExternalRx {
    pub(crate) fn bind(port: u16) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            port: socket.local_addr()?.port(),
            socket,
            version: 0,
            rows: VecDeque::new(),
            senders: VecDeque::new(),
        })
    }

    pub(crate) fn poll(&mut self, private: bool) {
        if private {
            self.clear_rows();
        }
        let mut bytes = [0; 2048];
        // Bound processing per tick, even if the sender is flooding the socket.
        for _ in 0..16 {
            let Ok((n, addr)) = self.socket.recv_from(&mut bytes) else {
                break;
            };
            if addr.ip().is_loopback() && n < bytes.len() {
                self.receive(addr, &bytes[..n], private);
            }
        }
    }

    pub(crate) fn clear_rows(&mut self) {
        if !self.rows.is_empty() {
            self.rows.clear();
            self.version += 1;
        }
    }

    fn receive(&mut self, addr: SocketAddr, bytes: &[u8], private: bool) {
        match parse(bytes) {
            Some(Message::Status { id, dial_hz, mode }) => {
                self.senders.retain(|s| s.addr != addr || s.id != id);
                if mode != "FT2" || dial_hz == 0 {
                    return;
                }
                if self.senders.len() == MAX_SENDERS {
                    self.senders.pop_front();
                }
                self.senders.push_back(Sender {
                    addr,
                    id: id.to_owned(),
                    dial_hz,
                });
            }
            Some(Message::Decode(mut row)) if !private => {
                row.dial_hz = self
                    .senders
                    .iter()
                    .find(|s| s.addr == addr && s.id == row.source)
                    .map(|s| s.dial_hz);
                if self.rows.contains(&row) {
                    return;
                }
                if self.rows.len() == MAX_ROWS {
                    self.rows.pop_front();
                }
                self.rows.push_back(row);
                self.version += 1;
            }
            Some(Message::Close { id }) => self.senders.retain(|s| s.addr != addr || s.id != id),
            _ => {}
        }
    }
}

struct Packet<'a>(&'a [u8]);

impl<'a> Packet<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (field, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(field)
    }

    fn number<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.number()?))
    }

    fn bool(&mut self) -> Option<bool> {
        match self.take(1)? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }

    fn string(&mut self, max: u32) -> Option<&'a str> {
        let len = self.u32()?;
        if len > max {
            return None;
        }
        let s = std::str::from_utf8(self.take(len as usize)?).ok()?;
        (!s.is_empty() && !s.chars().any(char::is_control)).then_some(s)
    }
}

fn parse(bytes: &[u8]) -> Option<Message<'_>> {
    // Qt QDataStream, big-endian, schemas 2 and 3. Status (1), Decode (2), Close (6).
    // https://sourceforge.net/p/wsjt/wsjtx/ci/master/tree/Network/NetworkMessage.hpp
    let mut p = Packet(bytes);
    if p.u32()? != MAGIC || !matches!(p.u32()?, 2 | 3) {
        return None;
    }
    let kind = p.u32()?;
    let id = p.string(128)?;
    match kind {
        1 => Some(Message::Status {
            id,
            dial_hz: u64::from_be_bytes(p.number()?),
            mode: p.string(16)?,
        }),
        2 => {
            if !p.bool()? {
                return None;
            }
            let utc_ms = p.u32()?;
            let snr = i32::from_be_bytes(p.number()?);
            let dt = f64::from_be_bytes(p.number()?);
            let freq = p.u32()?;
            // WSJT-X Improved's maintainer confirmed '*' for FT2.
            // https://sourceforge.net/p/wsjt-x-improved/mailman/message/59300908/
            let mode = match p.string(16)? {
                "*" => "FT2",
                _ => return None,
            };
            let message = p.string(256)?.to_owned();
            let low_confidence = p.bool()?;
            let off_air = p.bool()?;
            if utc_ms >= 86_400_000 || !dt.is_finite() {
                return None;
            }
            Some(Message::Decode(Reception {
                mode,
                source: id.to_owned(),
                utc_ms,
                snr,
                dt,
                freq,
                dial_hz: None,
                message,
                low_confidence,
                off_air,
            }))
        }
        6 => Some(Message::Close { id }),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    // Schema 3 Decode, QTime 00:00:03.750, SNR -12, DT 0.25, DF 1500,
    // FT2 marker, message "CQ K1ABC FN42", low-confidence false, off-air true.
    pub(crate) const FT2_DECODE: &[u8] = b"\xad\xbc\xcb\xda\0\0\0\x03\0\0\0\x02\0\0\0\x05WSJTX\x01\0\0\x0e\xa6\xff\xff\xff\xf4\x3f\xd0\0\0\0\0\0\0\0\0\x05\xdc\0\0\0\x01*\0\0\0\x0dCQ K1ABC FN42\0\x01";
    const STATUS: &[u8] =
        b"\xad\xbc\xcb\xda\0\0\0\x03\0\0\0\x01\0\0\0\x05WSJTX\0\0\0\0\0\xd6\xc0\x90\0\0\0\x03FT2";

    #[test]
    fn recognizes_only_documented_ft2_marker_and_valid_new_packets() {
        let Some(Message::Decode(row)) = parse(FT2_DECODE) else {
            panic!("expected FT2")
        };
        assert_eq!(row.source, "WSJTX");
        assert_eq!(row.mode, "FT2");
        assert_eq!(row.utc_ms, 3750);
        assert_eq!(row.snr, -12);
        assert_eq!(row.dt, 0.25);
        assert_eq!(row.freq, 1500);
        assert_eq!(row.message, "CQ K1ABC FN42");
        assert!(!row.low_confidence);
        assert!(row.off_air);

        for n in 0..FT2_DECODE.len() {
            assert!(parse(&FT2_DECODE[..n]).is_none(), "truncation at byte {n}");
        }
        let mut other = FT2_DECODE.to_vec();
        other[46] = b'+';
        assert!(parse(&other).is_none(), "FT4 marker");
        other[46] = b'~';
        assert!(parse(&other).is_none(), "FT8 marker");
        other[46] = b'*';
        other[21] = 0;
        assert!(parse(&other).is_none(), "replay");
        other[21] = 1;
        other[47] = 0xff;
        assert!(parse(&other).is_none(), "oversized string length");
    }

    #[test]
    fn udp_reception_preserves_source_and_dial_and_pauses_in_privacy_mode() {
        let mut receiver = ExternalRx::bind(0).unwrap();
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = (Ipv4Addr::LOCALHOST, receiver.port);
        sender.send_to(STATUS, target).unwrap();
        sender.send_to(FT2_DECODE, target).unwrap();
        sender.send_to(FT2_DECODE, target).unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        while receiver.rows.is_empty() && Instant::now() < until {
            receiver.poll(false);
            std::thread::yield_now();
        }
        assert_eq!(receiver.rows.len(), 1);
        assert_eq!(receiver.version, 1);
        let row = &receiver.rows[0];
        assert_eq!(row.dial_hz, Some(14_074_000));
        assert_eq!(row.source, "WSJTX");
        sender.send_to(FT2_DECODE, target).unwrap();
        receiver.poll(true);
        assert!(receiver.rows.is_empty());
        assert_eq!(receiver.version, 2);
    }
}

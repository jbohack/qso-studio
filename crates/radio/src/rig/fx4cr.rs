//! FX-4CR, F5BUD V2. Tested with V2R 2.19 over USB (115200 8N1).
//! ID021 is shared with the TS-590S. The dotted FV response distinguishes this firmware.
//! No AC tuner. PC truncates fractional watts and RM can return negative values, so
//! neither is safe to use as exact power for ADIF or as a calibrated SWR reading.

use super::{ascii, number, Port, Protocol};
use std::time::Duration;

const WAIT: Duration = Duration::from_millis(150);

pub struct Fx4cr;

// RTS can key the radio before it has replied to ID. The USB-C radio has
// a CH340 beside its audio module. This is a precaution, never identification.
// Retain the normal handshake on known dual-port Yaesu interfaces.
pub(crate) fn possible_port(port: &str, baud: u32, ports: &[crate::PortInfo]) -> bool {
    let name = crate::ports::match_port(port, ports);
    let info = ports.iter().find(|p| Some(&p.name) == name.as_ref());
    if info.is_some_and(|p| p.role == Some(crate::PortRole::Cat)) {
        return false;
    }
    baud == 115_200
        || info
            .and_then(|p| p.usb.as_ref())
            .is_some_and(|u| (u.vid, u.pid) == (0x1a86, 0x7523))
}

pub fn supports_tx(hz: u64) -> bool {
    (3_500_000..=54_000_000).contains(&hz) && qso_common::Bands::band(hz).is_some()
}

pub fn identify(p: &mut dyn Port) -> Option<String> {
    let fv = ascii(p, b"FV;", "FV", WAIT)?;
    let minor = fv.strip_prefix("FV2.")?.strip_suffix(';')?;
    if minor.len() != 2 || !minor.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("FX-4CR (F5BUD 2.{minor})"))
}

// IF reports the active dial, TX at byte 28 and mode at 29. Require a complete
// frame, even when the fields we need happen to precede a truncated tail.
fn status(p: &mut dyn Port) -> Option<(u64, bool, u8, bool)> {
    let msg = ascii(p, b"IF;", "IF", WAIT)?;
    let b = msg.as_bytes();
    if b.len() != 38
        || !b[2..13].iter().all(u8::is_ascii_digit)
        || &b[13..18] != b"     "
        || !matches!(b[18], b'+' | b'-')
        || !b[19..37].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let tx = match b[28] {
        b'0' => false,
        b'1' => true,
        _ => return None,
    };
    let simplex = &b[19..25] == b"000000" && b[30] == b'0' && b[32] == b'0';
    Some((msg[2..13].parse().ok()?, tx, b[29], simplex))
}

impl Protocol for Fx4cr {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        format!("FA{hz:011};").into_bytes()
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        if on {
            b"TX1;".to_vec()
        } else {
            b"RX;".to_vec()
        }
    }

    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        let fa = ascii(p, b"FA;", "FA", WAIT)?;
        let hz = number(&fa, "FA")?;
        (fa.len() == 14 && (200_000..=54_000_000).contains(&hz)).then_some(hz)
    }

    fn set_data_mode(&self, p: &mut dyn Port) {
        p.send(b"MD2;");
        p.send(b"DA1;");
    }

    fn reads_own_tx(&self) -> bool {
        true
    }

    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        status(p).map(|(_, tx, _, _)| tx)
    }

    fn is_fx4cr(&self) -> bool {
        true
    }

    fn check_tx(&self, p: &mut dyn Port, hz: u64) -> bool {
        // XIT or radio split can put TX elsewhere even with a correct FA reply.
        supports_tx(hz)
            && ascii(p, b"FR;", "FR", WAIT).as_deref() == Some("FR0;")
            && ascii(p, b"FT;", "FT", WAIT).as_deref() == Some("FT0;")
            && ascii(p, b"DA;", "DA", WAIT).as_deref() == Some("DA1;")
            && status(p) == Some((hz, false, b'2', true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::{self, testport::Scripted, RigKind, RigSpec, TuneStart};

    const RX: &[u8] = b"IF00014098000     +000000000020000000;";
    const TX: &[u8] = b"TX1;IF00014098000     +000000000120000000;";

    #[test]
    fn rts_precaution_does_not_identify_a_radio() {
        let mut p = crate::PortInfo {
            name: "COM7".into(),
            label: String::new(),
            aliases: vec![],
            role: None,
            usb: Some(crate::UsbInfo {
                vid: 0x1a86,
                pid: 0x7523,
                ..Default::default()
            }),
        };
        assert!(possible_port("com7", 38_400, &[p.clone()]));
        assert!(!possible_port("COM8", 38_400, &[p.clone()]));
        assert!(possible_port("COM8", 115_200, &[]));
        p.role = Some(crate::PortRole::Cat);
        assert!(!possible_port("COM7", 115_200, &[p]));
    }

    #[test]
    fn identification_requires_firmware_not_just_a_ts590_id() {
        for kind in [RigKind::Auto, RigKind::Kenwood, RigKind::Fx4cr] {
            let spec = RigSpec {
                kind,
                ..Default::default()
            };
            for fv in [
                "FV2.19;", "FV2.1;", "FV2.99x;", "FV2.19", "FV210;", "?;", "",
            ] {
                let mut p = Scripted::new(move |cmd| match cmd {
                    b"ID;" => b"ID021;".to_vec(),
                    b"FV;" => fv.as_bytes().to_vec(),
                    _ => panic!("unexpected CAT probe"),
                });
                let name = rig::identify(&spec, &mut p).map(|(_, name)| name);
                let want = match (fv, kind) {
                    ("FV2.19;", _) => Some("FX-4CR (F5BUD 2.19)"),
                    (_, RigKind::Fx4cr) => None,
                    _ => Some("TS-590S"),
                };
                assert_eq!(name.as_deref(), want);
            }
        }
        let mut p = Scripted::new(|_| b"ID023;".to_vec());
        assert!(rig::identify(
            &RigSpec {
                kind: RigKind::Fx4cr,
                ..Default::default()
            },
            &mut p
        )
        .is_none());
        assert_eq!(
            rig::for_wsjtx_rig("BG2FX FX-4CR"),
            Some((RigKind::Fx4cr, 0))
        );
    }

    #[test]
    fn captured_frames_and_bad_replies() {
        let mut p = Scripted::new(|_| TX.to_vec());
        assert_eq!(Fx4cr.read_own_tx(&mut p), Some(true));
        for bad in [
            "IF12;",
            "IF00014098000     +000000000X20000000;",
            "IF00014098000     +000000000120000000",
            "",
        ] {
            let mut p = Scripted::new(move |_| bad.as_bytes().to_vec());
            assert_eq!(Fx4cr.read_own_tx(&mut p), None);
        }
        for bad in [
            "FA;",
            "FA0001409800;",
            "FA0001409800X;",
            "FA00000000000;",
            "FA99999999999;",
            "?;",
            "",
        ] {
            let mut p = Scripted::new(move |_| bad.as_bytes().to_vec());
            assert_eq!(Fx4cr.read_freq(&mut p), None);
        }
        let mut p = Scripted::new(|_| panic!("no tuner or calibrated meters"));
        assert_eq!(Fx4cr.start_tune(&mut p), TuneStart::NotSupported);
        assert_eq!(Fx4cr.read_power(&mut p), None);
        assert_eq!(Fx4cr.read_meters(&mut p), rig::Meters::default());
    }

    #[test]
    fn require_active_dial_data_usb_simplex_and_receive() {
        for (override_cmd, reply) in [
            ("", ""),
            ("FT;", "FT1;"),
            ("FR;", "FR1;"),
            ("DA;", "DA0;"),
            ("DA;", ""),
            ("IF;", "IF00014098000     +000000000040000000;"),
            ("IF;", "IF00014098000     +000000000120000000;"),
            ("IF;", "IF00014098000     +000001000020000000;"),
            ("IF;", "IF00014098000     +000000000020010000;"),
            ("IF;", "IF00014098500     +000000000020000000;"),
        ] {
            let mut p = Scripted::new(move |cmd| match cmd {
                c if c == override_cmd.as_bytes() => reply.as_bytes().to_vec(),
                b"FR;" => b"FR0;".to_vec(),
                b"FT;" => b"FT0;".to_vec(),
                b"DA;" => b"DA1;".to_vec(),
                b"IF;" => RX.to_vec(),
                _ => panic!("unexpected command"),
            });
            assert_eq!(
                Fx4cr.check_tx(&mut p, 14_098_000),
                override_cmd.is_empty(),
                "{reply}"
            );
        }
    }
}

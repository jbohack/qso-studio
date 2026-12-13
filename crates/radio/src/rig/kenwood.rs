//! Kenwood's CAT (ASCII, "FA00014074000;"), and radios that speak it: Kenwood TS-480, TS-590S/SG,
//! TS-890, TS-990, TS-2000; Elecraft K3, K4, KX2, KX3; FlexRadio 6000/8000 (SmartSDR CAT); SDRs
//! that pose as a TS-2000 (Thetis, ExpertSDR).
//!
//! Where they differ:
//! - keying: "TX1;" (send with the DATA audio: USB / rear) on the TS-480 and later; "TX;"
//!   elsewhere. Always unkeyed with "RX;".
//! - data mode: USB plus "DA1;" (TS-590, TS-890, TS-990); DATA, DATA A ("MD6;DT0;") on
//!   Elecraft; DIGU ("MD9;") on Flex; plain USB otherwise.
//! - tuner: "AC" (P1 Rx through the tuner, P2 Tx through it, P3 tuning) on the Kenwoods.

use super::{ascii, dial, number, Port, Protocol, TuneStart, Tuner};
use std::time::Duration;

const WAIT: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// TS-590S/SG, TS-890, TS-990: TX1, USB + DA1, AC tuner.
    Ts590,
    /// TS-480: TX1, USB, AC tuner (the SAT).
    Ts480,
    /// TS-2000 and radios posing as one: TX, USB, AC tuner.
    Ts2000,
    Elecraft,
    Flex,
    Other,
}

pub struct Kenwood {
    pub name: String,
    pub family: Family,
}

impl Kenwood {
    /// From the "ID;" answer (asking "OM;" to tell an Elecraft from a TS-570, which share ID017).
    pub fn for_id(id: &str, p: &mut dyn Port) -> Kenwood {
        let n = number(id, "ID").unwrap_or(0);
        let (name, family) = match n {
            19 => ("TS-2000".to_string(), Family::Ts2000),
            20 => ("TS-480".into(), Family::Ts480),
            21 => ("TS-590S".into(), Family::Ts590),
            22 => ("TS-990S".into(), Family::Ts590),
            23 => ("TS-590SG".into(), Family::Ts590),
            24 => ("TS-890S".into(), Family::Ts590),
            17 if ascii(p, b"OM;", "OM", WAIT).is_some() => ("Elecraft".into(), Family::Elecraft),
            900..=999 => ("FlexRadio".into(), Family::Flex),
            _ => (format!("Kenwood {}", id.trim_start_matches("ID").trim_end_matches(';')), Family::Other),
        };
        Kenwood { name, family }
    }
}

pub fn identify(p: &mut dyn Port) -> Option<(Kenwood, String)> {
    let id = ascii(p, b"ID;", "ID", WAIT)?;
    let k = Kenwood::for_id(&id, p);
    let name = k.name.clone();
    Some((k, name))
}

fn read(p: &mut dyn Port, cmd: &str, prefix: &str) -> Option<String> {
    ascii(p, cmd.as_bytes(), prefix, WAIT)
}

/// "ACabc;": a = receive through the tuner, b = transmit through it (on), c = tuning.
pub fn tuner(reply: &str) -> Option<Tuner> {
    let b = reply.strip_prefix("AC")?.strip_suffix(';')?.as_bytes();
    if b.len() != 3 {
        return None;
    }
    Some(if b[2] == b'1' {
        Tuner::Tuning
    } else if b[1] == b'1' {
        Tuner::On
    } else {
        Tuner::Off
    })
}

impl Protocol for Kenwood {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        format!("FA{hz:011};").into_bytes()
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        let key = match self.family {
            Family::Ts590 | Family::Ts480 => "TX1;",
            _ => "TX;",
        };
        (if on { key } else { "RX;" }).as_bytes().to_vec()
    }

    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        // Eleven digits; a TS-2000 reaches 23 cm.
        read(p, "FA;", "FA").and_then(|r| dial(&r, "FA", 11, 1_300_000_000))
    }

    fn set_data_mode(&self, p: &mut dyn Port) {
        match self.family {
            Family::Ts590 => {
                p.send(b"MD2;");
                p.send(b"DA1;");
            }
            Family::Elecraft => {
                p.send(b"MD6;");
                p.send(b"DT0;");
            }
            Family::Flex => {
                p.send(b"MD9;");
            }
            _ => {
                p.send(b"MD2;");
            }
        }
    }

    fn read_power(&self, p: &mut dyn Port) -> Option<i32> {
        read(p, "PC;", "PC").and_then(|r| number(&r, "PC")).map(|v| v as i32)
    }

    fn read_tuner(&self, p: &mut dyn Port) -> Option<Tuner> {
        read(p, "AC;", "AC").as_deref().and_then(tuner)
    }

    fn reads_tuner(&self) -> bool {
        matches!(self.family, Family::Ts590 | Family::Ts480 | Family::Ts2000)
    }

    fn start_tune(&self, p: &mut dyn Port) -> TuneStart {
        if !self.reads_tuner() {
            return TuneStart::NotSupported;
        }
        p.send(b"AC111;");
        std::thread::sleep(Duration::from_millis(300));
        match self.read_tuner(p) {
            Some(Tuner::Tuning) => TuneStart::Started,
            // Short tunes can be over by now: only a tuner that's off was refused.
            Some(Tuner::Off) => TuneStart::Refused,
            _ => TuneStart::Started,
        }
    }

    /// "IF;" has the transmit state at [28] (0 receiving, 1 transmitting).
    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        let r = read(p, "IF;", "IF")?;
        match r.as_bytes().get(28)? {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        }
    }

    fn reads_own_tx(&self) -> bool {
        true
    }

    fn alive(&self, p: &mut dyn Port) -> bool {
        read(p, "ID;", "ID").is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testport::Scripted;
    use super::*;

    const IF_RX: &[u8] = b"IF00014074000     +000000000020000000;";
    const IF_TX: &[u8] = b"IF00014074000     +000000000120000000;";

    #[test]
    fn ts590sg() {
        let mut p = Scripted::new(|cmd| match cmd {
            b"ID;" => b"ID023;".to_vec(),
            b"FA;" => b"FA00014074000;".to_vec(),
            b"PC;" => b"PC050;".to_vec(),
            b"AC;" => b"AC110;".to_vec(),
            b"IF;" => IF_TX.to_vec(),
            _ => Vec::new(),
        });
        let (k, name) = identify(&mut p).unwrap();
        assert_eq!(name, "TS-590SG");
        assert_eq!(k.read_freq(&mut p), Some(14_074_000));
        for short in ["FA0140740;", "FA014074000;", "FA00000000000;"] {
            let mut p = Scripted::new(move |_| short.as_bytes().to_vec());
            assert_eq!(k.read_freq(&mut p), None, "{short}");
        }
        assert_eq!(k.read_power(&mut p), Some(50));
        assert_eq!(k.read_tuner(&mut p), Some(Tuner::On));
        assert_eq!(k.read_own_tx(&mut p), Some(true));
        assert_eq!(k.set_freq(7_074_000), b"FA00007074000;");
        assert_eq!(k.ptt(true), b"TX1;");
        assert_eq!(k.ptt(false), b"RX;");
        k.set_data_mode(&mut p);
        assert!(p.text().ends_with(&["MD2;".into(), "DA1;".into()]));
    }

    #[test]
    fn transmit_state_from_if() {
        assert_eq!(IF_RX.len(), 38);
        assert_eq!(IF_RX[28], b'0');
        assert_eq!(IF_TX[28], b'1');
    }

    #[test]
    fn elecraft_and_flex() {
        let mut p = Scripted::new(|cmd| match cmd {
            b"ID;" => b"ID017;".to_vec(),
            b"OM;" => b"OM AP----L-----;".to_vec(),
            _ => Vec::new(),
        });
        let (k, name) = identify(&mut p).unwrap();
        assert_eq!((name.as_str(), k.family), ("Elecraft", Family::Elecraft));
        assert_eq!(k.ptt(true), b"TX;");
        assert_eq!(k.start_tune(&mut p), TuneStart::NotSupported);
        k.set_data_mode(&mut p);
        assert!(p.text().ends_with(&["MD6;".into(), "DT0;".into()]));

        let mut p = Scripted::new(|cmd| if cmd == b"ID;" { b"ID909;".to_vec() } else { Vec::new() });
        let (k, _) = identify(&mut p).unwrap();
        assert_eq!(k.family, Family::Flex);
        k.set_data_mode(&mut p);
        assert_eq!(p.text().last().unwrap(), "MD9;");

        // ID017 without "OM": a TS-570.
        let mut p = Scripted::new(|cmd| if cmd == b"ID;" { b"ID017;".to_vec() } else { b"?;".to_vec() });
        assert_eq!(identify(&mut p).unwrap().1, "Kenwood 017");
    }

    #[test]
    fn tuner_answers() {
        assert_eq!(tuner("AC000;"), Some(Tuner::Off));
        assert_eq!(tuner("AC110;"), Some(Tuner::On));
        assert_eq!(tuner("AC111;"), Some(Tuner::Tuning));
        assert_eq!(tuner("AC1;"), None);
    }
}

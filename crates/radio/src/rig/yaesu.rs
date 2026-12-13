//! Yaesu's CAT ("new CAT", ASCII): FT-991/991A, FT-891, FT-710, FTdx10, FTdx101, FT-450, FT-950,
//! FTdx1200/3000/5000. The commands themselves are in `crate::cat`.

use super::{ascii, dial, Meters, Port, Protocol, TuneStart, Tuner};
use crate::cat;
use std::time::Duration;

const WAIT: Duration = Duration::from_millis(400);
/// A command that is normally not answered: "?;" within this long means it was refused.
const CHECKED_WAIT: Duration = Duration::from_millis(250);

pub struct Yaesu;

/// Yaesu answers "ID;" with four digits ("ID0670;"); Kenwood-style radios with three.
pub fn is_yaesu_id(id: &str) -> bool {
    cat::number(id, "ID").is_some() && id.len() == 7
}

pub fn model(id: &str) -> String {
    cat::model(id)
}

pub fn identify(p: &mut dyn Port) -> Option<(Yaesu, String)> {
    let id = ascii(p, b"ID;", "ID", WAIT)?;
    Some((Yaesu, cat::model(&id)))
}

fn read(p: &mut dyn Port, cmd: &str, prefix: &str) -> Option<String> {
    ascii(p, cmd.as_bytes(), prefix, WAIT)
}

impl Protocol for Yaesu {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        cat::fa_command(hz).into_bytes()
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        (if on { "TX1;" } else { "TX0;" }).as_bytes().to_vec()
    }

    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        // Nine digits; the FT-991A's top band is 70 cm.
        read(p, "FA;", "FA").and_then(|r| dial(&r, "FA", 9, 470_000_000))
    }

    fn set_data_mode(&self, p: &mut dyn Port) {
        p.send(b"MD0C;"); // DATA-USB
    }

    fn read_power(&self, p: &mut dyn Port) -> Option<i32> {
        read(p, "PC;", "PC").and_then(|r| cat::number(&r, "PC")).map(|v| v as i32)
    }

    fn read_meters(&self, p: &mut dyn Port) -> Meters {
        let swr = read(p, "RM6;", "RM6").and_then(|r| cat::meter(&r, "RM6")).map(cat::swr_from_meter);
        let po = read(p, "RM5;", "RM5").and_then(|r| cat::meter(&r, "RM5")).map(cat::meter_percent);
        let alc = read(p, "RM4;", "RM4").and_then(|r| cat::meter(&r, "RM4")).map(cat::meter_percent);
        Meters { po, alc, swr }
    }

    /// "AC00x;": x = 0 off, 1 on, 2 tuning.
    fn read_tuner(&self, p: &mut dyn Port) -> Option<Tuner> {
        read(p, "AC;", "AC").as_deref().and_then(cat::tuner)
    }

    fn reads_tuner(&self) -> bool {
        true
    }

    fn start_tune(&self, p: &mut dyn Port) -> TuneStart {
        // The FT-991A ignores "start tuning" with its tuner switched off, so switch it on first
        // (that's what pressing Antenna Tuner asks for).
        if self.read_tuner(p) == Some(Tuner::Off) {
            p.send(b"AC001;");
            std::thread::sleep(Duration::from_millis(300));
        }
        let refused = |b: &[u8]| b.windows(2).any(|w| w == b"?;");
        match p.ask(b"AC002;", CHECKED_WAIT, &refused) {
            Some(out) if !refused(&out) => TuneStart::Started,
            _ => TuneStart::Refused,
        }
    }

    /// The worker asks while its own PTT is off. Either TX state means the radio is keyed.
    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        match read(p, "TX;", "TX")?.as_str() {
            "TX0;" => Some(false),
            "TX1;" | "TX2;" => Some(true),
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

    #[test]
    fn talks_like_an_ft991a() {
        let mut p = Scripted::new(|cmd| match cmd {
            b"ID;" => b"ID0670;".to_vec(),
            b"FA;" => b"FA014074000;".to_vec(),
            b"PC;" => b"PC050;".to_vec(),
            b"RM6;" => b"RM6032;".to_vec(),
            b"RM5;" => b"RM5204000;".to_vec(),
            b"RM4;" => b"RM4051;".to_vec(),
            b"AC;" => b"AC000;".to_vec(),
            b"TX;" => b"TX2;".to_vec(),
            _ => Vec::new(),
        });
        let (y, name) = identify(&mut p).unwrap();
        assert_eq!(name, "FT-991A");
        assert_eq!(y.read_freq(&mut p), Some(14_074_000));
        for short in ["FA0140740;", "FA14074000;", "FA000000000;"] {
            let mut p = Scripted::new(move |_| short.as_bytes().to_vec());
            assert_eq!(y.read_freq(&mut p), None, "{short}");
        }
        assert_eq!(y.read_power(&mut p), Some(50));
        let m = y.read_meters(&mut p);
        assert_eq!(m.swr, Some(1.5));
        assert_eq!(m.po, Some(80));
        assert_eq!(m.alc, Some(20));
        assert_eq!(y.read_own_tx(&mut p), Some(true));
        for (answer, expected) in [
            ("TX0;", Some(false)),
            ("TX1;", Some(true)),
            ("TX9;", None),
            ("TX;", None),
        ] {
            let mut p = Scripted::new(move |_| answer.as_bytes().to_vec());
            assert_eq!(y.read_own_tx(&mut p), expected);
        }
        assert_eq!(y.set_freq(7_074_000), b"FA007074000;");
        assert_eq!(y.ptt(true), b"TX1;");
        assert_eq!(y.ptt(false), b"TX0;");
        assert_eq!(y.start_tune(&mut p), TuneStart::Started);
        assert!(p.text().ends_with(&["AC;".into(), "AC001;".into(), "AC002;".into()]));
    }

    #[test]
    fn refused_tune() {
        let mut p = Scripted::new(|cmd| match cmd {
            b"AC;" => b"AC001;".to_vec(),
            b"AC002;" => b"?;".to_vec(),
            _ => Vec::new(),
        });
        assert_eq!(Yaesu.start_tune(&mut p), TuneStart::Refused);
    }

    #[test]
    fn ids() {
        assert!(is_yaesu_id("ID0670;"));
        assert!(!is_yaesu_id("ID023;"));
        assert!(!is_yaesu_id("ID;"));
    }
}

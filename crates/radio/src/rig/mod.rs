//! The radio's command set (its CAT protocol), one per family:
//!
//! | kind | radios | protocol |
//! |---|---|---|
//! | `Yaesu` | FT-991/991A, FT-891, FT-710, FTdx10, FTdx101, FT-450, FT-950, FTdx1200/3000/5000 … | ASCII "FA014074000;" |
//! | `Kenwood` | TS-480, TS-590S/SG, TS-890, TS-990, TS-2000; Elecraft K3, K4, KX2, KX3; FlexRadio (SmartSDR CAT) | ASCII "FA00014074000;" |
//! | `Fx4cr` | FX-4CR with F5BUD firmware | TS-590S emulation, firmware and VFO checks |
//! | `Icom` | IC-7300, IC-7610, IC-705, IC-9700, IC-7100, IC-7851, IC-718 … | binary CI-V frames |
//! | `Ft817` | Yaesu FT-817, FT-818, FT-857, FT-897 | binary 5-byte commands |
//! | `Hamlib` | every radio WSJT-X lists: QSO Studio runs Hamlib's rigctld for it | rigctld's text protocol |
//! | `Rigctld` | a rigctld already running (on this computer or another) | rigctld's text protocol |
//!
//! `Auto` asks "ID;" and goes on as Yaesu, Kenwood or FX-4CR from the answer, then tries Icom.
//!
//! A `Protocol` turns what the radio is asked into bytes and reads its answers. Writes that must
//! not wait (PTT, the split dial move) are just bytes (`ptt`, `set_freq`), sent from any thread;
//! everything that waits for an answer goes through a `Port` on the CAT thread.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

pub mod ft817;
pub mod fx4cr;
pub mod hamlib;
pub mod icom;
pub mod kenwood;
pub mod yaesu;

/// Which command set the radio speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RigKind {
    /// Yaesu or Kenwood from the "ID;" answer, else Icom.
    #[default]
    Auto,
    Yaesu,
    Kenwood,
    Fx4cr,
    Icom,
    Ft817,
    Hamlib,
    Rigctld,
}

impl RigKind {
    pub const ALL: [RigKind; 8] =
        [RigKind::Auto, RigKind::Yaesu, RigKind::Kenwood, RigKind::Fx4cr, RigKind::Icom, RigKind::Ft817, RigKind::Hamlib, RigKind::Rigctld];

    pub fn from_name(s: &str) -> Option<RigKind> {
        Self::ALL.into_iter().find(|k| k.name().eq_ignore_ascii_case(s))
    }

    pub fn name(self) -> &'static str {
        match self {
            RigKind::Auto => "auto",
            RigKind::Yaesu => "yaesu",
            RigKind::Kenwood => "kenwood",
            RigKind::Fx4cr => "fx4cr",
            RigKind::Icom => "icom",
            RigKind::Ft817 => "ft817",
            RigKind::Hamlib => "hamlib",
            RigKind::Rigctld => "rigctld",
        }
    }

    /// Talks to rigctld rather than to a serial port of its own.
    pub fn is_hamlib(self) -> bool {
        matches!(self, RigKind::Hamlib | RigKind::Rigctld)
    }

    /// Serial stop bits: Yaesu wants 2 (and a radio that sends 1 is still read fine).
    pub fn two_stop_bits(self) -> bool {
        matches!(self, RigKind::Auto | RigKind::Yaesu | RigKind::Ft817)
    }
}

/// The antenna tuner's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tuner {
    Off,
    On,
    Tuning,
}

/// Meter readings while transmitting.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Meters {
    /// Power out, 0-100 % of the meter scale.
    pub po: Option<i32>,
    /// ALC, 0-100 % of the meter scale.
    pub alc: Option<i32>,
    pub swr: Option<f64>,
}

/// What became of a request to start the antenna tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuneStart {
    Started,
    Refused,
    /// This radio (or its protocol here) has no tuner command.
    NotSupported,
}

/// The CAT thread's side of the link: ask and wait for an answer, or just send.
pub trait Port {
    /// Drops anything unread, sends `cmd` and gathers what comes back until `done` says the
    /// answer is complete or `wait` passes. None if it couldn't be sent (port gone); otherwise
    /// what arrived, which may be incomplete or empty.
    fn ask(&mut self, cmd: &[u8], wait: Duration, done: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>>;
    /// Sends without waiting.
    fn send(&mut self, cmd: &[u8]) -> bool;
    /// Gathers what arrives, without dropping what's unread or sending anything, until `done`
    /// says it's complete or `wait` passes: the answer to a command sent without waiting.
    fn listen(&mut self, _wait: Duration, _done: &dyn Fn(&[u8]) -> bool) -> Vec<u8> {
        Vec::new()
    }
}

/// One radio family's commands.
pub trait Protocol: Send + Sync {
    /// The bytes that set the dial (VFO A) to `hz`. Sent from any thread, no answer awaited.
    fn set_freq(&self, hz: u64) -> Vec<u8>;
    /// The bytes that key (`true`) or unkey the transmitter.
    fn ptt(&self, on: bool) -> Vec<u8>;
    /// The dial, read from the radio.
    fn read_freq(&self, p: &mut dyn Port) -> Option<u64>;
    /// Puts the radio in its data mode on upper sideband (DATA-USB, USB-D, PKTUSB…).
    fn set_data_mode(&self, p: &mut dyn Port);
    /// Includes F5BUD detected through Auto or a TS-590S profile.
    fn is_fx4cr(&self) -> bool {
        false
    }
    /// Checks beyond the dial readback (which the caller has already made) before authorizing a
    /// timed transmission: the FX-4CR's mode and active VFO. Most radios have none.
    fn check_tx(&self, _p: &mut dyn Port, _hz: u64) -> bool {
        true
    }
    /// Waits until the unkey already written has been carried out (false: not confirmed). Only
    /// rigctld answers one; elsewhere the write is all there is.
    fn confirm_unkey(&self, _p: &mut dyn Port) -> bool {
        true
    }
    /// Its power setting, in watts.
    fn read_power(&self, _p: &mut dyn Port) -> Option<i32> {
        None
    }
    /// Power out, ALC and SWR while transmitting.
    fn read_meters(&self, _p: &mut dyn Port) -> Meters {
        Meters::default()
    }
    /// Reads the tuner's state (None: no answer, or no way to ask).
    fn read_tuner(&self, _p: &mut dyn Port) -> Option<Tuner> {
        None
    }
    /// Can say whether the tuner is tuning (so it's polled).
    fn reads_tuner(&self) -> bool {
        false
    }
    fn start_tune(&self, _p: &mut dyn Port) -> TuneStart {
        TuneStart::NotSupported
    }
    /// Whether the radio is transmitting without QSO Studio keying it (asked only when QSO Studio
    /// hasn't keyed it lately). None: no answer.
    fn read_own_tx(&self, _p: &mut dyn Port) -> Option<bool> {
        None
    }
    fn reads_own_tx(&self) -> bool {
        false
    }
    /// After QSO Studio's own unkey (a frame no answer is awaited for) the radio can be read back
    /// with `read_own_tx` and the unkey sent again if it was lost. Only where a lost frame is a
    /// real possibility and the read is cheap and unambiguous: CI-V (frames can collide on the
    /// bus). Not the ASCII radios: their "TX2" / IF flag can't tell our key from the mic's.
    fn resends_lost_unkey(&self) -> bool {
        false
    }
    /// The radio still answers (after reads of the dial went unanswered).
    fn alive(&self, p: &mut dyn Port) -> bool {
        self.read_freq(p).is_some()
    }
}

/// How to reach the radio and which commands it speaks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RigSpec {
    pub kind: RigKind,
    /// Icom CI-V address (None: found by asking).
    pub civ_address: Option<u8>,
    /// Hamlib's name for the model, as a label ("Icom IC-7300").
    pub hamlib_label: String,
}

/// Finds out what's on the other end and returns its commands and its name ("FT-991A").
pub fn identify(spec: &RigSpec, p: &mut dyn Port) -> Option<(Arc<dyn Protocol>, String)> {
    match spec.kind {
        RigKind::Yaesu => yaesu::identify(p).map(|(y, name)| (Arc::new(y) as Arc<dyn Protocol>, name)),
        RigKind::Fx4cr | RigKind::Kenwood => {
            let id = ascii(p, b"ID;", "ID", Duration::from_millis(400))?;
            identify_kenwood(&id, p, spec.kind)
        }
        RigKind::Icom => icom::identify(p, spec.civ_address).map(|(i, name)| (Arc::new(i) as Arc<dyn Protocol>, name)),
        RigKind::Ft817 => ft817::identify(p).map(|(f, name)| (Arc::new(f) as Arc<dyn Protocol>, name)),
        RigKind::Hamlib | RigKind::Rigctld => hamlib::identify(p, &spec.hamlib_label).map(|(h, name)| (Arc::new(h) as Arc<dyn Protocol>, name)),
        RigKind::Auto => {
            // "ID;" first: Yaesu answers four digits ("ID0670;"), Kenwood-style radios three.
            if let Some(id) = ascii(p, b"ID;", "ID", Duration::from_millis(400)) {
                return if yaesu::is_yaesu_id(&id) {
                    Some((Arc::new(yaesu::Yaesu), yaesu::model(&id)))
                } else {
                    identify_kenwood(&id, p, spec.kind)
                };
            }
            icom::identify(p, spec.civ_address).map(|(i, name)| (Arc::new(i) as Arc<dyn Protocol>, name))
        }
    }
}

// Also covers WSJT-X installations configured for the emulated TS-590S.
fn identify_kenwood(id: &str, p: &mut dyn Port, kind: RigKind) -> Option<(Arc<dyn Protocol>, String)> {
    if id == "ID021;" {
        if let Some(name) = fx4cr::identify(p) {
            return Some((Arc::new(fx4cr::Fx4cr), name));
        }
    }
    if kind == RigKind::Fx4cr {
        return None;
    }
    let k = kenwood::Kenwood::for_id(id, p);
    let name = k.name.clone();
    Some((Arc::new(k), name))
}

/// Yaesu models (Hamlib's names) that speak the ASCII "new CAT".
const YAESU_NEWCAT: &[&str] = &[
    "FT-450", "FT-450D", "FT-950", "FT-2000", "FTDX-9000", "FTDX-5000", "FTDX-1200", "FTDX-3000", "FT-991", "FT-891",
    "FTDX-101D", "FTDX-101MP", "FTDX-10", "FT-710", "FTX-1",
];

/// The kind (and Hamlib model, for `Hamlib`) for WSJT-X's radio setting ("Rig=Yaesu FT-991",
/// Hamlib's maker and model): spoken directly when QSO Studio knows the family, otherwise through
/// Hamlib. None: no radio, or one QSO Studio can't reach (DX Lab Commander, HRD, OmniRig).
pub fn for_wsjtx_rig(rig: &str) -> Option<(RigKind, u32)> {
    let r = rig.trim();
    let (mfg, model) = r.split_once(' ').unwrap_or((r, ""));
    let is = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(model));
    match mfg {
        "" | "None" => None,
        "Hamlib" if model == "NET rigctl" => Some((RigKind::Rigctld, 0)),
        "Yaesu" if is(YAESU_NEWCAT) => Some((RigKind::Yaesu, 0)),
        "Yaesu" if is(&["FT-817", "FT-818", "FT-857", "FT-897", "FT-897D"]) => Some((RigKind::Ft817, 0)),
        "BG2FX" if is(&["FX-4CR", "FX4CR"]) => Some((RigKind::Fx4cr, 0)),
        "Kenwood" if is(&["TS-480", "TS-590S", "TS-590SG", "TS-890S", "TS-990S", "TS-2000"]) => Some((RigKind::Kenwood, 0)),
        "Elecraft" if is(&["K3", "K3S", "KX2", "KX3", "K4"]) => Some((RigKind::Kenwood, 0)),
        "Icom" if icom::is_known(model) => Some((RigKind::Icom, 0)),
        _ => hamlib::model_named(r).map(|m| (RigKind::Hamlib, m.id)),
    }
}

/// Why WSJT-X's radio (`rig`, as WSJT-X names it) can't be used here, for one `for_wsjtx_rig`
/// found nothing for: QSO Studio can't reach it through that program, or it needs Hamlib and
/// Hamlib isn't installed (`hamlib`: None) or doesn't have the model (`hamlib`: its version, if
/// known). None for no radio.
pub fn wsjtx_rig_unavailable(rig: &str, hamlib: Option<Option<&str>>) -> Option<String> {
    let rig = rig.trim();
    if rig.is_empty() || rig == "None" {
        return None;
    }
    if ["DX Lab Suite Commander", "Ham Radio Deluxe", "OmniRig"].iter().any(|p| rig.starts_with(p)) {
        return Some(format!("QSO Studio can't control the radio through {rig}: choose the radio itself under Settings › Radio"));
    }
    Some(match hamlib {
        None => format!(
            "WSJT-X's {rig} needs Hamlib's rigctld, which isn't installed on this computer \
             (Linux: the libhamlib-utils or hamlib package)"
        ),
        Some(version) => {
            let which = version.map_or("this computer's Hamlib".to_string(), |v| format!("Hamlib {v} on this computer"));
            format!("WSJT-X's {rig} isn't in {which}: update Hamlib, or choose a model like it under Settings › Radio")
        }
    })
}

// MARK: Helpers shared by the ASCII protocols (Yaesu, Kenwood)

/// Asks an ASCII command and returns the first ";"-ended answer that starts with `prefix`
/// ("FA014074000;"), skipping others (a radio in Auto Information mode reports by itself).
/// None: no answer, or "?;" (not understood).
pub fn ascii(p: &mut dyn Port, cmd: &[u8], prefix: &str, wait: Duration) -> Option<String> {
    let pre = prefix.as_bytes().to_vec();
    let done = move |buf: &[u8]| find_ascii(buf, &pre).is_some() || buf.windows(2).any(|w| w == b"?;");
    let out = p.ask(cmd, wait, &done)?;
    find_ascii(&out, prefix.as_bytes())
}

fn find_ascii(buf: &[u8], prefix: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    let mut rest: &str = &text;
    while let Some(end) = rest.find(';') {
        let msg = rest[..=end].trim_start_matches(|c: char| c.is_whitespace() || c == '\0');
        if msg.as_bytes().starts_with(prefix) {
            return Some(msg.to_string());
        }
        rest = &rest[end + 1..];
    }
    None
}

/// The number after `prefix` in an ASCII answer ("FA014074000;" -> 14074000).
pub fn number(reply: &str, prefix: &str) -> Option<u64> {
    let digits = reply.strip_prefix(prefix)?.strip_suffix(';')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The dial in an ASCII answer, only with exactly `digits` digits and between 100 kHz and `max_hz`:
/// a short or garbled answer ("FA0140740;") mustn't read as another frequency.
pub fn dial(reply: &str, prefix: &str, digits: usize, max_hz: u64) -> Option<u64> {
    let hz = number(reply, prefix)?;
    (reply.len() == prefix.len() + digits + 1 && (100_000..=max_hz).contains(&hz)).then_some(hz)
}

#[cfg(test)]
pub mod testport;

#[cfg(test)]
mod tests {
    #[test]
    fn why_wsjtx_radio_is_unavailable() {
        use super::wsjtx_rig_unavailable as why;
        assert_eq!(why("", None), None);
        assert_eq!(why("None", Some(None)), None);
        let missing = why("Xiegu X6200", None).unwrap();
        assert!(missing.contains("Xiegu X6200") && missing.contains("isn't installed"), "{missing}");
        let old = why("Xiegu X6200", Some(Some("4.5.5"))).unwrap();
        assert!(old.contains("Hamlib 4.5.5") && old.contains("update Hamlib"), "{old}");
        assert!(why("Xiegu X6200", Some(None)).unwrap().contains("this computer's Hamlib"));
        assert!(why("OmniRig Rig 1", None).unwrap().contains("can't control the radio through OmniRig Rig 1"));
    }

    use super::testport::Scripted;
    use super::*;

    #[test]
    fn ascii_skips_reports_it_did_not_ask_for() {
        let mut p = Scripted::new(|cmd| if cmd == b"PC;" { b"FA014074000;PC100;".to_vec() } else { Vec::new() });
        assert_eq!(ascii(&mut p, b"PC;", "PC", Duration::from_millis(50)).as_deref(), Some("PC100;"));
        let mut p = Scripted::new(|_| b"?;".to_vec());
        assert_eq!(ascii(&mut p, b"PC;", "PC", Duration::from_millis(50)), None);
    }

    #[test]
    fn dials_need_every_digit() {
        assert_eq!(dial("FA014074000;", "FA", 9, 470_000_000), Some(14_074_000));
        assert_eq!(dial("FA0140740;", "FA", 9, 470_000_000), None);
        assert_eq!(dial("FA0140740000;", "FA", 9, 470_000_000), None);
        assert_eq!(dial("FA000000000;", "FA", 9, 470_000_000), None);
        assert_eq!(dial("FA999999999;", "FA", 9, 470_000_000), None);
        assert_eq!(dial("FA00014074000;", "FA", 11, 1_300_000_000), Some(14_074_000));
        assert_eq!(dial("FA01296174000;", "FA", 11, 1_300_000_000), Some(1_296_174_000));
        assert_eq!(dial("FA014074000;", "FA", 11, 1_300_000_000), None);
    }

    #[test]
    fn from_wsjtx() {
        assert_eq!(for_wsjtx_rig("Yaesu FT-991"), Some((RigKind::Yaesu, 0)));
        assert_eq!(for_wsjtx_rig("Yaesu FTDX-101D"), Some((RigKind::Yaesu, 0)));
        assert_eq!(for_wsjtx_rig("Yaesu FT-818"), Some((RigKind::Ft817, 0)));
        assert_eq!(for_wsjtx_rig("Kenwood TS-590SG"), Some((RigKind::Kenwood, 0)));
        assert_eq!(for_wsjtx_rig("Elecraft KX3"), Some((RigKind::Kenwood, 0)));
        assert_eq!(for_wsjtx_rig("Icom IC-7300"), Some((RigKind::Icom, 0)));
        assert_eq!(for_wsjtx_rig("Icom IC-706MkIIG"), Some((RigKind::Icom, 0)));
        assert_eq!(for_wsjtx_rig("Hamlib NET rigctl"), Some((RigKind::Rigctld, 0)));
        assert_eq!(for_wsjtx_rig("None"), None);
        assert_eq!(for_wsjtx_rig(""), None);
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(RigKind::from_name("icom"), Some(RigKind::Icom));
        assert_eq!(RigKind::from_name("Hamlib"), Some(RigKind::Hamlib));
        assert_eq!(RigKind::from_name("nope"), None);
        for k in RigKind::ALL {
            assert_eq!(RigKind::from_name(k.name()), Some(k));
        }
    }

    #[test]
    fn auto_tells_yaesu_kenwood_and_icom_apart() {
        let spec = RigSpec::default();
        let mut p = Scripted::new(|cmd| if cmd == b"ID;" { b"ID0670;".to_vec() } else { Vec::new() });
        assert_eq!(identify(&spec, &mut p).unwrap().1, "FT-991A");
        let mut p = Scripted::new(|cmd| match cmd {
            b"ID;" => b"ID023;".to_vec(),
            _ => Vec::new(),
        });
        assert_eq!(identify(&spec, &mut p).unwrap().1, "TS-590SG");
        // An IC-7300 doesn't answer "ID;", and does answer CI-V.
        let mut p = Scripted::new(icom::tests::ic7300);
        let (proto, name) = identify(&spec, &mut p).unwrap();
        assert_eq!(name, "IC-7300");
        assert_eq!(proto.read_freq(&mut p), Some(14_074_000));
        let mut p = Scripted::new(|_| Vec::new());
        assert!(identify(&spec, &mut p).is_none());
    }
}

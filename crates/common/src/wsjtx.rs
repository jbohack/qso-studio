//! WSJT-X settings (imported once, read-only), so QSO Studio starts with the same station, radio
//! and audio settings.

use crate::paths;

#[derive(Debug, Clone, PartialEq)]
pub struct WsjtxSettings {
    pub call: String,
    pub grid: String,
    pub serial_port: String,
    pub baud: u32,
    pub rig: String,
    pub audio_in: String,
    pub audio_out: String,
    pub in_right: bool,
    pub out_attenuation: f64,
    pub tx_delay: f64,
    pub tx_first: bool,
    pub dial_hz: u64,
    pub tx_freq: i32,
    pub mode: String,
    pub ptt_cat: bool,
    /// "cat", "rts", "dtr" or "vox".
    pub ptt_method: String,
    /// The port whose RTS / DTR keys the radio ("" for the CAT port).
    pub ptt_port: String,
    /// "host:port" for a networked radio (FLRig, rigctld).
    pub network_port: String,
    /// For settings read from WSJT-X.ini: the keys it really had, with usable values. `None` (a
    /// value built in code) means every field counts. See `has`.
    pub present: Option<std::collections::BTreeSet<&'static str>>,
}

impl Default for WsjtxSettings {
    fn default() -> Self {
        WsjtxSettings {
            call: String::new(),
            grid: String::new(),
            serial_port: String::new(),
            baud: 38_400,
            rig: String::new(),
            audio_in: String::new(),
            audio_out: String::new(),
            in_right: false,
            out_attenuation: 0.0,
            tx_delay: 0.2,
            tx_first: true,
            dial_hz: 0,
            tx_freq: 1500,
            mode: "FT8".into(),
            ptt_cat: true,
            ptt_method: "cat".into(),
            ptt_port: String::new(),
            network_port: String::new(),
            present: None,
        }
    }
}

/// Qt's ini escaping in a value: `\\`, `\n`, `\t`, `\xNNNN` (UTF-16 code units, up to four hex
/// digits) and octal `\0`..`\377`. Anything else after a backslash is kept as is.
fn unescape(v: &str) -> String {
    if !v.contains('\\') {
        return v.to_string();
    }
    let c: Vec<char> = v.chars().collect();
    let mut units: Vec<u16> = Vec::new();
    let mut i = 0;
    let push = |units: &mut Vec<u16>, ch: char| {
        let mut b = [0u16; 2];
        units.extend_from_slice(ch.encode_utf16(&mut b));
    };
    while i < c.len() {
        if c[i] != '\\' || i + 1 >= c.len() {
            push(&mut units, c[i]);
            i += 1;
            continue;
        }
        i += 1;
        match c[i] {
            'x' => {
                let mut n: u32 = 0;
                let mut digits = 0;
                while digits < 4 && i + 1 < c.len() && c[i + 1].is_ascii_hexdigit() {
                    n = n * 16 + c[i + 1].to_digit(16).unwrap_or(0);
                    i += 1;
                    digits += 1;
                }
                if digits == 0 {
                    push(&mut units, 'x');
                } else {
                    units.push(n as u16);
                }
            }
            '0'..='7' => {
                let mut n: u32 = 0;
                let mut digits = 0;
                while digits < 3 && i < c.len() && ('0'..='7').contains(&c[i]) {
                    n = n * 8 + c[i].to_digit(8).unwrap_or(0);
                    i += 1;
                    digits += 1;
                }
                units.push(n as u16);
                continue;
            }
            'n' => push(&mut units, '\n'),
            't' => push(&mut units, '\t'),
            'r' => push(&mut units, '\r'),
            other => push(&mut units, other),
        }
        i += 1;
    }
    String::from_utf16_lossy(&units)
}

impl WsjtxSettings {
    pub fn load() -> Option<WsjtxSettings> {
        let bytes = std::fs::read(paths::wsjtx_ini()).ok()?;
        // Qt writes Latin-1 characters raw: not UTF-8, but every byte is a character.
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
        };
        Self::parse(&text)
    }

    /// Whether WSJT-X.ini supplied a usable value for an imported field with a default.
    pub fn has(&self, field: &str) -> bool {
        self.present.as_ref().is_none_or(|p| p.contains(field))
    }

    pub fn parse(text: &str) -> Option<WsjtxSettings> {
        let mut s = WsjtxSettings::default();
        let mut present = std::collections::BTreeSet::new();
        let mut section = "";
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim_end_matches('\r');
            if line.starts_with('[') {
                section = line;
                continue;
            }
            if !["[Configuration]", "[Common]", "[MainWindow]"].contains(&section) {
                continue;
            }
            let Some(eq) = line.find('=') else { continue };
            let k = &line[..eq];
            let mut v = &line[eq + 1..];
            // Qt quotes values with commas or leading/trailing spaces ("USB Audio CODEC ").
            if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
                v = &v[1..v.len() - 1];
            }
            let decoded = unescape(v);
            let v = decoded.as_str();
            match k {
                "MyCall" => s.call = v.to_uppercase(),
                "MyGrid" => s.grid = v.to_uppercase(),
                "CATSerialPort" => s.serial_port = v.to_string(),
                "CATSerialRate" => {
                    if let Some(b) = v.trim().parse::<u32>().ok().filter(|b| *b > 0) {
                        s.baud = b;
                        present.insert("baud");
                    }
                }
                "Rig" => s.rig = v.to_string(),
                "SoundInName" => s.audio_in = v.to_string(),
                "SoundOutName" => s.audio_out = v.to_string(),
                "AudioInputChannel" => {
                    if matches!(v.trim(), "Mono" | "Left" | "Right" | "Both") {
                        s.in_right = v.trim() == "Right";
                        present.insert("in_right");
                    }
                }
                "OutAttenuation" => {
                    if let Some(a) = v.trim().parse::<f64>().ok().filter(|a| a.is_finite()) {
                        s.out_attenuation = a;
                        present.insert("attenuation");
                    }
                }
                "TxDelay" => {
                    if let Some(d) = v.trim().parse::<f64>().ok().filter(|d| d.is_finite() && *d >= 0.0) {
                        s.tx_delay = d;
                        present.insert("tx_delay");
                    }
                }
                "TxFirst" => {
                    if let Ok(first) = v.trim().parse::<bool>() {
                        s.tx_first = first;
                        present.insert("tx_first");
                    }
                }
                "DialFreq" => s.dial_hz = v.parse().unwrap_or(0),
                "TxFreq" => {
                    if let Some(f) = v.trim().parse::<i32>().ok().filter(|f| *f > 0) {
                        s.tx_freq = f;
                        present.insert("tx_freq");
                    }
                }
                "Mode" => s.mode = v.to_string(),
                "PTTMethod" => {
                    if let Some(method) = ["CAT", "RTS", "DTR", "VOX"].iter().find(|m| v.contains(&format!("PTT_method_{m}"))) {
                        s.ptt_cat = *method == "CAT";
                        s.ptt_method = method.to_ascii_lowercase();
                        present.insert("ptt_method");
                    }
                }
                "PTTport" => {
                    s.ptt_port = if v == "CAT" || v == "None" { String::new() } else { v.to_string() };
                    present.insert("ptt_port");
                }
                "CATNetworkPort" => s.network_port = v.to_string(),
                _ => {}
            }
        }
        if s.call.is_empty() {
            None
        } else {
            s.present = Some(present);
            Some(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_ini() {
        let s = WsjtxSettings::parse(
            "[Configuration]\r\nMyCall=k1abc\r\nMyGrid=fn42\r\nSoundInName=\"USB Audio CODEC \"\r\nCATSerialRate=4800\r\nPTTMethod=@Variant(PTT_method_RTS)\r\n[Other]\r\nMyCall=X\r\n",
        )
        .unwrap();
        assert_eq!(s.call, "K1ABC");
        assert_eq!(s.grid, "FN42");
        assert_eq!(s.audio_in, "USB Audio CODEC ");
        assert_eq!(s.baud, 4800);
        assert!(!s.ptt_cat);
        assert_eq!(s.ptt_method, "rts");
        assert_eq!(s.ptt_port, "");
    }

    #[test]
    fn only_keys_that_are_present_and_valid_count() {
        let s = WsjtxSettings::parse("[Configuration]\nMyCall=K1ABC\nCATSerialRate=0\nTxDelay=abc\nTxFreq=-5\nTxFirst=unknown\nAudioInputChannel=unknown\nPTTMethod=unknown\n").unwrap();
        for f in ["baud", "tx_delay", "tx_freq", "attenuation", "tx_first", "in_right", "ptt_method", "ptt_port"] {
            assert!(!s.has(f), "{f}");
        }
        let s = WsjtxSettings::parse("[Common]\nMyCall=K1ABC\nCATSerialRate=9600\nTxFreq=1200\n").unwrap();
        assert!(s.has("baud") && s.has("tx_freq") && !s.has("tx_delay"));
        assert_eq!((s.baud, s.tx_freq), (9600, 1200));
        // Built in code: every field counts.
        assert!(WsjtxSettings::default().has("baud"));
    }

    #[test]
    fn qt_escapes_are_decoded() {
        assert_eq!(unescape("Mikrofon (H\\xf6rer)"), "Mikrofon (H\u{f6}rer)");
        assert_eq!(unescape("\\x65e5\\x672c"), "\u{65e5}\u{672c}");
        assert_eq!(unescape("a\\\\b"), "a\\b");
        assert_eq!(unescape("\\xd83d\\xde00"), "\u{1f600}");
        assert_eq!(unescape("plain"), "plain");
        let s = WsjtxSettings::parse("\u{feff}[Configuration]\nMyCall=K1ABC\nSoundInName=\"Mikrofon (H\\xf6rer)\"\n").unwrap();
        assert_eq!(s.audio_in, "Mikrofon (H\u{f6}rer)");
    }

    #[test]
    fn ptt_and_network_settings() {
        let s = WsjtxSettings::parse(
            "[Configuration]\nMyCall=K1ABC\nRig=FLRig FLRig\nCATNetworkPort=127.0.0.1:12345\nPTTMethod=@Variant(\\0\\0\\0\\x7f\\0\\0\\0\\x1eTransceiverFactory::PTTMethod\\0\\0\\0\\0\\xfPTT_method_VOX\\0)\nPTTport=/dev/ttyUSB1\n",
        )
        .unwrap();
        assert_eq!(s.rig, "FLRig FLRig");
        assert_eq!(s.network_port, "127.0.0.1:12345");
        assert_eq!(s.ptt_method, "vox");
        assert_eq!(s.ptt_port, "/dev/ttyUSB1");
    }
}

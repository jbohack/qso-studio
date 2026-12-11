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
        }
    }
}

impl WsjtxSettings {
    pub fn load() -> Option<WsjtxSettings> {
        let text = std::fs::read_to_string(paths::wsjtx_ini()).ok()?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Option<WsjtxSettings> {
        let mut s = WsjtxSettings::default();
        let mut section = "";
        for line in text.lines() {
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
            match k {
                "MyCall" => s.call = v.to_uppercase(),
                "MyGrid" => s.grid = v.to_uppercase(),
                "CATSerialPort" => s.serial_port = v.to_string(),
                "CATSerialRate" => s.baud = v.parse().unwrap_or(38_400),
                "Rig" => s.rig = v.to_string(),
                "SoundInName" => s.audio_in = v.to_string(),
                "SoundOutName" => s.audio_out = v.to_string(),
                "AudioInputChannel" => s.in_right = v == "Right",
                "OutAttenuation" => s.out_attenuation = v.parse().unwrap_or(0.0),
                "TxDelay" => s.tx_delay = v.parse().unwrap_or(0.2),
                "TxFirst" => s.tx_first = v == "true",
                "DialFreq" => s.dial_hz = v.parse().unwrap_or(0),
                "TxFreq" => s.tx_freq = v.parse().unwrap_or(1500),
                "Mode" => s.mode = v.to_string(),
                "PTTMethod" => {
                    s.ptt_cat = v.contains("PTT_method_CAT");
                    s.ptt_method = ["CAT", "RTS", "DTR", "VOX"]
                        .iter()
                        .find(|m| v.contains(&format!("PTT_method_{m}")))
                        .map(|m| m.to_ascii_lowercase())
                        .unwrap_or_else(|| "cat".into());
                }
                "PTTport" => s.ptt_port = if v == "CAT" || v == "None" { String::new() } else { v.to_string() },
                "CATNetworkPort" => s.network_port = v.to_string(),
                _ => {}
            }
        }
        if s.call.is_empty() {
            None
        } else {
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

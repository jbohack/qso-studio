//! Settings: one JSON file in the data folder (settings.json), written whenever a setting changes.
//! The first run, with no file yet, starts from WSJT-X's settings if it has any.

use qso_common::{paths, Bands, WsjtxSettings};
use qso_radio::{PttMethod, RigConfig, RigKind};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecoderChoice {
    Wsjtx,
    Jtdx,
    /// Keep the original key for saved settings and web clients.
    #[serde(rename = "auto")]
    Hybrid,
    #[default]
    #[serde(other)]
    Native,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub my_call: String,
    pub my_grid: String,
    /// A confirmed field location is scoped to a single UTC day, never to settings.json.
    #[serde(skip)]
    pub(crate) field_grid: Option<(String, i64)>,
    pub audio_in: String,
    pub audio_out: String,
    /// Exact notification output name. Empty follows the system default.
    pub sound_output: String,
    pub in_right: bool,
    pub serial_port: String,
    pub baud: u32,
    /// Which command set the radio speaks (Auto: Yaesu, Kenwood or FX-4CR from ID and firmware, else Icom).
    pub rig_type: RigKind,
    /// Icom CI-V address in hex ("94"); empty: found by asking.
    pub civ_address: String,
    /// Hamlib's model number, for `rig_type` hamlib.
    pub hamlib_model: u32,
    /// "host:port" of a running rigctld, or of a networked Hamlib radio (FLRig…).
    pub rig_address: String,
    pub ptt_method: PttMethod,
    /// A separate port whose RTS / DTR keys the radio (empty: the CAT port).
    pub ptt_port: String,
    pub tx_freq: i32,
    pub rx_freq: i32,
    /// dB below full scale.
    pub attenuation: f64,
    pub tx_delay: f64,
    /// "FT8", "FT4" or "FT2".
    pub mode: String,
    /// OpMode's raw value ("auto", "hunt", "run").
    pub op_mode: String,
    pub manual_control: bool,
    pub cq_word: String,
    pub tx_first: bool,
    pub max_calls: i32,
    #[serde(rename = "maxCallsFT4")]
    pub max_calls_ft4: i32,
    #[serde(rename = "maxCallsFT2")]
    pub max_calls_ft2: i32,
    #[serde(rename = "ft2DialHz")]
    pub ft2_dial_hz: Option<u64>,
    pub skip_worked: bool,
    /// Only DX (another country): the lists show only DX, and Hunt and Auto answer only DX.
    pub dx_only: bool,
    pub watchdog_minutes: i32,
    pub depth: i32,
    pub decoder_choice: DecoderChoice,
    #[serde(rename = "writeWSJTXLog")]
    pub write_wsjtx_log: bool,
    pub auto_clear_freq: bool,
    pub split_fake_it: bool,
    pub tx_max_hz: i32,
    pub alert_new_country: bool,
    /// Transmitting stops (with an alert) when the radio reads an SWR this high; 0 = never.
    #[serde(rename = "swrLimit")]
    pub swr_limit: f64,
    pub sound_on_log: bool,
    pub log_sound: String,
    pub manual_band: String,
    pub web_enabled: bool,
    pub privacy_mode: bool,
    pub field_battery_saver: bool,
    pub roster_minutes: i32,
    pub record_listening_history: bool,
    pub history_retention_days: u16,
    pub lotw_upload: bool,
    pub lotw_location: String,
    /// Who signs LoTW uploads: "auto" (QSO Studio when a certificate is loaded, else TQSL),
    /// "builtin" or "tqsl".
    pub lotw_signer: String,
    pub connect_at_launch: bool,
    pub map_clean: bool,
    #[serde(rename = "mapShowQSOs")]
    pub map_show_qsos: bool,
    #[serde(rename = "importedWSJTXLog")]
    pub imported_wsjtx_log: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            my_call: String::new(),
            my_grid: String::new(),
            field_grid: None,
            audio_in: "USB Audio CODEC".into(),
            audio_out: "USB Audio CODEC".into(),
            sound_output: String::new(),
            in_right: false,
            serial_port: String::new(),
            baud: 38_400,
            rig_type: RigKind::Auto,
            civ_address: String::new(),
            hamlib_model: 0,
            rig_address: String::new(),
            ptt_method: PttMethod::Cat,
            ptt_port: String::new(),
            tx_freq: 1500,
            rx_freq: 1500,
            attenuation: 0.0,
            tx_delay: 0.2,
            mode: "FT8".into(),
            op_mode: "auto".into(),
            manual_control: false,
            cq_word: String::new(),
            tx_first: true,
            max_calls: 2,
            max_calls_ft4: 2,
            max_calls_ft2: 2,
            ft2_dial_hz: None,
            skip_worked: true,
            dx_only: false,
            watchdog_minutes: 20,
            depth: 3,
            decoder_choice: DecoderChoice::default(),
            write_wsjtx_log: true,
            auto_clear_freq: true,
            split_fake_it: true,
            tx_max_hz: 2600,
            alert_new_country: true,
            swr_limit: 3.0,
            sound_on_log: true,
            log_sound: crate::sound::default_name("").into(),
            manual_band: "20m".into(),
            web_enabled: false,
            privacy_mode: false,
            field_battery_saver: false,
            roster_minutes: 3,
            record_listening_history: false,
            history_retention_days: 90,
            lotw_upload: true,
            lotw_location: String::new(),
            lotw_signer: "auto".into(),
            connect_at_launch: true,
            map_clean: true,
            map_show_qsos: true,
            imported_wsjtx_log: false,
        }
    }
}

/// A CI-V address as typed: hex, with or without "0x" or "h" ("94", "0x94", "94h").
pub fn parse_civ(s: &str) -> Option<u8> {
    let t = s.trim().trim_start_matches("0x").trim_start_matches("0X").trim_end_matches(['h', 'H']);
    if t.is_empty() {
        return None;
    }
    u8::from_str_radix(t, 16).ok()
}

/// Where the settings came from on this run (logged once at start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Saved,
    Wsjtx,
    Defaults,
    Unreadable(String),
}

/// A call sign as typed ("k1abc/p "), or None if it isn't one.
pub(crate) fn call_sign(v: &str) -> Option<String> {
    if !v.is_ascii() {
        return None;
    }
    let c: String = v.trim().to_uppercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '/').collect();
    qso_common::Calls::is_callsign(&c).then_some(c)
}

/// A grid as typed, written "FN42" or "FN42ab"; None if it isn't one.
pub(crate) fn grid_square(v: &str) -> Option<String> {
    let g = v.trim();
    if !g.is_ascii() || !qso_common::Locator::is_grid(g) {
        return None;
    }
    Some(if g.len() == 6 { format!("{}{}", g[..4].to_uppercase(), g[4..].to_lowercase()) } else { g.to_uppercase() })
}

/// Keep the entire audio passband clear of band edges.
pub(crate) fn valid_ft2_dial(hz: u64) -> Option<&'static qso_common::Band> {
    let band = Bands::band(hz)?;
    (band.name != "60m" && hz.checked_add(3_100).and_then(Bands::band) == Some(band)).then_some(band)
}

impl Settings {
    pub(crate) fn operating_grid(&self) -> &str {
        self.field_grid.as_ref().map_or(&self.my_grid, |(grid, _)| grid)
    }

    pub(crate) fn dial(&self, band: &str, mode: qso_common::FtxMode) -> Option<u64> {
        if mode == qso_common::FtxMode::Ft2 {
            if let Some(hz) = self.ft2_dial_hz.filter(|&hz| valid_ft2_dial(hz).is_some_and(|b| b.name == band)) {
                return Some(hz);
            }
        }
        Bands::dial(band, mode)
    }

    pub fn path() -> PathBuf {
        paths::data_dir().join("settings.json")
    }

    /// Use WSJT-X or first-run defaults only when there is no saved file.
    pub fn load() -> (Settings, Origin) {
        match Self::read_saved(&Self::path()) {
            Ok(Some(s)) => return (s.clamped(), Origin::Saved),
            Ok(None) => {}
            Err(e) => {
                let safe = Settings { connect_at_launch: false, web_enabled: false, lotw_upload: false, ..Settings::default() };
                return (safe, Origin::Unreadable(e.to_string()));
            }
        }
        if paths::simulate() {
            return (Settings::default(), Origin::Defaults);
        }
        if let Some(w) = WsjtxSettings::load() {
            let mut s = Settings::default();
            let _ = s.apply_wsjtx(&w);
            s.manual_band = Bands::name(w.dial_hz);
            if s.manual_band.is_empty() || Bands::dial(&s.manual_band, qso_common::FtxMode::Ft8).is_none() {
                s.manual_band = "20m".into();
            }
            s.mode = w.mode.parse::<qso_common::FtxMode>().unwrap_or_default().name().into();
            return (s.clamped(), Origin::Wsjtx);
        }
        (Settings::default(), Origin::Defaults)
    }

    /// Station, radio and audio settings from WSJT-X (first run, and Settings' Import). A call or
    /// grid that isn't one is left as it was; what was left comes back as notes.
    pub fn apply_wsjtx(&mut self, w: &WsjtxSettings) -> Vec<String> {
        let mut kept = Vec::new();
        match call_sign(&w.call) {
            Some(c) => self.my_call = c,
            None if w.call.trim().is_empty() => {}
            None => kept.push(format!("Kept your call: “{}” from WSJT-X isn't a call sign", w.call.trim())),
        }
        match grid_square(&w.grid) {
            Some(g) => self.my_grid = g,
            None if w.grid.trim().is_empty() => {}
            None => kept.push(format!("Kept your grid: “{}” from WSJT-X isn't a grid like FN42 or FN42ab", w.grid.trim())),
        }
        if !w.audio_in.is_empty() {
            self.audio_in = w.audio_in.clone();
        }
        if !w.audio_out.is_empty() {
            self.audio_out = w.audio_out.clone();
        }
        if w.has("in_right") {
            self.in_right = w.in_right;
        }
        if !w.serial_port.is_empty() {
            self.serial_port = w.serial_port.clone();
        }
        if w.has("baud") {
            self.baud = w.baud;
        }
        // The radio as WSJT-X has it; one QSO Studio can't reach (DX Lab, HRD, OmniRig) is left as it was.
        if let Some((kind, model)) = qso_radio::rig::for_wsjtx_rig(&w.rig) {
            self.rig_type = kind;
            self.hamlib_model = model;
            if !w.network_port.is_empty() && kind.is_hamlib() {
                self.rig_address = w.network_port.clone();
            }
        } else if let Some(why) = qso_radio::rig::wsjtx_rig_unavailable(&w.rig, hamlib_state().as_ref().map(|v| v.as_deref())) {
            kept.push(format!("Kept your radio type: {why}"));
        }
        if w.has("ptt_method") {
            if let Some(m) = PttMethod::from_name(&w.ptt_method) {
                self.ptt_method = m;
            }
        }
        if w.has("ptt_port") {
            self.ptt_port = w.ptt_port.clone();
        }
        // Only what WSJT-X.ini really had: a missing key must not reset the operator's own value.
        if w.has("tx_freq") {
            self.tx_freq = w.tx_freq;
        }
        if w.has("attenuation") {
            self.attenuation = w.out_attenuation;
        }
        if w.has("tx_delay") {
            self.tx_delay = w.tx_delay;
        }
        if w.has("tx_first") {
            self.tx_first = w.tx_first;
        }
        kept
    }

    /// A manually selected radio type may have different connection defaults.
    pub(crate) fn select_rig(&mut self, kind: RigKind) {
        if kind == RigKind::Fx4cr && self.rig_type != kind {
            self.baud = 115_200;
            self.ptt_method = PttMethod::Cat;
            self.ptt_port.clear();
        }
        self.rig_type = kind;
    }

    /// How to reach the radio.
    pub fn rig_config(&self) -> RigConfig {
        RigConfig {
            kind: self.rig_type,
            port: self.serial_port.clone(),
            baud: self.baud,
            civ_address: parse_civ(&self.civ_address),
            hamlib_model: self.hamlib_model,
            address: self.rig_address.trim().to_string(),
            ptt: self.ptt_method,
            ptt_port: Some(self.ptt_port.clone()).filter(|p| !p.trim().is_empty()),
        }
    }

    /// Into the ranges the Settings page allows (a file edited by hand, or WSJT-X's own values).
    pub(crate) fn clamped(mut self) -> Settings {
        self.tx_max_hz = self.tx_max_hz.clamp(1000, 3000);
        let within = |v: f64, lo: f64, hi: f64, default: f64| if v.is_finite() { v.clamp(lo, hi) } else { default };
        self.tx_delay = within(self.tx_delay, 0.0, 0.5, 0.2);
        self.attenuation = within(self.attenuation, 0.0, 30.0, 0.0);
        self.depth = self.depth.clamp(1, 3);
        self.roster_minutes = self.roster_minutes.clamp(1, 15);
        self.history_retention_days = self.history_retention_days.clamp(1, 90);
        self.tx_freq = self.tx_freq.clamp(200, 2900);
        self.rx_freq = self.rx_freq.clamp(200, 2900);
        if !crate::sound::names(&self.sound_output).contains(&self.log_sound.as_str()) {
            self.log_sound = crate::sound::default_name(&self.sound_output).into();
        }
        self
    }

    fn read_saved(path: &Path) -> io::Result<Option<Self>> {
        match path.metadata() {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "settings path is not a file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound
                && path.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => return Ok(None),
            Err(e) => return Err(e),
        }
        let bytes = std::fs::read(path)?;
        serde_json::from_slice(&bytes).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Preserve unreadable originals and replace valid settings only after the new file is complete.
    pub fn save(&self) -> io::Result<()> {
        self.save_at(&Self::path())
    }

    fn save_at(&self, path: &Path) -> io::Result<()> {
        Self::read_saved(path).map_err(|e| {
            io::Error::new(e.kind(), format!("couldn't read {}; move it aside or repair it before saving ({e})", path.display()))
        })?;
        crate::files::replace_file(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Saved, but changed while operating rather than on the Settings page: they don't make an open
/// Settings page reload.
pub const OPERATING_KEYS: [&str; 9] = ["txFreq", "rxFreq", "mode", "opMode", "manualControl", "manualBand", "mapClean", "mapShowQSOs", "dxOnly"];

/// Whether Hamlib is installed (Some) and, if so, its version.
pub(crate) fn hamlib_state() -> Option<Option<String>> {
    qso_radio::rig::hamlib::find_rigctld().map(|_| qso_radio::rig::hamlib::version())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoder_choice_defaults_to_native_and_preserves_saved_choices() {
        assert_eq!(Settings::default().decoder_choice, DecoderChoice::Native);
        for old in [r#"{"depth":2}"#, r#"{"depth":2,"decoderChoice":"future"}"#] {
            let s: Settings = serde_json::from_str(old).unwrap();
            assert_eq!((s.depth, s.decoder_choice), (2, DecoderChoice::Native));
        }
        for key in ["auto", "native", "wsjtx", "jtdx"] {
            let value = serde_json::json!({"decoderChoice": key});
            let s: Settings = serde_json::from_value(value).unwrap();
            assert_eq!(serde_json::to_value(s).unwrap()["decoderChoice"], key);
        }
    }

    #[test]
    fn network_sharing_requires_opt_in() {
        assert!(!Settings::default().web_enabled);
        for (saved, enabled) in [(r#"{}"#, false), (r#"{"webEnabled":true}"#, true), (r#"{"webEnabled":false}"#, false)] {
            let s: Settings = serde_json::from_str(saved).unwrap();
            assert_eq!(s.web_enabled, enabled);
            assert_eq!(serde_json::to_value(s).unwrap()["webEnabled"], enabled);
        }
    }

    #[test]
    fn field_battery_saver_is_opt_in_and_round_trips() {
        let missing: Settings = serde_json::from_str("{}").unwrap();
        assert!(!missing.field_battery_saver);
        let enabled: Settings = serde_json::from_str(r#"{"fieldBatterySaver":true}"#).unwrap();
        assert!(enabled.field_battery_saver);
        assert_eq!(serde_json::to_value(enabled).unwrap()["fieldBatterySaver"], true);
    }

    #[test]
    fn json_keys() {
        let j = serde_json::to_value(Settings::default()).unwrap();
        for k in ["myCall", "maxCallsFT4", "writeWSJTXLog", "txMaxHz", "splitFakeIt", "importedWSJTXLog", "mapShowQSOs"] {
            assert!(j.get(k).is_some(), "{k}");
        }
        let s: Settings = serde_json::from_str(r#"{"myCall":"K1ABC","baud":4800,"unknown":1}"#).unwrap();
        assert_eq!(s.my_call, "K1ABC");
        assert_eq!(s.baud, 4800);
        assert_eq!(s.tx_freq, 1500);
        // Settings saved before radio types existed: a Yaesu found by its ID, keyed by CAT.
        assert_eq!(s.rig_type, RigKind::Auto);
        assert_eq!(s.ptt_method, PttMethod::Cat);
        let s: Settings = serde_json::from_str(r#"{"rigType":"icom","civAddress":"94","pttMethod":"rts","pttPort":"COM4"}"#).unwrap();
        let c = s.rig_config();
        assert_eq!((c.kind, c.civ_address, c.ptt, c.ptt_port.as_deref()), (RigKind::Icom, Some(0x94), PttMethod::Rts, Some("COM4")));
    }

    #[test]
    fn notification_output_is_independent_of_radio_audio() {
        let mut s: Settings = serde_json::from_str(r#"{"audioOut":"Speakers (FX-4CR)"}"#).unwrap();
        assert_eq!(s.sound_output, "");
        s.sound_output = "Headphones".into();
        let saved = serde_json::to_value(&s).unwrap();
        assert_eq!(saved["soundOutput"], "Headphones");
        assert_eq!(saved["audioOut"], "Speakers (FX-4CR)");
        assert_eq!(serde_json::from_value::<Settings>(saved).unwrap(), s);
    }

    #[test]
    fn fx4cr_profile_defaults_and_saved_settings() {
        let mut s = Settings {
            serial_port: "cat-port".into(),
            ptt_port: "separate-ptt-port".into(),
            ptt_method: PttMethod::Dtr,
            audio_in: "radio input".into(),
            audio_out: "radio output".into(),
            connect_at_launch: false,
            ..Settings::default()
        };
        s.select_rig(RigKind::Fx4cr);
        let c = s.rig_config();
        assert_eq!((c.kind, c.baud, c.ptt), (RigKind::Fx4cr, 115_200, PttMethod::Cat));
        assert_eq!(c.port, "cat-port");
        assert!(c.ptt_port.is_none());
        assert_eq!((s.audio_in.as_str(), s.audio_out.as_str()), ("radio input", "radio output"));
        assert!(!s.connect_at_launch);

        s.ptt_method = PttMethod::Rts;
        s.select_rig(RigKind::Fx4cr);
        assert_eq!(s.ptt_method, PttMethod::Rts);
        let saved = serde_json::to_value(&s).unwrap();
        assert_eq!(saved["rigType"], "fx4cr");
        assert_eq!(serde_json::from_value::<Settings>(saved).unwrap(), s);
    }

    #[test]
    fn preserves_unreadable_settings_until_moved_aside() {
        let dir = std::env::temp_dir().join(format!("qso-unreadable-settings-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.json");
        let settings = Settings { my_call: "K1ABC".into(), ..Settings::default() };
        assert!(Settings::read_saved(&path).unwrap().is_none());
        for unreadable in [&b"{invalid"[..], &b"\xff\xfe"[..]] {
            std::fs::write(&path, unreadable).unwrap();
            assert!(Settings::read_saved(&path).is_err());
            assert!(settings.save_at(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), unreadable);
        }
        let backup = dir.join("settings.original.json");
        std::fs::rename(&path, &backup).unwrap();
        settings.save_at(&path).unwrap();
        assert_eq!(Settings::read_saved(&path).unwrap().unwrap(), settings);
        assert_eq!(std::fs::read(&backup).unwrap(), b"\xff\xfe");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn civ_addresses() {
        assert_eq!(parse_civ("94"), Some(0x94));
        assert_eq!(parse_civ("0xA4"), Some(0xA4));
        assert_eq!(parse_civ("88h"), Some(0x88));
        assert_eq!(parse_civ(""), None);
        assert_eq!(parse_civ("zz"), None);
    }

    #[test]
    fn radio_from_wsjtx() {
        let mut s = Settings::default();
        let mut w = WsjtxSettings { call: "K1ABC".into(), rig: "Icom IC-7300".into(), baud: 19_200, ..WsjtxSettings::default() };
        w.ptt_method = "dtr".into();
        w.ptt_port = "/dev/ttyUSB1".into();
        s.apply_wsjtx(&w);
        assert_eq!((s.rig_type, s.baud, s.ptt_method, s.ptt_port.as_str()), (RigKind::Icom, 19_200, PttMethod::Dtr, "/dev/ttyUSB1"));
        // A radio QSO Studio can't reach keeps what was there.
        w.rig = "DX Lab Suite Commander".into();
        s.apply_wsjtx(&w);
        assert_eq!(s.rig_type, RigKind::Icom);
    }

    #[test]
    fn wsjtx_import_keeps_values_its_ini_lacks() {
        let mut s = Settings::default();
        (s.baud, s.tx_delay, s.tx_freq) = (9_600, 0.35, 1_800);
        (s.ptt_method, s.ptt_port) = (PttMethod::Dtr, "COM10".into());
        (s.in_right, s.tx_first) = (true, true);
        let w = WsjtxSettings::parse("[Configuration]\nMyCall=K1ABC\nCATSerialRate=0\nTxFirst=unknown\nAudioInputChannel=unknown\n").unwrap();
        s.apply_wsjtx(&w);
        assert_eq!((s.baud, s.tx_delay, s.tx_freq), (9_600, 0.35, 1_800));
        assert_eq!((s.ptt_method, s.ptt_port.as_str()), (PttMethod::Dtr, "COM10"));
        assert!(s.in_right && s.tx_first);

        let w = WsjtxSettings::parse("[Configuration]\nMyCall=K1ABC\nCATSerialRate=4800\nTxFreq=1000\nTxFirst=false\nAudioInputChannel=Left\nPTTMethod=PTT_method_CAT\nPTTport=CAT\n").unwrap();
        s.apply_wsjtx(&w);
        assert_eq!((s.baud, s.tx_delay, s.tx_freq), (4_800, 0.35, 1_000));
        assert_eq!((s.ptt_method, s.ptt_port.as_str()), (PttMethod::Cat, ""));
        assert!(!s.in_right && !s.tx_first);
    }
}

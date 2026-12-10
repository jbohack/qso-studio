//! Settings (the Swift app's UserDefaults): one JSON file in the data folder, written whenever a
//! setting changes. Key names are the Swift app's, so on a Mac the first run picks up the Swift
//! app's settings (`defaults export`), and otherwise WSJT-X's, as the Swift app did.

use qso_common::{paths, Bands, WsjtxSettings};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub my_call: String,
    pub my_grid: String,
    pub audio_in: String,
    pub audio_out: String,
    pub in_right: bool,
    pub serial_port: String,
    pub baud: u32,
    pub tx_freq: i32,
    pub rx_freq: i32,
    /// dB below full scale.
    pub attenuation: f64,
    pub tx_delay: f64,
    /// "FT8" / "FT4".
    pub mode: String,
    /// OpMode's raw value ("auto", "hunt", "run").
    pub op_mode: String,
    pub manual_control: bool,
    pub cq_word: String,
    pub tx_first: bool,
    pub max_calls: i32,
    #[serde(rename = "maxCallsFT4")]
    pub max_calls_ft4: i32,
    pub skip_worked: bool,
    /// Only DX (another country): the lists show only DX, and Hunt and Auto answer only DX.
    pub dx_only: bool,
    pub watchdog_minutes: i32,
    pub depth: i32,
    #[serde(rename = "writeWSJTXLog")]
    pub write_wsjtx_log: bool,
    pub auto_clear_freq: bool,
    pub split_fake_it: bool,
    pub tx_max_hz: i32,
    pub alert_new_country: bool,
    pub sound_on_log: bool,
    pub log_sound: String,
    pub manual_band: String,
    pub web_enabled: bool,
    pub privacy_mode: bool,
    pub roster_minutes: i32,
    pub lotw_upload: bool,
    pub lotw_location: String,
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
            audio_in: "USB Audio CODEC".into(),
            audio_out: "USB Audio CODEC".into(),
            in_right: false,
            serial_port: String::new(),
            baud: 38_400,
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
            skip_worked: true,
            dx_only: false,
            watchdog_minutes: 20,
            depth: 3,
            write_wsjtx_log: true,
            auto_clear_freq: true,
            split_fake_it: true,
            tx_max_hz: 2600,
            alert_new_country: true,
            sound_on_log: true,
            log_sound: crate::sound::DEFAULT.into(),
            manual_band: "20m".into(),
            web_enabled: true,
            privacy_mode: false,
            roster_minutes: 3,
            lotw_upload: true,
            lotw_location: String::new(),
            connect_at_launch: true,
            map_clean: true,
            map_show_qsos: true,
            imported_wsjtx_log: false,
        }
    }
}

/// The copy of a settings file that couldn't be read, beside it.
pub const UNREADABLE: &str = "settings.unreadable.json";
static DAMAGED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Why the saved settings couldn't be read on this run, if they couldn't.
pub fn damaged() -> Option<&'static str> {
    DAMAGED.get().map(String::as_str)
}

/// Where the settings came from on this run (logged once at start).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Saved,
    SwiftApp,
    Wsjtx,
    Defaults,
}

impl Settings {
    pub fn path() -> PathBuf {
        paths::data_dir().join("settings.json")
    }

    /// The saved settings, else the Swift app's (macOS), else WSJT-X's, else the defaults.
    pub fn load() -> (Settings, Origin) {
        let path = Self::path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Settings>(&text) {
                Ok(s) => return (s.clamped(), Origin::Saved),
                // Damaged (a hand edit gone wrong): a copy is kept before it's written over.
                Err(e) => {
                    let copy = path.with_file_name(UNREADABLE);
                    let _ = std::fs::copy(&path, &copy);
                    eprintln!("QSO Studio: {} can't be read ({e}); copied to {}", path.display(), copy.display());
                    let _ = DAMAGED.set(e.to_string());
                }
            }
        }
        if let Some(s) = Self::from_swift_app() {
            return (s.clamped(), Origin::SwiftApp);
        }
        if let Some(w) = WsjtxSettings::load() {
            let mut s = Settings::default();
            s.apply_wsjtx(&w);
            s.manual_band = Bands::name(w.dial_hz);
            if s.manual_band.is_empty() || Bands::dial(&s.manual_band, qso_common::FtxMode::Ft8).is_none() {
                s.manual_band = "20m".into();
            }
            s.mode = if w.mode == "FT4" { "FT4".into() } else { "FT8".into() };
            return (s.clamped(), Origin::Wsjtx);
        }
        (Settings::default(), Origin::Defaults)
    }

    /// Station, radio and audio settings from WSJT-X (first run, and Settings' Import).
    pub fn apply_wsjtx(&mut self, w: &WsjtxSettings) {
        self.my_call = w.call.clone();
        self.my_grid = w.grid.clone();
        if !w.audio_in.is_empty() {
            self.audio_in = w.audio_in.clone();
        }
        if !w.audio_out.is_empty() {
            self.audio_out = w.audio_out.clone();
        }
        self.in_right = w.in_right;
        if !w.serial_port.is_empty() {
            self.serial_port = w.serial_port.clone();
        }
        self.baud = w.baud;
        self.tx_freq = w.tx_freq;
        self.attenuation = w.out_attenuation;
        self.tx_delay = w.tx_delay;
        self.tx_first = w.tx_first;
    }

    fn clamped(mut self) -> Settings {
        self.tx_max_hz = self.tx_max_hz.clamp(1000, 3000);
        self.depth = self.depth.clamp(1, 3);
        self.roster_minutes = self.roster_minutes.clamp(1, 15);
        self.tx_freq = self.tx_freq.clamp(200, 2900);
        self.rx_freq = self.rx_freq.clamp(200, 2900);
        if !crate::sound::NAMES.contains(&self.log_sound.as_str()) {
            self.log_sound = crate::sound::DEFAULT.into();
        }
        self
    }

    /// Writes the file (to a temporary one first, so a crash never leaves half a file).
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(&tmp, &path)
    }

    /// macOS: the Swift QSO Studio's settings (UserDefaults), so moving to this version keeps them.
    #[cfg(target_os = "macos")]
    fn from_swift_app() -> Option<Settings> {
        let out = std::process::Command::new("/usr/bin/defaults")
            .args(["export", "local.nyanbook.qso-studio", "-"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v: plist::Value = plist::from_bytes(&out.stdout).ok()?;
        let dict = v.as_dictionary()?;
        dict.get("myCall")?;
        // Through JSON: the plist's keys are the same as ours; ones we don't know are ignored.
        let mut map = serde_json::Map::new();
        for (k, v) in dict {
            let j = match v {
                plist::Value::String(s) => serde_json::Value::from(s.clone()),
                plist::Value::Boolean(b) => serde_json::Value::from(*b),
                plist::Value::Integer(i) => i.as_signed().map(serde_json::Value::from).unwrap_or(serde_json::Value::Null),
                plist::Value::Real(r) => serde_json::Value::from(*r),
                _ => continue,
            };
            map.insert(k.clone(), j);
        }
        // The Swift app's settings that hold whole numbers sometimes come back as reals.
        let mut s: Settings = serde_json::from_value(serde_json::Value::Object(map.clone())).ok().or_else(|| {
            for (_, v) in map.iter_mut() {
                if let Some(f) = v.as_f64() {
                    if f.fract() == 0.0 && v.is_f64() {
                        *v = serde_json::Value::from(f as i64);
                    }
                }
            }
            serde_json::from_value(serde_json::Value::Object(map)).ok()
        })?;
        // The Swift app already copied WSJT-X's log into the shared log file.
        s.imported_wsjtx_log = true;
        Some(s)
    }

    #[cfg(not(target_os = "macos"))]
    fn from_swift_app() -> Option<Settings> {
        None
    }
}

/// Saved, but changed while operating rather than on the Settings page: they don't make an open
/// Settings page reload.
pub const OPERATING_KEYS: [&str; 9] = ["txFreq", "rxFreq", "mode", "opMode", "manualControl", "manualBand", "mapClean", "mapShowQSOs", "dxOnly"];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_keys_match_swift() {
        let j = serde_json::to_value(Settings::default()).unwrap();
        for k in ["myCall", "maxCallsFT4", "writeWSJTXLog", "txMaxHz", "splitFakeIt", "importedWSJTXLog", "mapShowQSOs"] {
            assert!(j.get(k).is_some(), "{k}");
        }
        let s: Settings = serde_json::from_str(r#"{"myCall":"K1ABC","baud":4800,"unknown":1}"#).unwrap();
        assert_eq!(s.my_call, "K1ABC");
        assert_eq!(s.baud, 4800);
        assert_eq!(s.tx_freq, 1500);
    }
}

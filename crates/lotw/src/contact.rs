//! An ADIF record turned into the contact LoTW signs, exactly as TQSL's ADIF converter
//! (tqslconvert.cpp) reads, normalises and checks it.

use crate::config::{atof, Config};
use chrono::NaiveDate;
use std::collections::HashMap;

/// A contact ready to sign: the tCONTACT fields plus the MY_ fields TQSL checks against the
/// station location.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contact {
    pub call: String,
    pub band: String,
    pub mode: String,
    pub freq: String,
    pub band_rx: String,
    pub freq_rx: String,
    pub prop_mode: String,
    pub sat_name: String,
    pub date: NaiveDate,
    /// Seconds after midnight UTC.
    pub time: u32,
    /// STATION_CALLSIGN, else OPERATOR (when either looks like a call sign).
    pub my_call: String,
    pub my_dxcc: i32,
    pub my_grid: String,
    pub my_state: String,
    pub my_county: String,
    /// The state part of MY_CNTY "CT,Hartford".
    pub my_county_state: String,
    pub my_cq_zone: String,
    pub my_itu_zone: String,
    pub my_iota: String,
}

impl Contact {
    /// "2026-12-14"
    pub fn date_text(&self) -> String {
        self.date.format("%Y-%m-%d").to_string()
    }

    /// "22:49:44Z"
    pub fn time_text(&self) -> String {
        format!("{:02}:{:02}:{:02}Z", self.time / 3600, self.time / 60 % 60, self.time % 60)
    }

    /// The contact half of the signed data, in the specification's order (TQSL's qso_details,
    /// also the contact's identity in the record of signed contacts).
    pub fn sign_data(&self, cfg: &Config) -> Result<String, String> {
        let mut out = String::new();
        for spec in &cfg.sigspec.contact {
            let v = match spec.name.as_str() {
                "CALL" => self.call.clone(),
                "BAND" => self.band.clone(),
                "BAND_RX" => self.band_rx.clone(),
                "MODE" => self.mode.clone(),
                "FREQ" => self.freq.clone(),
                "FREQ_RX" => self.freq_rx.clone(),
                "PROP_MODE" => self.prop_mode.clone(),
                "SAT_NAME" => self.sat_name.clone(),
                "QSO_DATE" => self.date_text(),
                "QSO_TIME" => self.time_text(),
                other => return Err(format!("Unknown field in signing specification: {other}")),
            };
            let v = v.trim();
            if v.is_empty() {
                if spec.required {
                    return Err(format!("{} field required by signature specification not found", spec.name));
                }
            } else {
                out.push_str(v);
            }
        }
        Ok(out)
    }

    /// One line for messages: "W9XYZ 20M FT8 2026-12-14 22:49Z".
    pub fn describe(&self) -> String {
        format!("{} {} {} {} {}Z", self.call, self.band, self.mode, self.date_text(), &self.time_text()[..5])
    }
}

/// Why a record can't be signed, in TQSL's words where it has them.
pub fn from_adif(cfg: &Config, rec: &HashMap<String, String>) -> Result<Contact, String> {
    // TQSL trims every value.
    let get = |k: &str| rec.get(k).map(|v| v.trim()).unwrap_or("");
    let call = get("call").to_uppercase();
    if call.is_empty() {
        return Err("Invalid contact - QSO does not specify a Callsign".into());
    }
    let mut band = get("band").to_uppercase();
    let freq = clean_freq(get("freq"));
    let freq_rx = clean_freq(get("freq_rx"));
    let band_given = !get("band").is_empty() || !get("freq").is_empty();
    if !band_given {
        return Err("Invalid contact - QSO does not specify a band or frequency".into());
    }
    let mode = get("mode").to_uppercase();
    if mode.is_empty() {
        return Err("Invalid contact - QSO does not specify a mode".into());
    }
    let submode = get("submode").to_uppercase();
    let date = get("qso_date");
    if date.is_empty() {
        return Err("Invalid contact - QSO does not specify a date".into());
    }
    let date = parse_date(date).ok_or_else(|| format!("Invalid date ({date})"))?;
    let time = get("time_on");
    if time.is_empty() {
        return Err("Invalid contact - QSO does not specify a time".into());
    }
    let time = parse_time(time).ok_or_else(|| format!("Invalid time ({time})"))?;
    if !valid_call(&call) {
        return Err(format!("Invalid amateur CALL ({call})"));
    }
    if band.is_empty() {
        band = cfg.band_for(&freq);
    }
    let mut band_rx = get("band_rx").to_uppercase();
    if band_rx.is_empty() {
        band_rx = cfg.band_for(&freq_rx);
    }
    let mode = cfg.tqsl_mode(&mode, &submode);
    if !cfg.is_mode(&mode) {
        return Err(format!("Invalid MODE ({mode})"));
    }
    if !cfg.is_band(&band) {
        return Err(format!("Invalid BAND ({band})"));
    }
    if !band_rx.is_empty() && !cfg.is_band(&band_rx) {
        return Err(format!("Invalid RX BAND ({band_rx})"));
    }
    // A frequency outside the band is dropped, not signed.
    let freq = if !freq.is_empty() && band != "SUBMM" && cfg.band_for(&freq) != band { String::new() } else { freq };
    let freq_rx =
        if !freq_rx.is_empty() && !band_rx.is_empty() && band_rx != "SUBMM" && cfg.band_for(&freq_rx) != band_rx { String::new() } else { freq_rx };
    let prop_mode = get("prop_mode").to_uppercase();
    let mut sat_name = get("sat_name").to_uppercase();
    // Two-line elements call it AO-07; LoTW wants AO-7.
    if sat_name == "AO-07" {
        sat_name = "AO-7".into();
    }
    if !prop_mode.is_empty() && !cfg.is_propmode(&prop_mode) {
        return Err(format!("Invalid PROP_MODE ({prop_mode})"));
    }
    if !sat_name.is_empty() && !cfg.is_satellite(&sat_name) {
        return Err(format!("Invalid SAT_NAME ({sat_name})"));
    }
    if prop_mode == "SAT" && sat_name.is_empty() {
        return Err("PROP_MODE = 'SAT' but no SAT_NAME".into());
    }
    if prop_mode != "SAT" && !sat_name.is_empty() {
        return Err("SAT_NAME set but PROP_MODE is not 'SAT'".into());
    }

    let station_call = get("station_callsign").to_uppercase();
    let operator = get("operator").to_uppercase();
    let my_call = if valid_call(&station_call) {
        station_call
    } else if valid_call(&operator) {
        operator
    } else {
        String::new()
    };
    let mut my_dxcc = leading_int(get("my_dxcc")) as i32;
    let country = get("my_country");
    if !country.is_empty() {
        let country = if country.eq_ignore_ascii_case("United States") { "UNITED STATES OF AMERICA" } else { country };
        if let Some(e) = cfg.entities().find(|e| e.name.eq_ignore_ascii_case(country)) {
            if my_dxcc == 0 {
                my_dxcc = e.number;
            } else if my_dxcc != e.number {
                return Err(format!("MY_DXCC {my_dxcc} and MY_COUNTRY {country} disagree"));
            }
        }
    }
    let vucc = get("my_vucc_grids");
    let my_grid = if vucc.is_empty() { get("my_gridsquare").to_string() } else { vucc.to_string() };
    let cnty = get("my_cnty").to_uppercase();
    let (my_county_state, my_county) = match cnty.split_once(',') {
        Some((s, c)) => (s.trim().to_string(), c.trim().to_string()),
        None => (String::new(), cnty.clone()),
    };
    let zone = |v: &str| match v.parse::<i64>() {
        Ok(n) => n.to_string(),
        Err(_) => v.to_string(),
    };
    Ok(Contact {
        call,
        band,
        mode,
        freq,
        band_rx,
        freq_rx,
        prop_mode,
        sat_name,
        date,
        time,
        my_call,
        my_dxcc,
        my_grid,
        my_state: get("my_state").to_uppercase(),
        my_county,
        my_county_state,
        my_cq_zone: zone(get("my_cq_zone")),
        my_itu_zone: zone(get("my_itu_zone")),
        my_iota: get("my_iota").to_uppercase(),
    })
}

/// TQSL's fix_freq: only the first decimal point counts; a zero frequency is no frequency.
fn clean_freq(s: &str) -> String {
    let mut seen = false;
    let out: String = s
        .chars()
        .filter(|&c| {
            if c == '.' {
                let keep = !seen;
                seen = true;
                keep
            } else {
                true
            }
        })
        .collect();
    if atof(&out) == 0.0 { String::new() } else { out }
}

fn leading_int(s: &str) -> i64 {
    let s = s.trim();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s[..end].parse().unwrap_or(0)
}

/// TQSL's checkCallSign: letters, digits and slashes, at least a letter and a digit, no empty
/// part, not starting with 0, Q, or 1 other than 1A, 1M and 1S.
pub fn valid_call(call: &str) -> bool {
    let b = call.as_bytes();
    if b.len() < 3 || !b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'/') {
        return false;
    }
    if !b.iter().any(u8::is_ascii_uppercase) || !b.iter().any(u8::is_ascii_digit) {
        return false;
    }
    if b[0] == b'0' || b[0] == b'Q' || (b[0] == b'1' && !matches!(b[1], b'A' | b'M' | b'S')) {
        return false;
    }
    call.split('/').all(|p| !p.is_empty())
}

/// TQSL's tqsl_initDate: YYYYMMDD or Y-M-D. Also rejects dates that don't exist, as
/// TQSL does when it writes the record.
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let num = |s: &str| leading_int(s) as i32;
    let (y, m, d) = if let Some((y, rest)) = s.split_once('-') {
        let (m, d) = rest.split_once('-')?;
        (num(y), num(m), num(d))
    } else if s.len() == 8 && s.is_ascii() {
        (num(&s[..4]), num(&s[4..6]), num(&s[6..]))
    } else {
        return None;
    };
    if !(1..=9999).contains(&y) {
        return None;
    }
    NaiveDate::from_ymd_opt(y, m.try_into().ok()?, d.try_into().ok()?)
}

/// TQSL's tqsl_initTime: HHMM, HHMMSS, HH:MM[:SS], or HMM.
pub fn parse_time(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() < 3 {
        return None;
    }
    let mut parts = [0u32; 3];
    let mut i = 0;
    for (n, part) in parts.iter_mut().enumerate() {
        if b.len() - i < 2 {
            break;
        }
        if !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
            return None;
        }
        if n == 0 && b.len() == 3 {
            *part = (b[i] - b'0') as u32;
            i += 1;
        } else {
            *part = ((b[i] - b'0') * 10 + b[i + 1] - b'0') as u32;
            i += 2;
        }
        if b.get(i) == Some(&b':') {
            i += 1;
        }
    }
    let [h, m, sec] = parts;
    (h <= 23 && m <= 59 && sec <= 59).then_some(h * 3600 + m * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(fields: &[(&str, &str)]) -> HashMap<String, String> {
        fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The record QSO Studio logs for an FT8 contact.
    pub(crate) fn ft8() -> HashMap<String, String> {
        rec(&[
            ("call", "W9XYZ"),
            ("gridsquare", "EN52"),
            ("mode", "FT8"),
            ("rst_sent", "-12"),
            ("rst_rcvd", "-10"),
            ("qso_date", "20261214"),
            ("time_on", "224944"),
            ("band", "20m"),
            ("freq", "14.076740"),
            ("station_callsign", "K1ABC"),
            ("my_gridsquare", "FN31"),
        ])
    }

    #[test]
    fn maps_qso_studio_records() {
        let cfg = Config::bundled();
        let c = from_adif(&cfg, &ft8()).unwrap();
        assert_eq!((c.call.as_str(), c.band.as_str(), c.mode.as_str(), c.freq.as_str()), ("W9XYZ", "20M", "FT8", "14.076740"));
        assert_eq!((c.date_text(), c.time_text()), ("2026-12-14".to_string(), "22:49:44Z".to_string()));
        assert_eq!((c.my_call.as_str(), c.my_grid.as_str()), ("K1ABC", "FN31"));
        assert_eq!(c.sign_data(&cfg).unwrap(), "20MW9XYZ14.076740FT82026-12-1422:49:44Z");

        let mut ft4 = ft8();
        ft4.insert("mode".into(), "MFSK".into());
        ft4.insert("submode".into(), "FT4".into());
        assert_eq!(from_adif(&cfg, &ft4).unwrap().mode, "FT4");
        ft4.insert("submode".into(), "FT2".into());
        assert_eq!(from_adif(&cfg, &ft4).unwrap().mode, "DATA");
    }

    #[test]
    fn band_and_frequency_like_tqsl() {
        let cfg = Config::bundled();
        let mut r = ft8();
        r.remove("band");
        r.insert("freq".into(), "7.047.5".into());
        let c = from_adif(&cfg, &r).unwrap();
        assert_eq!((c.band.as_str(), c.freq.as_str()), ("40M", "7.0475"));
        // A frequency outside the logged band is dropped, the band kept.
        let mut r = ft8();
        r.insert("freq".into(), "7.074".into());
        let c = from_adif(&cfg, &r).unwrap();
        assert_eq!((c.band.as_str(), c.freq.as_str()), ("20M", ""));
        let mut r = ft8();
        r.insert("freq".into(), "0".into());
        assert_eq!(from_adif(&cfg, &r).unwrap().freq, "");
        let mut r = ft8();
        r.remove("band");
        r.insert("freq".into(), "12.5".into());
        assert_eq!(from_adif(&cfg, &r).unwrap_err(), "Invalid BAND ()");
    }

    #[test]
    fn rejects_what_tqsl_rejects() {
        let cfg = Config::bundled();
        for (k, v, err) in [
            ("call", "Q1ABC", "Invalid amateur CALL (Q1ABC)"),
            ("call", "K1ABC/", "Invalid amateur CALL (K1ABC/)"),
            ("mode", "MFSK", "Invalid MODE (DATA)"),
            ("qso_date", "20261332", "Invalid date (20261332)"),
            ("time_on", "2460", "Invalid time (2460)"),
            ("prop_mode", "SAT", "PROP_MODE = 'SAT' but no SAT_NAME"),
        ] {
            let mut r = ft8();
            r.insert(k.into(), v.into());
            let got = from_adif(&cfg, &r);
            if k == "mode" {
                // MFSK without a submode is DATA, a LoTW mode.
                assert_eq!(got.unwrap().mode, "DATA");
            } else {
                assert_eq!(got.unwrap_err(), err, "{k}={v}");
            }
        }
        let mut r = ft8();
        r.remove("time_on");
        assert!(from_adif(&cfg, &r).unwrap_err().contains("does not specify a time"));
        let mut r = ft8();
        r.insert("mode".into(), "NOTAMODE".into());
        assert_eq!(from_adif(&cfg, &r).unwrap_err(), "Invalid MODE (NOTAMODE)");
    }

    #[test]
    fn dates_times_and_calls() {
        assert_eq!(parse_date("20240229"), NaiveDate::from_ymd_opt(2024, 2, 29));
        assert_eq!(parse_date("2024-2-9"), NaiveDate::from_ymd_opt(2024, 2, 9));
        assert_eq!(parse_date("20230229"), None);
        assert_eq!(parse_date("2024"), None);
        assert_eq!(parse_time("0102"), Some(3720));
        assert_eq!(parse_time("010203"), Some(3723));
        assert_eq!(parse_time("01:02:03"), Some(3723));
        assert_eq!(parse_time("102"), Some(3720));
        assert_eq!(parse_time("1a02"), None);
        assert!(valid_call("K1ABC") && valid_call("VE3/K1ABC/P") && valid_call("1A0KM"));
        assert!(!valid_call("K1") && !valid_call("ABC") && !valid_call("12") && !valid_call("1BABC") && !valid_call("K1ABC//P"));
    }

    #[test]
    fn my_fields() {
        let cfg = Config::bundled();
        let mut r = ft8();
        r.insert("my_cnty".into(), "ct, hartford".into());
        r.insert("my_country".into(), "United States".into());
        r.insert("my_cq_zone".into(), "05".into());
        r.insert("station_callsign".into(), "not a call".into());
        r.insert("operator".into(), "k1abc".into());
        let c = from_adif(&cfg, &r).unwrap();
        assert_eq!((c.my_county_state.as_str(), c.my_county.as_str()), ("CT", "HARTFORD"));
        assert_eq!(c.my_dxcc, 291);
        assert_eq!(c.my_cq_zone, "5");
        assert_eq!(c.my_call, "K1ABC");
    }
}

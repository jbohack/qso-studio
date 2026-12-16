//! The signed upload file (.tq8): TQSL's GABBI records, gzip-compressed. Layout follows
//! tqsllib's location.cpp and tqslconvert.cpp, and the TQSL app's writer (a newline after
//! every record, gzip level 9).

use crate::cert::{pem_body, Cert};
use crate::config::Config;
use crate::contact::Contact;
use crate::location::StationLocation;
use rsa::PrivateKey;
use std::io::Write;

/// The tqsllib version whose file format this reproduces, for TQSL_IDENT.
pub const LIB_VERSION: &str = "2.8.7";

/// `<NAME:len>value` followed by a newline; an empty value is written `<NAME>`.
pub(crate) fn field(name: &str, value: &str) -> String {
    make_field(name, None, value) + "\n"
}

/// TQSL's tqsl_adifMakeField: `<NAME:len[:type]>value`, length in bytes.
pub(crate) fn make_field(name: &str, kind: Option<char>, value: &str) -> String {
    if value.is_empty() {
        return format!("<{name}>");
    }
    match kind {
        Some(k) => format!("<{name}:{}:{k}>{value}", value.len()),
        None => format!("<{name}:{}>{value}", value.len()),
    }
}

/// TQSL's first record, naming the program and the formats it used.
pub fn ident(cfg: &Config, program_version: &str) -> String {
    let text = format!(
        "QSO Studio V{program_version} Lib: V{LIB_VERSION} Config: V{} AllowDupes: false Source: ADIF 3.1.7 Writer: QSO Studio {program_version}",
        cfg.version()
    );
    format!("<TQSL_IDENT:{}>{text}\n", text.len())
}

/// The tCERT record: the certificate's base64 body without its BEGIN and END lines.
pub fn cert_record(cert: &Cert, uid: u32) -> String {
    let body = pem_body(&cert.der);
    let mut s = String::from("<Rec_Type:5>tCERT\n");
    s += &field("CERT_UID", &uid.to_string());
    s += &format!("<CERTIFICATE:{}>{body}<eor>\n", body.len());
    s
}

/// The tCONTACT record and the exact text that was signed.
pub fn contact_record(
    cfg: &Config,
    key: &PrivateKey,
    location: &StationLocation,
    contact: &Contact,
    station_uid: u32,
) -> Result<(String, String), String> {
    let mut sign_data = location.sign_data(cfg)?;
    sign_data += &contact.sign_data(cfg)?;
    let sign_data = sign_data.to_uppercase();
    let signature = crate::key::sign(key, sign_data.as_bytes())?;
    let mut s = String::from("<Rec_Type:8>tCONTACT\n");
    s += &field("STATION_UID", &station_uid.to_string());
    s += &field("CALL", &contact.call);
    s += &field("BAND", &contact.band);
    s += &field("MODE", &contact.mode);
    for (name, value) in [
        ("FREQ", &contact.freq),
        ("FREQ_RX", &contact.freq_rx),
        ("PROP_MODE", &contact.prop_mode),
        ("SAT_NAME", &contact.sat_name),
        ("BAND_RX", &contact.band_rx),
    ] {
        if !value.is_empty() {
            s += &field(name, value);
        }
    }
    s += &field("QSO_DATE", &contact.date_text());
    s += &field("QSO_TIME", &contact.time_text());
    // The base64 signature already ends in a newline.
    s += &make_field(&cfg.sigspec.field_name(), Some('6'), &signature);
    s += &field("SIGNDATA", &sign_data);
    s += "<eor>\n";
    Ok((s, sign_data))
}

/// Builds an upload file record by record, emitting tCERT and tSTATION records when the
/// certificate or the station details change, as TQSL's converter does.
pub struct Writer {
    text: String,
    certs: Vec<String>,
    current_cert: Option<String>,
    station: Option<(String, StationLocation)>,
    station_uid: u32,
    pub contacts: usize,
}

impl Writer {
    pub fn new(cfg: &Config, program_version: &str) -> Writer {
        // The TQSL app writes each record followed by a newline, so a blank line follows each.
        Writer { text: ident(cfg, program_version) + "\n", certs: Vec::new(), current_cert: None, station: None, station_uid: 0, contacts: 0 }
    }

    fn push(&mut self, record: &str) {
        self.text.push_str(record);
        self.text.push('\n');
    }

    /// Adds a signed contact. Returns the signed text.
    pub fn add(&mut self, cfg: &Config, cert: &Cert, key: &PrivateKey, location: &StationLocation, contact: &Contact) -> Result<String, String> {
        // Sign first so a failure leaves the file unchanged.
        let uid = match self.certs.iter().position(|s| s == &cert.serial) {
            Some(i) => i as u32 + 1,
            None => self.certs.len() as u32 + 1,
        };
        let mut new_station = self.station.as_ref().is_none_or(|(serial, loc)| serial != &cert.serial || loc != location);
        let station_uid = if new_station { self.station_uid + 1 } else { self.station_uid };
        let (record, signed) = contact_record(cfg, key, location, contact, station_uid)?;
        if !self.certs.contains(&cert.serial) {
            self.certs.push(cert.serial.clone());
            let r = cert_record(cert, uid);
            self.push(&r);
            new_station = true;
        }
        self.current_cert = Some(cert.serial.clone());
        if new_station {
            self.station_uid = station_uid;
            let r = location.station_record(cfg, station_uid, uid);
            self.push(&r);
            self.station = Some((cert.serial.clone(), location.clone()));
        }
        self.push(&record);
        self.contacts += 1;
        Ok(signed)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The .tq8 file: the records, gzip-compressed at level 9.
    pub fn finish(self) -> Vec<u8> {
        gzip(self.text.as_bytes())
    }
}

pub(crate) fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    // Writing to a Vec can't fail.
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn ft8() -> HashMap<String, String> {
        [
            ("call", "W9XYZ"),
            ("mode", "FT8"),
            ("qso_date", "20261214"),
            ("time_on", "224944"),
            ("band", "20m"),
            ("freq", "14.076740"),
            ("station_callsign", "K1ABC"),
            ("my_gridsquare", "FN31"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn fixtures() -> (Config, Cert, PrivateKey, StationLocation) {
        let cfg = Config::bundled();
        let cert = Cert::all_from_pem(include_str!("../tests/fixtures/user.pem")).remove(0);
        let key = crate::key::decode(include_str!("../tests/fixtures/key-plain.pem"), None).unwrap();
        let loc = crate::location::parse_station_data(include_bytes!("../tests/fixtures/tqsl-store/station_data")).unwrap().remove(0);
        (cfg, cert, key, loc)
    }

    #[test]
    fn fields_like_tqsl() {
        assert_eq!(make_field("CALL", None, "K1ABC"), "<CALL:5>K1ABC");
        assert_eq!(make_field("X", None, ""), "<X>");
        assert_eq!(make_field("SIGN_LOTW_V2.0", Some('6'), "AB\n"), "<SIGN_LOTW_V2.0:3:6>AB\n");
    }

    #[test]
    fn golden_upload_file() {
        let (cfg, cert, key, loc) = fixtures();
        let c = crate::contact::from_adif(&cfg, &ft8()).unwrap();
        let checked = loc.check_contact(&cfg, &cert.call, &c).unwrap();
        let mut w = Writer::new(&cfg, "0.2.0");
        let signed = w.add(&cfg, &cert, &key, &checked, &c).unwrap();
        assert_eq!(signed, "5FN31PR8HARTFORDCT20MW9XYZ14.076740FT82026-12-1422:49:44Z");
        let body = pem_body(&cert.der);
        let sig = include_str!("../tests/fixtures/sig-openssl.b64");
        let expected = format!(
            "<TQSL_IDENT:106>QSO Studio V0.2.0 Lib: V2.8.7 Config: V11.35 AllowDupes: false Source: ADIF 3.1.7 Writer: QSO Studio 0.2.0\n\n\
             <Rec_Type:5>tCERT\n<CERT_UID:1>1\n<CERTIFICATE:{}>{body}<eor>\n\n\
             <Rec_Type:8>tSTATION\n<STATION_UID:1>1\n<CERT_UID:1>1\n<CALL:5>K1ABC\n<DXCC:3>291\n<GRIDSQUARE:6>FN31pr\n<ITUZ:1>8\n<CQZ:1>5\n<US_STATE:2>CT\n<US_COUNTY:8>Hartford\n<eor>\n\n\
             <Rec_Type:8>tCONTACT\n<STATION_UID:1>1\n<CALL:5>W9XYZ\n<BAND:3>20M\n<MODE:3>FT8\n<FREQ:9>14.076740\n<QSO_DATE:10>2026-12-14\n<QSO_TIME:9>22:49:44Z\n\
             <SIGN_LOTW_V2.0:175:6>{sig}<SIGNDATA:57>5FN31PR8HARTFORDCT20MW9XYZ14.076740FT82026-12-1422:49:44Z\n<eor>\n\n",
            body.len()
        );
        assert_eq!(w.text(), expected);

        // A second contact at the same place reuses the records; another place adds a tSTATION.
        let mut c2 = c.clone();
        c2.call = "N0CALL".into();
        w.add(&cfg, &cert, &key, &checked, &c2).unwrap();
        let mut other = checked.clone();
        other.fields.insert("GRIDSQUARE".into(), "FN31pq".into());
        w.add(&cfg, &cert, &key, &other, &c2).unwrap();
        let t = w.text();
        assert_eq!(t.matches("tCERT").count(), 1);
        assert_eq!(t.matches("Rec_Type:8>tSTATION").count(), 2);
        assert!(t.contains("<STATION_UID:1>2\n<CERT_UID:1>1\n"));
        assert_eq!(w.contacts, 3);

        let gz = w.finish();
        let mut out = String::new();
        use std::io::Read;
        flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut out).unwrap();
        assert!(out.starts_with("<TQSL_IDENT:"));
    }
}

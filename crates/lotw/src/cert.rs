//! LoTW callsign certificates: X.509 certificates whose subject carries the call sign and
//! whose private extensions carry the DXCC entity and the range of QSO dates they may sign.

use crate::der;
use base64::Engine;
use chrono::{NaiveDate, NaiveDateTime};

const LOTW: &str = "1.3.6.1.4.1.12348.1.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cert {
    pub der: Vec<u8>,
    /// Decimal, as TQSL shows it.
    pub serial: String,
    /// OpenSSL's one-line form, "/C=US/O=…/CN=…", as TQSL compares and sends it.
    pub issuer: String,
    pub subject: String,
    pub call: String,
    pub name: String,
    pub email: String,
    pub not_before: NaiveDateTime,
    pub not_after: NaiveDateTime,
    pub qso_not_before: Option<NaiveDate>,
    pub qso_not_after: Option<NaiveDate>,
    pub dxcc: i32,
    /// "<issuer>;<serial>" of the certificate this one replaces.
    pub supersedes: Option<String>,
    pub is_ca: bool,
    /// The SubjectPublicKeyInfo, to pair the certificate with its private key.
    pub public_key: Vec<u8>,
}

fn short_name(oid: &str) -> String {
    match oid {
        "2.5.4.3" => "CN",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "street",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.5" => "serialNumber",
        "2.5.4.17" => "postalCode",
        "0.9.2342.19200300.100.1.25" => "DC",
        "1.2.840.113549.1.9.1" => "emailAddress",
        "1.3.6.1.4.1.12348.1.1" => "AROcallsign",
        other => return other.to_string(),
    }
    .to_string()
}

/// A Name as (OID, text) pairs plus OpenSSL's X509_NAME_oneline.
fn name(t: &der::Tlv) -> Result<(Vec<(String, String)>, String), String> {
    let mut pairs = Vec::new();
    let mut line = String::new();
    for rdn in der::children(t.value)? {
        for atv in der::children(rdn.value)? {
            let parts = der::children(atv.value)?;
            let (Some(o), Some(v)) = (parts.first(), parts.get(1)) else { continue };
            let oid = der::oid_text(o.value);
            let text = if v.tag == 0x1e {
                // BMPString
                let units: Vec<u16> = v.value.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(v.value).into_owned()
            };
            line.push('/');
            line.push_str(&short_name(&oid));
            line.push('=');
            for b in v.value {
                if (b' '..=b'~').contains(b) {
                    line.push(*b as char);
                } else {
                    line.push_str(&format!("\\x{b:02X}"));
                }
            }
            pairs.push((oid, text));
        }
    }
    Ok((pairs, line))
}

fn time(t: &der::Tlv) -> Result<NaiveDateTime, String> {
    let s = std::str::from_utf8(t.value).map_err(|_| "bad certificate time")?;
    let s = s.trim_end_matches('Z');
    let full = match t.tag {
        0x17 => {
            let yy: i32 = s.get(..2).and_then(|y| y.parse().ok()).ok_or("bad certificate time")?;
            format!("{}{}", if yy >= 50 { 1900 + yy } else { 2000 + yy }, &s[2..])
        }
        0x18 => s.to_string(),
        _ => return Err("bad certificate time".into()),
    };
    let full = if full.len() == 12 { format!("{full}00") } else { full };
    NaiveDateTime::parse_from_str(full.get(..14).unwrap_or(""), "%Y%m%d%H%M%S").map_err(|_| "bad certificate time".into())
}

impl Cert {
    pub fn from_der(der_bytes: &[u8]) -> Result<Cert, String> {
        let (cert, _) = der::read(der_bytes)?;
        let top = der::children(cert.value)?;
        let tbs = top.first().ok_or("not a certificate")?;
        let mut f = der::children(tbs.value)?.into_iter().peekable();
        if f.peek().is_some_and(|t| t.tag == 0xa0) {
            f.next();
        }
        let serial = f.next().filter(|t| t.tag == 0x02).ok_or("not a certificate")?;
        f.next(); // signature algorithm
        let issuer = f.next().ok_or("not a certificate")?;
        let validity = f.next().ok_or("not a certificate")?;
        let subject = f.next().ok_or("not a certificate")?;
        let spki = f.next().ok_or("not a certificate")?;
        let mut extensions = Vec::new();
        for t in f {
            if t.tag == 0xa3 {
                if let Some(list) = der::children(t.value)?.first() {
                    extensions = der::children(list.value)?;
                }
            }
        }
        let times = der::children(validity.value)?;
        let (Some(nb), Some(na)) = (times.first(), times.get(1)) else { return Err("not a certificate".into()) };
        let (_, issuer_line) = name(&issuer)?;
        let (subject_pairs, subject_line) = name(&subject)?;
        let get = |oid: &str| subject_pairs.iter().find(|(o, _)| o == oid).map(|(_, v)| v.clone()).unwrap_or_default();
        let mut c = Cert {
            der: cert.raw.to_vec(),
            serial: der::int_decimal(serial.value),
            issuer: issuer_line,
            subject: subject_line,
            call: get("1.3.6.1.4.1.12348.1.1").trim().to_uppercase(),
            name: get("2.5.4.3"),
            email: get("1.2.840.113549.1.9.1"),
            not_before: time(nb)?,
            not_after: time(na)?,
            qso_not_before: None,
            qso_not_after: None,
            dxcc: 0,
            supersedes: None,
            is_ca: false,
            public_key: spki.raw.to_vec(),
        };
        for ext in extensions {
            let parts = der::children(ext.value)?;
            let Some(o) = parts.first() else { continue };
            let oid = der::oid_text(o.value);
            let Some(value) = parts.iter().rev().find(|t| t.tag == 0x04) else { continue };
            if oid == "2.5.29.19" {
                // BasicConstraints { cA BOOLEAN DEFAULT FALSE, … }
                if let Ok((bc, _)) = der::read(value.value) {
                    c.is_ca = der::children(bc.value)?.first().is_some_and(|t| t.tag == 0x01 && t.value.first().is_some_and(|&b| b != 0));
                }
                continue;
            }
            let Some(n) = oid.strip_prefix(LOTW) else { continue };
            // TQSL's extensions hold plain text, not a DER string.
            let text = String::from_utf8_lossy(value.value).trim().to_string();
            match n {
                "2" => c.qso_not_before = crate::contact::parse_date(&text),
                "3" => c.qso_not_after = crate::contact::parse_date(&text),
                "4" => c.dxcc = text.parse().unwrap_or(0),
                "5" => c.supersedes = Some(text),
                _ => {}
            }
        }
        Ok(c)
    }

    /// Every certificate in a PEM text, in order. Unparseable blocks are skipped.
    pub fn all_from_pem(text: &str) -> Vec<Cert> {
        pem_blocks(text, "CERTIFICATE").iter().filter_map(|der| Cert::from_der(der).ok()).collect()
    }

    pub fn pem(&self) -> String {
        format!("-----BEGIN CERTIFICATE-----\n{}-----END CERTIFICATE-----\n", pem_body(&self.der))
    }

    /// Whether this certificate is a LoTW callsign certificate (not a CA or something else).
    pub fn is_callsign_cert(&self) -> bool {
        !self.is_ca && !self.call.is_empty()
    }

    pub fn expired(&self, now: NaiveDateTime) -> bool {
        self.not_after < now
    }

    /// Whether a QSO on `date` falls inside the certificate's QSO range.
    pub fn covers(&self, date: NaiveDate) -> bool {
        self.qso_not_before.is_none_or(|d| date >= d) && self.qso_not_after.is_none_or(|d| date <= d)
    }

    /// "<issuer>;<serial>", how a newer certificate names the one it supersedes.
    pub fn issuer_serial(&self) -> String {
        format!("{};{}", self.issuer, self.serial)
    }

    /// Whether `newer` says it supersedes this one. ARRL writes "/Email=" where OpenSSL writes
    /// "/emailAddress=", so both are accepted.
    pub fn superseded_by(&self, newer: &Cert) -> bool {
        newer.supersedes.as_deref().is_some_and(|s| s == self.issuer_serial() || s.replacen("/Email=", "/emailAddress=", 1) == self.issuer_serial())
    }
}

/// Base64 in 64-character lines, each ending in a newline (OpenSSL's PEM and BIO style).
pub fn pem_body(der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::with_capacity(b64.len() + b64.len() / 64 + 1);
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out
}

/// The DER of every `-----BEGIN <label>-----` block.
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&begin) {
        let after = &rest[start + begin.len()..];
        let Some(stop) = after.find(&end) else { break };
        let body: String = after[..stop].chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) {
            out.push(der);
        }
        rest = &after[stop + end.len()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lotw_extensions() {
        let c = &Cert::all_from_pem(include_str!("../tests/fixtures/user.pem"))[0];
        assert_eq!(c.call, "K1ABC");
        assert_eq!(c.serial, "4242");
        assert_eq!(c.dxcc, 291);
        assert_eq!(c.qso_not_before, NaiveDate::from_ymd_opt(2001, 1, 1));
        assert_eq!(c.qso_not_after, NaiveDate::from_ymd_opt(2035, 12, 31));
        assert_eq!(c.name, "Test Operator");
        assert_eq!(c.email, "k1abc@example.com");
        assert_eq!(c.issuer, "/O=QSO Studio Test/OU=Test Authority/CN=QSO Studio Test Root");
        assert!(c.subject.starts_with("/AROcallsign=K1ABC/CN=Test Operator"));
        assert!(c.is_callsign_cert());
        assert!(c.covers(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()));
        assert!(!c.covers(NaiveDate::from_ymd_opt(2000, 12, 31).unwrap()));
        assert_eq!(Cert::from_der(&c.der).unwrap(), *c);
        assert_eq!(Cert::all_from_pem(&c.pem())[0], *c);
        let root = &Cert::all_from_pem(include_str!("../tests/fixtures/root.pem"))[0];
        assert!(root.is_ca && !root.is_callsign_cert());
        let old = &Cert::all_from_pem(include_str!("../tests/fixtures/old.pem"))[0];
        assert!(old.expired(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap()));
        assert_eq!(old.serial, "1717");
        let mut newer = c.clone();
        newer.supersedes = Some(format!("{};1717", old.issuer));
        assert!(old.superseded_by(&newer));
        newer.supersedes = Some("/O=Other;1717".into());
        assert!(!old.superseded_by(&newer));
    }
}

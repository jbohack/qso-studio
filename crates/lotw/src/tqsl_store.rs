//! Reading what an installed TQSL keeps (~/.tqsl, or %APPDATA%\TrustedQSL on Windows): callsign
//! certificates, their private keys, station locations and ARRL's certificate status list.
//! Only read when the operator asks to import.

use crate::cert::Cert;
use crate::location::StationLocation;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// TQSL's folder: $TQSLDIR, else %APPDATA%\TrustedQSL on Windows, else ~/.tqsl.
pub fn default_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TQSLDIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(a) = std::env::var_os("APPDATA") {
            return PathBuf::from(a).join("TrustedQSL");
        }
    }
    crate::home_dir().join(".tqsl")
}

/// One record of a TQSL key file (keys/<CALL>): CALLSIGN, PRIVATE_KEY, PUBLIC_KEY and the
/// request details (TQSL_CRQ_*), by field name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyRecord {
    pub fields: HashMap<String, String>,
}

impl KeyRecord {
    pub fn get(&self, k: &str) -> &str {
        self.fields.get(k).map(String::as_str).unwrap_or("")
    }

    pub fn deleted(&self) -> bool {
        self.get("DELETED").eq_ignore_ascii_case("true")
    }

    /// The SubjectPublicKeyInfo DER of PUBLIC_KEY.
    pub fn public_key(&self) -> Option<Vec<u8>> {
        crate::cert::pem_blocks(self.get("PUBLIC_KEY"), "PUBLIC KEY").into_iter().next()
    }
}

/// Parses a key file: ADIF-like `<NAME:len>value` fields, records ended by `<eor>`.
pub fn parse_key_file(bytes: &[u8]) -> Vec<KeyRecord> {
    qso_common::adif::parse(bytes)
        .into_iter()
        .map(|r| KeyRecord { fields: r.into_iter().map(|(k, v)| (k.to_uppercase(), v)).collect() })
        .filter(|r| !r.deleted() && !r.get("PRIVATE_KEY").is_empty())
        .collect()
}

#[derive(Debug, Default)]
pub struct TqslStore {
    pub user_certs: Vec<Cert>,
    pub authorities: Vec<Cert>,
    pub keys: Vec<KeyRecord>,
    /// Serial -> ARRL's status ("Expired", "Superceded", "Invalid", …).
    pub statuses: HashMap<String, String>,
    pub locations: Vec<StationLocation>,
}

impl TqslStore {
    pub fn read(dir: &Path) -> Result<TqslStore, String> {
        if !dir.is_dir() {
            return Err(format!("No TQSL folder at {}", dir.display()));
        }
        let read_text = |p: PathBuf| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let mut s = TqslStore {
            user_certs: Cert::all_from_pem(&read_text(dir.join("certs").join("user"))),
            ..TqslStore::default()
        };
        for f in ["root", "authorities"] {
            s.authorities.extend(Cert::all_from_pem(&read_text(dir.join("certs").join(f))));
        }
        if let Ok(entries) = std::fs::read_dir(dir.join("keys")) {
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for p in paths {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                // TQSL keeps backups beside the key files.
                if name.starts_with('.') || name.ends_with(".save") || name.ends_with(".new") || name.ends_with(".bad") || !p.is_file() {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&p) {
                    s.keys.extend(parse_key_file(&bytes));
                }
            }
        }
        if let Ok(bytes) = std::fs::read(dir.join("cert_status.xml")) {
            s.statuses = parse_cert_status(&bytes);
        }
        if let Ok(bytes) = std::fs::read(dir.join("station_data")) {
            s.locations = crate::location::parse_station_data(&bytes)?;
        }
        Ok(s)
    }

    /// The key record whose public key is the certificate's.
    pub fn key_for(&self, cert: &Cert) -> Option<&KeyRecord> {
        self.keys.iter().find(|k| k.public_key().as_deref() == Some(cert.public_key.as_slice()))
    }
}

pub fn parse_cert_status(bytes: &[u8]) -> HashMap<String, String> {
    let Ok(doc) = crate::xml::parse(bytes) else { return HashMap::new() };
    let Some(top) = doc.child("CertStatus") else { return HashMap::new() };
    top.all("Cert")
        .filter_map(|c| Some((c.attr("serial")?.to_string(), c.child("status")?.text.trim().to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tqsl-store")
    }

    #[test]
    fn reads_a_tqsl_folder() {
        let s = TqslStore::read(&fixture_dir()).unwrap();
        assert_eq!(s.user_certs.iter().map(|c| c.serial.as_str()).collect::<Vec<_>>(), ["1717", "4242"]);
        assert_eq!(s.authorities.len(), 1);
        assert_eq!(s.keys.len(), 2);
        assert_eq!(s.statuses.get("1717").map(String::as_str), Some("Expired"));
        assert_eq!(s.locations.len(), 2);
        let current = &s.user_certs[1];
        let key = s.key_for(current).unwrap();
        assert_eq!(key.get("CALLSIGN"), "K1ABC");
        assert_eq!(key.get("TQSL_CRQ_ADDRESS2"), "");
        assert!(crate::key::is_encrypted(key.get("PRIVATE_KEY")));
        assert!(!crate::key::is_encrypted(s.key_for(&s.user_certs[0]).unwrap().get("PRIVATE_KEY")));
        assert!(TqslStore::read(Path::new("/nonexistent/tqsl")).is_err());
    }
}

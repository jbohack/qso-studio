//! QSO Studio's own copies of the operator's callsign certificates and private keys
//! (lotw-certificates.json in the data folder, readable only by the owner). Keys stay as
//! they were imported: password-protected keys are only ever decrypted in memory, for the
//! session, after the operator types the password.

use crate::cert::Cert;
use crate::key::{self, KeyError};
use crate::tqsl_store::TqslStore;
use chrono::{NaiveDate, NaiveDateTime};
use rsa::PrivateKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// How many days before expiry a certificate is worth renewing (TQSL's window).
pub const RENEWAL_DAYS: i64 = 180;
/// How many days before expiry to warn.
pub const WARNING_DAYS: i64 = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// PEM.
    cert: String,
    /// PEM, as imported. Absent when only the certificate is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    /// The request details (TQSL_CRQ_* fields), kept for renewals.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    request: BTreeMap<String, String>,
    /// Where it came from: "tqsl", "p12" or "tq6" (empty in files from before this was kept).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    source: String,
}

/// A key made for a certificate request, waiting for ARRL's .tq6.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingKey {
    pub call: String,
    pub dxcc: i32,
    /// "2026-12-15 10:00Z", when it was made.
    pub created: String,
    pub key: String,
    #[serde(default)]
    pub request: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    certs: Vec<Entry>,
    /// ARRL's root and intermediate certificates, PEM, for .p12 backups.
    #[serde(default)]
    authorities: Vec<String>,
    /// Serial -> ARRL's status from TQSL's cert_status.xml.
    #[serde(default)]
    statuses: BTreeMap<String, String>,
    #[serde(default)]
    pending: Vec<PendingKey>,
}

/// Why no certificate can sign a contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// No certificate for this call at all.
    NoCertificate(String),
    /// Certificates for the call, but for another DXCC entity.
    OtherEntity(String, i32),
    /// The QSO date falls outside the available certificates' QSO ranges.
    OutsideDates(String),
    /// The QSO date is after the end of every certificate's QSO range: a renewed certificate
    /// will cover it, so the contact waits for one.
    AfterEnd(String),
    Expired(String),
    /// The certificate has no private key here.
    NoKey(String),
    /// The key needs its password.
    Locked(String, String),
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::NoCertificate(c) => write!(f, "No LoTW certificate for {c}. Add it in Settings › LoTW"),
            Unusable::OtherEntity(c, d) => write!(f, "No LoTW certificate for {c} in DXCC entity {d}"),
            Unusable::OutsideDates(why) | Unusable::AfterEnd(why) => write!(f, "{why}"),
            Unusable::Expired(c) => write!(f, "The LoTW certificate for {c} has expired. Renew it, then load the new one"),
            Unusable::NoKey(c) => write!(f, "The LoTW certificate for {c} has no private key here. Import a .p12 backup of it"),
            Unusable::Locked(c, _) => write!(f, "Enter the password for {c}'s LoTW certificate in Settings › LoTW"),
        }
    }
}

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
    file: File,
    parsed: Vec<Cert>,
    /// Decrypted keys, by certificate serial, for this session only.
    unlocked: HashMap<String, PrivateKey>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub without_key: Vec<String>,
}

impl ImportReport {
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.added.is_empty() {
            parts.push(format!("added {}", self.added.join(", ")));
        }
        if !self.updated.is_empty() {
            parts.push(format!("updated {}", self.updated.join(", ")));
        }
        if !self.without_key.is_empty() {
            parts.push(format!("no private key for {}", self.without_key.join(", ")));
        }
        if parts.is_empty() { "nothing new".into() } else { parts.join("; ") }
    }
}

fn now_text() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%MZ").to_string()
}

impl Store {
    /// Opens the store at `path`. A missing file is an empty store; an unreadable one is an
    /// error (and is left alone).
    pub fn open(path: &Path) -> Result<Store, String> {
        let file: File = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("couldn't read {} ({e})", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => File { version: 1, ..File::default() },
            Err(e) => return Err(format!("couldn't read {} ({e})", path.display())),
        };
        let mut s = Store { path: path.to_path_buf(), file, parsed: Vec::new(), unlocked: HashMap::new() };
        s.reparse();
        Ok(s)
    }

    fn reparse(&mut self) {
        self.parsed = self.file.certs.iter().map(|e| Cert::all_from_pem(&e.cert).into_iter().next().unwrap_or_else(|| Cert::from_der(&[]).unwrap_or_else(|_| empty_cert()))).collect();
    }

    fn save(&mut self) -> Result<(), String> {
        self.file.version = 1;
        let data = serde_json::to_vec_pretty(&self.file).map_err(|e| e.to_string())?;
        crate::write_private(&self.path, &data).map_err(|e| format!("couldn't save {} ({e})", self.path.display()))
    }

    pub fn certs(&self) -> &[Cert] {
        &self.parsed
    }

    fn index(&self, serial: &str) -> Option<usize> {
        self.parsed.iter().position(|c| c.serial == serial)
    }

    pub fn has_key(&self, serial: &str) -> bool {
        self.index(serial).is_some_and(|i| self.file.certs[i].key.is_some())
    }

    pub fn status(&self, serial: &str) -> Option<&str> {
        self.file.statuses.get(serial).map(String::as_str)
    }

    pub fn superseded(&self, cert: &Cert) -> bool {
        self.status(&cert.serial).is_some_and(|s| s.eq_ignore_ascii_case("Superceded"))
            || self.parsed.iter().any(|other| other.serial != cert.serial && cert.superseded_by(other))
    }

    pub fn expired(&self, cert: &Cert, now: NaiveDateTime) -> bool {
        cert.expired(now) || self.status(&cert.serial).is_some_and(|s| s.eq_ignore_ascii_case("Expired") || s.eq_ignore_ascii_case("Invalid"))
    }

    /// "missing", "locked" (needs its password this session) or "ready".
    pub fn key_state(&self, serial: &str) -> &'static str {
        let Some(i) = self.index(serial) else { return "missing" };
        match &self.file.certs[i].key {
            None => "missing",
            Some(_) if self.unlocked.contains_key(serial) => "ready",
            Some(pem) if key::is_encrypted(pem) => "locked",
            Some(_) => "ready",
        }
    }

    /// Adds or updates a certificate (and its key, if given). Keeps an existing key when the
    /// new copy has none.
    fn put(
        &mut self,
        cert: &Cert,
        key_pem: Option<String>,
        request: BTreeMap<String, String>,
        source: &str,
        report: &mut ImportReport,
    ) -> Result<(), String> {
        let label = format!("{} ({})", cert.call, cert.serial);
        match self.index(&cert.serial) {
            Some(i) => {
                if self.parsed[i].der != cert.der {
                    return Err(format!("A different certificate already uses serial {}", cert.serial));
                }
                let e = &mut self.file.certs[i];
                if e.key.is_none() && key_pem.is_some() {
                    e.key = key_pem;
                    e.source = source.to_string();
                    report.updated.push(label.clone());
                }
                if e.request.is_empty() {
                    e.request = request;
                }
                if e.key.is_none() {
                    report.without_key.push(label);
                }
            }
            None => {
                if key_pem.is_none() {
                    report.without_key.push(label.clone());
                }
                self.file.certs.push(Entry { cert: cert.pem(), key: key_pem, request, source: source.to_string() });
                self.parsed.push(cert.clone());
                report.added.push(label);
            }
        }
        Ok(())
    }

    fn add_authorities(&mut self, certs: &[Cert]) {
        for c in certs {
            let pem = c.pem();
            if !self.file.authorities.contains(&pem) {
                self.file.authorities.push(pem);
            }
        }
    }

    /// Imports every callsign certificate (with its key) from a TQSL folder.
    pub fn import_tqsl(&mut self, tqsl: &TqslStore) -> Result<ImportReport, String> {
        let mut report = ImportReport::default();
        for cert in tqsl.user_certs.iter().filter(|c| c.is_callsign_cert()) {
            let rec = tqsl.key_for(cert);
            let key_pem = rec.map(|r| r.get("PRIVATE_KEY").to_string());
            let request = rec
                .map(|r| r.fields.iter().filter(|(k, _)| k.starts_with("TQSL_CRQ_")).map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            self.put(cert, key_pem, request, "tqsl", &mut report)?;
        }
        // Keys waiting for ARRL's answer to a request made in TQSL, so its .tq6 can be loaded here.
        for rec in &tqsl.keys {
            let public = rec.public_key();
            if public.is_none() || self.parsed.iter().any(|c| Some(&c.public_key) == public.as_ref()) {
                continue;
            }
            if self.file.pending.iter().any(|p| pem_public_key(&p.key) == public || p.key == rec.get("PRIVATE_KEY")) {
                continue;
            }
            let request = rec.fields.iter().filter(|(k, _)| k.starts_with("TQSL_CRQ_")).map(|(k, v)| (k.clone(), v.clone())).collect();
            let dxcc = rec.get("TQSL_CRQ_DXCC_ENTITY").parse().unwrap_or(0);
            // Keep the public key beside the private one: an encrypted key can't be opened to compare.
            let pem = format!("{}{}", rec.get("PRIVATE_KEY"), rec.get("PUBLIC_KEY"));
            self.file.pending.push(new_pending(rec.get("CALLSIGN"), dxcc, pem, request));
        }
        self.add_authorities(&tqsl.authorities);
        for (serial, status) in &tqsl.statuses {
            self.file.statuses.insert(serial.clone(), status.clone());
        }
        self.save()?;
        Ok(report)
    }

    /// Imports a .p12 backup (TQSL's "Save the callsign certificate"). The key is stored
    /// encrypted with `key_password`, or unprotected (as TQSL does) when that is empty.
    pub fn import_p12(&mut self, data: &[u8], password: &str, key_password: &str) -> Result<ImportReport, String> {
        let archive = p12_keystore::Pkcs12Archive::from_pkcs12(data, password).map_err(|e| {
            let text = e.to_string();
            if text.to_lowercase().contains("mac") { "Wrong password for the .p12 file".to_string() } else { format!("Couldn't read the .p12 file ({text})") }
        })?;
        let certs: Vec<Cert> = archive.certs.iter().filter_map(|b| Cert::from_der(b.cert.as_der()).ok()).collect();
        let mut report = ImportReport::default();
        let mut matched = false;
        for bag in &archive.keys {
            use rsa::pkcs8::DecodePrivateKey;
            let Ok(private) = PrivateKey::from_pkcs8_der(bag.key.as_der()) else { continue };
            let public = key::public_key_der(&private);
            let Some(cert) = certs.iter().find(|c| c.public_key == public && c.is_callsign_cert()) else { continue };
            let pem = key::encode(&private, Some(key_password).filter(|p| !p.is_empty()))?;
            self.put(cert, Some(pem.to_string()), BTreeMap::new(), "p12", &mut report)?;
            self.unlocked.insert(cert.serial.clone(), private);
            matched = true;
        }
        if !matched {
            return Err("The .p12 file has no LoTW callsign certificate with its private key".into());
        }
        let authorities: Vec<Cert> = certs.into_iter().filter(|c| c.is_ca).collect();
        self.add_authorities(&authorities);
        self.save()?;
        Ok(report)
    }

    /// Loads ARRL's signed certificate (.tq6) for a request made here (or a key already held).
    /// Only the certificates are read: a copy of TQSL's configuration in the file is ignored.
    pub fn import_tq6(&mut self, data: &[u8]) -> Result<ImportReport, String> {
        if data.len() > crate::TQ6_LIMIT {
            return Err(format!("The .tq6 file is larger than {} MB. Check it's the right file", crate::TQ6_LIMIT >> 20));
        }
        let doc = crate::xml::parse(data).map_err(|e| format!("Couldn't read the .tq6 file ({e})"))?;
        let certs = doc.child("tqsldata").and_then(|d| d.child("tqslcerts")).ok_or("Not a LoTW certificate file (.tq6)")?;
        let pems = |name: &str| certs.all(name).flat_map(|e| Cert::all_from_pem(&e.text)).collect::<Vec<_>>();
        let users = pems("usercert");
        if users.is_empty() {
            return Err("The .tq6 file has no callsign certificate".into());
        }
        let mut report = ImportReport::default();
        for cert in &users {
            // A newer certificate for the same call blocks an older one, as in TQSL.
            if self.parsed.iter().any(|c| c.call == cert.call && c.dxcc == cert.dxcc && c.not_before > cert.not_before && self.has_key(&c.serial)) {
                return Err(format!("A newer certificate for {} is already loaded", cert.call));
            }
            let pending = self.file.pending.iter().position(|p| {
                key::decode(&p.key, None).ok().map(|k| key::public_key_der(&k)) == Some(cert.public_key.clone())
                    || pem_public_key(&p.key).as_deref() == Some(cert.public_key.as_slice())
            });
            let existing_key = self
                .file
                .certs
                .iter()
                .zip(&self.parsed)
                .find(|(e, c)| c.public_key == cert.public_key && e.key.is_some())
                .and_then(|(e, _)| e.key.clone());
            let (key_pem, request) = match (pending, existing_key) {
                (Some(i), _) => {
                    let p = self.file.pending.remove(i);
                    (Some(p.key), p.request)
                }
                (None, Some(k)) => (Some(k), BTreeMap::new()),
                (None, None) => {
                    return Err(format!(
                        "This certificate for {} doesn't match a request made in QSO Studio. Load it in TQSL, then import from TQSL here",
                        cert.call
                    ))
                }
            };
            self.put(cert, key_pem, request, "tq6", &mut report)?;
        }
        let mut authorities = pems("rootcert");
        authorities.extend(pems("cacert"));
        self.add_authorities(&authorities);
        self.save()?;
        Ok(report)
    }

    pub fn remove(&mut self, serial: &str) -> Result<String, String> {
        let i = self.index(serial).ok_or("No such certificate")?;
        let cert = self.parsed.remove(i);
        self.file.certs.remove(i);
        self.unlocked.remove(serial);
        self.save()?;
        Ok(format!("{} ({})", cert.call, cert.serial))
    }

    /// Decrypts a key for this session. The password is not kept.
    pub fn unlock(&mut self, serial: &str, password: &str) -> Result<(), KeyError> {
        let i = self.index(serial).ok_or(KeyError::Unreadable("no such certificate".into()))?;
        let k = self.decode_key(i, Some(password))?;
        self.unlocked.insert(serial.to_string(), k);
        Ok(())
    }

    /// Forgets every decrypted key.
    pub fn lock(&mut self) {
        self.unlocked.clear();
    }

    /// The private key for a certificate, if it is here and open.
    pub fn private_key(&self, serial: &str) -> Result<PrivateKey, KeyError> {
        if let Some(k) = self.unlocked.get(serial) {
            return Ok(k.clone());
        }
        let i = self.index(serial).ok_or(KeyError::Unreadable("no such certificate".into()))?;
        self.decode_key(i, None)
    }

    fn decode_key(&self, i: usize, password: Option<&str>) -> Result<PrivateKey, KeyError> {
        let pem = self.file.certs[i].key.as_deref().ok_or(KeyError::Unreadable("no private key".into()))?;
        let private = key::decode(pem, password)?;
        if key::public_key_der(&private) != self.parsed[i].public_key {
            return Err(KeyError::Unreadable("private key does not match the certificate".into()));
        }
        Ok(private)
    }

    /// The certificate to sign a contact with, as TQSL picks it: same call and DXCC entity,
    /// QSO date in range, not expired or superseded, newest first.
    pub fn pick(&self, call: &str, dxcc: i32, date: NaiveDate, now: NaiveDateTime) -> Result<(Cert, PrivateKey), Unusable> {
        let call = call.to_uppercase();
        let same_call: Vec<&Cert> = self.parsed.iter().filter(|c| c.is_callsign_cert() && c.call == call).collect();
        if same_call.is_empty() {
            return Err(Unusable::NoCertificate(call));
        }
        let mut same: Vec<&Cert> = same_call.iter().copied().filter(|c| c.dxcc == dxcc).collect();
        if same.is_empty() {
            return Err(Unusable::OtherEntity(call, dxcc));
        }
        same.sort_by_key(|c| std::cmp::Reverse(c.not_before));
        let in_range: Vec<&Cert> = same.iter().copied().filter(|c| c.covers(date)).collect();
        if in_range.is_empty() {
            let ranges: Vec<String> = same
                .iter()
                .map(|c| format!("{} to {}", c.qso_not_before.map(|d| d.to_string()).unwrap_or_default(), c.qso_not_after.map(|d| d.to_string()).unwrap_or_default()))
                .collect();
            let last_end = same.iter().filter_map(|c| c.qso_not_after).max();
            if last_end.is_some_and(|end| date > end) {
                return Err(Unusable::AfterEnd(format!(
                    "QSO date {date} is after the end of {call}'s certificate ({}). It needs a renewed certificate: renew it in TQSL, then import it in Settings › LoTW",
                    ranges.join(", ")
                )));
            }
            return Err(Unusable::OutsideDates(format!(
                "QSO date {date} is outside {call}'s certificate ({}). Request a certificate for that date in TQSL, then import it in Settings › LoTW",
                ranges.join(", ")
            )));
        }
        let current: Vec<&Cert> = in_range.iter().copied().filter(|c| !self.expired(c, now) && !self.superseded(c)).collect();
        let Some(cert) = current.iter().find(|c| self.has_key(&c.serial)).copied() else {
            return Err(if current.is_empty() { Unusable::Expired(call) } else { Unusable::NoKey(call) });
        };
        match self.private_key(&cert.serial) {
            Ok(k) => Ok((cert.clone(), k)),
            Err(KeyError::NeedsPassword) => Err(Unusable::Locked(call, cert.serial.clone())),
            Err(e) => Err(Unusable::NoKey(format!("{call} ({e})"))),
        }
    }

    /// A .p12 backup TQSL can import: the certificate, its chain and the key, encrypted with
    /// AES-256 under `password`.
    pub fn export_p12(&self, serial: &str, password: &str) -> Result<Vec<u8>, String> {
        use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKeyChain};
        use rsa::pkcs8::EncodePrivateKey;
        if password.is_empty() {
            return Err("Choose a password for the backup".into());
        }
        let i = self.index(serial).ok_or("No such certificate")?;
        let cert = &self.parsed[i];
        let private = self.private_key(serial).map_err(|e| match e {
            KeyError::NeedsPassword => "Enter the certificate's password first".to_string(),
            e => e.to_string(),
        })?;
        let der = private.to_pkcs8_der().map_err(|e| e.to_string())?;
        let p12_key = p12_keystore::PrivateKey::from_der(der.as_bytes()).map_err(|e| e.to_string())?;
        let mut chain = vec![Certificate::from_der(&cert.der).map_err(|e| e.to_string())?];
        for pem in &self.file.authorities {
            for a in Cert::all_from_pem(pem) {
                if let Ok(c) = Certificate::from_der(&a.der) {
                    chain.push(c);
                }
            }
        }
        use sha1::Digest;
        let local_id = sha1::Sha1::digest(&cert.der).to_vec();
        let mut ks = KeyStore::new();
        ks.add_entry("TrustedQSL user certificate", KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(local_id, p12_key, chain)));
        ks.writer(password).write().map_err(|e| e.to_string())
    }

    /// Adds a key made for a certificate request.
    pub fn add_pending(&mut self, pending: PendingKey) -> Result<(), String> {
        self.file.pending.push(pending);
        self.save()
    }

    pub fn pending(&self) -> &[PendingKey] {
        &self.file.pending
    }

    pub fn request_details(&self, serial: &str) -> BTreeMap<String, String> {
        self.index(serial).map(|i| self.file.certs[i].request.clone()).unwrap_or_default()
    }

    /// For Settings: one entry per certificate, newest first per call.
    pub fn summary(&self, cfg: &crate::config::Config, now: NaiveDateTime) -> Vec<Value> {
        let mut list: Vec<&Cert> = self.parsed.iter().filter(|c| c.is_callsign_cert()).collect();
        list.sort_by(|a, b| a.call.cmp(&b.call).then(b.not_before.cmp(&a.not_before)));
        list.into_iter()
            .map(|c| {
                let days_left = (c.not_after - now).num_days();
                let expired = self.expired(c, now);
                json!({
                    "id": c.serial,
                    "call": c.call,
                    "dxcc": c.dxcc,
                    "entity": cfg.entity(c.dxcc).map(|e| e.name.clone()).unwrap_or_default(),
                    "qsoFrom": c.qso_not_before.map(|d| d.to_string()),
                    "qsoTo": c.qso_not_after.map(|d| d.to_string()),
                    "validFrom": c.not_before.format("%Y-%m-%d").to_string(),
                    "validTo": c.not_after.format("%Y-%m-%d").to_string(),
                    "daysLeft": days_left,
                    "expired": expired,
                    "superseded": self.superseded(c),
                    "expiresSoon": !expired && days_left <= WARNING_DAYS,
                    "renewable": !expired && days_left <= RENEWAL_DAYS,
                    "key": self.key_state(&c.serial),
                "protected": self.index(&c.serial).and_then(|i| self.file.certs[i].key.as_deref()).is_some_and(key::is_encrypted),
                "source": self.index(&c.serial).map(|i| self.file.certs[i].source.as_str()).unwrap_or(""),
                })
            })
            .collect()
    }

    pub fn pending_summary(&self) -> Vec<Value> {
        self.file.pending.iter().map(|p| json!({"call": p.call, "dxcc": p.dxcc, "created": p.created})).collect()
    }
}

pub(crate) fn new_pending(call: &str, dxcc: i32, key_pem: String, request: BTreeMap<String, String>) -> PendingKey {
    PendingKey { call: call.to_uppercase(), dxcc, created: now_text(), key: key_pem, request }
}

/// The public key stored next to a pending key (encrypted keys can't be opened to compare).
fn pem_public_key(key_pem: &str) -> Option<Vec<u8>> {
    crate::cert::pem_blocks(key_pem, "PUBLIC KEY").into_iter().next()
}

fn empty_cert() -> Cert {
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default().and_hms_opt(0, 0, 0).unwrap_or_default();
    Cert {
        der: Vec::new(),
        serial: String::new(),
        issuer: String::new(),
        subject: String::new(),
        call: String::new(),
        name: String::new(),
        email: String::new(),
        not_before: epoch,
        not_after: epoch,
        qso_not_before: None,
        qso_not_after: None,
        dxcc: 0,
        supersedes: None,
        is_ca: false,
        public_key: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tqsl_store::TqslStore;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qso-lotw-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("lotw-certificates.json")
    }

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn at(s: &str) -> NaiveDateTime {
        day(s).and_hms_opt(12, 0, 0).unwrap()
    }

    #[test]
    fn imports_from_tqsl_and_unlocks_for_the_session() {
        let path = temp("tqsl");
        let mut s = Store::open(&path).unwrap();
        let tqsl = TqslStore::read(&fixtures().join("tqsl-store")).unwrap();
        let r = s.import_tqsl(&tqsl).unwrap();
        assert_eq!(r.added, ["K1ABC (1717)", "K1ABC (4242)"]);
        assert!(r.without_key.is_empty());
        assert_eq!(s.key_state("4242"), "locked");
        assert_eq!(s.key_state("1717"), "ready");
        let now = at("2026-12-15");
        // A 2012 QSO is in both certificates' ranges; the current one signs it.
        assert_eq!(s.pick("k1abc", 291, day("2012-05-01"), now).unwrap_err(), Unusable::Locked("K1ABC".into(), "4242".into()));
        assert_eq!(s.pick("K1ABC", 291, day("2026-12-14"), now).unwrap_err(), Unusable::Locked("K1ABC".into(), "4242".into()));
        assert_eq!(s.pick("K1ABC", 1, day("2026-12-14"), now).unwrap_err(), Unusable::OtherEntity("K1ABC".into(), 1));
        assert_eq!(s.pick("W9XYZ", 291, day("2026-12-14"), now).unwrap_err(), Unusable::NoCertificate("W9XYZ".into()));
        assert!(matches!(s.pick("K1ABC", 291, day("2000-01-01"), now), Err(Unusable::OutsideDates(_))));
        // After the certificate's QSO end date: kept for a renewed certificate.
        let later = s.pick("K1ABC", 291, day("2036-01-02"), at("2036-01-03")).unwrap_err();
        assert!(matches!(later, Unusable::AfterEnd(_)), "{later:?}");
        assert!(later.to_string().contains("needs a renewed certificate"));
        assert_eq!(s.unlock("4242", "nope").unwrap_err(), KeyError::WrongPassword);
        s.unlock("4242", "test-pass").unwrap();
        let (cert, _) = s.pick("K1ABC", 291, day("2026-12-14"), now).unwrap();
        assert_eq!(cert.serial, "4242");
        // Passwords and decrypted keys are never written.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("test-pass") && text.contains("ENCRYPTED PRIVATE KEY"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A fresh session needs the password again.
        let again = Store::open(&path).unwrap();
        assert_eq!(again.key_state("4242"), "locked");
        let summary = again.summary(&crate::config::Config::bundled(), now);
        assert_eq!(summary[0]["id"], "4242");
        assert_eq!(summary[0]["entity"], "UNITED STATES OF AMERICA");
        assert_eq!(summary[1]["expired"], true);
        assert_eq!(summary[0]["source"], "tqsl");
        assert_eq!(summary[0]["protected"], true);
        assert_eq!(summary[1]["protected"], false);
        // Importing again changes nothing.
        let mut again = again;
        assert_eq!(again.import_tqsl(&tqsl).unwrap().describe(), "nothing new");
        assert_eq!(again.remove("1717").unwrap(), "K1ABC (1717)");
        assert_eq!(Store::open(&path).unwrap().certs().len(), 1);
        // With only the expired certificate, nothing can sign.
        let mut old = Store::open(&temp("old")).unwrap();
        old.import_tqsl(&tqsl).unwrap();
        old.remove("4242").unwrap();
        assert_eq!(old.pick("K1ABC", 291, day("2012-05-01"), now).unwrap_err(), Unusable::Expired("K1ABC".into()));
    }

    #[test]
    fn rejects_a_private_key_from_a_different_certificate() {
        let mut store = Store::open(&temp("wrong-key")).unwrap();
        let tqsl = TqslStore::read(&fixtures().join("tqsl-store")).unwrap();
        store.import_tqsl(&tqsl).unwrap();
        let i = store.index("4242").unwrap();
        store.file.certs[i].key = Some(include_str!("../tests/fixtures/old-key-plain.pem").into());
        assert!(matches!(store.private_key("4242"), Err(KeyError::Unreadable(message)) if message.contains("does not match")));
        assert!(matches!(store.unlock("4242", "test-pass"), Err(KeyError::Unreadable(message)) if message.contains("does not match")));
        assert!(!store.unlocked.contains_key("4242"));
    }

    #[test]
    fn p12_backups_in_both_directions() {
        for (name, file) in [("modern", "modern.p12"), ("legacy", "legacy.p12")] {
            let path = temp(name);
            let mut s = Store::open(&path).unwrap();
            let data = std::fs::read(fixtures().join(file)).unwrap();
            assert_eq!(s.import_p12(&data, "wrong", "").unwrap_err(), "Wrong password for the .p12 file", "{name}");
            let r = s.import_p12(&data, "test-pass", "session-pass").unwrap();
            assert_eq!(r.added, ["K1ABC (4242)"], "{name}");
            assert_eq!(s.key_state("4242"), "ready");
            let backup = s.export_p12("4242", "backup-pass").unwrap();
            // Read the backup back as a new store would.
            let path2 = temp(&format!("{name}-back"));
            let mut s2 = Store::open(&path2).unwrap();
            s2.import_p12(&backup, "backup-pass", "").unwrap();
            let k1 = s.private_key("4242").unwrap();
            let k2 = s2.private_key("4242").unwrap();
            assert_eq!(k1, k2);
            // Stored under the new password.
            assert_eq!(Store::open(&path).unwrap().key_state("4242"), "locked");
        }
    }

    #[test]
    fn tq6_needs_a_matching_key() {
        let path = temp("tq6");
        let mut s = Store::open(&path).unwrap();
        let user = std::fs::read_to_string(fixtures().join("user.pem")).unwrap();
        let root = std::fs::read_to_string(fixtures().join("root.pem")).unwrap();
        let tq6 = format!("<tqsldata><tqslcerts><rootcert>{root}</rootcert><usercert>{user}</usercert></tqslcerts></tqsldata>");
        assert!(s.import_tq6(tq6.as_bytes()).unwrap_err().contains("doesn't match a request"));
        let key = std::fs::read_to_string(fixtures().join("key-plain.pem")).unwrap();
        s.add_pending(new_pending("K1ABC", 291, key, BTreeMap::new())).unwrap();
        assert_eq!(s.pending().len(), 1);
        let gz = crate::gabbi::gzip(tq6.as_bytes());
        let r = s.import_tq6(&gz).unwrap();
        assert_eq!(r.added, ["K1ABC (4242)"]);
        assert!(s.pending().is_empty());
        assert_eq!(s.key_state("4242"), "ready");
    }

    #[test]
    fn tq6_may_carry_a_large_tqsl_configuration() {
        let read = |f: &str| std::fs::read_to_string(fixtures().join(f)).unwrap();
        let (user, root) = (read("user.pem"), read("root.pem"));
        // Made-up lookup tables, varied enough not to compress away.
        let mut seed = 1u32;
        let places: String = (0..12_000)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                format!("<place id=\"{i}\" zone=\"{}\">Sample {seed:08x}</place>", seed % 40)
            })
            .collect();
        let tq6 = |padding: usize| {
            format!(
                "<tqsldata><tqslcerts><rootcert>{root}</rootcert><usercert>{user}</usercert></tqslcerts>\
                 <tqslconfig><places>{places}</places>{}</tqslconfig></tqsldata>",
                " ".repeat(padding)
            )
        };
        let plain = tq6(0);
        let gz = crate::gabbi::gzip(plain.as_bytes());
        assert!(plain.len() > 487 << 10 && gz.len() > 70 << 10, "{} bytes, {} compressed", plain.len(), gz.len());
        // As large as a file may be, and one byte more.
        let largest = tq6(crate::TQ6_LIMIT - plain.len());
        assert_eq!(largest.len(), crate::TQ6_LIMIT);
        for (name, file) in [("tq6-config", gz.as_slice()), ("tq6-largest", largest.as_bytes())] {
            let mut s = Store::open(&temp(name)).unwrap();
            s.add_pending(new_pending("K1ABC", 291, read("key-plain.pem"), BTreeMap::new())).unwrap();
            assert_eq!(s.import_tq6(file).unwrap().added, ["K1ABC (4242)"], "{name}");
            assert_eq!(s.key_state("4242"), "ready", "{name}");
        }
        let mut s = Store::open(&temp("tq6-over")).unwrap();
        let over = tq6(crate::TQ6_LIMIT - plain.len() + 1);
        assert!(s.import_tq6(over.as_bytes()).unwrap_err().contains("larger than 1 MB"));
    }
}

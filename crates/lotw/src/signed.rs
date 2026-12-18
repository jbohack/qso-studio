//! The record of contacts already uploaded (lotw-signed.jsonl), so the whole log can be sent
//! again without sending anything twice. Keyed as TQSL keys its upload database: the
//! certificate's call followed by the contact's signed fields; the value is the station
//! details it was signed with.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub station: String,
}

/// What the record says about a contact about to be signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    New,
    /// Uploaded before from the same station details.
    Duplicate,
    /// Uploaded before from different station details (TQSL refuses these too).
    Changed(String),
}

#[derive(Clone)]
pub struct Signed {
    path: PathBuf,
    map: HashMap<String, String>,
}

impl Signed {
    pub fn open(path: &Path) -> Signed {
        let mut map = HashMap::new();
        // A partial UTF-8 character invalidates only its own record.
        if let Ok(bytes) = std::fs::read(path) {
            for line in bytes.split(|&b| b == b'\n') {
                if let Ok(e) = serde_json::from_slice::<Entry>(line) {
                    map.insert(e.key, e.station);
                }
            }
        }
        Signed { path: path.to_path_buf(), map }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn key(cert_call: &str, qso_details: &str) -> String {
        format!("{}{qso_details}", cert_call.to_uppercase())
    }

    /// TQSL's rule: the same details are a duplicate; details that only add fields (a county
    /// where there was none) may be signed again; anything else changed is refused.
    pub fn check(&self, key: &str, station: &str) -> Seen {
        let Some(old) = self.map.get(key) else { return Seen::New };
        if old.eq_ignore_ascii_case(station) {
            return Seen::Duplicate;
        }
        let parse = |s: &str| -> HashMap<String, String> {
            s.split(", ").filter_map(|p| p.split_once(": ")).map(|(k, v)| (k.to_string(), v.to_uppercase())).collect()
        };
        let (o, n) = (parse(old), parse(station));
        if o.iter().all(|(k, v)| n.get(k) == Some(v)) {
            Seen::New
        } else {
            Seen::Changed(old.clone())
        }
    }

    /// Records contacts once LoTW has accepted them.
    pub fn commit(&mut self, entries: &[Entry]) -> std::io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&self.path)?;
        let mut text = String::new();
        // Separate a torn final record without rereading the whole upload history.
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                text.push('\n');
            }
        }
        for e in entries {
            text += &serde_json::to_string(e).unwrap_or_default();
            text.push('\n');
        }
        file.write_all(text.as_bytes())?;
        for e in entries {
            self.map.insert(e.key.clone(), e.station.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dupes_like_tqsl() {
        let path = std::env::temp_dir().join(format!("qso-lotw-signed-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = Signed::open(&path);
        let key = Signed::key("test", "details");
        assert_eq!(key, "TESTdetails");
        let here = "FIELD: one, OTHER: two";
        assert_eq!(s.check(&key, here), Seen::New);
        s.commit(&[Entry { key: key.clone(), station: here.into() }]).unwrap();
        let s = Signed::open(&path);
        assert_eq!(s.len(), 1);
        assert_eq!(s.check(&key, "FIELD: ONE, OTHER: two"), Seen::Duplicate);
        assert_eq!(s.check(&key, "FIELD: one, OTHER: two, EXTRA: three"), Seen::New);
        assert_eq!(s.check(&key, "FIELD: changed, OTHER: two"), Seen::Changed(here.into()));
    }

    #[test]
    fn a_cut_short_line_does_not_swallow_the_next_entry() {
        let path = std::env::temp_dir().join(format!("qso-lotw-signed-cut-{}.jsonl", std::process::id()));
        // The last write can stop in the middle of a UTF-8 character in a station field.
        std::fs::write(&path, b"{\"key\":\"before\",\"station\":\"one\"}\n{\"key\":\"cut\",\"station\":\"\xc3").unwrap();
        let mut s = Signed::open(&path);
        assert_eq!(s.check("before", "one"), Seen::Duplicate);
        s.commit(&[Entry { key: "after".into(), station: "two".into() }]).unwrap();
        let s = Signed::open(&path);
        assert_eq!(s.len(), 2);
        assert_eq!(s.check("before", "one"), Seen::Duplicate);
        assert_eq!(s.check("after", "two"), Seen::Duplicate);
        let _ = std::fs::remove_file(&path);
    }
}

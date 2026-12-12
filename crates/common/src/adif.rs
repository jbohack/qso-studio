//! ADIF: writing records and reading logs.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const HEADER: &str = "QSO Studio log\n<adif_ver:5>3.1.4 <programid:10>QSO Studio <eoh>\n";

pub fn record(fields: &[(&str, String)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in fields {
        if !v.is_empty() {
            parts.push(format!("<{}:{}>{}", k, v.len(), v));
        }
    }
    parts.join(" ") + " <eor>\n"
}

/// Appends one record (creating the file with a header if needed).
pub fn append(fields: &[(&str, String)], path: &Path) -> bool {
    let go = || -> std::io::Result<()> {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(path, HEADER)?;
        }
        let mut f = OpenOptions::new().read(true).write(true).open(path)?;
        let end = f.seek(SeekFrom::End(0))?;
        if end > 0 {
            // start on a new line
            f.seek(SeekFrom::Start(end - 1))?;
            let mut last = [0u8; 1];
            f.read_exact(&mut last)?;
            f.seek(SeekFrom::End(0))?;
            if last[0] != b'\n' {
                f.write_all(b"\n")?;
            }
        }
        f.write_all(record(fields).as_bytes())?;
        f.flush()
    };
    go().is_ok()
}

/// Every record, as lowercased field name -> value.
pub fn records(path: &Path) -> Vec<HashMap<String, String>> {
    match fs::read(path) {
        Ok(b) => parse(&b),
        Err(_) => Vec::new(),
    }
}

pub fn parse(b: &[u8]) -> Vec<HashMap<String, String>> {
    let mut out = Vec::new();
    let mut rec: HashMap<String, String> = HashMap::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(rel) = b[i..].iter().position(|&c| c == b'>') else {
            i += 1;
            continue;
        };
        let close = i + rel;
        let tag = &b[i + 1..close];
        let mut parts = tag.split(|&c| c == b':');
        let name = String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_lowercase();
        let len = parts.next().and_then(|p| std::str::from_utf8(p).ok()).and_then(|s| s.trim().parse::<usize>().ok());
        let mut next = close + 1;
        if let Some(len) = len {
            let end = (next + len).min(b.len());
            rec.insert(name, String::from_utf8_lossy(&b[next..end]).into_owned());
            next = end;
        } else if name == "eor" {
            if !rec.is_empty() {
                out.push(std::mem::take(&mut rec));
            }
        } else if name == "eoh" {
            rec.clear();
        }
        i = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("qso-adif-{}", std::process::id()));
        let p = dir.join("t.adi");
        let _ = fs::remove_file(&p);
        assert!(append(&[("call", "K1ABC".into()), ("band", "20m".into()), ("x", String::new())], &p));
        assert!(append(&[("call", "W9XYZ".into())], &p));
        let r = records(&p);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["call"], "K1ABC");
        assert_eq!(r[0]["band"], "20m");
        assert!(!r[0].contains_key("x"));
        assert_eq!(r[1]["call"], "W9XYZ");
        let _ = fs::remove_dir_all(dir);
    }
}

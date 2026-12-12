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

/// ADIF describes some modes (for example FT4) using a parent mode and a submode.
pub fn mode(record: &HashMap<String, String>) -> &str {
    record.get("submode").filter(|s| !s.is_empty()).or_else(|| record.get("mode")).map(String::as_str).unwrap_or("")
}

pub fn parse(b: &[u8]) -> Vec<HashMap<String, String>> {
    parse_records(b, false)
}

/// Completed records with well-formed fields. A malformed, duplicate or incomplete
/// field disqualifies its record from use as evidence.
pub fn parse_strict(b: &[u8]) -> Vec<HashMap<String, String>> {
    parse_records(b, true)
}

fn parse_records(b: &[u8], strict: bool) -> Vec<HashMap<String, String>> {
    let mut out = Vec::new();
    let mut rec: HashMap<String, String> = HashMap::new();
    let mut valid = true;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            if strict && !rec.is_empty() && !b[i].is_ascii_whitespace() {
                valid = false;
            }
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
        let length = parts.next();
        let len = length.and_then(|p| std::str::from_utf8(p).ok()).and_then(|s| s.trim().parse::<usize>().ok());
        let mut next = close + 1;
        if let Some(len) = len {
            let end = next.saturating_add(len).min(b.len());
            if strict
                && (name.is_empty()
                    || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || name == "eor"
                    || name == "eoh"
                    || length.is_some_and(|p| !p.iter().all(u8::is_ascii_digit))
                    || parts.next().is_some_and(|p| p.len() != 1 || !p[0].is_ascii_alphabetic())
                    || parts.next().is_some()
                    || std::str::from_utf8(&b[next..end]).is_err()
                    || rec.contains_key(&name))
            {
                valid = false;
            }
            rec.insert(name, String::from_utf8_lossy(&b[next..end]).into_owned());
            next = end;
        } else if name == "eor" && (!strict || length.is_none()) {
            if valid && !rec.is_empty() {
                out.push(std::mem::take(&mut rec));
            }
            rec.clear();
            valid = true;
        } else if name == "eoh" && (!strict || length.is_none()) {
            rec.clear();
            valid = true;
        } else if strict {
            valid = false;
        }
        i = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_records_keep_delimiters_in_field_values_and_skip_duplicates() {
        let bytes = b"header <programid:4>Test <eoh>\n\
            <call:5>K1ABC <comment:5><eor> <eor>\n\
            <call:5>K1ABC <call:5>W2XYZ <eor>\n\
            <call:5>K1ABC";
        let strict = parse_strict(bytes);
        assert_eq!(strict.len(), 1);
        assert_eq!(strict[0]["comment"], "<eor>");
        assert_eq!(parse(bytes)[1]["call"], "W2XYZ");
    }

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

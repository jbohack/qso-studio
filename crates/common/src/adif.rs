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
        let Some(rel) = b[i + 1..].iter().position(|&c| c == b'>' || c == b'<') else {
            break;
        };
        let close = i + 1 + rel;
        if b[close] == b'<' {
            i = close;
            continue;
        }
        let tag = &b[i + 1..close];
        let mut parts = tag.split(|&c| c == b':');
        let name = parts.next().unwrap_or_default();
        i = close + 1;
        if let Some(length) = parts.next() {
            let Some(len) = std::str::from_utf8(length).ok().and_then(|s| s.trim().parse::<usize>().ok()) else {
                continue;
            };
            let Some(value) = b[i..].get(..len) else {
                // Keep complete records before a truncated field.
                break;
            };
            rec.insert(String::from_utf8_lossy(name).to_lowercase(), String::from_utf8_lossy(value).into_owned());
            i += len;
        } else if name.eq_ignore_ascii_case(b"eor") {
            if !rec.is_empty() {
                out.push(std::mem::take(&mut rec));
            }
        } else if name.eq_ignore_ascii_case(b"eoh") {
            rec.clear();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_field_keeps_complete_records() {
        let log = format!("<call:5>K1ABC<eor><comment:{}>partial", usize::MAX);
        let records = parse(log.as_bytes());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["call"], "K1ABC");
    }

    #[test]
    fn unfinished_tag_does_not_consume_next_valid_tag() {
        let records = parse(b"<unfinished <CALL:5>K1ABC<EOR><");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["call"], "K1ABC");
    }

    #[test]
    fn malformed_control_tags_do_not_change_record_boundaries() {
        let records = parse(b"<call:5>K1ABC<eor:invalid><eoh:invalid><band:3>20m<eor>");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["call"], "K1ABC");
        assert_eq!(records[0]["band"], "20m");
    }

    #[test]
    fn utf8_and_literal_tags_round_trip() {
        let comment = "S\u{00e3}o Paulo <eor>";
        let log = record(&[("comment", comment.into()), ("call", "K1ABC".into())]);
        let records = parse(log.as_bytes());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["comment"], comment);
        assert_eq!(records[0]["call"], "K1ABC");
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

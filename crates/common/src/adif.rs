//! ADIF: writing records and reading logs.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const HEADER: &str = "QSO Studio log\n<adif_ver:5>3.1.7 <programid:10>QSO Studio <eoh>\n";

pub fn record(fields: &[(&str, String)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in fields {
        if !v.is_empty() {
            parts.push(format!("<{}:{}>{}", k, v.len(), v));
        }
    }
    parts.join(" ") + " <eor>\n"
}

/// How many bytes a field's declared length covers at `start`. The spec counts bytes, but some
/// programs count characters, which desyncs the reader on text like "São Paulo". Prefer the
/// byte count when a field ends cleanly there (at whitespace, '<' or the end); otherwise try
/// the character count; otherwise keep the byte count.
fn field_len(b: &[u8], start: usize, declared: usize) -> usize {
    let clean = |end: usize| end <= b.len() && b.get(end).is_none_or(|&c| c.is_ascii_whitespace() || c == b'<');
    if start.checked_add(declared).is_some_and(clean) {
        return declared;
    }
    let mut chars = 0;
    for (k, &c) in b[start.min(b.len())..].iter().enumerate() {
        if c & 0xC0 != 0x80 {
            if chars == declared {
                return if clean(start + k) { k } else { declared };
            }
            chars += 1;
        }
    }
    if chars == declared { b.len().saturating_sub(start) } else { declared }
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
        f.flush()?;
        // A QSO is worth the extra wait: make sure it is on disk if the power or the app dies next.
        f.sync_data()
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
    parse_bounded(b, false).0
}

/// Completed records with well-formed fields. A malformed, duplicate or incomplete
/// field disqualifies its record from use as evidence.
pub fn parse_strict(b: &[u8]) -> Vec<HashMap<String, String>> {
    parse_bounded(b, true).0
}

/// Also report whether a separately parsed append can follow these bytes without
/// joining an incomplete field or record across the boundary.
pub fn parse_bounded(b: &[u8], strict: bool) -> (Vec<HashMap<String, String>>, bool) {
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
        let Some(rel) = b[i + 1..].iter().position(|&c| c == b'>' || c == b'<') else {
            break;
        };
        let close = i + 1 + rel;
        if b[close] == b'<' {
            if strict {
                valid = false;
            }
            i = close;
            continue;
        }
        let tag = &b[i + 1..close];
        let mut parts = tag.split(|&c| c == b':');
        let name = String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_lowercase();
        let length = parts.next();
        let len = length.and_then(|p| std::str::from_utf8(p).ok()).and_then(|s| s.trim().parse::<usize>().ok());
        i = close + 1;
        if let Some(len) = len {
            let len = field_len(b, i, len);
            let Some(value) = b[i..].get(..len) else {
                // Keep complete records before a truncated field.
                return (out, false);
            };
            if strict
                && (name.is_empty()
                    || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || name == "eor"
                    || name == "eoh"
                    || length.is_some_and(|p| !p.iter().all(u8::is_ascii_digit))
                    || parts.next().is_some_and(|p| p.len() != 1 || !p[0].is_ascii_alphabetic())
                    || parts.next().is_some()
                    || std::str::from_utf8(value).is_err()
                    || rec.contains_key(&name))
            {
                valid = false;
            }
            rec.insert(name, String::from_utf8_lossy(value).into_owned());
            i += len;
        } else if name == "eor" && length.is_none() {
            if valid && !rec.is_empty() {
                out.push(std::mem::take(&mut rec));
            }
            rec.clear();
            valid = true;
        } else if name == "eoh" && length.is_none() {
            rec.clear();
            valid = true;
        } else if strict {
            valid = false;
        }
    }
    (out, i == b.len() && rec.is_empty() && valid)
}


/// Parses a complete, headered ADIF report without attempting to recover truncated
/// or malformed records. The visitor receives one record at a time.
pub fn strict_report(
    bytes: &[u8],
    max_records: usize,
    mut visit: impl FnMut(&HashMap<String, String>, HashMap<String, String>),
) -> Result<HashMap<String, String>, &'static str> {
    let mut pos = 0;
    while pos < bytes.len() && bytes[pos] != b'<' {
        pos += 1;
    }
    let mut fields = HashMap::new();
    let mut header = None;
    let mut count = 0;
    loop {
        let gap = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos == bytes.len() {
            break;
        }
        if bytes[pos] != b'<' {
            // ADIF ignores text outside data specifiers, and LoTW's detailed reports annotate
            // values this way, e.g. "<CQZ:2>05 // CQ Zone". Text right after a value, with no
            // space, means a wrong field length: still reject it.
            if pos == gap {
                return Err("Unexpected text between ADIF fields.");
            }
            while pos < bytes.len() && bytes[pos] != b'<' {
                pos += 1;
            }
            continue;
        }
        let tag_start = pos + 1;
        let tag_end = tag_start + bytes[tag_start..].iter().take(128).position(|&b| b == b'>').ok_or("Invalid ADIF tag.")?;
        let tag = std::str::from_utf8(&bytes[tag_start..tag_end]).map_err(|_| "Invalid ADIF tag.")?;
        pos = tag_end + 1;
        if tag.eq_ignore_ascii_case("eoh") && header.is_none() && !fields.is_empty() {
            header = Some(std::mem::take(&mut fields));
            continue;
        }
        if tag.eq_ignore_ascii_case("eor") {
            let h = header.as_ref().ok_or("ADIF header is missing.")?;
            if fields.is_empty() {
                return Err("Empty ADIF record.");
            }
            count += 1;
            if count > max_records {
                return Err("ADIF record limit exceeded. Split this report into smaller imports.");
            }
            visit(h, std::mem::take(&mut fields));
            continue;
        }
        let mut parts = tag.split(':');
        let name = parts.next().unwrap_or_default().to_ascii_lowercase();
        let Some(length) = parts.next() else {
            // LoTW ends its reports with <APP_LoTW_EOF>, a marker without a length.
            if name == "app_lotw_eof" && fields.is_empty() {
                continue;
            }
            return Err("ADIF field length is missing.");
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || matches!(name.as_str(), "eor" | "eoh")
            || length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit())
            || parts.next().is_some_and(|p| p.len() != 1 || !p.as_bytes()[0].is_ascii_alphabetic())
            || parts.next().is_some() || fields.len() >= 256
        {
            return Err("Invalid ADIF field.");
        }
        let len = length.parse::<usize>().map_err(|_| "Invalid ADIF field length.")?;
        let len = field_len(bytes, pos, len);
        if len > 65_536 || len > bytes.len() - pos {
            return Err("ADIF field is too large or incomplete.");
        }
        let value = std::str::from_utf8(&bytes[pos..pos + len]).map_err(|_| "ADIF field is not valid UTF-8.")?;
        if fields.insert(name, value.to_owned()).is_some() {
            return Err("Duplicate ADIF field.");
        }
        pos += len;
    }
    if !fields.is_empty() {
        return Err("ADIF record is missing its closing tag.");
    }
    let header = header.ok_or("ADIF header is missing.")?;
    if let Some(declared) = header.get("app_lotw_numrec") {
        if declared.trim().parse::<usize>().ok() != Some(count) {
            return Err("LoTW record count does not match the report.");
        }
    }
    Ok(header)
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
    fn strict_report_ignores_text_between_fields() {
        let bytes = b"ARRL Logbook of the World Status Report\n<PROGRAMID:4>LoTW\n<APP_LoTW_NUMREC:1>1\n<eoh>\n\
            <CALL:5>K1ABC\n<CQZ:2>05 // CQ Zone\n<APP_LoTW_RXQSL:19>2026-01-02 03:04:05 // QSL record matched/modified at LoTW\n<eor>\n<APP_LoTW_EOF>\n";
        let mut records = Vec::new();
        let header = strict_report(bytes, 10, |_, r| records.push(r)).unwrap();
        assert_eq!(header["app_lotw_numrec"], "1");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["cqz"], "05");
        assert_eq!(records[0]["app_lotw_rxqsl"], "2026-01-02 03:04:05");

        // A field length shorter than its value, a stray <eoh> or an unknown bare tag still fails.
        for bad in [
            &b"<programid:4>LoTW<eoh><call:4>K1ABC <eor>"[..],
            b"<programid:4>LoTW<eoh><call:5>K1ABC<eoh><qsl_rcvd:1>Y<eor>",
            b"<programid:4>LoTW<eoh><call:5>K1ABC<eor><other_marker>",
            b"<programid:4>LoTW<eoh><call:5>K1ABC<app_lotw_eof><eor>",
        ] {
            assert!(strict_report(bad, 10, |_, _| {}).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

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
    fn character_counted_lengths_are_tolerated() {
        // "São Paulo" is 9 characters, 10 bytes; some programs write 9.
        let log = "<comment:9>São Paulo <call:5>K1ABC <eor>\n<comment:9>São Paulo<call:5>W2XYZ<eor>";
        let records = parse(log.as_bytes());
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["comment"], "São Paulo");
        assert_eq!(records[0]["call"], "K1ABC");
        assert_eq!(records[1]["comment"], "São Paulo");
        assert_eq!(records[1]["call"], "W2XYZ");
        let strict = "h <programid:4>Test <eoh>\n<comment:9>São Paulo <call:5>K1ABC <eor>\n";
        let mut seen = Vec::new();
        strict_report(strict.as_bytes(), 10, |_, r| seen.push(r)).unwrap();
        assert_eq!(seen[0]["comment"], "São Paulo");
        // The spec's byte count still works, including a value that ends in a multi-byte character.
        let exact = record(&[("comment", "São Paulo".into()), ("call", "K1ABC".into())]);
        assert_eq!(parse_strict(exact.as_bytes())[0]["comment"], "São Paulo");
        let tail = record(&[("name", "José".into()), ("call", "K1ABC".into())]);
        assert_eq!(parse_strict(tail.as_bytes())[0]["name"], "José");
        // Character count at the very end of the data.
        let tail = parse("<call:5>K1ABC<comment:3>São<eor>".as_bytes());
        assert_eq!(tail[0]["comment"], "São");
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

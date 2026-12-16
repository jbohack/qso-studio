//! Sending a signed file to LoTW the way TQSL does: a multipart POST of field `upfile` to
//! https://lotw.arrl.org/lotw/upload, then reading the status ARRL embeds in HTML comments.

use std::time::Duration;

pub const UPLOAD_URL: &str = "https://lotw.arrl.org/lotw/upload";

/// How a request went, before the page is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    Response(u16, String),
    /// Couldn't connect, timed out, or the connection broke: worth retrying later.
    Failed(String),
}

/// The network, replaceable in tests.
pub trait Transport: Send + Sync {
    fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Sent;
}

pub struct Https;

impl Transport for Https {
    fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Sent {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout(Duration::from_secs(180))
            .redirects(0)
            .user_agent(&format!("QSO Studio/{}", env!("CARGO_PKG_VERSION")))
            .build();
        match agent.post(url).set("Content-Type", content_type).send_bytes(body) {
            Ok(r) => {
                let status = r.status();
                Sent::Response(status, r.into_string().unwrap_or_default())
            }
            Err(ureq::Error::Status(code, r)) => Sent::Response(code, r.into_string().unwrap_or_default()),
            Err(e) => Sent::Failed(e.to_string()),
        }
    }
}

/// What LoTW said about an upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted(String),
    Rejected(String),
    /// Not LoTW's answer page (maybe the site is down): retry later.
    Unexpected(String),
    /// The network failed: retry later.
    Failed(String),
}

/// TQSL's parse: `<!-- .UPL. accepted -->` and `<!-- .UPLMESSAGE. text -->`.
pub fn read_response(html: &str) -> Outcome {
    let between = |marker: &str| -> Option<String> {
        let start = html.find(marker)? + marker.len();
        let rest = &html[start..];
        let end = rest.find("-->")?;
        Some(rest[..end].trim().to_string())
    };
    let status = between("<!-- .UPL.");
    let message = between("<!-- .UPLMESSAGE.").unwrap_or_default();
    match status {
        Some(s) if s.to_lowercase() == "accepted" => Outcome::Accepted(message),
        Some(_) => Outcome::Rejected(if message.is_empty() { "LoTW rejected the upload".into() } else { message }),
        None => Outcome::Unexpected("LoTW sent an unexpected response (maybe the site is down)".into()),
    }
}

/// The multipart body and its content type. The file name follows TQSL's
/// "<TQSLUpl YYYYMMDD-HHMM> name.tq8".
pub fn multipart(file_name: &str, data: &[u8], now: chrono::DateTime<chrono::Utc>) -> (String, Vec<u8>) {
    let boundary = format!("----QSOStudio{:x}", now.timestamp_nanos_opt().unwrap_or(0) as u64 ^ data.len() as u64);
    let name = format!("<TQSLUpl {}> {file_name}", now.format("%Y%m%d-%H%M"));
    let mut body = Vec::with_capacity(data.len() + 300);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(format!("Content-Disposition: form-data; name=\"upfile\"; filename=\"{name}\"\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub fn send(transport: &dyn Transport, file_name: &str, data: &[u8]) -> Outcome {
    let (content_type, body) = multipart(file_name, data, chrono::Utc::now());
    match transport.post(UPLOAD_URL, &content_type, &body) {
        Sent::Failed(e) => Outcome::Failed(format!("couldn't reach LoTW ({e})")),
        Sent::Response(code, _) if !(200..300).contains(&code) => {
            Outcome::Unexpected(format!("LoTW sent an unexpected response (HTTP {code})"))
        }
        Sent::Response(_, html) => read_response(&html),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lotw_pages() {
        let ok = "<html><!-- .UPL.  accepted --><!-- .UPLMESSAGE. File queued for processing --></html>";
        assert_eq!(read_response(ok), Outcome::Accepted("File queued for processing".into()));
        let bad = "<!-- .UPL. rejected --><!-- .UPLMESSAGE. Certificate not valid -->";
        assert_eq!(read_response(bad), Outcome::Rejected("Certificate not valid".into()));
        assert!(matches!(read_response("<html>Maintenance</html>"), Outcome::Unexpected(_)));
    }

    #[test]
    fn multipart_like_tqsl() {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-15T10:05:00Z").unwrap().with_timezone(&chrono::Utc);
        let (ct, body) = multipart("qso-studio.tq8", b"DATA", when);
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"upfile\"; filename=\"<TQSLUpl 20261215-1005> qso-studio.tq8\""));
        assert!(text.ends_with(&format!("\r\nDATA\r\n--{boundary}--\r\n").replacen("\r\nDATA", "DATA", 1)));
    }

    struct Down;
    impl Transport for Down {
        fn post(&self, _: &str, _: &str, _: &[u8]) -> Sent {
            Sent::Failed("timed out".into())
        }
    }

    #[test]
    fn network_failures_retry() {
        assert_eq!(send(&Down, "x.tq8", b""), Outcome::Failed("couldn't reach LoTW (timed out)".into()));
    }

    #[test]
    fn failed_http_status_cannot_acknowledge_an_upload() {
        struct FailedResponse;
        impl Transport for FailedResponse {
            fn post(&self, _: &str, _: &str, _: &[u8]) -> Sent {
                Sent::Response(503, "<!-- .UPL. accepted -->".into())
            }
        }
        assert!(matches!(send(&FailedResponse, "x.tq8", b""), Outcome::Unexpected(m) if m.contains("503")));
    }
}

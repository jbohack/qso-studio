//! One explicit DXVerify lookup per CRC-checked, locally received SuperFox frame.
//! The over-the-air code is never sent to the browser, printed or persisted.
//! Protocol: WSJTX/wsjtx Network/FoxVerifier.cpp and the SuperFox User Guide.
use chrono::{DateTime, Utc};
use std::io::Read;
use std::sync::{atomic::{AtomicU8, Ordering}, Arc};
use std::time::Duration;

const READY: u8 = 0;
const CHECKING: u8 = 1;
const VERIFIED: u8 = 2;
const INVALID: u8 = 3;
const UNKNOWN: u8 = 4;

#[derive(Clone)]
pub(crate) struct Verification {
    url: String,
    status: Arc<AtomicU8>,
}

impl Verification {
    pub(crate) fn new(call: &str, slot: i64, code: u32) -> Option<Self> {
        if !(1..=999_999).contains(&code) || slot % 2 != 0
            || !(3..=11).contains(&call.len()) || !qso_common::Calls::is_callsign(call)
            || !call.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return None;
        }
        let time = DateTime::<Utc>::from_timestamp(slot.checked_mul(15)?, 0)?;
        let stamp = time.format("%Y-%m-%dT%H:%M:%SZ");
        Some(Self {
            url: format!("https://www.9dx.cc/check/{call}/{stamp}/{code:06}.text"),
            status: Arc::new(AtomicU8::new(READY)),
        })
    }

    pub(crate) fn label(&self) -> &'static str {
        match self.status.load(Ordering::Acquire) {
            READY => "available",
            CHECKING => "checking",
            VERIFIED => "verified",
            INVALID => "invalid",
            _ => "unavailable",
        }
    }

    pub(crate) fn request(&self) -> Result<(), &'static str> {
        if crate::files::simulate() || cfg!(test) {
            return Err("DXVerify is unavailable in a dry run.");
        }
        self.status.compare_exchange(READY, CHECKING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "This frame has already been checked or a check is pending.")?;
        let this = self.clone();
        // No callback into the sequencer. Results die with the candidate and can
        // never authenticate another call, frame, connection or session.
        std::thread::Builder::new().name("dxverify".into()).spawn(move || {
            let result = lookup(&this.url).unwrap_or(UNKNOWN);
            this.status.store(result, Ordering::Release);
        }).map_err(|_| {
            self.status.store(UNKNOWN, Ordering::Release);
            "Could not start DXVerify."
        })?;
        Ok(())
    }
}

fn lookup(url: &str) -> Option<u8> {
    let service = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5)).redirects(0)
        .user_agent(concat!("QSO-Studio/", env!("CARGO_PKG_VERSION")))
        .build();
    let reply = service.get(url).call().ok()?;
    if reply.status() != 200 { return None; }
    let mut body = String::new();
    reply.into_reader().take(1025).read_to_string(&mut body).ok()?;
    Some(classify(&body))
}

fn classify(body: &str) -> u8 {
    let line = body.trim_end_matches(['\r','\n']);
    if body.len() > 1024 || !line.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        || line.contains(['<','>']) || line.contains("NOT VERIFIED")
    {
        UNKNOWN
    } else if line.ends_with(" VERIFIED") {
        VERIFIED
    } else if line.ends_with(" INVALID") {
        INVALID
    } else {
        UNKNOWN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_local_frame_never_authenticates_another() {
        let first = Verification::new("K8R", 0, 42).unwrap();
        assert!(first.url.ends_with("/K8R/1970-01-01T00:00:00Z/000042.text"));
        let next = Verification::new("K8R", 2, 42).unwrap();
        first.status.store(classify("K8R VERIFIED\n"), Ordering::Release);
        assert_eq!(first.label(), "verified");
        assert_eq!(next.label(), "available");
        assert!(next.request().is_err());
        assert_eq!(classify("K8R INVALID"), INVALID);
        for response in ["", "VERIFIED", "K8R unchecked", "NOT VERIFIED", "status\nK8R VERIFIED", "<b> VERIFIED"] {
            assert_eq!(classify(response), UNKNOWN);
        }
        assert!(Verification::new("K8R", 0, 0).is_none());
        assert!(Verification::new("K8R", 1, 1).is_none());
        assert!(Verification::new("<K8R>", 0, 1).is_none());
        assert!(Verification::new("K8R", 0, 1_000_000).is_none());
    }
}

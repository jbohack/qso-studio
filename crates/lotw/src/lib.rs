//! Logbook of the World without the TQSL app: callsign certificates, station locations,
//! signing contacts into TQSL's upload format and sending them to ARRL. Formats follow
//! TQSL's source (tqsllib); the configuration data is ARRL's config.xml, shipped under
//! its licence (Resources/tqsl/LICENSE.txt).

pub mod cert;
pub mod config;
pub mod contact;
mod der;
pub mod gabbi;
pub mod key;
pub mod location;
pub mod tqsl_store;
mod xml;

use std::io::Read;
use std::path::PathBuf;

/// Undoes gzip compression when the data starts with gzip's magic number.
pub(crate) fn gunzip_if_needed(bytes: &[u8]) -> std::io::Result<std::borrow::Cow<'_, [u8]>> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes).take(64 << 20).read_to_end(&mut out)?;
        Ok(out.into())
    } else {
        Ok(bytes.into())
    }
}

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

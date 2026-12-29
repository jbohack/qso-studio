//! Logbook of the World without the TQSL app: callsign certificates, station locations,
//! signing contacts into TQSL's upload format and sending them to ARRL. Formats follow
//! TQSL's source (tqsllib); the configuration data is ARRL's config.xml, shipped under
//! its licence (Resources/tqsl/LICENSE.txt).

pub mod batch;
pub mod cert;
pub mod config;
pub mod contact;
mod der;
pub mod gabbi;
pub mod key;
pub mod location;
pub mod native;
pub mod signed;
pub mod stations;
pub mod store;
pub mod tqsl_store;
pub mod upload;
mod xml;

use std::io::Read;
use std::path::PathBuf;

/// The largest .tq6 file taken, as it is on disk. ARRL's certificate alone is a few KB, but the
/// file can also carry a copy of TQSL's configuration (about 70 KB in all, compressed).
pub const TQ6_LIMIT: usize = 1 << 20;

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

/// Writes a file only its owner can read (0600 on Unix), replacing it only once the new
/// contents are complete.
pub(crate) fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = opts.open(&tmp).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    let result = result.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// `write_private` for callers outside this crate (certificate backups).
pub fn write_file_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    write_private(path, data)
}

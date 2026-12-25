#![recursion_limit = "256"]
//! QSO Studio's station: settings, decoding, sequencing, transmitting, logging, and the web
//! page's API and server.

pub mod api;
mod awards;
mod beacon;
mod catalog;
pub mod core;
mod diagnostics;
mod external_rx;
pub mod files;
pub mod fmt;
mod goals;
pub(crate) mod history;
mod local_log;
mod log_views;
mod lotw_download;
mod lotw_vault;
pub mod platform;
mod receive;
mod scout;
mod pota;
mod pota_spots;
mod qrz;
pub mod settings;
pub mod sound;
mod sfrx;
mod js8;
mod js8_tx;
mod sstv;
mod sstv_tx;
mod superfox;
mod superhound;
mod fox_verify;
pub mod timer;
pub mod web;
pub(crate) mod wspr;
mod wspr_history;
mod wspr_reports;

pub use crate::core::Station;

/// The country file (AD1C's cty.dat), built in.
const CTY: &[u8] = include_bytes!("../../../Resources/cty.dat");

/// A folder holding cty.dat: QSO_STUDIO_RESOURCES, or a newer cty.dat next to the program (a
/// user can drop one in), else the built-in one, written once to the cache folder.
pub fn resources_dir() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("QSO_STUDIO_RESOURCES") {
        return p.into();
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for d in [dir.to_path_buf(), dir.join("../Resources"), dir.join("resources")] {
                if d.join("cty.dat").exists() {
                    return d;
                }
            }
        }
    }
    let dir = qso_common::paths::cache_dir().join("resources");
    let path = dir.join("cty.dat");
    if std::fs::read(&path).map(|b| b != CTY).unwrap_or(true) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = files::replace_file(&path, CTY);
    }
    dir
}

/// Tests that start child processes hold this shared; tests that need a lock file or a port to
/// themselves hold it alone. macOS marks a new socket close-on-exec only after creating it, so a
/// child started in between keeps a copy and holds the port (or lock) until it exits.
#[cfg(test)]
pub(crate) static TEST_CHILDREN: std::sync::RwLock<()> = std::sync::RwLock::new(());

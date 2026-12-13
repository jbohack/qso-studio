//! Where files live on each platform.
//!
//! | | macOS | Windows | Linux |
//! |---|---|---|---|
//! | QSO Studio data | ~/Library/Application Support/QSO Studio | %APPDATA%\QSO Studio | ~/.local/share/qso-studio |
//! | WSJT-X.ini | ~/Library/Preferences/WSJT-X.ini | %LOCALAPPDATA%\WSJT-X\WSJT-X.ini | ~/.config/WSJT-X.ini |
//! | WSJT-X log | ~/Library/Application Support/WSJT-X/wsjtx_log.adi | %LOCALAPPDATA%\WSJT-X\wsjtx_log.adi | ~/.local/share/WSJT-X/wsjtx_log.adi |

use std::path::PathBuf;

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Whether this process is an isolated dry run.
pub fn simulate() -> bool {
    static SIMULATE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SIMULATE.get_or_init(|| std::env::var("QSOSTUDIO_SIMULATE").as_deref() == Ok("1"))
}

/// QSO Studio's own data folder (log, settings, caches). Overridable with QSO_STUDIO_DATA.
pub fn data_dir() -> PathBuf {
    let live = || {
        if cfg!(target_os = "linux") {
            dirs::data_dir().unwrap_or_else(|| home().join(".local/share")).join("qso-studio")
        } else {
            // macOS: ~/Library/Application Support; Windows: %APPDATA% (roaming).
            dirs::data_dir().unwrap_or_else(home).join("QSO Studio")
        }
    };
    resolve_data_dir(std::env::var_os("QSO_STUDIO_DATA"), simulate(), live)
}

/// An empty override is ignored; a dry run never writes straight into the folder it was pointed at.
fn resolve_data_dir(over: Option<std::ffi::OsString>, simulate: bool, live: impl FnOnce() -> PathBuf) -> PathBuf {
    let base = match over.filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => live(),
    };
    if simulate { base.join("simulation") } else { base }
}

/// Files that can be thrown away (downloaded lists, the jt9 scratch folder).
pub fn cache_dir() -> PathBuf {
    if simulate() || std::env::var_os("QSO_STUDIO_DATA").is_some_and(|p| !p.is_empty()) {
        return data_dir().join("cache");
    }
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "linux") {
        base.join("qso-studio")
    } else {
        base.join("QSO Studio")
    }
}

/// WSJT-X's settings file.
pub fn wsjtx_ini() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Preferences/WSJT-X.ini")
    } else if cfg!(windows) {
        dirs::data_local_dir().unwrap_or_else(home).join("WSJT-X").join("WSJT-X.ini")
    } else {
        dirs::config_dir().unwrap_or_else(|| home().join(".config")).join("WSJT-X.ini")
    }
}

/// WSJT-X's data folder (its ADIF log, ALL.TXT).
pub fn wsjtx_data() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/WSJT-X")
    } else if cfg!(windows) {
        dirs::data_local_dir().unwrap_or_else(home).join("WSJT-X")
    } else {
        dirs::data_dir().unwrap_or_else(|| home().join(".local/share")).join("WSJT-X")
    }
}

/// WSJT-X's log, read for what's been worked (and written to as well, if chosen).
pub fn wsjtx_log() -> PathBuf {
    wsjtx_data().join("wsjtx_log.adi")
}

/// Where WSJT-X's decoder (jt9) may be installed, most likely first.
pub fn jt9_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("QSO_STUDIO_JT9") {
        v.push(PathBuf::from(p));
    }
    // Bundled next to our own executable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join(if cfg!(windows) { "jt9.exe" } else { "jt9" }));
        }
    }
    if cfg!(target_os = "macos") {
        v.push(PathBuf::from("/Applications/wsjtx.app/Contents/MacOS/jt9"));
        v.push(home().join("Applications/wsjtx.app/Contents/MacOS/jt9"));
        v.push(home().join("Applications/QSO Studio.app/Contents/MacOS/jt9"));
    } else if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(pf) = std::env::var_os(var) {
                let pf = PathBuf::from(pf);
                v.push(pf.join("wsjtx").join("bin").join("jt9.exe"));
                v.push(pf.join("WSJT-X").join("bin").join("jt9.exe"));
                v.push(pf.join("Programs").join("wsjtx").join("bin").join("jt9.exe"));
            }
        }
        v.push(PathBuf::from(r"C:\WSJT\wsjtx\bin\jt9.exe"));
    } else {
        v.push(PathBuf::from("/usr/bin/jt9"));
        v.push(PathBuf::from("/usr/local/bin/jt9"));
        v.push(PathBuf::from("/opt/wsjtx/bin/jt9"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_override_and_simulation() {
        let live = || PathBuf::from("/live");
        assert_eq!(resolve_data_dir(None, false, live), PathBuf::from("/live"));
        assert_eq!(resolve_data_dir(None, true, live), PathBuf::from("/live/simulation"));
        assert_eq!(resolve_data_dir(Some("/over".into()), false, live), PathBuf::from("/over"));
        // A dry run with an override must not write into the override itself.
        assert_eq!(resolve_data_dir(Some("/over".into()), true, live), PathBuf::from("/over/simulation"));
        assert_eq!(resolve_data_dir(Some("".into()), false, live), PathBuf::from("/live"));
    }
}

//! Is WSJT-X running? (`Radio.wsjtxRunning` / `WSJTXWatch` in Sources/App/Radio.swift.) While it
//! is, it owns the radio and QSO Studio doesn't connect.
//!
//! The Swift app watched NSWorkspace launch / quit notifications because scanning every app's
//! name every 3 s cost ~10% of the main thread. Here the process list is read directly (macOS
//! `proc_listallpids` / `proc_name`, Linux /proc, Windows Toolhelp: no child process) and the
//! answer is kept for a second.

use std::sync::Mutex;
use std::time::{Duration, Instant};

static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
const KEEP: Duration = Duration::from_secs(1);

/// True if a WSJT-X ("wsjtx") process is running.
pub fn wsjtx_running() -> bool {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = *c {
        if at.elapsed() < KEEP {
            return v;
        }
    }
    let v = scan();
    *c = Some((Instant::now(), v));
    v
}

/// A process name that is WSJT-X (its executable is "wsjtx", "wsjtx.exe" on Windows).
pub fn is_wsjtx(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n == "wsjtx" || n == "wsjtx.exe"
}

#[cfg(target_os = "macos")]
fn scan() -> bool {
    let mut pids = vec![0 as libc::c_int; 4096];
    loop {
        let bytes = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut libc::c_void, bytes) };
        if n < 0 {
            return false;
        }
        if (n as usize) < pids.len() {
            pids.truncate(n as usize);
            break;
        }
        let len = pids.len() * 2;
        pids.resize(len, 0);
    }
    let mut buf = [0u8; 256];
    pids.iter().any(|&pid| {
        let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
        n > 0 && is_wsjtx(&String::from_utf8_lossy(&buf[..n as usize]))
    })
}

#[cfg(target_os = "linux")]
fn scan() -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        std::fs::read_to_string(e.path().join("comm")).map(|c| is_wsjtx(&c)).unwrap_or(false)
    })
}

#[cfg(windows)]
fn scan() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if is_wsjtx(&String::from_utf16_lossy(&e.szExeFile[..len])) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn scan() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_wsjtx("wsjtx"));
        assert!(is_wsjtx("wsjtx\n"));
        assert!(is_wsjtx("WSJTX.EXE"));
        assert!(!is_wsjtx("wsjtx_app_version"));
        assert!(!is_wsjtx("jt9"));
        // Reads the process list only.
        let _ = wsjtx_running();
    }
}

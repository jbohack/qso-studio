//! Crash-time unkey (the `catFD`, `unkeyBytes`, `restoreBytes`, `writeUnkey`, `unkeyAndExit` and
//! `installSafetyHandlers` globals of Sources/App/Radio.swift): if the app is killed or crashes
//! mid-transmission, the radio is still unkeyed and, if the dial was moved for split, put back.
//!
//! Unix: signal handlers (SIGTERM, SIGINT, SIGHUP, SIGQUIT, SIGABRT, SIGSEGV, SIGBUS, SIGILL,
//! SIGTRAP, SIGFPE, SIGSYS) and atexit. Windows: the console control handler (Ctrl-C, close,
//! logoff, shutdown), the unhandled-exception filter and atexit. Both: a panic hook.
//! Everything they use is in atomics, so the handlers neither lock nor allocate.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};

/// The last open CAT port, so a crash or a kill can still unkey the radio (-1: none).
static CAT_FD: AtomicI64 = AtomicI64::new(-1);
/// A port whose RTS / DTR line keys the radio (-1: PTT by CAT), and which line.
static PTT_FD: AtomicI64 = AtomicI64::new(-1);
static PTT_DTR: AtomicBool = AtomicBool::new(false);

/// "TX0;" in a fixed buffer: a signal handler mustn't allocate (the crash may be inside malloc).
const UNKEY_BYTES: [u8; 4] = *b"TX0;";

/// "FA<receive dial>;" while the dial is moved for split, so a crash mid-transmission can still
/// put the dial back (set before the move, under the radio's lock).
static RESTORE_BYTES: [AtomicU8; 12] = [const { AtomicU8::new(0) }; 12];
static RESTORE_ARMED: AtomicBool = AtomicBool::new(false);

static INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_cat_handle(h: Option<i64>) {
    CAT_FD.store(h.unwrap_or(-1), Ordering::SeqCst);
}

pub(crate) fn set_ptt_line(h: Option<i64>, dtr: bool) {
    PTT_DTR.store(dtr, Ordering::SeqCst);
    PTT_FD.store(h.unwrap_or(-1), Ordering::SeqCst);
}

/// Arms (or clears) the crash-time restore of the receive dial.
pub(crate) fn arm_restore(cmd: Option<&[u8]>) {
    match cmd {
        Some(b) => {
            for (i, slot) in RESTORE_BYTES.iter().enumerate() {
                slot.store(b.get(i).copied().unwrap_or(0), Ordering::SeqCst);
            }
            RESTORE_ARMED.store(true, Ordering::SeqCst);
        }
        None => RESTORE_ARMED.store(false, Ordering::SeqCst),
    }
}

pub(crate) fn disarm_restore() {
    RESTORE_ARMED.store(false, Ordering::SeqCst);
}

fn restore_bytes() -> ([u8; 12], usize) {
    let mut b = [0u8; 12];
    let mut n = 0;
    for (i, slot) in RESTORE_BYTES.iter().enumerate() {
        b[i] = slot.load(Ordering::SeqCst);
        if b[i] != 0 {
            n = i + 1;
        }
    }
    (b, n)
}

/// Unkeys (and puts the dial back) through the raw handles. Async-signal-safe.
pub fn write_unkey() {
    let ptt = PTT_FD.load(Ordering::SeqCst);
    if ptt >= 0 {
        os::clear_line(ptt, PTT_DTR.load(Ordering::SeqCst));
    }
    let fd = CAT_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    os::write(fd, &UNKEY_BYTES);
    if RESTORE_ARMED.load(Ordering::SeqCst) {
        os::drain(fd);
        os::sleep_100ms(); // the FT-991 wants a moment after TX0
        let (b, n) = restore_bytes();
        os::write(fd, &b[..n]);
    }
    os::drain(fd);
}

/// Installs the handlers, once.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write_unkey();
        previous(info);
    }));
    os::install();
}

#[cfg(unix)]
mod os {
    pub fn write(fd: i64, b: &[u8]) {
        unsafe {
            libc::write(fd as libc::c_int, b.as_ptr() as *const libc::c_void, b.len());
        }
    }

    pub fn drain(fd: i64) {
        unsafe {
            libc::tcdrain(fd as libc::c_int);
        }
    }

    pub fn sleep_100ms() {
        let pause = libc::timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        unsafe {
            libc::nanosleep(&pause, std::ptr::null_mut());
        }
    }

    pub fn clear_line(fd: i64, dtr: bool) {
        let bits: libc::c_int = if dtr { libc::TIOCM_DTR } else { libc::TIOCM_RTS };
        unsafe {
            libc::ioctl(fd as libc::c_int, libc::TIOCMBIC as _, &bits);
        }
    }

    extern "C" fn unkey_and_exit(sig: libc::c_int) {
        super::write_unkey();
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    extern "C" fn at_exit() {
        super::write_unkey();
    }

    pub fn install() {
        // SIGTRAP: runtime traps on Apple silicon.
        let sigs = [
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGHUP,
            libc::SIGQUIT,
            libc::SIGABRT,
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGTRAP,
            libc::SIGFPE,
            libc::SIGSYS,
        ];
        let handler = unkey_and_exit as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for s in sigs {
            unsafe {
                libc::signal(s, handler);
            }
        }
        unsafe {
            libc::atexit(at_exit);
        }
    }
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Devices::Communication::{EscapeCommFunction, CLRDTR, CLRRTS};
    use windows_sys::Win32::Foundation::{BOOL, FALSE, HANDLE, TRUE};
    use windows_sys::Win32::Storage::FileSystem::{FlushFileBuffers, WriteFile};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
    use windows_sys::Win32::System::Threading::Sleep;

    pub fn write(h: i64, b: &[u8]) {
        let mut written = 0u32;
        unsafe {
            WriteFile(h as HANDLE, b.as_ptr(), b.len() as u32, &mut written, std::ptr::null_mut());
        }
    }

    pub fn drain(h: i64) {
        unsafe {
            FlushFileBuffers(h as HANDLE);
        }
    }

    pub fn sleep_100ms() {
        unsafe { Sleep(100) }
    }

    pub fn clear_line(h: i64, dtr: bool) {
        unsafe {
            EscapeCommFunction(h as HANDLE, if dtr { CLRDTR } else { CLRRTS });
        }
    }

    unsafe extern "system" fn ctrl(_kind: u32) -> BOOL {
        super::write_unkey();
        FALSE // and let Windows end the process as usual
    }

    unsafe extern "system" fn crashed(_info: *const EXCEPTION_POINTERS) -> i32 {
        super::write_unkey();
        0 // EXCEPTION_CONTINUE_SEARCH
    }

    extern "C" fn at_exit() {
        super::write_unkey();
    }

    pub fn install() {
        unsafe {
            SetConsoleCtrlHandler(Some(ctrl), TRUE);
            SetUnhandledExceptionFilter(Some(crashed));
            libc::atexit(at_exit);
            let _ = libc::signal(libc::SIGABRT, abort_handler as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }

    extern "C" fn abort_handler(sig: libc::c_int) {
        super::write_unkey();
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_bytes_round_trip() {
        arm_restore(Some(crate::cat::fa_command(14_074_000).as_bytes()));
        let (b, n) = restore_bytes();
        assert_eq!(&b[..n], b"FA014074000;");
        assert!(RESTORE_ARMED.load(Ordering::SeqCst));
        disarm_restore();
        assert!(!RESTORE_ARMED.load(Ordering::SeqCst));
        // No port: a no-op.
        write_unkey();
    }
}

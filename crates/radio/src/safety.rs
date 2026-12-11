//! Crash-time unkey: if the app is killed or crashes mid-transmission, the radio is still unkeyed
//! and, if the dial was moved for split, put back.
//!
//! Unix: signal handlers (SIGTERM, SIGINT, SIGHUP, SIGQUIT, SIGABRT, SIGSEGV, SIGBUS, SIGILL,
//! SIGTRAP, SIGFPE, SIGSYS) and atexit. A handler the app installed before (Ctrl-C's clean
//! shutdown) still runs after the unkey for SIGINT, SIGTERM and SIGHUP.
//! Windows: the console control handler (Ctrl-C, close; logoff and shutdown only with a console),
//! a hidden window for logoff and shutdown (the release app has no console), the
//! unhandled-exception filter and atexit. Both: a panic hook.
//! Everything the handlers use is in atomics, so they neither lock nor allocate.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU8, AtomicUsize, Ordering};

/// The last open CAT port (or rigctld socket), so a crash or a kill can still unkey the radio
/// (-1: none).
static CAT_FD: AtomicI64 = AtomicI64::new(-1);
/// CAT_FD is a network socket (Windows writes to those with `send`).
static CAT_SOCKET: AtomicBool = AtomicBool::new(false);
/// A port whose RTS / DTR line keys the radio (-1: PTT by CAT), and which line.
static PTT_FD: AtomicI64 = AtomicI64::new(-1);
static PTT_DTR: AtomicBool = AtomicBool::new(false);
/// A rigctld QSO Studio started (0: none): stopped when the app ends, after the unkey.
static CHILD: AtomicU32 = AtomicU32::new(0);

/// Command bytes kept in atomics: a signal handler mustn't allocate or lock (the crash may be
/// inside malloc). Binary protocols use 0 bytes, so the length is kept apart.
struct Bytes {
    data: [AtomicU8; 40],
    len: AtomicUsize,
}

impl Bytes {
    const fn new() -> Bytes {
        Bytes { data: [const { AtomicU8::new(0) }; 40], len: AtomicUsize::new(0) }
    }

    fn set(&self, b: &[u8]) {
        let n = b.len().min(self.data.len());
        self.len.store(0, Ordering::SeqCst); // never half old, half new
        for (slot, &x) in self.data.iter().zip(&b[..n]) {
            slot.store(x, Ordering::SeqCst);
        }
        self.len.store(n, Ordering::SeqCst);
    }

    fn get(&self) -> ([u8; 40], usize) {
        let mut b = [0u8; 40];
        let n = self.len.load(Ordering::SeqCst);
        for (i, slot) in self.data.iter().enumerate().take(n) {
            b[i] = slot.load(Ordering::SeqCst);
        }
        (b, n)
    }
}

/// The radio's unkey command ("TX0;", "RX;", a CI-V frame, "+\set_ptt 0"), set on connect.
static UNKEY: Bytes = Bytes::new();

/// The command that puts the dial back on the receive frequency while it's moved for split, so a
/// crash mid-transmission can still put it back (set before the move, under the radio's lock).
static RESTORE: Bytes = Bytes::new();
static RESTORE_ARMED: AtomicBool = AtomicBool::new(false);

static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Run when Windows logs off or shuts down, after the unkey (the app's clean shutdown).
static SESSION_END: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// Run when Windows is about to suspend, after the unkey (the app stops transmitting).
static SUSPEND: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// What to do, after the unkey, just before Windows suspends (sleep or hibernate). Set once.
pub fn on_suspend(f: impl Fn() + Send + Sync + 'static) {
    let _ = SUSPEND.set(Box::new(f));
}

/// What to do, after the unkey, when the computer logs off or shuts down under the app (Windows;
/// elsewhere that arrives as SIGTERM / SIGHUP). Set once.
pub fn on_session_end(f: impl Fn() + Send + Sync + 'static) {
    let _ = SESSION_END.set(Box::new(f));
}

pub(crate) fn set_cat_handle(h: Option<i64>, socket: bool) {
    CAT_FD.store(-1, Ordering::SeqCst);
    CAT_SOCKET.store(socket, Ordering::SeqCst);
    CAT_FD.store(h.unwrap_or(-1), Ordering::SeqCst);
}

/// The radio's unkey command (empty: none known yet, nothing is sent).
pub(crate) fn set_unkey(cmd: &[u8]) {
    UNKEY.set(cmd);
}

pub(crate) fn set_ptt_line(h: Option<i64>, dtr: bool) {
    PTT_DTR.store(dtr, Ordering::SeqCst);
    PTT_FD.store(h.unwrap_or(-1), Ordering::SeqCst);
}

pub(crate) fn set_child(pid: Option<u32>) {
    CHILD.store(pid.unwrap_or(0), Ordering::SeqCst);
}

/// Arms (or clears) the crash-time restore of the receive dial.
pub(crate) fn arm_restore(cmd: Option<&[u8]>) {
    match cmd {
        Some(b) => {
            RESTORE_ARMED.store(false, Ordering::SeqCst);
            RESTORE.set(b);
            RESTORE_ARMED.store(true, Ordering::SeqCst);
        }
        None => RESTORE_ARMED.store(false, Ordering::SeqCst),
    }
}

pub(crate) fn disarm_restore() {
    RESTORE_ARMED.store(false, Ordering::SeqCst);
}

fn send(fd: i64, b: &[u8]) {
    if CAT_SOCKET.load(Ordering::SeqCst) {
        os::send(fd, b);
    } else {
        os::write(fd, b);
        os::drain(fd);
    }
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
    let (b, n) = UNKEY.get();
    if n > 0 {
        send(fd, &b[..n]);
    }
    if RESTORE_ARMED.load(Ordering::SeqCst) {
        os::sleep_100ms(); // the FT-991 wants a moment after TX0
        let (b, n) = RESTORE.get();
        send(fd, &b[..n]);
    }
}

/// The app is ending: unkey, then stop the rigctld it started (which would otherwise keep the
/// radio's port), once rigctld has had a moment to pass the unkey on.
fn unkey_for_exit() {
    write_unkey();
    let pid = CHILD.swap(0, Ordering::SeqCst);
    if pid != 0 {
        os::sleep_100ms();
        os::sleep_100ms();
        os::kill(pid);
    }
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
    pub fn send(fd: i64, b: &[u8]) {
        write(fd, b);
    }

    pub fn kill(pid: u32) {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }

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

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The handler each signal had before ours (0: none worth calling), so the app's own Ctrl-C
    /// shutdown still runs after the unkey.
    static PREVIOUS: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];

    /// Signals that ask the app to quit (rather than report a crash): passed on to the app's own
    /// handler when it has one.
    fn graceful(sig: libc::c_int) -> bool {
        sig == libc::SIGINT || sig == libc::SIGTERM || sig == libc::SIGHUP
    }

    extern "C" fn unkey_and_exit(sig: libc::c_int) {
        super::unkey_for_exit();
        let prev = PREVIOUS.get(sig as usize).map(|p| p.load(Ordering::SeqCst)).unwrap_or(0);
        if graceful(sig) && prev != 0 {
            // The app's handler (Ctrl-C: stop, let go of the radio, exit).
            let f: extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(prev) };
            f(sig);
            return;
        }
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    extern "C" fn at_exit() {
        super::unkey_for_exit();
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
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = handler;
                new.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut new.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(s, &new, &mut old) == 0 {
                    let h = old.sa_sigaction;
                    // Only a plain handler can be called on: not SIG_DFL / SIG_IGN, nor a
                    // three-argument SA_SIGINFO one.
                    let callable = h != libc::SIG_DFL && h != libc::SIG_IGN && h != handler && old.sa_flags & libc::SA_SIGINFO == 0;
                    if let Some(p) = PREVIOUS.get(s as usize) {
                        p.store(if callable { h } else { 0 }, Ordering::SeqCst);
                    }
                }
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

    pub fn send(s: i64, b: &[u8]) {
        unsafe {
            windows_sys::Win32::Networking::WinSock::send(s as usize, b.as_ptr(), b.len() as i32, 0);
        }
    }

    pub fn kill(pid: u32) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
            if h != 0 {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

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
        super::unkey_for_exit();
        FALSE // and let Windows end the process as usual
    }

    unsafe extern "system" fn crashed(_info: *const EXCEPTION_POINTERS) -> i32 {
        super::unkey_for_exit();
        0 // EXCEPTION_CONTINUE_SEARCH
    }

    extern "C" fn at_exit() {
        super::unkey_for_exit();
    }

    /// A hidden top-level window: the only way a program without a console hears that Windows
    /// is logging off or shutting down (WM_ENDSESSION). Unkeys, then runs the app's shutdown,
    /// before Windows ends the process.
    fn watch_session_end() {
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, TranslateMessage, MSG,
            PBT_APMSUSPEND, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW,
        };

        unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            match msg {
                WM_QUERYENDSESSION => 1,
                // About to sleep or hibernate: never sleep with the radio keyed.
                WM_POWERBROADCAST if w == PBT_APMSUSPEND as usize => {
                    super::write_unkey();
                    if let Some(f) = super::SUSPEND.get() {
                        f();
                    }
                    1
                }
                WM_ENDSESSION => {
                    if w != 0 {
                        super::write_unkey();
                        if let Some(f) = super::SESSION_END.get() {
                            f();
                        }
                    }
                    0
                }
                _ => DefWindowProcW(hwnd, msg, w, l),
            }
        }

        let _ = std::thread::Builder::new().name("qso-session-end".into()).spawn(|| unsafe {
            let class: Vec<u16> = "QSOStudioSessionEnd\0".encode_utf16().collect();
            let module = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: module,
                hIcon: 0,
                hCursor: 0,
                hbrBackground: 0,
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            if RegisterClassW(&wc) == 0 {
                return;
            }
            // Not a message-only window: those don't get WM_ENDSESSION. Never shown.
            let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, 0, 0, module, std::ptr::null());
            if hwnd == 0 {
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }

    pub fn install() {
        watch_session_end();
        unsafe {
            SetConsoleCtrlHandler(Some(ctrl), TRUE);
            SetUnhandledExceptionFilter(Some(crashed));
            libc::atexit(at_exit);
            let _ = libc::signal(libc::SIGABRT, abort_handler as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }

    extern "C" fn abort_handler(sig: libc::c_int) {
        super::unkey_for_exit();
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app's own handler (Ctrl-C's clean shutdown) still runs after the unkey, instead of
    /// the process being killed.
    #[cfg(unix)]
    #[test]
    fn quit_signal_passes_on_to_the_apps_handler() {
        static APP_SAW: AtomicBool = AtomicBool::new(false);
        extern "C" fn app_handler(_sig: libc::c_int) {
            APP_SAW.store(true, Ordering::SeqCst);
        }
        unsafe {
            libc::signal(libc::SIGHUP, app_handler as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
        os::install(); // over the app's handler, as when the radio connects after launch
        unsafe {
            libc::raise(libc::SIGHUP);
        }
        assert!(APP_SAW.load(Ordering::SeqCst), "the app's handler should run after the unkey");
    }

    #[test]
    fn restore_bytes_round_trip() {
        arm_restore(Some(crate::cat::fa_command(14_074_000).as_bytes()));
        let (b, n) = RESTORE.get();
        assert_eq!(&b[..n], b"FA014074000;");
        // Binary commands keep their 0 bytes.
        let civ = [0xFE, 0xFE, 0x94, 0xE0, 0x05, 0x00, 0x40, 0x07, 0x14, 0x00, 0xFD];
        arm_restore(Some(&civ));
        let (b, n) = RESTORE.get();
        assert_eq!(&b[..n], &civ);
        assert!(RESTORE_ARMED.load(Ordering::SeqCst));
        disarm_restore();
        assert!(!RESTORE_ARMED.load(Ordering::SeqCst));
        // No port: a no-op.
        write_unkey();
    }
}

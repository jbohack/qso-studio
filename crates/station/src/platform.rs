//! What each system needs for PTT timing to hold while QSO Studio is in the background, and to
//! stop transmitting before the computer sleeps.

/// macOS: App Nap would slow the timers of an app whose window is hidden or covered (the Swift
/// app's beginActivity(.userInitiated, .latencyCritical)). keepawake only stops idle sleep.
/// Also wakes the display fully at launch: started during a dark wake (an installer, the lid
/// closed), the app would fall asleep again with its USB audio dead.
#[cfg(target_os = "macos")]
pub fn latency_critical() {
    // `defaults write <id> NSAppSleepDisabled -bool YES` does it per app, and is what a bundle
    // without code can set: written for our bundle id (harmless when run outside a bundle).
    let _ = std::process::Command::new("/usr/bin/defaults")
        .args(["write", "local.nyanbook.qso-studio", "NSAppSleepDisabled", "-bool", "YES"])
        .status();
    mac::declare_user_activity();
}

/// Windows and Linux don't throttle background timers like that (Windows' 1 ms timer resolution
/// is set in timer.rs).
#[cfg(not(target_os = "macos"))]
pub fn latency_critical() {}

/// Runs `f` just before the computer sleeps (it waits for `f`): stop transmitting, as the Mac
/// app did on NSWorkspace's willSleep. macOS: IOKit's system power notifications (with or
/// without a window). Windows: WM_POWERBROADCAST, through the radio's hidden window. Linux: not
/// before; the station notices the sleep when it wakes and stops then.
pub fn on_will_sleep(f: impl Fn() + Send + Sync + 'static) {
    #[cfg(target_os = "macos")]
    mac::on_will_sleep(Box::new(f));
    #[cfg(windows)]
    qso_radio::safety::on_suspend(f);
    #[cfg(not(any(target_os = "macos", windows)))]
    drop(f);
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::OnceLock;

    type CFStringRef = *const c_void;
    type CFRunLoopRef = *mut c_void;
    type CFRunLoopSourceRef = *mut c_void;
    type IONotificationPortRef = *mut c_void;
    type IoConnect = u32;
    type IoObject = u32;
    type PowerCallback = extern "C" fn(refcon: *mut c_void, service: IoObject, message_type: u32, argument: *mut c_void);

    const CAN_SYSTEM_SLEEP: u32 = 0xE000_0270; // kIOMessageCanSystemSleep
    const SYSTEM_WILL_SLEEP: u32 = 0xE000_0280; // kIOMessageSystemWillSleep
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IORegisterForSystemPower(refcon: *mut c_void, port: *mut IONotificationPortRef, callback: PowerCallback, notifier: *mut IoObject) -> IoConnect;
        fn IONotificationPortGetRunLoopSource(port: IONotificationPortRef) -> CFRunLoopSourceRef;
        fn IOAllowPowerChange(kernel_port: IoConnect, notification_id: isize) -> i32;
        fn IOPMAssertionDeclareUserActivity(name: CFStringRef, user_type: u32, id: *mut u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: CFStringRef;
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRun();
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const std::ffi::c_char, encoding: u32) -> CFStringRef;
    }

    static ROOT_PORT: AtomicU32 = AtomicU32::new(0);
    static WILL_SLEEP: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

    extern "C" fn power(_refcon: *mut c_void, _service: IoObject, message_type: u32, argument: *mut c_void) {
        let port = ROOT_PORT.load(Ordering::SeqCst);
        match message_type {
            CAN_SYSTEM_SLEEP => unsafe {
                IOAllowPowerChange(port, argument as isize);
            },
            SYSTEM_WILL_SLEEP => {
                if let Some(f) = WILL_SLEEP.get() {
                    f();
                }
                unsafe {
                    IOAllowPowerChange(port, argument as isize);
                }
            }
            _ => {}
        }
    }

    pub fn on_will_sleep(f: Box<dyn Fn() + Send + Sync>) {
        if WILL_SLEEP.set(f).is_err() {
            return;
        }
        let _ = std::thread::Builder::new().name("qso-power".into()).spawn(|| unsafe {
            let mut port: IONotificationPortRef = std::ptr::null_mut();
            let mut notifier: IoObject = 0;
            let root = IORegisterForSystemPower(std::ptr::null_mut(), &mut port, power, &mut notifier);
            if root == 0 || port.is_null() {
                return;
            }
            ROOT_PORT.store(root, Ordering::SeqCst);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), IONotificationPortGetRunLoopSource(port), kCFRunLoopDefaultMode);
            CFRunLoopRun();
        });
    }

    /// As if someone touched the keyboard: a launch during a dark wake becomes a full wake.
    pub fn declare_user_activity() {
        unsafe {
            let name = CFStringCreateWithCString(std::ptr::null(), c"QSO Studio started".as_ptr(), UTF8);
            if name.is_null() {
                return;
            }
            let mut id = 0u32;
            IOPMAssertionDeclareUserActivity(name, 0, &mut id); // kIOPMUserActiveLocal
        }
    }
}

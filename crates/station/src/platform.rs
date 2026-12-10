//! What each system needs for PTT timing to hold while QSO Studio is in the background.

/// macOS: App Nap would slow the timers of an app whose window is hidden or covered (the Swift
/// app's beginActivity(.userInitiated, .latencyCritical)). keepawake only stops idle sleep.
#[cfg(target_os = "macos")]
pub fn latency_critical() {
    // `defaults write <id> NSAppSleepDisabled -bool YES` does it per app, and is what a bundle
    // without code can set: written for our bundle id (harmless when run outside a bundle).
    let _ = std::process::Command::new("/usr/bin/defaults")
        .args(["write", "io.github.jbohack.qso-studio", "NSAppSleepDisabled", "-bool", "YES"])
        .status();
}

/// Windows and Linux don't throttle background timers like that (Windows' 1 ms timer resolution
/// is set in timer.rs).
#[cfg(not(target_os = "macos"))]
pub fn latency_critical() {}

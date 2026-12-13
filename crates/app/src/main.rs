//! QSO Studio for Windows, macOS and Linux.
//!
//!   qso-studio              the app in its own window (optional network access for a phone)
//!   qso-studio --browser    the app in the default web browser instead of a window
//!   qso-studio --headless   no window (a shack PC or Raspberry Pi): use it from a phone or browser
//!   qso-studio --port N     listen on port N (default 8075, or QSOSTUDIO_WEB_PORT)
//!
//! The station (radio, audio, decoding, the sequencer, the log) runs on threads of its own; this
//! thread only shows the window. Closing the window, Ctrl-C or a shutdown stops transmitting and
//! lets go of the radio first.

#![cfg_attr(all(windows, feature = "window", not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "window")]
mod window;

use std::io::ErrorKind;

#[derive(PartialEq)]
enum Ui {
    Window,
    Browser,
    Headless,
}

fn usage() -> ! {
    println!("QSO Studio {}\n\nUsage: qso-studio [--browser | --headless] [--port N]", env!("CARGO_PKG_VERSION"));
    std::process::exit(0)
}

fn main() {
    let mut ui = if cfg!(feature = "window") { Ui::Window } else { Ui::Browser };
    let mut port: u16 = std::env::var("QSOSTUDIO_WEB_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8075);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--headless" => ui = Ui::Headless,
            "--browser" => ui = Ui::Browser,
            "--window" => ui = Ui::Window,
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or_else(|| usage()),
            "-h" | "--help" => usage(),
            "-V" | "--version" => {
                println!("QSO Studio {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            // macOS adds this when an app is opened from Finder.
            a if a.starts_with("-psn_") => {}
            other => {
                eprintln!("Unknown option {other}");
                usage()
            }
        }
    }
    // One station per data folder, whatever port it uses: two would share the log and the radio.
    // The lock goes when the process does, however it ends.
    let mut instance = match take_instance_lock() {
        Ok(lock) => Some(lock),
        Err(Some(running)) => {
            let existing = running.filter(|p| qso_station::web::is_qso_studio(*p));
            match existing {
                Some(p) => show_existing(ui, &format!("http://127.0.0.1:{p}/")),
                None => {
                    startup_error(ui, "QSO Studio is already running with this data folder.");
                    std::process::exit(1);
                }
            }
            return;
        }
        Err(None) => None, // can't make the lock file: carry on without it
    };
    let station = match qso_station::Station::launch(port) {
        Ok(station) => station,
        Err(e) => {
            if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied)
                && qso_station::web::is_qso_studio(port)
            {
                show_existing(ui, &format!("http://127.0.0.1:{port}/"));
                return;
            }
            startup_error(ui, &format!(
                "QSO Studio could not start its web server on port {port}. {e}\nClose the service using that port or start QSO Studio with --port N to choose another port."
            ));
            std::process::exit(1);
        }
    };
    if let Some(lock) = instance.as_mut() {
        record_port(lock, station.web_port());
    }
    // Held for the life of the process (`show` never returns normally).
    std::mem::forget(instance);
    let url = format!("http://127.0.0.1:{}/", station.web_port());
    {
        let s = station.clone();
        let _ = ctrlc::set_handler(move || {
            s.shutdown();
            std::process::exit(0);
        });
    }
    let urls = station.web_urls();
    if !urls.is_empty() {
        eprintln!("QSO Studio on the network: {}", urls.join("  "));
    }
    let s = station.clone();
    show(ui, url, move || s.shutdown());
}

/// Takes the exclusive lock on `instance.lock` in the data folder. `Err(Some(port))` means another
/// QSO Studio holds it (`port` is where it says it listens, if it has said); `Err(None)` that
/// the file couldn't be used at all.
fn take_instance_lock() -> Result<std::fs::File, Option<Option<u16>>> {
    use std::fs::{OpenOptions, TryLockError};
    let dir = qso_common::paths::data_dir();
    std::fs::create_dir_all(&dir).map_err(|_| None::<Option<u16>>)?;
    let path = dir.join("instance.lock");
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|_| None::<Option<u16>>)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            let said = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok());
            Err(Some(said))
        }
        Err(TryLockError::Error(_)) => Err(None),
    }
}

/// Leaves the port in the lock file for a second launch to find.
fn record_port(lock: &mut std::fs::File, port: u16) {
    use std::io::Write;
    let _ = lock.set_len(0);
    let _ = std::io::Seek::rewind(lock);
    let _ = write!(lock, "{port}");
    let _ = lock.flush();
}

fn show(ui: Ui, url: String, _on_close: impl FnOnce() + Send + 'static) {
    #[cfg(feature = "window")]
    if ui == Ui::Window {
        // Returns only if the window couldn't be made.
        if let Err(e) = window::run(url.clone(), _on_close) {
            eprintln!("No window ({e}): opening the browser instead");
            open_browser(&url);
            park();
        }
        return;
    }
    if ui == Ui::Browser {
        open_browser(&url);
    } else {
        eprintln!("Running without a window: open {url} in a browser on this computer");
    }
    park();
}

fn open_browser(url: &str) {
    if webbrowser::open(url).is_err() {
        eprintln!("Open {url} in a browser");
    }
}

/// Shows the copy that's already running, then returns (never parks: there's nothing to keep
/// alive here).
fn show_existing(ui: Ui, url: &str) {
    match ui {
        #[cfg(feature = "window")]
        Ui::Window => {
            eprintln!("QSO Studio is already running: showing it");
            if let Err(e) = window::run(url.to_string(), || {}) {
                eprintln!("No window ({e}): opening the browser instead");
                open_browser(url);
            }
        }
        Ui::Headless => {
            eprintln!("QSO Studio is already running on {url}");
            std::process::exit(1);
        }
        _ => {
            eprintln!("QSO Studio is already running: opening it in the browser");
            open_browser(url);
        }
    }
}

/// Runs until Ctrl-C (or the system ends the process).
fn park() -> ! {
    loop {
        std::thread::park();
    }
}

fn startup_error(_ui: Ui, message: &str) {
    eprintln!("{message}");
    #[cfg(all(windows, feature = "window", not(debug_assertions)))]
    if _ui != Ui::Headless {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

        let title: Vec<u16> = "QSO Studio".encode_utf16().chain([0]).collect();
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        // Both strings are NUL-terminated and live for the entire call.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    }
}

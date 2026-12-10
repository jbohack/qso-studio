//! QSO Studio for Windows, macOS and Linux.
//!
//!   qso-studio              the app in its own window (and on the network for a phone)
//!   qso-studio --browser    the app in the default web browser instead of a window
//!   qso-studio --headless   no window (a shack PC or Raspberry Pi): use it from a phone or browser
//!   qso-studio --port N     listen on port N (default 8075, or QSOSTUDIO_WEB_PORT)
//!
//! The station (radio, audio, decoding, the sequencer, the log) runs on threads of its own; this
//! thread only shows the window. Closing the window, Ctrl-C or a shutdown stops transmitting and
//! lets go of the radio first.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "window")]
mod window;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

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
    let url = format!("http://127.0.0.1:{port}/");

    // Already running (this or the Mac app): only one may own the radio. Show that one.
    if already_running(port) {
        show_existing(ui, &url);
        return;
    }

    let station = qso_station::Station::launch(port);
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

fn show(ui: Ui, url: String, on_close: impl FnOnce() + Send + 'static) {
    #[cfg(feature = "window")]
    if ui == Ui::Window {
        // Returns only if the window couldn't be made.
        if let Err(e) = window::run(url.clone(), on_close) {
            eprintln!("No window ({e}): opening the browser instead");
            open_browser(&url);
            park();
        }
        return;
    }
    if ui == Ui::Browser {
        open_browser(&url);
    } else {
        eprintln!("Running without a window: open {url} (or this computer's address) in a browser");
    }
    park();
    #[allow(unreachable_code)]
    on_close();
}

fn open_browser(url: &str) {
    // Give the server a moment to listen.
    std::thread::sleep(Duration::from_millis(300));
    if webbrowser::open(url).is_err() {
        eprintln!("Open {url} in a browser");
    }
}

/// Runs until Ctrl-C (or the system ends the process).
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

fn park() -> ! {
    loop {
        std::thread::park();
    }
}

/// Something answering QSO Studio's API on this port.
fn already_running(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let req = format!("GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = s.take(4096).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    text.starts_with("HTTP/1.1 200") && text.contains("X-Page-Version")
}

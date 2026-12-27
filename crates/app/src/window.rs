//! The desktop window: the page in the system's web view (WebView2 on Windows, WebKit on macOS,
//! WebKitGTK on Linux), the same page a phone gets. Links to other sites open in the browser.

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon, WindowBuilder};
use wry::WebViewBuilder;

const ICON: &[u8] = include_bytes!("../../../Resources/icons/icon-256.png");

fn icon() -> Option<Icon> {
    let img = image::load_from_memory(ICON).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// macOS: the Dock and app-switcher icon. Inside QSO Studio.app it comes from AppIcon.icns; run
/// as a bare program (from a build folder) macOS would show a blank one, and ignores the window
/// icon, so it's set here.
#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    const ICNS: &[u8] = include_bytes!("../../../Resources/AppIcon.icns");
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(ICNS);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else { return };
    let app = NSApplication::sharedApplication(mtm);
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

/// From the menu bar to the event loop.
#[derive(Debug, Clone, Copy)]
enum UserEvent {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quit,
}

/// Where a link goes: the window, the system browser, or nowhere.
#[derive(Debug, PartialEq)]
enum Navigation {
    Here,
    Browser,
    Refuse,
}

/// Decides a navigation from the page. `own` is the station's origin ("http://127.0.0.1:8075").
/// Only that exact origin stays in the window (a bare prefix test would also let
/// "http://127.0.0.1:80750/" and "http://127.0.0.1:8075.example.com/" in). Only web and mail links
/// are handed to the system: a page must not be able to launch other programs through a
/// `file:` or custom-scheme link.
fn navigation(own: &str, url: &str) -> Navigation {
    let lower = url.to_ascii_lowercase();
    if !own.is_empty() {
        let matches_origin = |origin| {
            lower.strip_prefix(origin).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
        };
        // Webviews can omit HTTP's default port when serializing the station URL.
        if matches_origin(own)
            || (own == "http://127.0.0.1:80" && matches_origin("http://127.0.0.1"))
        {
            return Navigation::Here;
        }
    }
    if lower.starts_with("about:") || lower.starts_with("data:") {
        return Navigation::Here;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
        Navigation::Browser
    } else {
        Navigation::Refuse
    }
}

/// macOS: a menu bar, which a Mac app is expected to have. Edit makes ⌘C, ⌘V, ⌘X, ⌘A and ⌘Z
/// work in the page's text fields (WebKit routes them through it); Quit (⌘Q) runs the same clean
/// shutdown as closing the window. The page's own shortcuts (⌘., ⌘↩…) aren't in it, so they
/// reach the page.
#[cfg(target_os = "macos")]
fn mac_menu(proxy: tao::event_loop::EventLoopProxy<UserEvent>) -> Option<muda::Menu> {
    use muda::accelerator::{Accelerator, Code, Modifiers};
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    let quit = MenuItem::new("Quit QSO Studio", true, Some(Accelerator::new(Modifiers::META, Code::KeyQ)));
    let app = Submenu::with_items(
        "QSO Studio",
        true,
        &[
            &PredefinedMenuItem::about(
                Some("About QSO Studio"),
                Some(muda::AboutMetadata {
                    name: Some("QSO Studio".into()),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                    copyright: Some("Copyright © 2026 jbohack, Graphite, and contributors. Free software under the GNU GPL, version 3 or later.".into()),
                    ..Default::default()
                }),
            ),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &quit,
        ],
    )
    .ok()?;
    let edit = Submenu::with_items(
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(None),
            &PredefinedMenuItem::redo(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(None),
            &PredefinedMenuItem::copy(None),
            &PredefinedMenuItem::paste(None),
            &PredefinedMenuItem::select_all(None),
        ],
    )
    .ok()?;
    let window = Submenu::with_items(
        "Window",
        true,
        &[&PredefinedMenuItem::minimize(None), &PredefinedMenuItem::fullscreen(None), &PredefinedMenuItem::separator(), &PredefinedMenuItem::close_window(None)],
    )
    .ok()?;
    let menu = Menu::with_items(&[&app, &edit, &window]).ok()?;
    menu.init_for_nsapp();
    window.set_as_windows_menu_for_nsapp();
    let quit_id = quit.id().clone();
    let proxy = std::sync::Mutex::new(proxy);
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == quit_id {
            let _ = proxy.lock().map(|p| p.send_event(UserEvent::Quit));
        }
    })));
    Some(menu)
}

/// Shows `url` in a window until it's closed, then runs `on_close` (on the main thread, which this
/// must be called on). Returns an error if the window or web view can't be made (no WebView2 on
/// an old Windows, no WebKitGTK on Linux): the caller opens the browser instead.
pub fn run(url: String, on_close: impl FnOnce() + 'static) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    let _menu = mac_menu(event_loop.create_proxy());
    let window = WindowBuilder::new()
        .with_title("QSO Studio")
        .with_inner_size(LogicalSize::new(1280.0, 820.0))
        .with_min_inner_size(LogicalSize::new(380.0, 500.0))
        .with_window_icon(icon())
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    let origin = url.trim_end_matches('/').to_string();
    let own = origin.clone();
    let builder = WebViewBuilder::new()
        .with_url(&url)
        // The page's computer layout, whatever the pointer reports.
        .with_initialization_script("window.QSO_APP = true;")
        // Only this page in the window; anything else (a QRZ or PSK Reporter link) in the browser.
        .with_navigation_handler(move |u| match navigation(&own, &u) {
            Navigation::Here => true,
            Navigation::Browser => {
                let _ = webbrowser::open(&u);
                false
            }
            Navigation::Refuse => false,
        })
        .with_new_window_req_handler(|u, _| {
            if navigation("", &u) == Navigation::Browser {
                let _ = webbrowser::open(&u);
            }
            wry::NewWindowResponse::Deny
        });

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window).map_err(|e| e.to_string())?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().ok_or("no GTK box")?;
        builder.build_gtk(vbox).map_err(|e| e.to_string())?
    };

    let mut on_close = Some(on_close);
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _keep = &webview;
        // Once the app has finished launching: set earlier, macOS puts its own blank icon back.
        #[cfg(target_os = "macos")]
        if let Event::NewEvents(tao::event::StartCause::Init) = event {
            set_dock_icon();
        }
        match event {
            // The window closed, or Quit: stop, let go of the radio, and exit.
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } | Event::UserEvent(UserEvent::Quit) => {
                if let Some(f) = on_close.take() {
                    f();
                }
                *flow = ControlFlow::Exit;
            }
            // Ended some other way (the system quitting the app): the same shutdown, once.
            Event::LoopDestroyed => {
                if let Some(f) = on_close.take() {
                    f();
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "http://127.0.0.1:8075";

    #[test]
    fn only_the_stations_own_origin_stays_in_the_window() {
        for u in ["http://127.0.0.1:8075", "http://127.0.0.1:8075/", "http://127.0.0.1:8075/#log", "http://127.0.0.1:8075?x=1", "about:blank"] {
            assert_eq!(navigation(OWN, u), Navigation::Here, "{u}");
        }
        for u in ["http://127.0.0.1:80750/", "http://127.0.0.1:8075.example.com/", "http://127.0.0.1:8075@evil.example/"] {
            assert_eq!(navigation(OWN, u), Navigation::Browser, "{u}");
        }
    }

    #[test]
    fn other_sites_open_in_the_browser_and_other_schemes_are_refused() {
        assert_eq!(navigation(OWN, "https://www.qrz.com/db/K1ABC"), Navigation::Browser);
        assert_eq!(navigation(OWN, "mailto:someone@example.com"), Navigation::Browser);
        for u in ["file:///etc/passwd", "ms-settings:network", "javascript:alert(1)", "smb://host/share", ""] {
            assert_eq!(navigation(OWN, u), Navigation::Refuse, "{u}");
        }
        // A new window never opens inside this one, even for the station's own address.
        assert_eq!(navigation("", "http://127.0.0.1:8075/"), Navigation::Browser);
    }

    #[test]
    fn the_default_http_port_can_be_omitted_by_the_webview() {
        let own = "http://127.0.0.1:80";
        for u in ["http://127.0.0.1/", "http://127.0.0.1:80/", "http://127.0.0.1#log"] {
            assert_eq!(navigation(own, u), Navigation::Here, "{u}");
        }
        for u in ["http://127.0.0.1:8000/", "http://127.0.0.1.example/", "http://127.0.0.1@other.example/"] {
            assert_eq!(navigation(own, u), Navigation::Browser, "{u}");
        }
        assert_eq!(navigation(OWN, "http://127.0.0.1/"), Navigation::Browser);
    }
}

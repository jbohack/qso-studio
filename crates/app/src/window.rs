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

/// Shows `url` in a window until it's closed, then runs `on_close` (on the main thread, which this
/// must be called on). Returns an error if the window or web view can't be made (no WebView2 on
/// an old Windows, no WebKitGTK on Linux): the caller opens the browser instead.
pub fn run(url: String, on_close: impl FnOnce() + 'static) -> Result<(), String> {
    let event_loop = EventLoopBuilder::new().build();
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
        // Only this page in the window; anything else (a QRZ or PSK Reporter link) in the browser.
        .with_navigation_handler(move |u| {
            if u.starts_with(&own) || u.starts_with("about:") || u.starts_with("data:") {
                true
            } else {
                let _ = webbrowser::open(&u);
                false
            }
        })
        .with_new_window_req_handler(|u, _| {
            let _ = webbrowser::open(&u);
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
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            if let Some(f) = on_close.take() {
                f();
            }
            *flow = ControlFlow::Exit;
        }
    });
}

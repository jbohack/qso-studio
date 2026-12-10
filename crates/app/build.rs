// Windows: the app's icon and version in the .exe (Explorer, the taskbar, Task Manager). Checked
// by target, not host, so a cross build from macOS or Linux gets them too (MinGW's windres).
fn main() {
    println!("cargo:rerun-if-changed=../../Resources/icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../Resources/icons/icon.ico");
        res.set("ProductName", "QSO Studio");
        res.set("FileDescription", "QSO Studio");
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon in the .exe: {e}");
        }
    }
}

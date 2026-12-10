//! Serial port discovery and naming (ports `Radio.ports()` in Sources/App/Radio.swift, which the
//! Settings page's `SettingsDevices` in RosterMap.swift lists, and the WSJT-X `CATSerialPort`
//! name that Station.swift's `importWSJTX` copies), made cross-platform with `serialport`.
//!
//! | | names listed | also matched |
//! |---|---|---|
//! | macOS | /dev/cu.* (not Bluetooth, debug-console, wlan-debug) | /dev/tty.*, bare cu.* |
//! | Linux | /dev/serial/by-id/* when there is one (stable across replugging), else /dev/ttyUSB* / ttyACM* / real ttyS* | the /dev/ttyX a by-id link points to, and back |
//! | Windows | COMn | com5, \\.\COM5 |
//!
//! Enumeration only reads the OS's device lists (IOKit, /sys, SetupAPI): no port is opened.
//!
//! Yaesu's dual-port radios (FT-991A, FT-710, FTdx10, FTdx101) have a Silicon Labs CP2105: the
//! Enhanced port (interface 0) carries CAT, the Standard port (interface 1) carries RTS / DTR
//! for PTT and keying. The Swift app lets you pick; `PortInfo::role` says which is which so the
//! picker can label them and `suggest_cat_port` can pick the Enhanced one.

use serde::Serialize;

/// Silicon Labs.
pub const VID_SILABS: u16 = 0x10C4;
/// CP2105 dual UART (FT-991A, FT-710, FTdx10, FTdx101).
pub const PID_CP2105: u16 = 0xEA70;

/// What a port of a dual-port radio is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PortRole {
    /// CP2105 Enhanced port: CAT.
    Cat,
    /// CP2105 Standard port: RTS / DTR PTT.
    Ptt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct UsbInfo {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub interface: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortInfo {
    /// The name to store and open: /dev/cu.usbserial-01D137C10, /dev/serial/by-id/usb-…, COM5.
    pub name: String,
    /// For a picker: short name, plus the USB product and role when known.
    pub label: String,
    pub usb: Option<UsbInfo>,
    pub role: Option<PortRole>,
    /// Other names for the same port (/dev/tty.* on macOS, /dev/ttyUSB0 on Linux).
    pub aliases: Vec<String>,
}

/// The serial ports to offer, sorted (the Swift `Radio.ports()`).
pub fn ports() -> Vec<String> {
    port_infos().into_iter().map(|p| p.name).collect()
}

/// The serial ports with what's known about them, sorted.
pub fn port_infos() -> Vec<PortInfo> {
    let raw = enumerate();
    let mut v = build_infos(raw, &platform_aliases);
    sort_ports(&mut v);
    v
}

/// One port as the OS lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPort {
    pub name: String,
    pub usb: Option<UsbInfo>,
}

fn enumerate() -> Vec<RawPort> {
    // serialport (without libudev) reads /sys/class/tty on Linux, and panics if it isn't there.
    if cfg!(target_os = "linux") && !std::path::Path::new("/sys/class/tty").is_dir() {
        return Vec::new();
    }
    let list = serialport::available_ports().unwrap_or_default();
    list.into_iter()
        .map(|p| RawPort {
            name: p.port_name,
            usb: match p.port_type {
                serialport::SerialPortType::UsbPort(u) => Some(UsbInfo {
                    vid: u.vid,
                    pid: u.pid,
                    serial: u.serial_number,
                    manufacturer: u.manufacturer,
                    product: u.product,
                    interface: u.interface,
                }),
                _ => None,
            },
        })
        .filter(|p| keep_linux_tty_s(&p.name))
        .collect()
}

/// /dev/ttyS0-31 all exist on most PCs; only those with a UART behind them (sysfs `type` not 0)
/// are real. Checked without opening them.
fn keep_linux_tty_s(name: &str) -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    let Some(dev) = name.strip_prefix("/dev/") else { return true };
    if !dev.starts_with("ttyS") {
        return true;
    }
    std::fs::read_to_string(format!("/sys/class/tty/{dev}/type"))
        .map(|t| t.trim() != "0")
        .unwrap_or(true)
}

/// Platform-specific other names: on Linux the /dev/serial/by-id links to a device.
fn platform_aliases(name: &str) -> Vec<String> {
    let mut v = Vec::new();
    if cfg!(target_os = "linux") {
        if let Ok(dir) = std::fs::read_dir("/dev/serial/by-id") {
            for e in dir.flatten() {
                let link = e.path();
                if let Ok(target) = std::fs::canonicalize(&link) {
                    if target.to_string_lossy() == name {
                        v.push(link.to_string_lossy().into_owned());
                    }
                }
            }
        }
        v.sort();
    }
    v
}

/// Turns the OS's list into what's offered: macOS keeps /dev/cu.* only (with /dev/tty.* as an
/// alias), minus Bluetooth and debug consoles; Linux prefers a /dev/serial/by-id name.
pub fn build_infos(raw: Vec<RawPort>, aliases_of: &dyn Fn(&str) -> Vec<String>) -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = Vec::new();
    for p in raw {
        let file = display_name(&p.name).to_string();
        if p.name.starts_with("/dev/tty.") {
            continue; // macOS lists each port twice; the call-out (cu.) device is the one to use
        }
        if p.name.starts_with("/dev/cu.")
            && (file.contains("Bluetooth") || file.contains("debug-console") || file.contains("wlan-debug"))
        {
            continue;
        }
        if out.iter().any(|o| o.name == p.name || o.aliases.contains(&p.name)) {
            continue;
        }
        let mut aliases = aliases_of(&p.name);
        let mut name = p.name.clone();
        if let Some(by_id) = aliases.iter().find(|a| a.starts_with("/dev/serial/by-id/")).cloned() {
            aliases.retain(|a| *a != by_id);
            aliases.insert(0, p.name.clone());
            name = by_id;
        }
        if let Some(rest) = p.name.strip_prefix("/dev/cu.") {
            aliases.push(format!("/dev/tty.{rest}"));
        }
        let role = p.usb.as_ref().and_then(|u| role_for(u, &name));
        let label = make_label(&p.name, p.usb.as_ref(), role);
        out.push(PortInfo { name, label, usb: p.usb, role, aliases });
    }
    out
}

fn make_label(os_name: &str, usb: Option<&UsbInfo>, role: Option<PortRole>) -> String {
    let mut s = display_name(os_name).to_string();
    let product = usb.and_then(|u| u.product.clone()).filter(|p| !p.is_empty());
    if let Some(p) = product {
        // Windows' product is the device's friendly name, which already ends "(COM5)".
        let p = p.trim_end_matches(&format!(" ({s})")).to_string();
        s += &format!(" · {p}");
    }
    match role {
        Some(PortRole::Cat) => s += " (CAT)",
        Some(PortRole::Ptt) => s += " (PTT)",
        None => {}
    }
    s
}

/// Which port of a CP2105 radio this is: Windows names them "…Enhanced COM Port" and
/// "…Standard COM Port"; elsewhere the USB interface number says (0 = Enhanced), or failing
/// that the name (Linux by-id "-if00-", macOS "cu.usbserial-<serial>0").
pub fn role_for(usb: &UsbInfo, name: &str) -> Option<PortRole> {
    if let Some(p) = &usb.product {
        let p = p.to_ascii_lowercase();
        if p.contains("enhanced") {
            return Some(PortRole::Cat);
        }
        if p.contains("standard") {
            return Some(PortRole::Ptt);
        }
    }
    if !(usb.vid == VID_SILABS && usb.pid == PID_CP2105) {
        return None;
    }
    let iface = usb.interface.or_else(|| {
        if let Some(i) = name.find("-if") {
            return name.get(i + 3..i + 5).and_then(|n| u8::from_str_radix(n, 16).ok());
        }
        let serial = usb.serial.as_deref()?;
        let file = display_name(name);
        let tail = file.strip_prefix("cu.usbserial-")?.strip_prefix(serial)?;
        tail.parse().ok()
    })?;
    match iface {
        0 => Some(PortRole::Cat),
        1 => Some(PortRole::Ptt),
        _ => None,
    }
}

/// The CAT port of a dual-port Yaesu, if exactly one radio's Enhanced port is plugged in.
pub fn suggest_cat_port(ports: &[PortInfo]) -> Option<String> {
    let mut cat = ports.iter().filter(|p| p.role == Some(PortRole::Cat));
    let first = cat.next()?;
    cat.next().is_none().then(|| first.name.clone())
}

/// The PTT (Standard) port of the same radio as `cat_port`.
pub fn companion_ptt_port(ports: &[PortInfo], cat_port: &str) -> Option<String> {
    let cat = ports.iter().find(|p| p.name == cat_port)?;
    let serial = cat.usb.as_ref()?.serial.clone();
    ports
        .iter()
        .find(|p| p.role == Some(PortRole::Ptt) && p.usb.as_ref().map(|u| u.serial.clone()) == Some(serial.clone()))
        .map(|p| p.name.clone())
}

/// Sorts by name, with Windows COM ports in number order (COM2 before COM10).
pub fn sort_ports(v: &mut [PortInfo]) {
    v.sort_by_key(|p| sort_key(&p.name));
}

fn sort_key(name: &str) -> (String, u32) {
    let upper = name.to_ascii_uppercase();
    if let Some(n) = upper.strip_prefix("COM").and_then(|n| n.parse::<u32>().ok()) {
        return ("COM".into(), n);
    }
    (name.to_string(), 0)
}

/// The last part of a port's name ("cu.usbserial-01D137C10", "ttyUSB0", "COM5"): the Swift
/// `URL(fileURLWithPath: port).lastPathComponent`.
pub fn display_name(port: &str) -> &str {
    let p = port.strip_prefix(r"\\.\").unwrap_or(port);
    let p = p.trim_end_matches(['/', '\\']);
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// The path to open. Windows needs \\.\COM10 for COM10 and up (fine for COM1-9 too).
pub fn open_path(port: &str) -> String {
    open_path_for(port, cfg!(windows))
}

pub fn open_path_for(port: &str, windows: bool) -> String {
    let p = port.trim();
    if windows && !p.starts_with(r"\\") && is_com_name(p) {
        return format!(r"\\.\{}", p.to_ascii_uppercase());
    }
    p.to_string()
}

fn is_com_name(p: &str) -> bool {
    // By bytes: a name with a multi-byte character near the start must not panic.
    let b = p.as_bytes();
    b.len() > 3 && b[..3].eq_ignore_ascii_case(b"COM") && b[3..].iter().all(|c| c.is_ascii_digit())
}

/// A port name as saved by us or by WSJT-X (`CATSerialPort`), reduced to one spelling so
/// equivalent names compare equal: macOS /dev/tty.X and bare "cu.X" become /dev/cu.X; Windows
/// "\\.\com5" becomes "COM5".
pub fn normalize(port: &str) -> String {
    let p = port.trim();
    let p = p.strip_prefix(r"\\.\").unwrap_or(p);
    if is_com_name(p) {
        return p.to_ascii_uppercase();
    }
    if let Some(rest) = p.strip_prefix("/dev/tty.") {
        return format!("/dev/cu.{rest}");
    }
    if p.starts_with("cu.") || p.starts_with("tty.") {
        let rest = p.split_once('.').map(|x| x.1).unwrap_or("");
        return format!("/dev/cu.{rest}");
    }
    if !p.contains('/') && (p.starts_with("ttyUSB") || p.starts_with("ttyACM") || p.starts_with("ttyS")) {
        return format!("/dev/{p}");
    }
    p.to_string()
}

/// Finds `wanted` (our saved port, or WSJT-X's CATSerialPort) among the ports present, under
/// any of its names; returns the listed name. Symlinks (/dev/serial/by-id) are followed.
pub fn match_port(wanted: &str, ports: &[PortInfo]) -> Option<String> {
    match_port_with(wanted, ports, &|p| std::fs::canonicalize(p).ok().map(|c| c.to_string_lossy().into_owned()))
}

pub fn match_port_with(wanted: &str, ports: &[PortInfo], canon: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if wanted.trim().is_empty() {
        return None;
    }
    let w = normalize(wanted);
    let names = |p: &PortInfo| std::iter::once(p.name.clone()).chain(p.aliases.clone()).collect::<Vec<_>>();
    if let Some(p) = ports.iter().find(|p| names(p).iter().any(|n| normalize(n) == w)) {
        return Some(p.name.clone());
    }
    // A symlink to one of them (or one of them a symlink to it).
    let wc = canon(&w)?;
    ports
        .iter()
        .find(|p| names(p).iter().any(|n| canon(n).as_deref() == Some(wc.as_str())))
        .map(|p| p.name.clone())
}

/// The port is there (the Swift app's `FileManager.fileExists(atPath: serialPort)`). On Windows
/// COM ports aren't files: it's looked up in the list instead.
pub fn port_exists(port: &str) -> bool {
    if port.trim().is_empty() {
        return false;
    }
    if cfg!(windows) || is_com_name(port.trim().trim_start_matches(r"\\.\")) {
        let w = normalize(port);
        return port_infos().iter().any(|p| normalize(&p.name) == w);
    }
    std::path::Path::new(&normalize(port)).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silabs(serial: &str, iface: Option<u8>, product: &str) -> Option<UsbInfo> {
        Some(UsbInfo {
            vid: VID_SILABS,
            pid: PID_CP2105,
            serial: Some(serial.into()),
            manufacturer: Some("Silicon Labs".into()),
            product: Some(product.into()),
            interface: iface,
        })
    }

    fn raw(name: &str, usb: Option<UsbInfo>) -> RawPort {
        RawPort { name: name.into(), usb }
    }

    fn mac_list() -> Vec<PortInfo> {
        let p = "CP2105 Dual USB to UART Bridge Controller";
        build_infos(
            vec![
                raw("/dev/cu.Bluetooth-Incoming-Port", None),
                raw("/dev/tty.Bluetooth-Incoming-Port", None),
                raw("/dev/cu.debug-console", None),
                raw("/dev/cu.wlan-debug", None),
                raw("/dev/cu.usbserial-01D137C11", silabs("01D137C1", Some(1), p)),
                raw("/dev/tty.usbserial-01D137C11", silabs("01D137C1", Some(1), p)),
                raw("/dev/cu.usbserial-01D137C10", silabs("01D137C1", Some(0), p)),
                raw("/dev/tty.usbserial-01D137C10", silabs("01D137C1", Some(0), p)),
                raw("/dev/cu.DJIMic3TX-87f5f7", None),
            ],
            &|_| vec![],
        )
    }

    #[test]
    fn com_names_never_panic() {
        assert!(is_com_name("COM5") && is_com_name("com12"));
        assert!(!is_com_name("COM") && !is_com_name("COMx") && !is_com_name("/dev/cu.usbserial"));
        // A multi-byte character across byte 3 must not panic.
        for p in ["abé", "abéd", "é", "COMé", "日本語"] {
            assert!(!is_com_name(p), "{p}");
            let _ = normalize(p);
        }
    }

    #[test]
    fn macos_listing() {
        let mut v = mac_list();
        sort_ports(&mut v);
        let names: Vec<_> = v.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["/dev/cu.DJIMic3TX-87f5f7", "/dev/cu.usbserial-01D137C10", "/dev/cu.usbserial-01D137C11"]);
        assert_eq!(v[1].role, Some(PortRole::Cat));
        assert_eq!(v[2].role, Some(PortRole::Ptt));
        assert_eq!(v[1].aliases, ["/dev/tty.usbserial-01D137C10"]);
        assert_eq!(v[1].label, "cu.usbserial-01D137C10 · CP2105 Dual USB to UART Bridge Controller (CAT)");
        assert_eq!(suggest_cat_port(&v).as_deref(), Some("/dev/cu.usbserial-01D137C10"));
        assert_eq!(companion_ptt_port(&v, "/dev/cu.usbserial-01D137C10").as_deref(), Some("/dev/cu.usbserial-01D137C11"));
    }

    #[test]
    fn macos_role_from_name_without_interface() {
        let u = silabs("01D137C1", None, "CP2105 Dual USB to UART Bridge Controller").unwrap();
        assert_eq!(role_for(&u, "/dev/cu.usbserial-01D137C10"), Some(PortRole::Cat));
        assert_eq!(role_for(&u, "/dev/cu.usbserial-01D137C11"), Some(PortRole::Ptt));
        assert_eq!(role_for(&u, "/dev/cu.SLAB_USBtoUART"), None);
        let other = UsbInfo { vid: 0x0403, pid: 0x6001, ..Default::default() };
        assert_eq!(role_for(&other, "/dev/cu.usbserial-A1"), None);
    }

    #[test]
    fn windows_listing() {
        let v = {
            let mut v = build_infos(
                vec![
                    raw("COM10", silabs("01D137C1", Some(1), "Silicon Labs Dual CP2105 USB to UART Bridge: Standard COM Port (COM10)")),
                    raw("COM9", silabs("01D137C1", Some(0), "Silicon Labs Dual CP2105 USB to UART Bridge: Enhanced COM Port (COM9)")),
                    raw("COM1", None),
                ],
                &|_| vec![],
            );
            sort_ports(&mut v);
            v
        };
        let names: Vec<_> = v.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["COM1", "COM9", "COM10"]);
        assert_eq!(v[1].role, Some(PortRole::Cat));
        assert_eq!(v[2].role, Some(PortRole::Ptt));
        assert_eq!(v[1].label, "COM9 · Silicon Labs Dual CP2105 USB to UART Bridge: Enhanced COM Port (CAT)");
        // Friendly name alone decides, even without the interface number.
        let u = UsbInfo { product: Some("Silicon Labs Dual CP2105 USB to UART Bridge: Enhanced COM Port (COM3)".into()), ..Default::default() };
        assert_eq!(role_for(&u, "COM3"), Some(PortRole::Cat));
        assert_eq!(match_port("com9", &v).as_deref(), Some("COM9"));
        assert_eq!(match_port(r"\\.\COM10", &v).as_deref(), Some("COM10"));
        assert_eq!(match_port("COM4", &v), None);
    }

    #[test]
    fn windows_open_path() {
        assert_eq!(open_path_for("COM10", true), r"\\.\COM10");
        assert_eq!(open_path_for("com3", true), r"\\.\COM3");
        assert_eq!(open_path_for(r"\\.\COM12", true), r"\\.\COM12");
        assert_eq!(open_path_for("/dev/ttyUSB0", true), "/dev/ttyUSB0");
        assert_eq!(open_path_for("COM10", false), "COM10");
        assert_eq!(open_path_for("/dev/cu.usbserial-1", false), "/dev/cu.usbserial-1");
    }

    #[test]
    fn linux_listing_prefers_by_id() {
        let by0 = "/dev/serial/by-id/usb-Silicon_Labs_CP2105_Dual_USB_to_UART_Bridge_Controller_01D137C1-if00-port0";
        let by1 = "/dev/serial/by-id/usb-Silicon_Labs_CP2105_Dual_USB_to_UART_Bridge_Controller_01D137C1-if01-port0";
        let aliases = move |n: &str| match n {
            "/dev/ttyUSB0" => vec![by0.to_string()],
            "/dev/ttyUSB1" => vec![by1.to_string()],
            _ => vec![],
        };
        let mut v = build_infos(
            vec![
                raw("/dev/ttyUSB1", silabs("01D137C1", None, "CP2105 Dual USB to UART Bridge Controller")),
                raw("/dev/ttyUSB0", silabs("01D137C1", None, "CP2105 Dual USB to UART Bridge Controller")),
                raw("/dev/ttyS0", None),
            ],
            &aliases,
        );
        sort_ports(&mut v);
        let names: Vec<_> = v.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, [by0, by1, "/dev/ttyS0"]);
        assert_eq!(v[0].aliases, ["/dev/ttyUSB0"]);
        assert_eq!(v[0].role, Some(PortRole::Cat)); // from "-if00-"
        assert_eq!(v[1].role, Some(PortRole::Ptt));
        assert_eq!(v[0].label, "ttyUSB0 · CP2105 Dual USB to UART Bridge Controller (CAT)");
        assert_eq!(suggest_cat_port(&v).as_deref(), Some(by0));
        assert_eq!(companion_ptt_port(&v, by0).as_deref(), Some(by1));
        // WSJT-X saved /dev/ttyUSB0: found under its by-id name.
        assert_eq!(match_port("/dev/ttyUSB0", &v).as_deref(), Some(by0));
        assert_eq!(match_port("ttyUSB1", &v).as_deref(), Some(by1));
        // A by-id link we don't list: followed.
        let canon = |p: &str| match p {
            "/dev/serial/by-id/other-link" | "/dev/ttyUSB0" => Some("/dev/ttyUSB0".to_string()),
            _ => None,
        };
        assert_eq!(match_port_with("/dev/serial/by-id/other-link", &v, &canon).as_deref(), Some(by0));
        assert_eq!(match_port_with("/dev/ttyUSB7", &v, &canon), None);
    }

    #[test]
    fn mac_name_matching() {
        let v = mac_list();
        // WSJT-X's CATSerialPort, as saved on this Mac.
        assert_eq!(match_port("/dev/cu.usbserial-01D137C10", &v).as_deref(), Some("/dev/cu.usbserial-01D137C10"));
        assert_eq!(match_port("/dev/tty.usbserial-01D137C10", &v).as_deref(), Some("/dev/cu.usbserial-01D137C10"));
        assert_eq!(match_port("cu.usbserial-01D137C11", &v).as_deref(), Some("/dev/cu.usbserial-01D137C11"));
        assert_eq!(match_port("", &v), None);
        assert_eq!(match_port_with("/dev/cu.usbserial-XYZ", &v, &|_| None), None);
    }

    #[test]
    fn names() {
        assert_eq!(display_name("/dev/cu.usbserial-01D137C10"), "cu.usbserial-01D137C10");
        assert_eq!(display_name("COM5"), "COM5");
        assert_eq!(display_name(r"\\.\COM12"), "COM12");
        assert_eq!(display_name("/dev/serial/by-id/usb-x-if00-port0"), "usb-x-if00-port0");
        assert_eq!(normalize(" com7 "), "COM7");
        assert_eq!(normalize("/dev/tty.SLAB_USBtoUART"), "/dev/cu.SLAB_USBtoUART");
        assert_eq!(normalize("ttyACM0"), "/dev/ttyACM0");
        assert_eq!(normalize("/dev/ttyUSB0"), "/dev/ttyUSB0");
    }

    #[test]
    fn enumeration_does_not_panic() {
        // Lists only (IOKit / sysfs / SetupAPI); never opens a port.
        for p in port_infos() {
            eprintln!("{} | {} | {:?} | {:?}", p.name, p.label, p.role, p.aliases);
        }
    }
}

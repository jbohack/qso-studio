//! Hamlib, the radio library WSJT-X uses, for every radio it knows: QSO Studio runs Hamlib's
//! rigctld (the copy WSJT-X installs, `rigctld-wsjtx`, or a Hamlib install's `rigctld`) for the
//! chosen model and talks to it over a local TCP port, or talks to a rigctld that's already
//! running.
//!
//! Every command is sent with "+" (extended answers): the answer starts with the command's name
//! and ends with "RPRT <code>", so it's known when it's complete and whether it worked, and an
//! answer to a command another thread sent (PTT, a split move) is never taken for this one's.

use super::{Meters, Port, Protocol, TuneStart};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// rigctld answers once the radio has; a slow radio (or Hamlib's retries) can take a while.
const WAIT: Duration = Duration::from_millis(1500);

/// Hamlib's "not implemented" (-4) and "not available on this radio" (-11).
const UNSUPPORTED: [i32; 2] = [-4, -11];
/// Other errors (-6 EIO, -8 EPROTO, -9 ERJCTED…) can pass: given up on only this many in a row.
const GIVE_UP_AFTER: u32 = 3;

/// A reading the radio may not have: turned off for good once it says so, or fails every time.
#[derive(Default)]
struct Probe(AtomicU32);

impl Probe {
    fn off(&self) -> bool {
        self.0.load(Ordering::Relaxed) >= GIVE_UP_AFTER
    }

    fn worked(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    fn failed(&self, code: i32) {
        if UNSUPPORTED.contains(&code) {
            self.0.store(GIVE_UP_AFTER, Ordering::Relaxed);
        } else if code != -5 {
            // A timeout says nothing about the radio.
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct Hamlib {
    name: String,
    last_hz: AtomicU64,
    swr: Probe,
    alc: Probe,
    po: Probe,
    power: Probe,
    ptt_read: Probe,
}

impl Hamlib {
    pub fn new(name: &str) -> Hamlib {
        Hamlib {
            name: name.to_string(),
            last_hz: AtomicU64::new(0),
            swr: Probe::default(),
            alc: Probe::default(),
            po: Probe::default(),
            power: Probe::default(),
            ptt_read: Probe::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What a command gave back.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The lines between the command's name and "RPRT 0".
    Ok(Vec<String>),
    /// "RPRT -n": Hamlib's error code (-11: not available on this radio, -5: timed out).
    Err(i32),
}

/// The extended answer to `name` in `buf`, once it's complete (its "RPRT" line ended).
pub fn parse(buf: &[u8], name: &str) -> Option<Reply> {
    let text = String::from_utf8_lossy(buf);
    let head = format!("{name}:");
    // Every piece but the last ended with '\n'; the last is a line still arriving.
    // A rigctld on Windows may end its lines with "\r\n".
    let whole: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let whole = &whole[..whole.len() - 1];
    let start = whole.iter().position(|l| *l == head || l.starts_with(&format!("{head} ")))?;
    let mut body = Vec::new();
    for l in &whole[start + 1..] {
        if let Some(code) = l.strip_prefix("RPRT ") {
            let code: i32 = code.trim().parse().ok()?;
            return Some(if code == 0 { Reply::Ok(body) } else { Reply::Err(code) });
        }
        body.push(l.to_string());
    }
    None
}

/// Sends "+\<name> <args>" and returns its answer.
fn run(p: &mut dyn Port, name: &str, args: &str) -> Option<Reply> {
    let line = if args.is_empty() { format!("+\\{name}\n") } else { format!("+\\{name} {args}\n") };
    let key = name.to_string();
    let done = move |b: &[u8]| parse(b, &key).is_some();
    let out = p.ask(line.as_bytes(), WAIT, &done)?;
    parse(&out, name)
}

/// The value after "<key>: " in an answer ("Frequency: 14074000"); with an empty key, the first
/// line (get_level answers with just the number).
fn value(reply: &Reply, key: &str) -> Option<String> {
    let Reply::Ok(lines) = reply else { return None };
    if key.is_empty() {
        return lines.iter().map(|l| l.trim()).find(|l| !l.is_empty()).map(str::to_string);
    }
    let pre = format!("{key}: ");
    lines.iter().find_map(|l| l.strip_prefix(&pre).map(|v| v.trim().to_string()))
}

pub fn identify(p: &mut dyn Port, label: &str) -> Option<(Hamlib, String)> {
    let h = Hamlib::new(label);
    h.read_freq(p)?;
    let name = if label.is_empty() {
        // A rigctld that was already running: ask it which radio it has.
        match run(p, "get_rig_info", "") {
            Some(Reply::Ok(lines)) => lines.iter().find_map(|l| l.strip_prefix("Rig=").map(str::to_string)),
            _ => None,
        }
        .unwrap_or_else(|| "Hamlib rigctld".into())
    } else {
        label.to_string()
    };
    Some((Hamlib::new(&name), name))
}

impl Hamlib {
    /// A level (0..1, or the SWR), turning itself off for good once the radio says it has none.
    fn level(&self, p: &mut dyn Port, which: &str, probe: &Probe) -> Option<f64> {
        if probe.off() {
            return None;
        }
        match run(p, "get_level", which)? {
            r @ Reply::Ok(_) => {
                probe.worked();
                value(&r, "").and_then(|v| v.parse().ok())
            }
            Reply::Err(code) => {
                probe.failed(code);
                None
            }
        }
    }
}

impl Protocol for Hamlib {
    fn set_freq(&self, hz: u64) -> Vec<u8> {
        format!("+\\set_freq {hz}\n").into_bytes()
    }

    fn ptt(&self, on: bool) -> Vec<u8> {
        format!("+\\set_ptt {}\n", on as u8).into_bytes()
    }

    fn read_freq(&self, p: &mut dyn Port) -> Option<u64> {
        let r = run(p, "get_freq", "")?;
        let hz = value(&r, "Frequency")?.parse::<f64>().ok()?.round() as u64;
        if hz == 0 {
            return None; // a radio that's off or not answering, not a dial at 0 Hz
        }
        self.last_hz.store(hz, Ordering::Relaxed);
        Some(hz)
    }

    /// PKTUSB (DATA-USB, USB-D…), or USB on radios without one. -1: keep the filter.
    fn set_data_mode(&self, p: &mut dyn Port) {
        if !matches!(run(p, "set_mode", "PKTUSB -1"), Some(Reply::Ok(_))) {
            run(p, "set_mode", "USB -1");
        }
    }

    /// The power setting (0..1) in watts for this band and mode, as the radio's backend knows it.
    fn read_power(&self, p: &mut dyn Port) -> Option<i32> {
        let level = self.level(p, "RFPOWER", &self.power)?;
        let hz = self.last_hz.load(Ordering::Relaxed).max(1);
        let mw = value(&run(p, "power2mW", &format!("{level} {hz} PKTUSB"))?, "Power mW")?;
        Some((mw.parse::<f64>().ok()? / 1000.0).round() as i32)
    }

    fn read_meters(&self, p: &mut dyn Port) -> Meters {
        let swr = self.level(p, "SWR", &self.swr).filter(|s| *s >= 1.0);
        let po = self.level(p, "RFPOWER_METER", &self.po).map(|v| (v * 100.0).round().clamp(0.0, 100.0) as i32);
        let alc = self.level(p, "ALC", &self.alc).map(|v| (v * 100.0).round().clamp(0.0, 100.0) as i32);
        Meters { po, alc, swr }
    }

    fn start_tune(&self, p: &mut dyn Port) -> TuneStart {
        match run(p, "vfo_op", "TUNE") {
            Some(Reply::Ok(_)) => TuneStart::Started,
            Some(Reply::Err(-11)) | Some(Reply::Err(-4)) => TuneStart::NotSupported,
            _ => TuneStart::Refused,
        }
    }

    fn read_own_tx(&self, p: &mut dyn Port) -> Option<bool> {
        if self.ptt_read.off() {
            return None;
        }
        match run(p, "get_ptt", "")? {
            r @ Reply::Ok(_) => {
                self.ptt_read.worked();
                ptt_state(&r)
            }
            Reply::Err(code) => {
                self.ptt_read.failed(code);
                None
            }
        }
    }

    fn reads_own_tx(&self) -> bool {
        true
    }

    /// rigctld answers each connection's commands in order, so any answer to "get_ptt" comes
    /// after the "set_ptt 0" already written was carried out; asked again only if still keyed.
    fn confirm_unkey(&self, p: &mut dyn Port) -> bool {
        match run(p, "get_ptt", "") {
            None => false,
            Some(r) if ptt_state(&r) == Some(false) => true,
            Some(Reply::Err(-5)) => false, // the radio isn't answering: nor would it to set_ptt
            Some(_) => matches!(run(p, "set_ptt", "0"), Some(Reply::Ok(_))),
        }
    }
}

/// "PTT: n": 0 receiving; 1, 2 or 3 transmitting (CAT, mic, data).
fn ptt_state(r: &Reply) -> Option<bool> {
    match value(r, "PTT")?.as_str() {
        "0" => Some(false),
        "1" | "2" | "3" => Some(true),
        _ => None,
    }
}

// MARK: rigctld itself

/// One radio model in Hamlib's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: u32,
    pub mfg: String,
    pub model: String,
}

impl Model {
    /// As WSJT-X names it ("Icom IC-7300"), which is also its `Rig=` setting.
    pub fn label(&self) -> String {
        format!("{} {}", self.mfg, self.model)
    }

    /// For people: "Icom IC-7300", but "FLRig" rather than "FLRig FLRig".
    pub fn display(&self) -> String {
        if self.model.starts_with(&self.mfg) {
            self.model.clone()
        } else {
            self.label()
        }
    }
}

/// How a model is reached (Hamlib's "Port type").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortType {
    Serial,
    /// "host:port" (FLRig, NET rigctl, SmartSDR…).
    Network,
    /// USB, or nothing at all (the Dummy).
    Other,
}

/// Where Hamlib's rigctld is: QSO_STUDIO_RIGCTLD, WSJT-X's own copy, or a Hamlib install.
pub fn find_rigctld() -> Option<PathBuf> {
    candidates().into_iter().find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        m.is_file()
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

fn candidates() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("QSO_STUDIO_RIGCTLD") {
        v.push(p.into());
    }
    let home = home_dir();
    if cfg!(target_os = "macos") {
        for app in ["/Applications/wsjtx.app".into(), home.join("Applications/wsjtx.app")] {
            v.push(app.join("Contents/MacOS/rigctld-wsjtx"));
        }
        v.push("/opt/homebrew/bin/rigctld".into());
        v.push("/usr/local/bin/rigctld".into());
    } else if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                let pf = PathBuf::from(pf);
                v.push(pf.join(r"wsjtx\bin\rigctld-wsjtx.exe"));
                v.push(pf.join(r"hamlib\bin\rigctld.exe"));
            }
        }
        v.push(r"C:\WSJT\wsjtx\bin\rigctld-wsjtx.exe".into());
    } else {
        v.push("/usr/bin/rigctld-wsjtx".into());
        v.push("/usr/local/bin/rigctld-wsjtx".into());
        v.push("/usr/bin/rigctld".into());
        v.push("/usr/local/bin/rigctld".into());
    }
    // And anywhere on PATH.
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["rigctld-wsjtx", "rigctld"] {
                v.push(dir.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }));
            }
        }
    }
    v
}

fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

static VERSION: Mutex<Option<String>> = Mutex::new(None);

/// The installed Hamlib's version ("4.5.5"), from `rigctld --version`; None without one. Kept
/// once known (an install found later is still asked).
pub fn version() -> Option<String> {
    let mut cache = VERSION.lock().unwrap_or_else(|e| e.into_inner());
    if cache.is_none() {
        let exe = find_rigctld()?;
        let out = quiet(Command::new(exe).arg("--version")).stderr(Stdio::null()).output().ok()?;
        *cache = parse_version(&String::from_utf8_lossy(&out.stdout));
    }
    cache.clone()
}

/// "rigctld Hamlib 4.7.2 2026-06-21T13:07:37Z SHA=40f6348 64-bit" -> "4.7.2".
pub fn parse_version(text: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    words.find(|w| w.eq_ignore_ascii_case("Hamlib"))?;
    let v = words.next()?;
    v.starts_with(|c: char| c.is_ascii_digit()).then(|| v.to_string())
}

static MODELS: Mutex<Vec<Model>> = Mutex::new(Vec::new());

/// Hamlib's radio models (empty if Hamlib isn't installed), read once.
pub fn models() -> Vec<Model> {
    let mut cache = MODELS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.is_empty() {
        if let Some(exe) = find_rigctld() {
            if let Ok(out) = quiet(Command::new(exe).arg("-l")).stderr(Stdio::null()).output() {
                *cache = parse_models(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }
    cache.clone()
}

/// "rigctld -l": a header naming the columns, then one model a line.
pub fn parse_models(text: &str) -> Vec<Model> {
    let mut lines = text.lines();
    let Some(head) = lines.find(|l| l.contains("Mfg") && l.contains("Model")) else { return Vec::new() };
    let (mfg_at, model_at) = (head.find("Mfg").unwrap_or(0), head.find("Model").unwrap_or(0));
    let version_at = head.find("Version").unwrap_or(head.len());
    let mut out: Vec<Model> = Vec::new();
    for l in lines {
        let col = |a: usize, b: usize| l.get(a..b.min(l.len())).unwrap_or("").trim().to_string();
        let Ok(id) = col(0, mfg_at).parse::<u32>() else { continue };
        let (mfg, model) = (col(mfg_at, model_at), col(model_at, version_at));
        if model.is_empty() || out.iter().any(|m| m.id == id) {
            continue;
        }
        out.push(Model { id, mfg, model });
    }
    out.sort_by(|a, b| a.mfg.to_lowercase().cmp(&b.mfg.to_lowercase()).then(a.model.cmp(&b.model)));
    out
}

pub fn model(id: u32) -> Option<Model> {
    models().into_iter().find(|m| m.id == id)
}

/// The model WSJT-X calls `label` ("Yaesu FT-991").
pub fn model_named(label: &str) -> Option<Model> {
    models().into_iter().find(|m| m.label().eq_ignore_ascii_case(label.trim()))
}

static PORT_TYPES: Mutex<Vec<(u32, PortType)>> = Mutex::new(Vec::new());

/// How `id` is reached, from Hamlib's description of it.
pub fn port_type(id: u32) -> PortType {
    if let Some(t) = PORT_TYPES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|t| t.0 == id) {
        return t.1;
    }
    let Some(exe) = find_rigctld() else { return PortType::Serial };
    let caps = quiet(Command::new(exe).args(["-m", &id.to_string(), "-u"])).stderr(Stdio::null()).output();
    let t = match caps {
        Ok(out) => port_type_from_caps(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => PortType::Serial,
    };
    PORT_TYPES.lock().unwrap_or_else(|e| e.into_inner()).push((id, t));
    t
}

pub fn port_type_from_caps(caps: &str) -> PortType {
    let t = caps.lines().find_map(|l| l.strip_prefix("Port type:")).unwrap_or("").trim().to_ascii_lowercase();
    if t.contains("network") {
        PortType::Network
    } else if t.contains("rs-232") || t.contains("serial") || t.is_empty() {
        PortType::Serial
    } else {
        PortType::Other
    }
}

/// How rigctld is to key the radio when it isn't by CAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PttLine {
    /// "RTS" or "DTR".
    pub line: &'static str,
    /// The port whose line it is (the CAT port if it's the same).
    pub port: String,
}

/// A rigctld QSO Studio started: stopped (and waited for) when dropped.
pub struct Daemon {
    pub child: Child,
    pub addr: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Asked to stop first, so it finishes what it was sent and closes the radio's port;
        // killed if it hasn't within 0.3 s.
        #[cfg(unix)]
        if matches!(self.child.try_wait(), Ok(None)) {
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
            }
            let end = Instant::now() + Duration::from_millis(300);
            while Instant::now() < end && matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        forget_pid();
    }
}

/// Starts rigctld for `model` on `port` (a serial port, or "host:port" for networked models; empty
/// for none) at `baud`, listening on a free local port, and waits until it answers.
pub fn start(model: u32, port: &str, baud: u32, ptt: Option<&PttLine>) -> Result<Daemon, String> {
    let exe = find_rigctld().ok_or("Hamlib isn't installed: install WSJT-X (which includes it), or Hamlib")?;
    kill_stale();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_err(|e| format!("No free local port for rigctld ({e})"))?
        .port();
    let mut cmd = Command::new(&exe);
    cmd.args(["-m", &model.to_string(), "-T", "127.0.0.1", "-t", &tcp.to_string()]);
    if !port.is_empty() {
        cmd.args(["-r", &crate::ports::open_path(port)]);
        if port_type(model) == PortType::Serial {
            cmd.args(["-s", &baud.to_string()]);
        }
    }
    if let Some(l) = ptt {
        cmd.args(["-P", l.line, "-p", &crate::ports::open_path(&l.port)]);
    }
    let log = std::env::temp_dir().join(format!("qso-studio-rigctld-{}.log", std::process::id()));
    // In a folder every user can write (/tmp): never open through a link someone left there.
    let _ = std::fs::remove_file(&log);
    let err = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&log)
        .map_err(|e| format!("Couldn't start rigctld ({e})"))?;
    quiet(&mut cmd).stdout(Stdio::null()).stderr(err);
    die_with_us(&mut cmd);
    let child = cmd.spawn().map_err(|e| format!("Couldn't start {} ({e})", exe.display()))?;
    let mut d = Daemon { child, addr: format!("127.0.0.1:{tcp}") };
    remember_pid(d.child.id());
    // rigctld opens the radio first, then listens.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(Some(status)) = d.child.try_wait() {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            let why = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            return Err(if why.is_empty() { format!("rigctld stopped ({status})") } else { format!("Hamlib: {why}") });
        }
        if std::net::TcpStream::connect_timeout(&d.addr.parse().expect("an address"), Duration::from_millis(200)).is_ok() {
            let _ = std::fs::remove_file(&log);
            return Ok(d);
        }
        if Instant::now() > deadline {
            let _ = d.child.kill();
            let _ = std::fs::remove_file(&log);
            return Err("rigctld didn't start (no answer from the radio after 10 s)".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Linux: rigctld is ended by the kernel if QSO Studio dies (it would hold the radio's port).
fn die_with_us(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let _ = cmd;
}

fn pid_file() -> PathBuf {
    qso_common::paths::data_dir().join("rigctld.pid")
}

fn remember_pid(pid: u32) {
    crate::safety::set_child(Some(pid));
    let _ = std::fs::create_dir_all(qso_common::paths::data_dir());
    let _ = std::fs::write(pid_file(), pid.to_string());
}

fn forget_pid() {
    crate::safety::set_child(None);
    let _ = std::fs::remove_file(pid_file());
}

/// A rigctld left running by a QSO Studio that was killed holds the radio's port: stop it.
fn kill_stale() {
    let Some(pid) = std::fs::read_to_string(pid_file()).ok().and_then(|t| t.trim().parse::<u32>().ok()) else { return };
    let _ = std::fs::remove_file(pid_file());
    if is_rigctld(pid) {
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        #[cfg(windows)]
        {
            let _ = quiet(Command::new("taskkill").args(["/PID", &pid.to_string(), "/F"])).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// `pid` is a running rigctld (and not some other program that has its number now).
fn is_rigctld(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.contains("rigctld"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = if cfg!(windows) {
            quiet(Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"])).stderr(Stdio::null()).output()
        } else {
            quiet(Command::new("/bin/ps").args(["-p", &pid.to_string(), "-o", "comm="])).stderr(Stdio::null()).output()
        };
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("rigctld"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hamlib_version() {
        use super::parse_version;
        assert_eq!(parse_version("rigctld Hamlib 4.7.2 2026-06-21T13:07:37Z SHA=40f6348 64-bit\n").as_deref(), Some("4.7.2"));
        assert_eq!(parse_version("rigctld Hamlib 4.5.5\n").as_deref(), Some("4.5.5"));
        assert_eq!(parse_version("rigctld, Hamlib 4.7.3~rc").as_deref(), Some("4.7.3~rc"));
        assert_eq!(parse_version("command not found"), None);
    }

    use super::super::testport::Scripted;
    use super::*;

    fn dummy(cmd: &[u8]) -> Vec<u8> {
        let c = String::from_utf8_lossy(cmd);
        let c = c.trim_end();
        let reply = match c {
            "+\\get_freq" => "get_freq:\nFrequency: 14074000\nRPRT 0\n".to_string(),
            "+\\get_rig_info" => "get_rig_info:\nVFO=VFOA Freq=14074000\nRig=IC-7300\nRPRT 0\n".into(),
            "+\\get_level RFPOWER" => "get_level: RFPOWER\n0.5\nRPRT 0\n".into(),
            "+\\power2mW 0.5 14074000 PKTUSB" => "power2mW: 0.5 14074000 PKTUSB\nPower mW: 50000\nRPRT 0\n".into(),
            "+\\get_level SWR" => "get_level: SWR\n1.5\nRPRT 0\n".into(),
            "+\\get_level RFPOWER_METER" => "get_level: RFPOWER_METER\n0.8\nRPRT 0\n".into(),
            "+\\get_level ALC" => "get_level: ALC\nRPRT -11\n".into(),
            "+\\get_ptt" => "get_ptt:\nPTT: 0\nRPRT 0\n".into(),
            "+\\set_mode PKTUSB -1" => "set_mode: PKTUSB -1\nRPRT -1\n".into(),
            "+\\vfo_op TUNE" => "vfo_op: TUNE\nRPRT -11\n".into(),
            other => format!("{}:\nRPRT 0\n", other.trim_start_matches("+\\").split(' ').next().unwrap_or("")),
        };
        // Another thread's PTT answer arriving first must not be taken for this one.
        format!("set_ptt: 0\nRPRT 0\n{reply}").into_bytes()
    }

    #[test]
    fn answers() {
        assert_eq!(parse(b"get_freq:\nFrequency: 7074000\nRPRT 0\n", "get_freq"), Some(Reply::Ok(vec!["Frequency: 7074000".into()])));
        assert_eq!(parse(b"get_freq:\nFrequency: 7074000\nRPRT 0", "get_freq"), None); // not whole yet
        assert_eq!(parse(b"get_freq:\nFrequency: 7074000\n", "get_freq"), None);
        assert_eq!(parse(b"get_level: SWR\nRPRT -11\n", "get_level"), Some(Reply::Err(-11)));
        assert_eq!(parse(b"set_ptt: 1\nRPRT 0\n", "get_freq"), None);
        assert_eq!(parse(b"get_freq:\r\nFrequency: 7074000\r\nRPRT 0\r\n", "get_freq"), Some(Reply::Ok(vec!["Frequency: 7074000".into()])));
    }

    #[test]
    fn talks_to_rigctld() {
        let mut p = Scripted::new(dummy);
        let (h, name) = identify(&mut p, "Icom IC-7300").unwrap();
        assert_eq!(name, "Icom IC-7300");
        assert_eq!(h.read_freq(&mut p), Some(14_074_000));
        assert_eq!(h.read_power(&mut p), Some(50));
        let m = h.read_meters(&mut p);
        assert_eq!((m.swr, m.po, m.alc), (Some(1.5), Some(80), None));
        // ALC isn't asked again once the radio said it has none.
        let n = p.sent.len();
        h.read_meters(&mut p);
        assert_eq!(p.sent.len(), n + 2);
        assert_eq!(h.read_own_tx(&mut p), Some(false));
        assert_eq!(h.start_tune(&mut p), TuneStart::NotSupported);
        h.set_data_mode(&mut p);
        assert!(p.text().ends_with(&["+\\set_mode PKTUSB -1\n".into(), "+\\set_mode USB -1\n".into()]));
        assert_eq!(h.set_freq(7_074_000), b"+\\set_freq 7074000\n");
        assert_eq!(h.ptt(true), b"+\\set_ptt 1\n");
        assert_eq!(h.ptt(false), b"+\\set_ptt 0\n");
    }

    /// rigctld answering get_level SWR with the error `codes` in turn (0, and after them: 1.5),
    /// get_ptt with `ptt`.
    fn flaky(codes: Vec<i32>, ptt: &'static str) -> Scripted {
        let mut codes = codes.into_iter();
        Scripted::new(move |cmd| {
            let c = String::from_utf8_lossy(cmd);
            match c.trim_end() {
                "+\\get_level SWR" => match codes.next() {
                    Some(0) | None => "get_level: SWR\n1.5\nRPRT 0\n".into(),
                    Some(code) => format!("get_level: SWR\nRPRT {code}\n"),
                },
                "+\\get_ptt" => ptt.to_string(),
                "+\\set_ptt 0" => "set_ptt: 0\nRPRT 0\n".into(),
                other => format!("{}:\nRPRT -11\n", other.trim_start_matches("+\\").split(' ').next().unwrap_or("")),
            }
            .into_bytes()
        })
    }

    fn swr_reads(p: &mut Scripted, h: &Hamlib, n: usize) -> Vec<Option<f64>> {
        (0..n).map(|_| h.read_meters(p).swr).collect()
    }

    #[test]
    fn a_passing_error_doesnt_turn_a_meter_off() {
        let h = Hamlib::new("Icom IC-7300");
        // EIO, EPROTO, ERJCTED and timeouts pass; a reading in between starts the count again.
        let mut p = flaky(vec![-6, -8, -5, 0, -9, -6, -5], "");
        let reads = swr_reads(&mut p, &h, 10);
        assert_eq!(reads.iter().filter(|r| r.is_some()).count(), 4, "{reads:?}");
        assert_eq!(reads.last(), Some(&Some(1.5)));
        // Three in a row: given up.
        let h = Hamlib::new("Icom IC-7300");
        let mut p = flaky(vec![-1, -1, -1], "");
        assert_eq!(swr_reads(&mut p, &h, 5), vec![None; 5]);
        let asked = p.text().iter().filter(|c| c.as_str() == "+\\get_level SWR\n").count();
        assert_eq!(asked, 3);
        // "Not available" or "not implemented": at once.
        for code in [-11, -4] {
            let h = Hamlib::new("Icom IC-7300");
            let mut p = flaky(vec![code], "");
            assert_eq!(swr_reads(&mut p, &h, 3), vec![None; 3]);
            assert_eq!(p.text().iter().filter(|c| c.as_str() == "+\\get_level SWR\n").count(), 1);
        }
    }

    #[test]
    fn ptt_reads_survive_a_passing_error() {
        let h = Hamlib::new("Icom IC-7300");
        let mut p = flaky(vec![], "get_ptt:\nRPRT -6\n");
        assert_eq!(h.read_own_tx(&mut p), None);
        assert_eq!(h.read_own_tx(&mut p), None);
        let mut p = flaky(vec![], "get_ptt:\nPTT: 0\nRPRT 0\n");
        assert_eq!(h.read_own_tx(&mut p), Some(false), "still asked after two");
        let mut p = flaky(vec![], "get_ptt:\nRPRT -11\n");
        assert_eq!(h.read_own_tx(&mut p), None);
        let mut p = flaky(vec![], "get_ptt:\nPTT: 1\nRPRT 0\n");
        assert_eq!(h.read_own_tx(&mut p), None, "not available: not asked again");
    }

    #[test]
    fn unkey_confirmed_by_rigctld() {
        let h = Hamlib::new("Icom IC-7300");
        let mut p = flaky(vec![], "get_ptt:\nPTT: 0\nRPRT 0\n");
        assert!(h.confirm_unkey(&mut p));
        assert_eq!(p.text(), ["+\\get_ptt\n"]);
        // Still keyed, or no way to ask: unkeyed again and that answer waited for.
        for ptt in ["get_ptt:\nPTT: 1\nRPRT 0\n", "get_ptt:\nRPRT -11\n"] {
            let mut p = flaky(vec![], ptt);
            assert!(h.confirm_unkey(&mut p));
            assert_eq!(p.text(), ["+\\get_ptt\n", "+\\set_ptt 0\n"]);
        }
        let mut p = flaky(vec![], "get_ptt:\nRPRT -5\n");
        assert!(!h.confirm_unkey(&mut p));
        let mut p = flaky(vec![], "");
        assert!(!h.confirm_unkey(&mut p));
    }

    #[test]
    fn a_dial_of_zero_is_no_answer() {
        let mut p = Scripted::new(|_| b"get_freq:\nFrequency: 0\nRPRT 0\n".to_vec());
        assert_eq!(Hamlib::new("Dummy").read_freq(&mut p), None);
    }

    #[test]
    fn a_running_rigctld_names_its_radio() {
        let mut p = Scripted::new(dummy);
        assert_eq!(identify(&mut p, "").unwrap().1, "IC-7300");
        let mut p = Scripted::new(|_| b"get_freq:\nRPRT -5\n".to_vec());
        assert!(identify(&mut p, "").is_none());
    }

    #[test]
    fn model_list() {
        let text = " Rig #  Mfg                    Model                   Version         Status      Macro\n\
                    \x20    1  Hamlib                 Dummy                   20240709.0      Stable      RIG_MODEL_DUMMY\n\
                    \x20 1035  Yaesu                  FT-991                  20241118.18     Stable      RIG_MODEL_FT991\n\
                    \x20    1  Hamlib                 Dummy                   20240709.0      Stable      RIG_MODEL_DUMMY\n\
                    \x20 3073  Icom                   IC-7300                 20250517.14     Stable      RIG_MODEL_IC7300\n\
                    \x2016011  Ten-Tec                TT-588 Omni VII         20231002.0      Stable      RIG_MODEL_TT588\n";
        let m = parse_models(text);
        assert_eq!(m.len(), 4);
        assert_eq!(m[0], Model { id: 1, mfg: "Hamlib".into(), model: "Dummy".into() });
        assert_eq!(m[1].label(), "Icom IC-7300");
        assert_eq!(m[2].label(), "Ten-Tec TT-588 Omni VII");
        let flrig = Model { id: 4, mfg: "FLRig".into(), model: "FLRig".into() };
        assert_eq!((flrig.label().as_str(), flrig.display().as_str()), ("FLRig FLRig", "FLRig"));
        assert_eq!(m[3].id, 1035);
    }

    #[test]
    fn port_types() {
        assert_eq!(port_type_from_caps("Model name:\tFLRig\nPort type:\tNetwork link\n"), PortType::Network);
        assert_eq!(port_type_from_caps("Port type:\tRS-232\n"), PortType::Serial);
        assert_eq!(port_type_from_caps("Port type:\tNone\n"), PortType::Other);
    }
}

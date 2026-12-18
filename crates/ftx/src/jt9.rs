//! WSJT-X's own decoder, the `jt9` program.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use qso_common::{paths, Calls, FtxMode};

use crate::ftx::{trim_ws, FtxDecoder, FtxEncoder, Raw};

/// What WSJT-X tells jt9 about the QSO in progress, for its AP decoding (JT9Decoder.Context).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JT9Context {
    pub my_call: String,
    pub my_grid: String,
    pub dx_call: String,
    pub dx_grid: String,
    pub rx_freq: i32,
    /// WSJT-X's QSO progress: 0 calling CQ, 1 replying, 2 report, 3 R-report, 4 RR73, 5 73.
    pub progress: i32,
}

impl Default for JT9Context {
    fn default() -> Self {
        JT9Context {
            my_call: String::new(),
            my_grid: String::new(),
            dx_call: String::new(),
            dx_grid: String::new(),
            rx_freq: 1500,
            progress: 0,
        }
    }
}

/// WSJT-X's own decoder: the `jt9` program (bundled next to QSO Studio, or WSJT-X's), run on each
/// period as WSJT-X's "Decode" does with a saved file. Its decodes are WSJT-X's decodes, AP
/// included.
///
/// One decode runs at a time per instance (they share the work folder); concurrent calls wait.
pub struct JT9Decoder {
    dir: PathBuf,
    busy: Mutex<()>,
    multithread_ft8: bool,
}

enum Run<'a> {
    File { timeout: f64, earlier: Option<&'a [f32]> },
    Station { allow_late: bool },
}

impl JT9Decoder {
    /// The jt9 to use (the first of `paths::jt9_candidates()` that can be run). None: not available.
    pub fn executable() -> Option<PathBuf> {
        static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
        EXE.get_or_init(|| {
            paths::jt9_candidates()
                .into_iter()
                .find(|p| is_executable(p))
        })
        .clone()
    }

    /// None when jt9 isn't available.
    pub fn new() -> Option<JT9Decoder> {
        let exe = Self::executable()?;
        let dir = Self::work_dir("jt9");
        // Check support on the decode worker before the first live slot.
        let multithread_ft8 = std::env::var("QSO_STUDIO_JT9_MT").as_deref() == Ok("1")
            && run_decoder(Command::new(exe).arg("--help"), &dir, 1.0)
                .is_some_and(|help| supports_multithread_ft8(&help));
        Some(JT9Decoder {
            dir,
            multithread_ft8,
            busy: Mutex::new(()),
        })
    }

    // A separate scratch directory for each program and process. A late
    // external decode must never overwrite the next backend's input.
    pub(crate) fn work_dir(program: &str) -> PathBuf {
        let root = paths::cache_dir().join(program);
        let me = std::process::id();
        if let Ok(rd) = fs::read_dir(&root) {
            for e in rd.flatten() {
                let name = e.file_name();
                if let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) {
                    if pid != me && process_gone(pid) {
                        let _ = fs::remove_dir_all(e.path());
                    }
                }
            }
        }
        let dir = root.join(me.to_string());
        let _ = fs::create_dir_all(&dir);
        dir
    }

    /// The work folder (one per process).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Leave time to reply when deep decoding took most of the last period's budget.
    pub fn period_depth(requested: i32, running: bool, last_ms: i64) -> i32 {
        if running && requested >= 3 && last_ms > 600 {
            2
        } else {
            requested
        }
    }

    pub fn period_timeout(mode: FtxMode) -> f64 {
        match mode {
            FtxMode::Ft8 => 1.1,
            FtxMode::Ft4 => 0.75,
            FtxMode::Ft2 => 0.0,
        }
    }

    /// Run both decoders on the same period after the caller sets up AP. The flag
    /// indicates whether jt9 completed. Keep the built-in results on failure or timeout.
    pub fn decode_period(
        &self,
        own: &mut FtxDecoder,
        samples: &[f32],
        depth: i32,
        ctx: &JT9Context,
    ) -> (Vec<Raw>, bool) {
        self.decode_live(own, samples, depth, ctx, |_| {})
    }

    /// Live slot with a display-only callback. Keep the native depth cap here
    /// so the station and the synthetic peer exercise the same fallback.
    pub fn decode_live(
        &self,
        own: &mut FtxDecoder,
        samples: &[f32],
        depth: i32,
        ctx: &JT9Context,
        preview: impl FnOnce(&[Raw]),
    ) -> (Vec<Raw>, bool) {
        self.decode_period_with_preview(own, samples, depth, depth.min(2), ctx, preview)
    }

    /// Use the same timing and merge path for offline comparisons of independent depths.
    pub fn decode_period_with_depths(
        &self,
        own: &mut FtxDecoder,
        samples: &[f32],
        depth: i32,
        local_depth: i32,
        ctx: &JT9Context,
    ) -> (Vec<Raw>, bool) {
        self.decode_period_with_preview(own, samples, depth, local_depth, ctx, |_| {})
    }

    /// Observe the built-in pass immediately, before waiting for jt9. The
    /// callback runs on the decode thread and should return promptly. Only
    /// the final return value is suitable for logging or sequencing a slot.
    pub fn decode_period_with_preview(
        &self,
        own: &mut FtxDecoder,
        samples: &[f32],
        depth: i32,
        local_depth: i32,
        ctx: &JT9Context,
        preview: impl FnOnce(&[Raw]),
    ) -> (Vec<Raw>, bool) {
        let mode = own.mode();
        if mode == FtxMode::Ft2 {
            let local = own.decode(samples, local_depth.clamp(1, 3));
            preview(&local);
            return (local, false);
        }
        thread::scope(|scope| {
            let jt9 = scope.spawn(|| self.decode(samples, mode, depth, ctx, Self::period_timeout(mode)));
            let local = own.decode(samples, local_depth.clamp(1, 3));
            preview(&local);
            match jt9.join().ok().flatten() {
                Some(rows) => (Self::merge(&rows, &local), true),
                None => (local, false),
            }
        })
    }

    /// Decodes one period (12 kHz from its start). None if jt9 failed or ran out of time
    /// (`timeout`, seconds).
    pub fn decode(
        &self,
        samples: &[f32],
        mode: FtxMode,
        depth: i32,
        c: &JT9Context,
        timeout: f64,
    ) -> Option<Vec<Raw>> {
        self.decode_with_history(samples, mode, depth, c, timeout, None)
    }

    /// For offline replay, optionally let the same jt9 process hear an earlier
    /// period first. Its callsign hash table lives only for that process. Return
    /// only the current period, even when the earlier audio was the only decode.
    pub fn decode_with_history(
        &self,
        samples: &[f32],
        mode: FtxMode,
        depth: i32,
        c: &JT9Context,
        timeout: f64,
        earlier: Option<&[f32]>,
    ) -> Option<Vec<Raw>> {
        let _one = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        self.decode_file(samples, mode, depth, c, Run::File { timeout, earlier })
    }

    /// Run on a worker. The station independently bounds its foreground wait.
    /// A previous Deep process may still own this directory after a mode switch.
    /// Never queue another live period behind it or overwrite its input.
    pub fn try_decode_station(
        &self,
        samples: &[f32],
        mode: FtxMode,
        depth: i32,
        c: &JT9Context,
        allow_late: bool,
    ) -> Option<Vec<Raw>> {
        let _one = self.busy.try_lock().ok()?;
        self.decode_file(samples, mode, depth, c, Run::Station { allow_late })
    }

    fn decode_file(
        &self,
        samples: &[f32],
        mode: FtxMode,
        depth: i32,
        c: &JT9Context,
        run: Run<'_>,
    ) -> Option<Vec<Raw>> {
        if mode == FtxMode::Ft2 {
            return None;
        }
        let exe = Self::executable()?;
        let deadline = Self::period_timeout(mode);
        let (timeout, earlier, live) = match run {
            Run::File { timeout, earlier } => (timeout, earlier, earlier.is_none() && timeout == deadline),
            // Leave one second before the next audio cutoff for cleanup.
            Run::Station { allow_late } => (if allow_late { mode.period() - 1.0 } else { deadline }, None, true),
        };
        let full = (mode.period() * 12_000.0) as usize;
        let current = if let Some(prior) = earlier {
            if !Self::write_wav(prior, full, &self.dir.join("000000.wav")) {
                return None;
            }
            "000015"
        } else {
            "000000"
        };
        if !Self::write_wav(samples, full, &self.dir.join(format!("{current}.wav"))) {
            return None;
        }
        let dir = self.dir.to_string_lossy().into_owned();
        let mut args: Vec<String> = vec![
            if mode == FtxMode::Ft8 { "-8" } else { "-5" }.into(),
            "-d".into(),
            depth.clamp(1, 3).to_string(),
            "-q".into(),
            "-L".into(),
            "100".into(),
            "-H".into(),
            "3100".into(),
            "-f".into(),
            c.rx_freq.to_string(),
            "-a".into(),
            dir.clone(),
            "-t".into(),
            dir,
        ];
        // A new Windows process cache starts without FFTW wisdom. Measured
        // planning can exhaust the entire live deadline before jt9 saves it,
        // leaving every subsequent slot cold too. Estimate plans for live runs.
        #[cfg(windows)]
        if live || timeout <= deadline {
            args.extend(["-w".into(), "0".into()]);
        }
        // Keep the normal argument list for history, offline and peer decoding.
        if live {
            let extra = live_multithread_ft8_args(self.multithread_ft8, mode, depth);
            args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        }
        if Calls::is_callsign(&c.my_call) {
            args.extend(["-c".into(), c.my_call.to_uppercase()]);
        }
        if c.my_grid.chars().count() >= 4 {
            args.extend(["-G".into(), prefix4(&c.my_grid).to_uppercase()]);
        }
        if !c.dx_call.is_empty() {
            args.extend(["-x".into(), c.dx_call.to_uppercase()]);
        }
        if c.dx_grid.chars().count() >= 4 {
            args.extend(["-g".into(), prefix4(&c.dx_grid).to_uppercase()]);
        }
        args.extend(["-Q".into(), c.progress.to_string()]);
        if earlier.is_some() {
            args.push("000000.wav".into());
        }
        args.push(format!("{current}.wav"));

        let text = run_decoder(Command::new(&exe).args(&args), &self.dir, timeout)?;
        Some(
            text.lines()
                .filter(|line| earlier.is_none() || line.split_whitespace().next() == Some(current))
                .filter_map(Self::parse)
                .collect(),
        )
    }

    /// "000000 -12  0.1 1234 ~  CQ K1ABC FN42                          a1"
    pub fn parse(line: &str) -> Option<Raw> {
        let f: Vec<&str> = line.split(' ').filter(|s| !s.is_empty()).collect();
        if f.len() < 6 || f[0].chars().count() != 6 || f[0].parse::<i64>().is_err() {
            return None;
        }
        let snr: i32 = f[1].parse().ok()?;
        // "NaN" and "inf" parse as numbers; neither is a time offset.
        let dt: f64 = f[2].parse().ok().filter(|dt: &f64| dt.is_finite())?;
        let freq: i32 = f[3].parse().ok()?;
        if !["~", "+", ":", "#", "@", "&", "`"].contains(&f[4]) {
            return None;
        }
        // The message, then WSJT-X's flags after a wide gap: "?" (doubtful) and aN (AP type).
        let mark = format!(" {} ", f[4]);
        let at = line.find(&mark)?;
        let rest = &line[at + mark.len()..];
        let parts: Vec<&str> = rest
            .split("   ")
            .map(trim_ws)
            .filter(|s| !s.is_empty())
            .collect();
        let msg = *parts.first()?;
        if msg.is_empty() {
            return None;
        }
        let mut ap = 0;
        let flags = parts[1..].join(" ");
        for flag in flags.split(' ').filter(|s| !s.is_empty()) {
            if let Some(n) = flag.strip_prefix('a') {
                ap = n.parse().unwrap_or(ap);
            }
        }
        Some(Raw {
            text: msg.to_string(),
            freq,
            dt,
            snr,
            ap,
        })
    }

    /// 16-bit mono 12 kHz WAV of `s`, zero-padded to `pad_to` samples, written atomically.
    pub fn write_wav(s: &[f32], pad_to: usize, path: &Path) -> bool {
        let count = pad_to.max(s.len());
        let mut d: Vec<u8> = Vec::with_capacity(44 + count * 2);
        let u32le = |d: &mut Vec<u8>, v: u32| d.extend_from_slice(&v.to_le_bytes());
        let u16le = |d: &mut Vec<u8>, v: u16| d.extend_from_slice(&v.to_le_bytes());
        d.extend_from_slice(b"RIFF");
        u32le(&mut d, (36 + count * 2) as u32);
        d.extend_from_slice(b"WAVEfmt ");
        u32le(&mut d, 16);
        u16le(&mut d, 1);
        u16le(&mut d, 1);
        u32le(&mut d, 12_000);
        u32le(&mut d, 24_000);
        u16le(&mut d, 2);
        u16le(&mut d, 16);
        d.extend_from_slice(b"data");
        u32le(&mut d, (count * 2) as u32);
        for i in 0..count {
            let v = if i < s.len() {
                (s[i] * 32767.0).clamp(-32767.0, 32767.0) as i16
            } else {
                0
            };
            d.extend_from_slice(&v.to_le_bytes());
        }
        // Atomic: written beside, then renamed over.
        let tmp = path.with_extension("wav.tmp");
        if fs::write(&tmp, &d).is_err() {
            return false;
        }
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        true
    }

    /// One period's decodes: everything WSJT-X (jt9) decoded, hashed calls named from QSO Studio's
    /// own decoder, plus what only QSO Studio's found (some weak FT4 signals). Calls jt9 heard in
    /// full are remembered, so later hashed references to them resolve.
    pub fn merge(jt9: &[Raw], own: &[Raw]) -> Vec<Raw> {
        let named = Self::resolve_hashes(jt9, own);
        let extra: Vec<Raw> = own
            .iter()
            .filter(|o| {
                !named
                    .iter()
                    .any(|n| Self::same_signal(o, n.freq, &n.text))
            })
            .cloned()
            .collect();
        for r in jt9 {
            for t in Calls::tokens(&r.text) {
                if !t.starts_with('<') && Calls::is_callsign(&t) {
                    FtxEncoder::remember(&t);
                }
            }
        }
        let mut all = named;
        all.extend(extra);
        all
    }

    /// Use the live merge tolerance for supplemental read-only results too.
    pub fn same_signal(row: &Raw, frequency: i32, message: &str) -> bool {
        row.freq.abs_diff(frequency) <= 20 && compatible(&row.text, message)
    }

    pub fn resolve_hashes(jt9: &[Raw], own: &[Raw]) -> Vec<Raw> {
        jt9.iter()
            .map(|r| {
                if !r.text.contains("<...>") {
                    return r.clone();
                }
                let mut candidates = own.iter().filter(|o| {
                    o.freq.abs_diff(r.freq) <= 10
                        && !o.text.contains("<...>")
                        && compatible(&o.text, &r.text)
                });
                // The order of two nearby decodes cannot tell us which call was hashed.
                match candidates.next() {
                    Some(m) if candidates.all(|o| compatible(&m.text, &o.text)) => Raw {
                        text: m.text.clone(),
                        freq: r.freq,
                        dt: r.dt,
                        snr: r.snr,
                        ap: r.ap,
                    },
                    _ => r.clone(),
                }
            })
            .collect()
    }
}

// A hash can stand for a named call in the same position only. Removing all
// bracketed tokens would also erase known callers and even reverse a reply.
fn compatible(a: &str, b: &str) -> bool {
    let named = |t: &str| t.starts_with('<') && t.ends_with('>') && t.len() > 2;
    let mut words = b.split_ascii_whitespace();
    for left in a.split_ascii_whitespace() {
        let Some(right) = words.next() else { return false };
        if !(left.eq_ignore_ascii_case(right)
            || (left == "<...>" && named(right))
            || (right == "<...>" && named(left)))
        {
            return false;
        }
    }
    words.next().is_none()
}

// Bound decoder work per slot to one cycle and four worker threads.
const MULTITHREAD_FT8_ARGS: &[&str] = &["-M", "-C", "1", "-N", "4", "-U", "-E", "2"];

fn live_multithread_ft8_args(enabled: bool, mode: FtxMode, depth: i32) -> &'static [&'static str] {
    if enabled && mode == FtxMode::Ft8 && depth >= 2 {
        MULTITHREAD_FT8_ARGS
    } else {
        &[]
    }
}

fn supports_multithread_ft8(help: &str) -> bool {
    MULTITHREAD_FT8_ARGS
        .iter()
        .filter(|arg| arg.starts_with('-'))
        .all(|flag| {
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(*flag))
        })
}

fn prefix4(s: &str) -> String {
    s.chars().take(4).collect()
}

/// Both WSJT-X command line decoders run with bounded output and a deadline.
pub(crate) fn run_decoder(cmd: &mut Command, dir: &Path, timeout: f64) -> Option<String> {
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    // The reader runs beside the wait, so a full pipe never stalls the decoder.
    let out = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        const LIMIT: usize = 1024 * 1024;
        let ok = out.take((LIMIT + 1) as u64).read_to_end(&mut data).is_ok() && data.len() <= LIMIT;
        let _ = tx.send(ok.then_some(data));
    });
    let status = match wait_timeout(&mut child, Duration::from_secs_f64(timeout.max(0.0))) {
        Some(s) => s,
        None => {
            terminate(&mut child);
            // One that ignores SIGTERM mustn't run on beside the next (same folder, same files).
            if wait_timeout(&mut child, Duration::from_millis(200)).is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return None;
        }
    };
    let data = rx.recv_timeout(Duration::from_millis(500)).ok()??;
    if !status.success() {
        return None;
    }
    String::from_utf8(data).ok()
}

pub(crate) fn is_executable(p: &Path) -> bool {
    let Ok(m) = fs::metadata(p) else { return false };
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

/// Waits up to `limit` for the child to exit.
fn wait_timeout(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) => {}
            Err(_) => return None,
        }
        let now = Instant::now();
        if now >= end {
            return None;
        }
        thread::sleep((end - now).min(Duration::from_millis(5)));
    }
}

/// Asks the child to stop (SIGTERM on Unix; Windows has no such request: TerminateProcess).
fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGTERM: i32 = 15;
        // SAFETY: plain syscall on our own (not yet reaped) child.
        unsafe {
            kill(child.id() as i32, SIGTERM);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

/// Whether process `pid` certainly no longer exists.
#[cfg(unix)]
fn process_gone(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const ESRCH: i32 = 3; // the same on Linux, macOS and the BSDs
    let Ok(p) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let r = unsafe { kill(p, 0) };
    r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
}

/// Whether process `pid` certainly no longer exists.
#[cfg(windows)]
fn process_gone(pid: u32) -> bool {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(h: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: plain Win32 calls; the handle is closed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER; // no such process (else: exists, not ours)
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code != STILL_ACTIVE
    }
}

#[cfg(not(any(unix, windows)))]
fn process_gone(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_offset_that_is_not_a_number_is_refused() {
        let line = |dt: &str| format!("000000 -12 {dt} 1234 ~  CQ K1ABC FN42");
        assert!(JT9Decoder::parse(&line("0.1")).is_some());
        assert!(JT9Decoder::parse(&line("NaN")).is_none());
        assert!(JT9Decoder::parse(&line("inf")).is_none());
    }

    #[test]
    fn live_period_cannot_enter_a_busy_work_folder() {
        let decoder = JT9Decoder {
            dir: PathBuf::new(),
            busy: Mutex::new(()),
            multithread_ft8: false,
        };
        let _busy = decoder.busy.lock().unwrap();
        assert!(decoder.try_decode_station(&[], FtxMode::Ft8, 3, &JT9Context::default(), true).is_none());
    }

    #[test]
    fn multithread_requires_all_advertised_flags() {
        let help = " OPTIONS:\n -M\n -C CYCLES\n -N NUMTHREADS\n -U\n -E SENSITIVITY";
        assert!(supports_multithread_ft8(help));
        assert!(!supports_multithread_ft8(&help.replace("-N", "-n")));
        assert!(!supports_multithread_ft8("use -M -C -N -U -E"));
    }

    #[test]
    fn multithread_args_are_only_for_eligible_live_periods() {
        assert!(live_multithread_ft8_args(false, FtxMode::Ft8, 3).is_empty());
        assert!(live_multithread_ft8_args(true, FtxMode::Ft8, 1).is_empty());
        assert!(live_multithread_ft8_args(true, FtxMode::Ft4, 3).is_empty());
        assert!(live_multithread_ft8_args(true, FtxMode::Ft2, 3).is_empty());
        for depth in [2, 3] {
            assert_eq!(
                live_multithread_ft8_args(true, FtxMode::Ft8, depth),
                ["-M", "-C", "1", "-N", "4", "-U", "-E", "2"]
            );
        }
    }
}

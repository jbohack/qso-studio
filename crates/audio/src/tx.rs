//! Transmit audio.
//!
//! Plays transmit audio to the rig's input (the USB codec) at an exact UTC time. Opened only for
//! transmitting with the radio connected; nothing plays otherwise.
//!
//! Callers synthesize at `sample_rate()` (the device's own rate, so nothing is resampled) and call
//! `play(samples, at, gain)`.
//! Timing: the stream runs continuously (silence when idle). Each output callback knows, from
//! cpal's timestamps, when its first frame reaches the device (`playback - callback`, the
//! output latency); the callback that contains the requested UTC time starts the audio at the
//! exact frame, and later buffers continue it sample by sample. If the start is already past
//! (a busy system, a long ALSA buffer), the part already gone is skipped so the rest stays on
//! time (`last_play()` reports it). `latency()` is the device's current output latency.
//!
//! Threads: the cpal stream lives on an owner thread ("qso-tx-audio"); `open`/`close` wait for it.
//! The real-time callback never blocks: it takes a newly scheduled transmission with `try_lock`
//! and learns of `stop` from an atomic counter.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};

use crate::devices::AudioDevices;
use crate::{ChangeCallback, LogCallback};

/// How a transmission actually started (for the log's timing lines).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayReport {
    /// The UTC time asked for, and when the first sample played reached the device.
    pub requested: f64,
    pub started: f64,
    /// Samples dropped from the start because their time had already gone.
    pub skipped_samples: usize,
    /// The output latency the start was computed with, seconds.
    pub latency: f64,
}

/// A snapshot of the transmitter for the UI and the web page.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TxStatus {
    pub open: bool,
    /// The name it was opened with (what the settings say), and the device that matched it.
    pub device_name: String,
    pub device: String,
    pub sample_rate: f64,
    pub channels: u16,
    pub latency_ms: f64,
    pub playing: bool,
    /// The stream died or moved off its device since it was opened: `open` again.
    pub stale: bool,
    pub last_error: Option<String>,
    pub last_play: Option<PlayReport>,
}

/// Coordination between the PTT timer and the first output buffer of an intact frame.
#[derive(Default)]
pub struct ExactPlayback(AtomicU8);

impl ExactPlayback {
    const WAITING: u8 = 0;
    const KEYING: u8 = 1;
    const KEYED: u8 = 2;
    const STARTED: u8 = 3;
    const MISSED: u8 = 4;
    const CANCELED: u8 = 5;

    pub fn claim_key(&self) -> bool {
        self.0.compare_exchange(Self::WAITING, Self::KEYING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// Cancel a frame whose PTT request hasn't begun.
    pub fn cancel_pending(&self) -> bool {
        self.0.compare_exchange(Self::WAITING, Self::CANCELED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// Authorize playback after the radio accepted key-up.
    pub fn authorize(&self) {
        let _ = self.0.compare_exchange(Self::KEYING, Self::KEYED, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn missed(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::MISSED
    }

    pub fn started(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::STARTED
    }

    fn start(&self, lateness: f64) -> bool {
        // A small timestamp error is normal. Play the whole frame within that slack.
        if lateness <= 0.010
            && self.0.compare_exchange(Self::KEYED, Self::STARTED, Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            return true;
        }
        self.0.store(Self::MISSED, Ordering::Release);
        false
    }
}

/// A receipt for the output time of a specific waveform's first sample.
#[derive(Default)]
pub struct PlaybackStart(AtomicU64);

impl PlaybackStart {
    pub fn at(&self) -> Option<f64> {
        let bits = self.0.load(Ordering::Acquire);
        (bits != 0).then(|| f64::from_bits(bits))
    }

    fn started(&self, at: f64) {
        self.0.store(at.to_bits(), Ordering::Release);
    }
}

/// A transmission waiting for, or being played by, the callback.
pub(crate) struct Scheduled {
    pub(crate) seq: u64,
    pub(crate) samples: Arc<Vec<f32>>,
    pub(crate) at: f64,
    exact: Option<Arc<ExactPlayback>>,
    start: Option<Arc<PlaybackStart>>,
    permit: Option<Arc<AtomicBool>>,
}

struct Playing {
    s: Scheduled,
    /// The next sample to play, once started.
    pos: Option<usize>,
}

/// The callback's own state: what's playing.
#[derive(Default)]
pub(crate) struct Player {
    current: Option<Playing>,
    /// Where finished transmissions go to be freed (None: freed here, in tests).
    retire: Option<mpsc::SyncSender<Scheduled>>,
}

/// Finished transmissions waiting to be freed. Each `play` frees them, so one or two at most.
const RETIRE_SLOTS: usize = 8;

impl Player {
    pub(crate) fn new(retire: mpsc::SyncSender<Scheduled>) -> Player {
        Player { current: None, retire: Some(retire) }
    }

    /// Ends what's playing. Its samples (a whole frame, megabytes) are handed to another thread
    /// to free: freeing them in the real-time callback can stall it into a dropout.
    fn finish(&mut self) {
        let (Some(c), Some(retire)) = (self.current.take(), &self.retire) else { return };
        // Full (nobody has played for a while): freed here after all, rather than kept.
        let _ = retire.try_send(c.s);
    }

    /// Takes a newly scheduled transmission (replacing what was playing) and drops anything a
    /// `stop` since its scheduling has cancelled.
    pub(crate) fn update(&mut self, new: Option<Scheduled>, stop_seq: u64) {
        if let Some(s) = new {
            self.finish();
            self.current = Some(Playing { s, pos: None });
        }
        if self.current.as_ref().is_some_and(|c| c.s.seq < stop_seq) {
            self.finish();
        }
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.current.is_some()
    }

    /// Fills `out` (mono, zeroed) for a buffer whose first frame reaches the device at UTC
    /// `utc0`. Returns a report when the transmission starts in this buffer.
    pub(crate) fn render(&mut self, out: &mut [f32], utc0: f64, sr: f64, latency: f64) -> Option<PlayReport> {
        let c = self.current.as_mut()?;
        let n = out.len();
        let mut report = None;
        let mut o = 0usize;
        if let Some(permit) = &c.s.permit {
            if let Some(pos) = c.pos {
                // A WSPR frame must stay on the original UTC clock and behind
                // live authorization to transmit.
                if !permit.load(Ordering::Acquire) || (utc0 - (c.s.at + pos as f64 / sr)).abs() > 0.25 {
                    self.finish();
                    return None;
                }
            }
        }
        if c.pos.is_none() {
            let offset = ((c.s.at - utc0) * sr).round() as i64;
            if offset >= n as i64 {
                return None; // not yet
            }
            if c.s.permit.as_ref().is_some_and(|permit| offset < 0 || !permit.load(Ordering::Acquire)) {
                self.finish();
                return None;
            }
            let (start_frame, skip) = if let Some(exact) = &c.s.exact {
                if !exact.start((-offset).max(0) as f64 / sr) {
                    self.finish();
                    return None;
                }
                (offset.max(0) as usize, 0)
            } else if offset >= 0 {
                (offset as usize, 0)
            } else {
                (0, usize::try_from(offset.unsigned_abs()).unwrap_or(usize::MAX))
            };
            if skip >= c.s.samples.len() {
                self.finish();
                return None;
            }
            c.pos = Some(skip);
            o = start_frame;
            let started = utc0 + start_frame as f64 / sr;
            if let Some(start) = &c.s.start {
                start.started(started);
            }
            report = Some(PlayReport {
                requested: c.s.at,
                started,
                skipped_samples: skip,
                latency,
            });
        }
        let pos = c.pos.unwrap_or(0);
        let avail = c.s.samples.len().saturating_sub(pos);
        let k = avail.min(n - o);
        out[o..o + k].copy_from_slice(&c.s.samples[pos..pos + k]);
        c.pos = Some(pos + k);
        if pos + k >= c.s.samples.len() {
            self.finish();
        }
        report
    }
}

struct TxData {
    device_name: String,
    device: String,
    sample_rate: f64,
    channels: u16,
    open: bool,
    /// The stream reconfigured itself, died or moved since it was opened.
    stale: bool,
    /// It moved to another device (the system's default output): where it went is `stray`.
    moved: bool,
    opened_at: Option<Instant>,
    last_error: Option<String>,
}

struct Shared {
    data: Mutex<TxData>,
    pending: Mutex<Option<Scheduled>>,
    stop_seq: AtomicU64,
    report: Mutex<Option<PlayReport>>,
    /// Nanoseconds since `base` of the last callback, plus one (0: none yet).
    heartbeat: AtomicU64,
    latency_bits: AtomicU64,
    playing: AtomicBool,
    base: Instant,
    version: AtomicU64,
    /// Bumps only when the output itself changes: opened, closed, stopped or moved.
    epoch: AtomicU64,
    gen: AtomicU64,
    on_change: Mutex<Option<ChangeCallback>>,
    on_log: Mutex<Option<LogCallback>>,
    /// The callback's finished transmissions, freed off the real-time thread.
    retire: mpsc::SyncSender<Scheduled>,
    retired: Mutex<mpsc::Receiver<Scheduled>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A stream that hasn't called back for this long has stopped.
const DEAD_AFTER: f64 = 1.0;

/// Frames of the callback's mono buffer allocated up front.
const MONO_FRAMES: usize = 16_384;

impl Shared {
    fn changed(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.notify();
    }

    /// `status()` changed, but the output plays on.
    fn notify(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        let cb = lock(&self.on_change).clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn log(&self, msg: &str) {
        let cb = lock(&self.on_log).clone();
        if let Some(cb) = cb {
            cb(msg);
        }
    }

    fn since_callback(&self) -> Option<f64> {
        let hb = self.heartbeat.load(Ordering::Relaxed);
        if hb == 0 {
            return None;
        }
        let now = self.base.elapsed().as_nanos() as u64;
        Some(now.saturating_sub(hb - 1) as f64 / 1e9)
    }

    /// Open, running, and still playing to the device it was opened on.
    fn is_open(&self) -> bool {
        self.is_open_locked(&lock(&self.data))
    }

    fn is_open_locked(&self, d: &TxData) -> bool {
        if !d.open || d.stale {
            return false;
        }
        // Stopped calling back (died without saying so): not open. Allow the first second.
        match (d.opened_at, self.since_callback()) {
            (Some(at), None) => at.elapsed().as_secs_f64() < DEAD_AFTER * 2.0,
            (_, Some(s)) => s < DEAD_AFTER,
            _ => false,
        }
    }

    /// Frees what the callback has finished playing.
    fn free_retired(&self) {
        let retired = lock(&self.retired);
        while retired.try_recv().is_ok() {}
    }

    fn cancel_playback(&self) {
        let mut pending = lock(&self.pending);
        self.stop_seq.fetch_add(1, Ordering::SeqCst);
        *pending = None;
        self.playing.store(false, Ordering::SeqCst);
    }

    fn schedule(&self, gen: u64, mut frame: Scheduled) -> bool {
        self.free_retired();
        let d = lock(&self.data);
        if gen != self.gen.load(Ordering::SeqCst) || !self.is_open_locked(&d) {
            return false;
        }
        let mut pending = lock(&self.pending);
        if self.stop_seq.load(Ordering::SeqCst) != frame.seq {
            return false;
        }
        frame.seq = self.stop_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *pending = Some(frame);
        true
    }

    /// The stream's error callback. A configuration change is reported whenever an output
    /// isn't the system's default (macOS did it right after every start), with nothing actually
    /// wrong: only a real change counts (the stream stopped, or moved to another device).
    fn stream_error(&self, gen: u64, err: cpal::Error) {
        let kind = err.kind();
        let real = matches!(
            kind,
            cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::DeviceChanged
        );
        let msg = err.to_string();
        let name = {
            let mut d = lock(&self.data);
            if gen != self.gen.load(Ordering::SeqCst) {
                return;
            }
            d.last_error = Some(msg.clone());
            if real {
                d.stale = true;
                d.moved |= kind == cpal::ErrorKind::DeviceChanged;
                self.cancel_playback();
            }
            d.device_name.clone()
        };
        if real {
            self.changed();
            self.log(&format!("Tx audio to {name}: {msg}"));
        } else {
            self.notify();
        }
    }
}

enum Cmd {
    Open { device: String, reply: mpsc::Sender<Result<(), String>> },
    Close { reply: mpsc::Sender<()> },
    Shutdown,
}

/// Plays transmit audio; see the module doc.
pub struct TxAudio {
    shared: Arc<Shared>,
    cmds: Mutex<Option<mpsc::Sender<Cmd>>>,
}

impl Default for TxAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl TxAudio {
    pub fn new() -> TxAudio {
        let (retire, retired) = mpsc::sync_channel(RETIRE_SLOTS);
        TxAudio {
            shared: Arc::new(Shared {
                data: Mutex::new(TxData {
                    device_name: String::new(),
                    device: String::new(),
                    sample_rate: 48_000.0,
                    channels: 0,
                    open: false,
                    stale: false,
                    moved: false,
                    opened_at: None,
                    last_error: None,
                }),
                pending: Mutex::new(None),
                stop_seq: AtomicU64::new(0),
                report: Mutex::new(None),
                heartbeat: AtomicU64::new(0),
                latency_bits: AtomicU64::new(0f64.to_bits()),
                playing: AtomicBool::new(false),
                base: Instant::now(),
                version: AtomicU64::new(1),
                epoch: AtomicU64::new(1),
                gen: AtomicU64::new(1),
                on_change: Mutex::new(None),
                on_log: Mutex::new(None),
                retire,
                retired: Mutex::new(retired),
            }),
            cmds: Mutex::new(None),
        }
    }

    /// The gain for an attenuation setting in dB below full scale: 10^(-dB/20) * 0.98.
    pub fn gain_for_attenuation(db: f64) -> f32 {
        (10f64.powf(-db.max(0.0) / 20.0) * 0.98) as f32
    }

    /// Called (no lock held) whenever `version` bumps.
    pub fn set_on_change(&self, f: Option<ChangeCallback>) {
        *lock(&self.shared.on_change) = f;
    }

    /// Called with a line for the station's log when the output dies or moves.
    pub fn set_on_log(&self, f: Option<LogCallback>) {
        *lock(&self.shared.on_log) = f;
    }

    /// The name it was opened with ("" when closed).
    pub fn device_name(&self) -> String {
        lock(&self.shared.data).device_name.clone()
    }

    /// The device's rate: synthesize transmit audio at this rate.
    pub fn sample_rate(&self) -> f64 {
        lock(&self.shared.data).sample_rate
    }

    /// The output latency (a buffer's queueing to the device), seconds; 0 before the first callback.
    pub fn latency(&self) -> f64 {
        f64::from_bits(self.shared.latency_bits.load(Ordering::Relaxed))
    }

    /// Open, running, and still playing to the device it was opened on. An output following the
    /// system's default can move to a new default output when one appears (AirPods connecting,
    /// say): the radio would then be keyed with its audio going to the headphones. Checked before
    /// every transmission; when it's false, the device is opened again.
    pub fn is_open(&self) -> bool {
        self.shared.is_open()
    }

    /// Where the audio went, when it's no longer on the device it was opened on (for the log).
    pub fn stray_device_name(&self) -> Option<String> {
        let moved = {
            let d = lock(&self.shared.data);
            d.open && d.moved
        };
        if moved {
            AudioDevices::default_output_name()
        } else {
            None
        }
    }

    /// Whether a transmission is scheduled or playing.
    pub fn is_playing(&self) -> bool {
        // The callback publishes the hand-off from pending to playing under this lock.
        let pending = lock(&self.shared.pending);
        pending.is_some() || self.shared.playing.load(Ordering::Relaxed)
    }

    /// How the last transmission started.
    pub fn last_play(&self) -> Option<PlayReport> {
        lock(&self.shared.report).clone()
    }

    fn send(&self, cmd: Cmd) -> bool {
        let mut g = lock(&self.cmds);
        if g.is_none() {
            let (tx, rx) = mpsc::channel::<Cmd>();
            let shared = self.shared.clone();
            if std::thread::Builder::new()
                .name("qso-tx-audio".into())
                .spawn(move || owner_loop(shared, rx))
                .is_err()
            {
                return false;
            }
            *g = Some(tx);
        }
        g.as_ref().is_some_and(|tx| tx.send(cmd).is_ok())
    }

    /// Opens the output device by name (matched as in `AudioDevices::rank`, best match only).
    /// Returns an error message.
    pub fn open(&self, device: &str) -> Result<(), String> {
        let (reply, answer) = mpsc::channel();
        if !self.send(Cmd::Open { device: device.to_string(), reply }) {
            return Err("Can't use the audio output".into());
        }
        let r = answer
            .recv_timeout(Duration::from_secs(6))
            .unwrap_or_else(|_| Err(format!("Audio output “{device}” didn't respond")));
        self.shared.changed();
        r
    }

    pub fn close(&self) {
        self.stop();
        let (reply, done) = mpsc::channel();
        if self.send(Cmd::Close { reply }) {
            let _ = done.recv_timeout(Duration::from_secs(3));
        }
        self.shared.changed();
    }

    /// Plays `samples` (at `sample_rate`) starting at UTC time `at`, scaled by `gain` (0...1).
    /// Replaces anything scheduled or playing. False when the output isn't open.
    pub fn play(&self, samples: &[f32], at: f64, gain: f32) -> bool {
        self.play_with_policy(samples, at, gain, None, None)
    }

    /// Plays a whole frame after PTT authorizes it. A late or unkeyed frame is dropped.
    pub fn play_exact(&self, samples: &[f32], at: f64, gain: f32, exact: Arc<ExactPlayback>) -> bool {
        self.play_with_policy(samples, at, gain, Some(exact), None)
    }

    /// Queue a waveform and report when its first sample reaches the output.
    pub fn play_tracked(&self, samples: &[f32], at: f64, gain: f32, exact: Option<Arc<ExactPlayback>>, start: Arc<PlaybackStart>) -> bool {
        self.play_with_policy(samples, at, gain, exact, Some(start))
    }

    fn play_with_policy(
        &self, samples: &[f32], at: f64, gain: f32, exact: Option<Arc<ExactPlayback>>, start: Option<Arc<PlaybackStart>>,
    ) -> bool {
        let gen = self.shared.gen.load(Ordering::SeqCst);
        let previous_seq = self.shared.stop_seq.load(Ordering::SeqCst);
        if !self.is_open() {
            return false;
        }
        let g = gain.clamp(0.0, 1.0);
        let scaled = samples.iter().map(|v| v * g).collect();
        self.shared.schedule(gen, Scheduled { seq: previous_seq, samples: Arc::new(scaled), at, exact, start, permit: None })
    }

    /// Queue a pre-scaled complete frame. If key-up isn't authorized when the
    /// first audio buffer is due, or the start is already past, discard it.
    pub fn play_complete(&self, samples: Arc<Vec<f32>>, at: f64, permit: Arc<AtomicBool>) -> bool {
        let gen = self.shared.gen.load(Ordering::SeqCst);
        let previous_seq = self.shared.stop_seq.load(Ordering::SeqCst);
        self.shared.schedule(gen, Scheduled { seq: previous_seq, samples, at, exact: None, start: None, permit: Some(permit) })
    }

    /// Stops what's playing (and what's scheduled).
    pub fn stop(&self) {
        self.shared.cancel_playback();
    }

    pub fn status(&self) -> TxStatus {
        let open = self.is_open();
        let playing = self.is_playing();
        let last_play = self.last_play();
        let latency = self.latency();
        let d = lock(&self.shared.data);
        TxStatus {
            open,
            device_name: d.device_name.clone(),
            device: d.device.clone(),
            sample_rate: d.sample_rate,
            channels: d.channels,
            latency_ms: latency * 1000.0,
            playing,
            stale: d.stale,
            last_error: d.last_error.clone(),
            last_play,
        }
    }

    /// Bumps whenever `status()` changes through open/close or a stream error.
    pub fn version(&self) -> u64 {
        self.shared.version.load(Ordering::SeqCst)
    }

    /// Which output is open: bumps when it's opened, closed, stops or moves to another device, but
    /// not for a passing fault such as an underrun.
    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::SeqCst)
    }
}

impl Drop for TxAudio {
    fn drop(&mut self) {
        self.shared.stop_seq.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = lock(&self.cmds).take() {
            let _ = tx.send(Cmd::Shutdown);
        }
    }
}

fn reset(shared: &Shared) {
    let mut d = lock(&shared.data);
    shared.gen.fetch_add(1, Ordering::SeqCst);
    shared.heartbeat.store(0, Ordering::SeqCst);
    shared.cancel_playback();
    d.open = false;
    d.stale = false;
    d.moved = false;
    d.device_name.clear();
    d.device.clear();
    d.opened_at = None;
}

/// The owner thread: holds the cpal stream; every few seconds while open, checks the device is
/// still there and the stream still running.
fn owner_loop(shared: Arc<Shared>, cmds: mpsc::Receiver<Cmd>) {
    let mut stream: Option<cpal::Stream> = None;
    loop {
        match cmds.recv_timeout(Duration::from_secs(5)) {
            Ok(Cmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Cmd::Close { reply }) => {
                reset(&shared);
                drop(stream.take());
                let _ = reply.send(());
            }
            Ok(Cmd::Open { device, reply }) => {
                reset(&shared);
                drop(stream.take());
                let r = match open_output(&shared, &device) {
                    Ok(s) => {
                        stream = Some(s);
                        Ok(())
                    }
                    Err(e) => Err(e),
                };
                let _ = reply.send(r);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stream.is_some() {
                    watch(&shared);
                }
            }
        }
        // The last transmission's samples, when nothing new has been played since.
        shared.free_retired();
    }
    reset(&shared);
    drop(stream);
}

/// Device-gone and stream-died checks between transmissions: the stream is marked stale only when
/// the device is no longer listed or the stream has stopped calling back.
fn watch(shared: &Shared) {
    let (open, stale, device, name, opened_at) = {
        let d = lock(&shared.data);
        (d.open, d.stale, d.device.clone(), d.device_name.clone(), d.opened_at)
    };
    if !open || stale {
        return;
    }
    let gone = !AudioDevices::outputs().contains(&device);
    let silent = opened_at.is_some_and(|t| t.elapsed().as_secs_f64() > 2.0 * DEAD_AFTER)
        && !matches!(shared.since_callback(), Some(s) if s <= 2.0 * DEAD_AFTER);
    if gone || silent {
        {
            let mut d = lock(&shared.data);
            d.stale = true;
            shared.cancel_playback();
        }
        shared.changed();
        shared.log(&if gone {
            format!("Tx audio: {name} was disconnected")
        } else {
            format!("Tx audio to {name} stopped")
        });
    }
}

fn open_output(shared: &Arc<Shared>, device: &str) -> Result<cpal::Stream, String> {
    let gen = shared.gen.load(Ordering::SeqCst);
    let candidates = AudioDevices::find(device, false).map_err(|_| {
        format!("More than one audio output matches “{device}”. Pick a specific output in Settings › Audio.")
    })?;
    let Some((dev, info)) = candidates.into_iter().next() else {
        return Err(format!("Audio output “{device}” isn't connected"));
    };
    let (cfg, fmt) = crate::rx::choose_config(&dev, false).map_err(|_| format!("“{device}” has no output format"))?;
    if cfg.sample_rate == 0 || cfg.channels == 0 {
        return Err(format!("“{device}” has no output format"));
    }
    macro_rules! build {
        ($t:ty) => {
            build_output::<$t>(shared, &dev, cfg, gen)
        };
    }
    let stream = match fmt {
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::F64 => build!(f64),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::I24 => build!(cpal::I24),
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::I64 => build!(i64),
        cpal::SampleFormat::U8 => build!(u8),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::U24 => build!(cpal::U24),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::U64 => build!(u64),
        _ => return Err(format!("“{device}” has no output format")),
    }
    .map_err(|e| start_error(&info.name, e))?;
    stream.play().map_err(|e| start_error(&info.name, e))?;
    let mut d = lock(&shared.data);
    d.open = true;
    d.device_name = device.to_string();
    d.device = info.name;
    d.sample_rate = cfg.sample_rate as f64;
    d.channels = cfg.channels;
    d.opened_at = Some(Instant::now());
    d.last_error = None;
    Ok(stream)
}

/// Why the output didn't start; a busy device says what usually holds it.
fn start_error(name: &str, e: cpal::Error) -> String {
    if e.kind() == cpal::ErrorKind::DeviceBusy {
        crate::devices::busy_message(name, false)
    } else {
        format!("Couldn't start audio output: {e}")
    }
}

fn build_output<T>(shared: &Arc<Shared>, dev: &cpal::Device, cfg: cpal::StreamConfig, gen: u64) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let s = shared.clone();
    let err_shared = shared.clone();
    let chans = cfg.channels.max(1) as usize;
    let sr = cfg.sample_rate as f64;
    let mut player = Player::new(shared.retire.clone());
    // Room for any usual buffer, so the callback doesn't allocate (only a larger one grows it).
    let mut mono: Vec<f32> = Vec::with_capacity(MONO_FRAMES);
    dev.build_output_stream::<T, _, _>(
        cfg,
        move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
            if s.gen.load(Ordering::Relaxed) != gen {
                for x in data.iter_mut() {
                    *x = T::EQUILIBRIUM;
                }
                return;
            }
            s.heartbeat.store(s.base.elapsed().as_nanos() as u64 + 1, Ordering::Relaxed);
            // When this buffer's first frame reaches the device, in UTC.
            let ts = info.timestamp();
            let latency = ts.playback.duration_since(ts.callback).as_secs_f64();
            s.latency_bits.store(latency.to_bits(), Ordering::Relaxed);
            let utc0 = qso_common::now() + latency;
            let seq;
            if let Ok(mut pending) = s.pending.try_lock() {
                if s.gen.load(Ordering::SeqCst) != gen {
                    data.fill(T::EQUILIBRIUM);
                    return;
                }
                seq = s.stop_seq.load(Ordering::SeqCst);
                player.update(pending.take(), seq);
                s.playing.store(player.is_playing(), Ordering::Relaxed);
            } else {
                seq = s.stop_seq.load(Ordering::SeqCst);
                player.update(None, seq);
            }
            let frames = data.len() / chans;
            mono.clear();
            mono.resize(frames, 0.0);
            let report = player.render(&mut mono, utc0, sr, latency);
            if s.gen.load(Ordering::SeqCst) != gen || s.stop_seq.load(Ordering::SeqCst) != seq {
                data.fill(T::EQUILIBRIUM);
                return;
            }
            if let Some(rep) = report {
                if let Ok(mut r) = s.report.try_lock() {
                    *r = Some(rep);
                }
            }
            // Mono to every channel.
            for (frame, v) in data.chunks_mut(chans).zip(&mono) {
                let x = T::from_sample(*v);
                for o in frame {
                    *o = x;
                }
            }
            s.playing.store(player.is_playing(), Ordering::Relaxed);
        },
        move |e| err_shared.stream_error(gen, e),
        Some(Duration::from_secs(5)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sched(seq: u64, n: usize, at: f64) -> Scheduled {
        Scheduled { seq, samples: Arc::new((1..=n).map(|i| i as f32).collect()), at, exact: None, start: None, permit: None }
    }

    /// Runs the player over buffers of `frames` starting at `utc0`, returning the whole output.
    fn run(p: &mut Player, utc0: f64, sr: f64, frames: usize, buffers: usize) -> (Vec<f32>, Vec<PlayReport>) {
        let mut out = vec![];
        let mut reps = vec![];
        for b in 0..buffers {
            let mut buf = vec![0f32; frames];
            if let Some(r) = p.render(&mut buf, utc0 + (b * frames) as f64 / sr, sr, 0.01) {
                reps.push(r);
            }
            out.extend(buf);
        }
        (out, reps)
    }

    #[test]
    fn only_the_waveform_that_starts_gets_a_receipt() {
        let mut player = Player::default();
        let cancelled = Arc::new(PlaybackStart::default());
        let started = Arc::new(PlaybackStart::default());
        let mut first = sched(1, 400, 100.02);
        first.start = Some(cancelled.clone());
        let mut replacement = sched(2, 400, 100.02);
        replacement.start = Some(started.clone());

        player.update(Some(first), 1);
        run(&mut player, 100.0, 48_000.0, 480, 1);
        assert_eq!(cancelled.at(), None);
        player.update(Some(replacement), 2);
        run(&mut player, 100.02, 48_000.0, 480, 1);
        assert_eq!(cancelled.at(), None);
        assert_eq!(started.at(), Some(100.02));
    }

    #[test]
    fn starts_on_the_exact_frame() {
        // FT8: the audio starts 0.5 s into the period.
        let sr = 48_000.0;
        let t0 = 1_765_000_005.0; // a period start
        let mut p = Player::default();
        p.update(Some(sched(1, 1000, t0 + qso_common::FtxMode::TX_START)), 1);
        let (out, reps) = run(&mut p, t0, sr, 441, 100);
        let first = out.iter().position(|v| *v != 0.0).unwrap();
        assert_eq!(first, 24_000);
        assert_eq!(out[first], 1.0);
        assert_eq!(out[first + 999], 1000.0);
        assert_eq!(out[first + 1000], 0.0);
        assert_eq!(out.iter().filter(|v| **v != 0.0).count(), 1000, "continuous across buffers");
        assert_eq!(reps.len(), 1);
        assert!((reps[0].started - (t0 + 0.5)).abs() < 1e-6);
        assert_eq!(reps[0].skipped_samples, 0);
        assert!(!p.is_playing());
    }

    #[test]
    fn beacon_audio_requires_a_live_permit_and_a_complete_start() {
        let permit = Arc::new(AtomicBool::new(false));
        let complete_frame = || {
            let mut frame = sched(1, 500, 101.0);
            frame.permit = Some(permit.clone());
            frame
        };
        let mut player = Player::default();
        player.update(Some(complete_frame()), 1);
        let (out, reports) = run(&mut player, 100.995, 12_000.0, 50, 1);
        assert!(out.iter().all(|v| *v == 0.0) && reports.is_empty());
        assert!(player.is_playing());
        let (out, reports) = run(&mut player, 101.0, 12_000.0, 50, 1);
        assert!(out.iter().all(|v| *v == 0.0) && reports.is_empty());
        assert!(!player.is_playing());

        permit.store(true, Ordering::Release);
        player.update(Some(complete_frame()), 1);
        let (out, reports) = run(&mut player, 101.1, 12_000.0, 100, 1);
        assert!(out.iter().all(|v| *v == 0.0) && reports.is_empty());
        assert!(!player.is_playing());

        player.update(Some(complete_frame()), 1);
        let (out, reports) = run(&mut player, 100.995, 12_000.0, 100, 1);
        assert_eq!(&out[58..63], &[0.0, 0.0, 1.0, 2.0, 3.0]);
        assert_eq!(reports[0].started, 101.0);
        assert_eq!(reports[0].skipped_samples, 0);
        permit.store(false, Ordering::Release);
        let (out, reports) = run(&mut player, 101.0 + 40.0 / 12_000.0, 12_000.0, 100, 1);
        assert!(out.iter().all(|v| *v == 0.0) && reports.is_empty());
        assert!(!player.is_playing());
    }

    #[test]
    fn late_start_skips_what_is_gone() {
        let sr = 12_000.0;
        let t0 = 1_765_000_020.0;
        let mut p = Player::default();
        p.update(Some(sched(1, 2400, t0)), 1);
        // The first buffer reaches the device 0.1 s after the requested start.
        let (out, reps) = run(&mut p, t0 + 0.1, sr, 256, 20);
        assert_eq!(out[0], 1201.0, "1200 samples (0.1 s) skipped: still on time");
        assert_eq!(reps[0].skipped_samples, 1200);
        assert_eq!(out.iter().filter(|v| **v != 0.0).count(), 1200);
    }

    #[test]
    fn exact_playback_requires_key_and_keeps_or_drops_the_whole_frame() {
        let mut player = Player::default();
        for (late, key, played) in [(0.0, true, true), (0.005, true, true), (0.02, true, false), (0.0, false, false)] {
            let exact = Arc::new(ExactPlayback::default());
            if key {
                assert!(exact.claim_key());
                exact.authorize();
            }
            let mut frame = sched(1, 10, 100.0);
            frame.exact = Some(exact.clone());
            player.update(Some(frame), 1);
            let (out, report) = run(&mut player, 100.0 + late, 48_000.0, 64, 1);
            assert_eq!(report.len(), usize::from(played));
            if played {
                assert_eq!(report[0].skipped_samples, 0);
                assert_eq!(&out[..10], &[1., 2., 3., 4., 5., 6., 7., 8., 9., 10.]);
                assert!(exact.started());
            } else {
                assert!(out.iter().all(|&sample| sample == 0.0));
                assert!(exact.missed());
                assert!(!exact.claim_key());
            }
        }
        let cancelled = ExactPlayback::default();
        assert!(cancelled.cancel_pending());
        assert!(!cancelled.claim_key());
    }

    #[test]
    fn stop_and_replace() {
        let sr = 12_000.0;
        let t0 = 1_765_000_035.0;
        let mut p = Player::default();
        p.update(Some(sched(5, 10_000, t0)), 5);
        let (out, _) = run(&mut p, t0, sr, 100, 2);
        assert_eq!(out[199], 200.0);
        assert!(p.is_playing());
        // A stop after it was scheduled cancels it.
        p.update(None, 6);
        assert!(!p.is_playing());
        let (out, _) = run(&mut p, t0 + 200.0 / sr, sr, 100, 1);
        assert!(out.iter().all(|v| *v == 0.0));
        // A newer schedule replaces the old; one scheduled before a later stop doesn't play.
        p.update(Some(sched(7, 10, t0 + 1.0)), 7);
        assert!(p.is_playing());
        p.update(None, 8);
        assert!(!p.is_playing());
        p.update(Some(sched(8, 10, t0 + 1.0)), 8);
        let (out, _) = run(&mut p, t0 + 1.0, sr, 100, 1);
        assert_eq!(&out[..3], &[1.0, 2.0, 3.0]);
    }

    #[test]
    fn completely_expired_playback_returns_silence() {
        let mut player = Player::default();
        player.update(Some(sched(1, 10, 100.0)), 1);
        let (out, reports) = run(&mut player, 101.0, 48_000.0, 64, 1);
        assert_eq!(out, vec![0.0; 64]);
        assert!(reports.is_empty());
        assert!(!player.is_playing());
    }

    #[test]
    fn replacing_output_discards_waveform_queued_for_old_stream() {
        let tx = TxAudio::new();
        {
            let mut d = lock(&tx.shared.data);
            d.open = true;
            d.opened_at = Some(Instant::now());
        }
        assert!(tx.play(&[0.5; 10], 101.0, 1.0));
        reset(&tx.shared);
        let mut replacement = Player::default();
        let pending = lock(&tx.shared.pending).take();
        replacement.update(pending, tx.shared.stop_seq.load(Ordering::SeqCst));
        let (out, _) = run(&mut replacement, 101.0, 48_000.0, 64, 1);
        assert_eq!(out, vec![0.0; 64]);
        assert!(!replacement.is_playing());
    }

    #[test]
    fn stop_and_reopen_reject_audio_prepared_before_the_change() {
        let tx = TxAudio::new();
        let initialize_output = || {
            let mut d = lock(&tx.shared.data);
            d.open = true;
            d.opened_at = Some(Instant::now());
        };
        initialize_output();
        let gen = tx.shared.gen.load(Ordering::SeqCst);
        let seq = tx.shared.stop_seq.load(Ordering::SeqCst);
        tx.stop();
        assert!(!tx.shared.schedule(gen, sched(seq, 10, 101.0)));
        reset(&tx.shared);
        initialize_output();
        let seq = tx.shared.stop_seq.load(Ordering::SeqCst);
        assert!(!tx.shared.schedule(gen, sched(seq, 10, 101.0)));
        tx.shared.stream_error(gen, cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert!(tx.is_open());
        assert!(tx.play(&[0.5; 10], 101.0, 1.0));
    }

    #[test]
    fn closed_output_refuses_to_play() {
        let tx = TxAudio::new();
        assert!(!tx.is_open());
        assert_eq!(tx.sample_rate(), 48_000.0);
        assert_eq!(tx.device_name(), "");
        assert!(!tx.play(&[0.1; 10], qso_common::now() + 1.0, 1.0));
        assert!(!tx.is_playing());
        assert_eq!(tx.stray_device_name(), None);
        let st = tx.status();
        assert!(!st.open && !st.stale);
        assert_eq!(serde_json::to_value(&st).unwrap()["sampleRate"], 48_000.0);
    }

    #[test]
    fn attenuation_gain() {
        assert!((TxAudio::gain_for_attenuation(0.0) - 0.98).abs() < 1e-6);
        assert!((TxAudio::gain_for_attenuation(6.0) - 0.98 * 0.501_187).abs() < 1e-5);
        assert!((TxAudio::gain_for_attenuation(-3.0) - 0.98).abs() < 1e-6);
    }

    #[test]
    fn real_changes_only() {
        let tx = TxAudio::new();
        {
            let mut d = lock(&tx.shared.data);
            d.open = true;
            d.opened_at = Some(Instant::now());
            d.device_name = "USB Audio CODEC".into();
        }
        tx.shared.heartbeat.store(tx.shared.base.elapsed().as_nanos() as u64 + 1, Ordering::SeqCst);
        assert!(tx.is_open());
        let gen = tx.shared.gen.load(Ordering::SeqCst);
        // An underrun isn't a reason to reopen or cancel queued audio.
        assert!(tx.play(&[0.5; 10], 101.0, 1.0));
        let epoch = tx.epoch();
        tx.shared.stream_error(gen, cpal::Error::new(cpal::ErrorKind::Xrun));
        assert!(tx.is_open());
        assert_eq!(tx.epoch(), epoch, "the same output: a long transmission goes on");
        let mut player = Player::default();
        let pending = lock(&tx.shared.pending).take().expect("waveform survived underrun");
        player.update(Some(pending), tx.shared.stop_seq.load(Ordering::SeqCst));
        assert!(player.is_playing());
        // An old stream's error is ignored.
        tx.shared.stream_error(gen - 1, cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert!(tx.is_open());
        // Moved to another device: reopen.
        let logs = Arc::new(Mutex::new(vec![]));
        let l = logs.clone();
        tx.set_on_log(Some(Arc::new(move |m: &str| l.lock().unwrap().push(m.to_string()))));
        tx.shared.stream_error(gen, cpal::Error::new(cpal::ErrorKind::DeviceChanged));
        assert!(!tx.is_open());
        assert_ne!(tx.epoch(), epoch);
        assert!(tx.status().stale);
        player.update(None, tx.shared.stop_seq.load(Ordering::SeqCst));
        assert!(!player.is_playing());
        assert_eq!(logs.lock().unwrap().len(), 1);
    }

    #[test]
    fn finished_frames_are_freed_off_the_callback() {
        let (retire, retired) = mpsc::sync_channel(RETIRE_SLOTS);
        let mut p = Player::new(retire);
        // Played to the end.
        let s = sched(1, 100, 100.0);
        let samples = Arc::downgrade(&s.samples);
        p.update(Some(s), 1);
        run(&mut p, 100.0, 12_000.0, 64, 2);
        assert!(!p.is_playing());
        assert!(samples.upgrade().is_some(), "not freed by the callback");
        assert_eq!(retired.try_recv().map(|s| s.seq).ok(), Some(1));
        assert!(samples.upgrade().is_none());
        // Replaced, and stopped.
        p.update(Some(sched(2, 100, 200.0)), 2);
        p.update(Some(sched(3, 100, 200.0)), 3);
        p.update(None, 4);
        let seqs: Vec<u64> = retired.try_iter().map(|s| s.seq).collect();
        assert_eq!(seqs, [2, 3]);
        // Nobody freeing them: the callback goes on, freeing them itself.
        for seq in 0..RETIRE_SLOTS as u64 + 2 {
            p.update(Some(sched(seq + 5, 10, 300.0)), 0);
        }
        assert_eq!(retired.try_iter().count(), RETIRE_SLOTS);
    }
}

//! Receive audio.
//!
//! Reads the rig's audio (read-only: macOS and Windows let several apps share an input, so
//! WSJT-X keeps working; on Linux that depends on the PCM, see devices.rs), converts it to 12 kHz
//! mono, and keeps the last 125 s indexed by UTC time so each period can be cut out exactly. Also
//! computes the waterfall.
//!
//! Threads: cpal streams stay on an owner thread ("qso-rx-audio"), which opens and closes them
//! on command (only the newest command counts: a dead device's slow close mustn't queue up
//! restarts). The stream's callback only picks the channel, stamps the chunk with UTC and hands
//! it to a DSP thread ("qso-rx-dsp"), which resamples, fills the ring
//! and makes the waterfall. Everything public takes `&self` and may be called from any thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};

use crate::devices::{AudioDevices, DeviceInfo};
use crate::resample::Resampler;
use crate::waterfall::{self, WaterfallDsp, WebWaterfall, FFT_LEN, ROWS, ROW_SAMPLES};
use crate::{ChangeCallback, LogCallback};

/// The receiver's state. `Asking` and `Denied` are for macOS's microphone permission: `Denied` is
/// reported when the system refuses the stream with a permission error; nothing reports `Asking`
/// (macOS asks by itself when the stream opens).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "camelCase")]
pub enum RxState {
    Off,
    Asking,
    Denied,
    NoDevice(String),
    Running(String),
    Failed(String),
}

/// A snapshot of the receiver for the UI and the web page.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RxStatus {
    pub state: RxState,
    /// Input level, dBFS RMS (-99 before any audio).
    pub level_db: f32,
    /// The device's own rate and channel count, and which channel is used.
    pub device_rate: u32,
    pub channels: u16,
    pub right_channel: bool,
    /// UTC of the newest sample (0 before any audio).
    pub newest_time: f64,
    /// Seconds the open input has gone without audio (not tracked by `version`).
    pub silent_for: f64,
    /// The stream's last error, if it reported one.
    pub last_error: Option<String>,
    /// Everything since the input opened has been exact zeros: on macOS that is what an input
    /// delivers when the app has no microphone permission (a real codec always has some noise).
    pub all_zero: bool,
}

pub(crate) const RING_SIZE: usize = 12_000 * 125;

/// The last 125 s of 12 kHz audio, indexed by absolute sample number (UTC seconds * 12000).
pub(crate) struct Ring {
    ring: Vec<f32>,
    /// Absolute index (UTC seconds * 12000) of the next sample; -1 before any audio.
    write_pos: i64,
    /// The first sample written since the audio (re)started or jumped: anything older in the ring
    /// is from before a gap, possibly 125 s old (the ring's length), and must read as silence.
    valid_from: i64,
    /// Padded samples are fine for the decoder but cannot establish listening time.
    /// This is the start of the latest gap-free range, even after a short dropout.
    continuous_from: i64,
    /// How far the capture clock runs ahead of the sample count, smoothed over chunks, in
    /// samples. A sound card's clock drifts from UTC (100 ppm is 40 ms in under 7 minutes).
    drift: f64,
}

/// Smoothing of the measured clock offset per chunk: timestamps jitter by milliseconds.
const DRIFT_SMOOTHING: f64 = 1.0 / 32.0;
/// Offset at which the count is nudged one sample toward the clock (10 ms).
const DRIFT_SLEW: f64 = 120.0;

impl Ring {
    pub(crate) fn new() -> Ring {
        Ring { ring: vec![0.0; RING_SIZE], write_pos: -1, valid_from: i64::MAX, continuous_from: i64::MAX, drift: 0.0 }
    }

    pub(crate) fn reset(&mut self) {
        self.write_pos = -1;
        self.continuous_from = i64::MAX;
        self.drift = 0.0;
    }

    /// Writes `out`, whose first sample was measured at absolute index `measured`.
    pub(crate) fn write(&mut self, measured: i64, out: &[f32]) {
        let size = RING_SIZE as i64;
        // Keep a continuous sample count; re-sync to the clock only if it's 40 ms off.
        if self.write_pos < 0 {
            self.write_pos = measured;
            self.valid_from = measured;
            self.continuous_from = measured;
            self.drift = 0.0;
        } else if measured - self.write_pos > 480 {
            self.continuous_from = measured;
            // A gap (capture stalled, device restarted, sleep): what's between is silence, not
            // whatever the ring held before the gap.
            if measured - self.write_pos >= size {
                self.valid_from = measured;
            } else {
                for i in self.write_pos..measured {
                    self.ring[i.rem_euclid(size) as usize] = 0.0;
                }
            }
            self.write_pos = measured;
            self.drift = 0.0;
        } else if self.write_pos - measured > 480 {
            self.write_pos = measured; // clock stepped back: rewrite from here
            self.continuous_from = measured;
            self.drift = 0.0;
        } else {
            // Follow the sound card's clock drift a sample at a time, so the count stays within
            // about 10 ms of UTC (DT stays true) and never reaches the 40 ms re-sync, which would
            // break the listening time. WSJT-X restarts its count every period instead
            // (Detector.cpp writeData).
            self.drift += ((measured - self.write_pos) as f64 - self.drift) * DRIFT_SMOOTHING;
            if self.drift > DRIFT_SLEW {
                // The clock is ahead: repeat a sample.
                let last = self.ring[(self.write_pos - 1).rem_euclid(size) as usize];
                self.ring[self.write_pos.rem_euclid(size) as usize] = last;
                self.write_pos += 1;
                self.drift -= 1.0;
            } else if self.drift < -DRIFT_SLEW {
                // The clock is behind: the next chunk overwrites the last sample.
                self.write_pos -= 1;
                self.drift += 1.0;
            }
        }
        for (i, v) in out.iter().enumerate() {
            self.ring[(self.write_pos + i as i64).rem_euclid(size) as usize] = *v;
        }
        self.write_pos += out.len() as i64;
    }

    fn covers(&self, start: i64, count: usize) -> bool {
        count != 0
            && self.write_pos > 0
            && start >= self.continuous_from.max(self.valid_from).max(self.write_pos - RING_SIZE as i64)
            && start.checked_add_unsigned(count as u64).is_some_and(|end| end <= self.write_pos)
    }

    /// `count` samples from absolute index `start`. Missing audio is silence.
    pub(crate) fn samples(&self, start: i64, count: usize) -> Vec<f32> {
        let mut out = vec![0f32; count];
        if self.write_pos <= 0 {
            return out;
        }
        // The part the ring still holds, copied in at most two runs (the DSP thread waits on
        // this lock: no per-sample work for 13.9 s of audio).
        let size = RING_SIZE as i64;
        let lo = start.max(self.write_pos - size).max(self.valid_from);
        let hi = (start + count as i64).min(self.write_pos);
        let mut i = lo;
        while i < hi {
            let p = i.rem_euclid(size);
            let run = (hi - i).min(size - p);
            let o = (i - start) as usize;
            out[o..o + run as usize].copy_from_slice(&self.ring[p as usize..(p + run) as usize]);
            i += run;
        }
        out
    }

    /// The newest `n` samples (raw ring contents, as the waterfall reads them).
    pub(crate) fn last(&self, n: usize) -> Vec<f32> {
        let size = RING_SIZE as i64;
        let end = self.write_pos.max(0);
        (0..n as i64).map(|i| self.ring[(end - n as i64 + i).rem_euclid(size) as usize]).collect()
    }

    pub(crate) fn newest_time(&self) -> f64 {
        if self.write_pos > 0 {
            self.write_pos as f64 / RxAudio::RATE
        } else {
            0.0
        }
    }
}

struct RxData {
    ring: Ring,
    web: WebWaterfall,
    /// Band name stamped on waterfall rows.
    band: String,
    /// When audio last arrived, and when the input was (re)opened.
    last_audio: Option<Instant>,
    opened_at: Option<Instant>,
    state: RxState,
    level_db: f32,
    spectrum: Vec<f32>,
    row_times: VecDeque<f64>, // newest first
    row_bands: VecDeque<String>,
    device_rate: u32,
    channels: u16,
    right: bool,
    last_error: Option<String>,
    all_zero: bool,
}

/// The DSP thread's state.
struct Dsp {
    gen: u64,
    resampler: Option<Resampler>,
    out: Vec<f32>,
    since_row: usize,
    level_acc: f64,
    level_n: usize,
    wf: WaterfallDsp,
    nonzero: bool,
    samples_seen: usize,
}

struct Chunk {
    gen: u64,
    rate: u32,
    first_utc: f64,
    data: Vec<f32>,
}

struct Shared {
    data: Mutex<RxData>,
    dsp: Mutex<Dsp>,
    version: AtomicU64,
    /// Bumped on every open and stop: chunks from an older stream are ignored.
    gen: AtomicU64,
    on_change: Mutex<Option<ChangeCallback>>,
    on_log: Mutex<Option<LogCallback>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Bumps the version and tells the observer. Never called with `data` locked.
    fn changed(&self) {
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

    fn set_state(&self, s: RxState) {
        let changed = {
            let mut d = lock(&self.data);
            let changed = d.state != s;
            d.state = s;
            changed
        };
        if changed {
            self.changed();
        }
    }

    /// One captured chunk, after the format checks.
    fn process(&self, c: Chunk) {
        if c.gen != self.gen.load(Ordering::SeqCst) || c.data.is_empty() || c.rate == 0 {
            return;
        }
        let notify = {
            let mut dsp = lock(&self.dsp);
            self.process_locked(&mut dsp, c)
        };
        if notify {
            self.changed();
        }
    }

    /// `process` with the DSP state locked; true when observers should hear of it.
    fn process_locked(&self, dsp: &mut Dsp, c: Chunk) -> bool {
        if dsp.gen != c.gen || dsp.resampler.as_ref().map(|r| r.in_rate()) != Some(c.rate) {
            // A new stream or rate: a new converter, and the ring re-syncs to the clock.
            dsp.gen = c.gen;
            dsp.resampler = Some(Resampler::new(c.rate, RxAudio::RATE as u32));
            dsp.nonzero = false;
            dsp.samples_seen = 0;
            lock(&self.data).ring.reset();
        }
        let res = dsp.resampler.as_mut().expect("resampler");
        // When the first sample this chunk completes was captured, in UTC.
        let lag = (res.next_output_time() - res.received() as f64) / c.rate as f64;
        let first_out_utc = c.first_utc + lag;
        dsp.out.clear();
        res.process(&c.data, &mut dsp.out);
        let out = &dsp.out;
        if out.is_empty() {
            return false;
        }
        if !dsp.nonzero && c.data.iter().any(|v| *v != 0.0) {
            dsp.nonzero = true;
        }
        dsp.samples_seen += out.len();
        let all_zero = !dsp.nonzero && dsp.samples_seen > 3 * RxAudio::RATE as usize;

        let band_now;
        let mut flag_changed = false;
        {
            let mut d = lock(&self.data);
            d.last_audio = Some(Instant::now());
            let measured = (first_out_utc * RxAudio::RATE).round() as i64;
            d.ring.write(measured, out);
            band_now = d.band.clone();
            if d.all_zero != all_zero {
                d.all_zero = all_zero;
                flag_changed = true;
            }
        }

        // Level and waterfall.
        let ms: f64 = out.iter().map(|v| (*v as f64) * (*v as f64)).sum();
        dsp.level_acc += ms;
        dsp.level_n += out.len();
        dsp.since_row += out.len();
        let mut row_made = false;
        if dsp.since_row >= ROW_SAMPLES {
            dsp.since_row = 0;
            let db = (10.0 * (dsp.level_acc / dsp.level_n.max(1) as f64 + 1e-12).log10()) as f32;
            dsp.level_acc = 0.0;
            dsp.level_n = 0;
            self.make_row(&mut dsp.wf, &band_now, db);
            row_made = true;
        }
        row_made || flag_changed
    }

    fn make_row(&self, wf: &mut WaterfallDsp, band: &str, level: f32) {
        let x = lock(&self.data).ring.last(FFT_LEN);
        let row = wf.row(&x);
        let spec_bytes = waterfall::spectrum_bytes(&row.spectrum);
        let t = qso_common::now();
        let mut d = lock(&self.data);
        d.web.push(t, band, row.px, spec_bytes);
        d.spectrum = row.spectrum;
        d.row_times.push_front(t);
        d.row_bands.push_front(band.to_string());
        d.row_times.truncate(ROWS);
        d.row_bands.truncate(ROWS);
        d.level_db = level;
    }

    /// The stream's error callback.
    fn stream_error(&self, gen: u64, device: &str, err: cpal::Error) {
        if gen != self.gen.load(Ordering::SeqCst) {
            return;
        }
        let dead = matches!(
            err.kind(),
            cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::DeviceChanged
        );
        let msg = format!("{err}");
        lock(&self.data).last_error = Some(msg.clone());
        self.changed();
        // A device that went away just stops delivering audio: `silent_for` grows and the station
        // opens it again.
        if dead {
            self.log(&format!("Audio input {device}: {msg}"));
        }
    }
}

enum Cmd {
    Start { device: String, right: bool, ack: mpsc::Sender<()> },
    Stop,
    Shutdown,
}

/// Reads the rig's audio; see the module doc.
pub struct RxAudio {
    shared: Arc<Shared>,
    cmds: Mutex<Option<mpsc::Sender<Cmd>>>,
}

impl Default for RxAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl RxAudio {
    pub const RATE: f64 = 12_000.0;
    pub const MAX_HZ: f64 = waterfall::MAX_HZ;
    pub const COL_HZ: f64 = waterfall::COL_HZ;
    pub const COLUMNS: usize = waterfall::COLUMNS;
    pub const ROWS: usize = waterfall::ROWS;

    pub fn new() -> RxAudio {
        let data = RxData {
            ring: Ring::new(),
            web: WebWaterfall::default(),
            band: String::new(),
            last_audio: None,
            opened_at: None,
            state: RxState::Off,
            level_db: -99.0,
            spectrum: vec![],
            row_times: VecDeque::new(),
            row_bands: VecDeque::new(),
            device_rate: 0,
            channels: 0,
            right: false,
            last_error: None,
            all_zero: false,
        };
        let dsp = Dsp {
            gen: 0,
            resampler: None,
            out: Vec::new(),
            since_row: 0,
            level_acc: 0.0,
            level_n: 0,
            wf: WaterfallDsp::new(),
            nonzero: false,
            samples_seen: 0,
        };
        RxAudio {
            shared: Arc::new(Shared {
                data: Mutex::new(data),
                dsp: Mutex::new(dsp),
                version: AtomicU64::new(1),
                gen: AtomicU64::new(1),
                on_change: Mutex::new(None),
                on_log: Mutex::new(None),
            }),
            cmds: Mutex::new(None),
        }
    }

    /// Called (on some audio thread, no lock held) whenever `version` bumps: state changes and
    /// each waterfall row (twice a second while running).
    pub fn set_on_change(&self, f: Option<ChangeCallback>) {
        *lock(&self.shared.on_change) = f;
    }

    /// Called with a line for the station's log when the input reports a lost device.
    pub fn set_on_log(&self, f: Option<LogCallback>) {
        *lock(&self.shared.on_log) = f;
    }

    // MARK: Start / stop

    /// Opens `device` (matched as in `AudioDevices::rank`; empty: the default input), reading its
    /// left or right channel. Closes whatever was open. Returns once it's open or has failed
    /// (state set), or after 1.5 s if the audio system is slow (the state follows later).
    pub fn start(&self, device: &str, right_channel: bool) {
        let (ack, done) = mpsc::channel();
        self.send(Cmd::Start { device: device.to_string(), right: right_channel, ack });
        let _ = done.recv_timeout(Duration::from_millis(1500));
    }

    pub fn stop(&self) {
        self.shared.gen.fetch_add(1, Ordering::SeqCst);
        {
            let mut d = lock(&self.shared.data);
            d.opened_at = None;
        }
        self.send(Cmd::Stop);
        self.shared.set_state(RxState::Off);
    }

    fn send(&self, cmd: Cmd) {
        let mut g = lock(&self.cmds);
        if g.is_none() {
            let (tx, rx) = mpsc::channel::<Cmd>();
            let (ctx, crx) = mpsc::channel::<Chunk>();
            let shared = self.shared.clone();
            let ok = std::thread::Builder::new()
                .name("qso-rx-dsp".into())
                .spawn(move || {
                    for c in crx {
                        shared.process(c);
                    }
                })
                .is_ok();
            let shared = self.shared.clone();
            if ok
                && std::thread::Builder::new()
                    .name("qso-rx-audio".into())
                    .spawn(move || owner_loop(shared, rx, ctx))
                    .is_ok()
            {
                *g = Some(tx);
            } else {
                drop(g);
                self.shared.set_state(RxState::Failed("Couldn't start the audio thread".into()));
                return;
            }
        }
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(cmd);
        }
    }

    pub fn state(&self) -> RxState {
        lock(&self.shared.data).state.clone()
    }

    /// Band name stamped on waterfall rows.
    pub fn band(&self) -> String {
        lock(&self.shared.data).band.clone()
    }
    pub fn set_band(&self, band: &str) {
        lock(&self.shared.data).band = band.to_string();
    }

    /// How long the open input has gone without delivering any audio. An input doesn't always
    /// notice its device going away (radio power-cycled, USB reset, the computer waking): it
    /// just stops. 0 when nothing is open.
    pub fn silent_for(&self) -> f64 {
        let d = lock(&self.shared.data);
        let Some(opened) = d.opened_at else { return 0.0 };
        let since = d.last_audio.map_or(opened, |a| a.max(opened));
        since.elapsed().as_secs_f64()
    }

    // MARK: Reading periods

    /// 12 kHz samples starting at UTC time `t` (seconds since 1970). Missing audio is silence.
    pub fn samples(&self, from: f64, count: usize) -> Vec<f32> {
        let start = (from * Self::RATE).round() as i64;
        lock(&self.shared.data).ring.samples(start, count)
    }

    /// Copy exactly the samples used for decoding and snapshot their continuity under one
    /// lock. Inspect silence after releasing the lock so the capture worker can continue.
    pub fn period_samples(&self, from: f64, count: usize) -> (Vec<f32>, bool) {
        copy_period(&self.shared, from, count)
    }

    /// Read a period on a decoder thread without making it own the capture stream.
    pub fn period_reader(&self) -> impl Fn(f64, usize) -> (Vec<f32>, bool) + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move |from, count| copy_period(&shared, from, count)
    }

    /// `newest_time` for a worker thread.
    pub fn newest_reader(&self) -> impl Fn() -> f64 + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move || lock(&shared.data).ring.newest_time()
    }

    /// UTC time of the newest sample, or 0 before any audio.
    pub fn newest_time(&self) -> f64 {
        lock(&self.shared.data).ring.newest_time()
    }

    /// No audio since the input (re)opened.
    pub fn is_empty(&self) -> bool {
        lock(&self.shared.data).ring.write_pos <= 0
    }

    /// Input level, dBFS RMS, updated twice a second (-99 before any audio).
    pub fn level_db(&self) -> f32 {
        lock(&self.shared.data).level_db
    }

    /// dB above the noise floor per 5 Hz column (the last 4 rows averaged).
    pub fn spectrum(&self) -> Vec<f32> {
        lock(&self.shared.data).spectrum.clone()
    }

    /// Waterfall rows' times (UTC) and bands, newest first.
    pub fn row_times(&self) -> Vec<f64> {
        lock(&self.shared.data).row_times.iter().copied().collect()
    }
    pub fn row_bands(&self) -> Vec<String> {
        lock(&self.shared.data).row_bands.iter().cloned().collect()
    }

    /// The top of the radio's receive passband on `band` (see `WebWaterfall::passband_top_hz`).
    pub fn passband_top_hz(&self, band: &str) -> Option<i32> {
        lock(&self.shared.data).web.passband_top_hz(band)
    }

    /// Waterfall rows newer than `since` (all of them, up to 2 minutes, for a new page), oldest
    /// first, and the current spectrum; for the web page (`/api/waterfall?since=`). Any thread.
    pub fn web_waterfall(&self, since: i64) -> serde_json::Value {
        // Copy under the lock, encode outside it: the DSP thread waits on this lock.
        let (seq, rows, spectrum) = lock(&self.shared.data).web.snapshot(since);
        waterfall::web_json(seq, &rows, &spectrum)
    }

    pub fn status(&self) -> RxStatus {
        let silent_for = self.silent_for();
        let d = lock(&self.shared.data);
        RxStatus {
            state: d.state.clone(),
            level_db: d.level_db,
            device_rate: d.device_rate,
            channels: d.channels,
            right_channel: d.right,
            newest_time: d.ring.newest_time(),
            silent_for,
            last_error: d.last_error.clone(),
            all_zero: d.all_zero,
        }
    }

    /// Bumps whenever `status()` (other than `silent_for`/`newest_time`) or the waterfall changes.
    pub fn version(&self) -> u64 {
        self.shared.version.load(Ordering::SeqCst)
    }

    /// Feeds mono audio at `rate` whose first sample was at UTC `first_utc`, as if captured by
    /// an open input (tests; replaying a recording). Processed on the caller's thread.
    pub fn inject(&self, rate: u32, first_utc: f64, mono: &[f32]) {
        let gen = self.shared.gen.load(Ordering::SeqCst);
        {
            let mut d = lock(&self.shared.data);
            if d.opened_at.is_none() {
                d.opened_at = Some(Instant::now());
            }
        }
        self.shared.process(Chunk { gen, rate, first_utc, data: mono.to_vec() });
    }
}

fn copy_period(shared: &Shared, from: f64, count: usize) -> (Vec<f32>, bool) {
    let start = (from * RxAudio::RATE).round() as i64;
    let (audio, covered) = {
        let data = lock(&shared.data);
        (data.ring.samples(start, count), !data.all_zero && data.ring.covers(start, count))
    };
    let usable = covered && audio.iter().any(|x| x.is_finite() && *x != 0.0);
    (audio, usable)
}

impl Drop for RxAudio {
    fn drop(&mut self) {
        if let Some(tx) = lock(&self.cmds).take() {
            let _ = tx.send(Cmd::Shutdown);
        }
    }
}

/// The owner thread: holds the cpal stream (not `Send` everywhere), opens and closes it.
fn owner_loop(shared: Arc<Shared>, cmds: mpsc::Receiver<Cmd>, chunks: mpsc::Sender<Chunk>) {
    let mut stream: Option<cpal::Stream> = None;
    while let Ok(first) = cmds.recv() {
        // Only the newest command matters.
        let mut cmd = first;
        let mut acks = vec![];
        while let Ok(next) = cmds.try_recv() {
            if let Cmd::Start { ack, .. } = std::mem::replace(&mut cmd, next) {
                acks.push(ack);
            }
        }
        match cmd {
            Cmd::Shutdown => break,
            Cmd::Stop => {
                // Off the caller's thread: a dead device's close can be slow.
                drop(stream.take());
                // A start that was opening while `stop` ran may have set Running.
                shared.set_state(RxState::Off);
            }
            Cmd::Start { device, right, ack } => {
                drop(stream.take());
                stream = open(&shared, &device, right, &chunks);
                acks.push(ack);
            }
        }
        for a in acks {
            let _ = a.send(());
        }
    }
    drop(stream);
}

fn open(shared: &Arc<Shared>, device: &str, right: bool, chunks: &mpsc::Sender<Chunk>) -> Option<cpal::Stream> {
    let gen = shared.gen.fetch_add(1, Ordering::SeqCst) + 1;
    let Ok(candidates) = AudioDevices::find(device, true) else {
        shared.set_state(RxState::Failed(format!("More than one audio input matches “{device}”")));
        return None;
    };
    if candidates.is_empty() {
        shared.set_state(RxState::NoDevice(device.to_string()));
        return None;
    }
    let mut denied = false;
    let mut busy = false;
    let mut name = String::new();
    for (dev, info) in candidates {
        name = info.name.clone();
        match open_input(shared, &dev, &info, right, gen, chunks.clone()) {
            Ok((s, rate, chans)) => {
                {
                    let mut d = lock(&shared.data);
                    d.opened_at = Some(Instant::now());
                    d.last_audio = None;
                    d.device_rate = rate;
                    d.channels = chans;
                    d.right = right;
                    d.last_error = None;
                    d.all_zero = false;
                }
                shared.set_state(RxState::Running(info.name));
                shared.changed();
                return Some(s);
            }
            Err(e) => {
                denied |= e.kind() == cpal::ErrorKind::PermissionDenied;
                busy |= e.kind() == cpal::ErrorKind::DeviceBusy;
                lock(&shared.data).last_error = Some(e.to_string());
            }
        }
    }
    shared.set_state(if denied {
        RxState::Denied
    } else if busy {
        RxState::Failed(crate::devices::busy_message(&name, true))
    } else {
        RxState::Failed(format!("Couldn't open {name}"))
    });
    None
}

/// The system's own buffer, except on a Linux sound server: left to itself, PulseAudio (and
/// PipeWire in its place) buffers about 2 s, so audio arrives in lumps and transmissions can't
/// start on time. 2048 frames are 43 ms at 48 kHz.
fn buffer_size(host: &str) -> cpal::BufferSize {
    if host == "pulseaudio" { cpal::BufferSize::Fixed(2048) } else { cpal::BufferSize::Default }
}

/// The stream configuration: the device's own (on macOS changing it would change the device's
/// rate for every app, WSJT-X included); on ALSA 48 kHz when the device can (hw: devices
/// often default to their highest rate).
pub(crate) fn choose_config(
    dev: &cpal::Device,
    input: bool,
) -> Result<(cpal::StreamConfig, cpal::SampleFormat), cpal::Error> {
    let def = if input { dev.default_input_config()? } else { dev.default_output_config()? };
    let fmt = def.sample_format();
    let mut cfg = def.config();
    // The device's own host: a sound-server device converts rates itself.
    let host = dev.id().map(|id| id.host().name().to_ascii_lowercase()).unwrap_or_default();
    cfg.buffer_size = buffer_size(&host);
    let alsa = host == "alsa";
    if alsa && cfg.sample_rate != 48_000 {
        let ranges: Vec<cpal::SupportedStreamConfigRange> = if input {
            dev.supported_input_configs().map(|r| r.collect()).unwrap_or_default()
        } else {
            dev.supported_output_configs().map(|r| r.collect()).unwrap_or_default()
        };
        if ranges.iter().any(|r| {
            r.channels() == cfg.channels
                && r.sample_format() == fmt
                && r.min_sample_rate() <= 48_000
                && 48_000 <= r.max_sample_rate()
        }) {
            cfg.sample_rate = 48_000;
        }
    }
    Ok((cfg, fmt))
}

fn open_input(
    shared: &Arc<Shared>,
    dev: &cpal::Device,
    info: &DeviceInfo,
    right: bool,
    gen: u64,
    chunks: mpsc::Sender<Chunk>,
) -> Result<(cpal::Stream, u32, u16), cpal::Error> {
    let (cfg, fmt) = choose_config(dev, true)?;
    let chans = cfg.channels.max(1) as usize;
    let ch = if right { 1.min(chans - 1) } else { 0 };
    let rate = cfg.sample_rate;
    macro_rules! build {
        ($t:ty) => {
            build_input::<$t>(shared, dev, cfg, chans, ch, rate, gen, chunks, info.name.clone())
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
        other => {
            return Err(cpal::Error::with_message(
                cpal::ErrorKind::UnsupportedConfig,
                format!("sample format {other} isn't supported"),
            ))
        }
    }?;
    stream.play()?;
    Ok((stream, rate, chans as u16))
}

/// How long before its callback a buffer was captured. A backend that reports nonsense here (a
/// timestamp from another clock) would shift a whole period's audio against the UTC grid and
/// make every decode in it fail, so a delay no real input has counts as none: the ring then
/// follows the callback's own time.
fn capture_delay(secs: f64) -> f64 {
    if secs.is_finite() && (0.0..=0.5).contains(&secs) {
        secs
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn build_input<T>(
    shared: &Arc<Shared>,
    dev: &cpal::Device,
    cfg: cpal::StreamConfig,
    chans: usize,
    ch: usize,
    rate: u32,
    gen: u64,
    chunks: mpsc::Sender<Chunk>,
    name: String,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let data_shared = shared.clone();
    let err_shared = shared.clone();
    dev.build_input_stream::<T, _, _>(
        cfg,
        move |data: &[T], info: &cpal::InputCallbackInfo| {
            if data_shared.gen.load(Ordering::Relaxed) != gen {
                return;
            }
            // When the first sample was captured, in UTC.
            let ts = info.timestamp();
            let delay = capture_delay(ts.callback.duration_since(ts.capture).as_secs_f64());
            let first_utc = qso_common::now() - delay;
            let frames = data.len() / chans;
            let mono: Vec<f32> = (0..frames).map(|i| data[i * chans + ch].to_sample::<f32>()).collect();
            let _ = chunks.send(Chunk { gen, rate, first_utc, data: mono });
        },
        move |e| err_shared.stream_error(gen, &name, e),
        Some(Duration::from_secs(5)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Left to itself the sound server buffers seconds of audio.
    #[test]
    fn only_the_sound_server_gets_a_buffer_size() {
        assert_eq!(buffer_size("pulseaudio"), cpal::BufferSize::Fixed(2048));
        for host in ["alsa", "coreaudio", "wasapi", ""] {
            assert_eq!(buffer_size(host), cpal::BufferSize::Default);
        }
    }

    #[test]
    fn coverage_rejects_padding_stalls_clock_steps_and_overwrites() {
        let mut ring = Ring::new();
        let first = 12_000_000;
        assert!(!ring.covers(first, 1));
        ring.write(first, &[1.0; 1200]);
        assert!(ring.covers(first, 1200));
        assert!(!ring.covers(first - 1, 1200));
        assert!(!ring.covers(first, 1201));
        ring.write(first + 1200 + 481, &[1.0; 1000]);
        assert!(!ring.covers(first, 2681));
        assert!(ring.covers(first + 1681, 1000));
        ring.write(first + 2000, &[1.0; 700]);
        assert!(!ring.covers(first + 1681, 1000));
        assert!(ring.covers(first + 2000, 700));
        ring.write(first + 2700, &vec![1.0; RING_SIZE]);
        assert!(!ring.covers(first + 2000, 1));
        ring.reset();
        assert!(!ring.covers(first + 2700, 1));
    }

    #[test]
    fn sound_card_drift_is_followed_without_breaking_continuity() {
        // Half an hour of 40 ms chunks from a sound card 300 ppm slow or fast, with timestamps
        // jittering by up to 12 ms: 0.54 s of drift, many times the 40 ms re-sync.
        for ppm in [300.0, -300.0] {
            let mut ring = Ring::new();
            let first: i64 = 1_765_000_000 * 12_000;
            let chunk = 480;
            let mut seed = 7u64;
            let (mut start, mut end) = (None, first);
            for k in 0..45_000i64 {
                let clock = first as f64 + (k * chunk) as f64 * (1.0 + ppm * 1e-6);
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let jitter = ((seed >> 33) % 289) as f64 - 144.0;
                let measured = (clock + jitter).round() as i64;
                start.get_or_insert(measured);
                ring.write(measured, &[1.0; 480]);
                end = (clock + chunk as f64).round() as i64;
            }
            // Never re-synced: the last FT8 period is one gap-free capture.
            assert!(ring.covers(end - 15 * 12_000, 15 * 12_000 - 500), "{ppm} ppm");
            assert_eq!(Some(ring.continuous_from), start, "{ppm} ppm: re-synced");
            // And the count still matches the clock within about 10 ms.
            assert!((ring.write_pos - end).abs() <= 200, "{ppm} ppm: {} samples off", ring.write_pos - end);
            assert!(ring.samples(end - 12_000, 11_000).iter().all(|x| *x == 1.0));
        }
    }

    #[test]
    fn observed_period_distinguishes_audio_from_silent_padding() {
        let rx = RxAudio::new();
        let t = 1_765_000_000.0;
        rx.inject(12_000, t, &tone(12_000, 500., 12_000, 0.5, 0));
        let (samples, valid) = rx.period_samples(t, 11900);
        assert!(valid);
        assert_eq!(samples, rx.samples(t, 11900));
        assert!(!rx.period_samples(t, 13000).1);
        rx.inject(12_000, t + 1.0, &[0.0; 12000]);
        assert!(!rx.period_samples(t + 1.1, 9000).1);
    }

    #[test]
    fn implausible_capture_delays_are_ignored() {
        assert_eq!(capture_delay(0.0), 0.0);
        assert_eq!(capture_delay(0.021), 0.021);
        assert_eq!(capture_delay(0.5), 0.5);
        assert_eq!(capture_delay(3_600.0), 0.0);
        assert_eq!(capture_delay(f64::NAN), 0.0);
        assert_eq!(capture_delay(-1.0), 0.0);
    }

    #[test]
    fn ring_bookkeeping() {
        let mut r = Ring::new();
        assert_eq!(r.samples(100, 4), vec![0.0; 4]);
        assert_eq!(r.newest_time(), 0.0);
        let t0: i64 = 1_765_000_000 * 12_000; // a 2025 UTC second, in samples
        let a: Vec<f32> = (0..12_000).map(|i| i as f32).collect();
        r.write(t0, &a);
        assert_eq!(r.newest_time(), (t0 + 12_000) as f64 / 12_000.0);
        // Exact cut, and the parts outside are silence.
        let s = r.samples(t0 - 2, 6);
        assert_eq!(s, vec![0.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
        let s = r.samples(t0 + 11_998, 4);
        assert_eq!(s, vec![11_998.0, 11_999.0, 0.0, 0.0]);
        // Small jitter (under 40 ms) keeps the count continuous.
        r.write(t0 + 12_000 + 300, &[5.0; 10]);
        assert_eq!(r.samples(t0 + 12_000, 2), vec![5.0, 5.0]);
        // A gap: the skipped part reads as silence (not old ring contents).
        let pos = t0 + 12_010;
        r.write(pos + 6_000, &[7.0; 10]);
        assert_eq!(r.samples(pos, 3), vec![0.0; 3]);
        assert_eq!(r.samples(pos + 6_000, 2), vec![7.0, 7.0]);
        // Clock stepped back by more than 40 ms: rewritten from there.
        let end = pos + 6_010;
        r.write(end - 1_000, &[9.0; 4]);
        assert_eq!(r.samples(end - 1_000, 5), vec![9.0, 9.0, 9.0, 9.0, 0.0]);
        assert_eq!(r.newest_time(), (end - 996) as f64 / 12_000.0);
    }

    #[test]
    fn ring_wraps_and_forgets() {
        let mut r = Ring::new();
        let t0: i64 = 1_765_000_005 * 12_000;
        let block: Vec<f32> = vec![1.0; 12_000];
        let seconds = RING_SIZE as i64 / 12_000;
        for s in 0..seconds + 10 {
            r.write(t0 + s * 12_000, &block);
        }
        // The first 10 s have been overwritten.
        assert_eq!(r.samples(t0, 12_000), vec![0.0; 12_000]);
        let s = r.samples(t0 + 10 * 12_000 - 1, 3);
        assert_eq!(s, vec![0.0, 1.0, 1.0]);
        // A gap longer than the ring: nothing from before it is valid.
        let later = t0 + 300 * 12_000;
        r.write(later, &[2.0; 5]);
        assert_eq!(r.samples(later - 10, 12), [vec![0.0; 10], vec![2.0, 2.0]].concat());
        // A period across the wrap point comes out whole.
        let mut r = Ring::new();
        let start = (RING_SIZE as i64) * 1000 - 100;
        let x: Vec<f32> = (0..200).map(|i| i as f32).collect();
        r.write(start, &x);
        assert_eq!(r.samples(start + 95, 10), (95..105).map(|i| i as f32).collect::<Vec<_>>());
    }

    fn tone(rate: u32, hz: f64, n: usize, amp: f32, offset: usize) -> Vec<f32> {
        (offset..offset + n)
            .map(|i| amp * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    #[test]
    fn injected_audio_period_level_waterfall() {
        let rx = RxAudio::new();
        rx.set_band("20m");
        let changes = Arc::new(AtomicU64::new(0));
        let c = changes.clone();
        rx.set_on_change(Some(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })));
        assert!(rx.is_empty());
        assert_eq!(rx.level_db(), -99.0);
        // 3 s of a 1 kHz tone at 48 kHz, amplitude 0.1 (-23 dBFS RMS), in 10 ms chunks, starting
        // exactly on a 15 s period boundary.
        let t0 = 1_765_000_005.0;
        let rate = 48_000u32;
        let chunk = 480;
        let mut seed = 1u32;
        for k in 0..300 {
            let mut x = tone(rate, 1000.0, chunk, 0.1, k * chunk);
            // A little noise, so there is a noise floor.
            for v in &mut x {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v += 1e-4 * ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5);
            }
            rx.inject(rate, t0 + (k * chunk) as f64 / rate as f64, &x);
        }
        assert!(!rx.is_empty());
        // Everything but the resampler's look-ahead is in.
        let newest = rx.newest_time();
        assert!((newest - (t0 + 3.0)).abs() < 0.01, "newest {}", newest - t0);
        // The period cut starts exactly at t0: sample k is the tone at time k / 12000.
        let s = rx.samples(t0, 35_900);
        for k in (100..35_900).step_by(1234) {
            let want = 0.1 * (2.0 * std::f64::consts::PI * 1000.0 * k as f64 / 12_000.0).sin() as f32;
            assert!((s[k] - want).abs() < 2e-3, "k={k}: {} vs {want}", s[k]);
        }
        // Before t0: silence. After the newest: silence.
        assert_eq!(rx.samples(t0 - 1.0, 100), vec![0.0; 100]);
        assert!(rx.samples(t0 + 2.95, 12_000)[11_000..].iter().all(|v| *v == 0.0));
        // Level: 0.1 peak = -23.0 dBFS RMS.
        assert!((rx.level_db() - (-23.01)).abs() < 0.2, "level {}", rx.level_db());
        // 6 rows (2 a second), the tone in column 200.
        let wf = rx.web_waterfall(0);
        let rows = wf["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 5, "36000 samples less look-ahead -> 5 full rows");
        assert_eq!(rows[0]["band"], "20m");
        use base64::Engine as _;
        let px = base64::engine::general_purpose::STANDARD.decode(rows[4]["px"].as_str().unwrap()).unwrap();
        assert_eq!(px.len(), RxAudio::COLUMNS);
        assert_eq!(px[200], 255);
        let spec = rx.spectrum();
        let peak = spec.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(peak, 200);
        assert!(px[100] < 100 && px[400] < 100, "noise elsewhere: {} {}", px[100], px[400]);
        assert_eq!(rx.row_times().len(), 5);
        assert_eq!(rx.row_bands()[0], "20m");
        assert_eq!(spec.len(), RxAudio::COLUMNS);
        assert!(changes.load(Ordering::SeqCst) >= 5);
        assert!(rx.version() >= 6);
        let st = rx.status();
        assert_eq!(st.state, RxState::Off);
        assert!(!st.all_zero);
        let j = serde_json::to_value(&st).unwrap();
        assert_eq!(j["state"]["state"], "off");
        assert_eq!(
            serde_json::to_value(RxState::Running("USB Audio CODEC ".into())).unwrap(),
            serde_json::json!({"state": "running", "detail": "USB Audio CODEC "})
        );
    }

    #[test]
    fn rate_change_resyncs_and_gap_is_silence() {
        let rx = RxAudio::new();
        let t0 = 1_765_000_020.0;
        rx.inject(48_000, t0, &tone(48_000, 500.0, 48_000, 0.5, 0));
        // The device comes back at 44.1 kHz 2 s later.
        rx.inject(44_100, t0 + 3.0, &tone(44_100, 500.0, 44_100, 0.5, 0));
        let s = rx.samples(t0 + 1.2, 12_000);
        assert!(s[..9_000].iter().all(|v| *v == 0.0), "nothing between the two streams");
        let newest = rx.newest_time();
        assert!((newest - (t0 + 4.0)).abs() < 0.01, "{}", newest - t0);
        assert!(rx.silent_for() < 1.0);
    }

    #[test]
    fn all_zero_input_is_flagged() {
        let rx = RxAudio::new();
        let t0 = 1_765_000_040.0;
        for k in 0..40 {
            rx.inject(48_000, t0 + k as f64 * 0.1, &vec![0.0; 4_800]);
        }
        assert!(rx.status().all_zero);
    }
}

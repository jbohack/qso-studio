//! Decodes and the engine: `Decode`, `FtxDecoder`, `FtxEncoder` (the mode is
//! `qso_common::FtxMode`).

use std::ffi::{CStr, CString};
use std::hash::{Hash, Hasher};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use qso_common::{Bands, Calls, FtxMode};

use crate::fast::{Ft2Decoder, Ft2Encoder};
use crate::ffi;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One decoded message.
///
/// Two decodes are equal (and hash alike) only when they are the same decode (`id`); a clone keeps
/// the id.
#[derive(Debug, Clone)]
pub struct Decode {
    pub id: u64,
    pub slot: i64,
    pub mode: FtxMode,
    pub snr: i32,
    pub dt: f64,
    pub freq: i32,
    pub message: String,
    pub dial_hz: u64,
    /// 0, or how it was decoded with a-priori help (WSJT-X's a1 CQ, a2 your call, a3 your QSO).
    pub ap: i32,
}

impl Decode {
    pub fn new(
        slot: i64,
        mode: FtxMode,
        snr: i32,
        dt: f64,
        freq: i32,
        message: impl Into<String>,
        dial_hz: u64,
    ) -> Decode {
        Decode {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            slot,
            mode,
            snr,
            dt,
            freq,
            message: message.into(),
            dial_hz,
            ap: 0,
        }
    }

    pub fn parity(&self) -> i64 {
        self.slot & 1
    }
    /// The period's start, seconds since 1970.
    pub fn time(&self) -> f64 {
        self.mode.start_of_slot(self.slot)
    }
    pub fn tokens(&self) -> Vec<String> {
        Calls::tokens(&self.message)
    }
    pub fn band(&self) -> String {
        Bands::name(self.dial_hz)
    }

    /// "HHMMSS" UTC, as WSJT-X shows it.
    pub fn utc(&self) -> String {
        let t = (self.mode.start_of_slot(self.slot).round() as i64) % 86_400;
        format!("{:02}{:02}{:02}", t / 3600, t / 60 % 60, t % 60)
    }
}

impl PartialEq for Decode {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Decode {}
impl Hash for Decode {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id.hash(h)
    }
}

/// One message as a decoder reports it (FTXDecoder.Raw).
#[derive(Debug, Clone, PartialEq)]
pub struct Raw {
    pub text: String,
    pub freq: i32,
    pub dt: f64,
    pub snr: i32,
    pub ap: i32,
}

impl Raw {
    /// Native Deep result guided by a recent transmitter. Never sequence it.
    /// External decoders use their own AP numbering.
    pub const NATIVE_HISTORY: i32 = ffi::QS_AP_HISTORY;
}

type PassSender = SyncSender<(Instant, Vec<Raw>)>;

/// What a Deep progress callback needs: where to send each pass, and the DT correction.
struct PassContext<'a> {
    sender: &'a PassSender,
    dt_offset: f64,
}

fn raw_rows(rows: &[ffi::qs_decode_t], frequency_scale: f32, dt_offset: f64) -> Vec<Raw> {
    rows.iter()
        .map(|r| Raw {
            text: trim_ws(&text_of(&r.text)).to_string(),
            freq: (r.freq_hz * frequency_scale).round() as i32,
            dt: r.dt as f64 + dt_offset,
            snr: r.snr,
            ap: r.ap,
        })
        .collect()
}

unsafe extern "C" fn report_pass(
    context: *mut c_void,
    rows: *const ffi::qs_decode_t,
    count: c_int,
) {
    // SAFETY: decode_native lends its pass context to this synchronous callback.
    // The C decoder has joined all measurement workers and passes a nonempty
    // slice of the output array. Copy it before C resumes the search.
    let pass = unsafe { &*context.cast::<PassContext>() };
    let batch = raw_rows(
        unsafe { std::slice::from_raw_parts(rows, count as usize) },
        1.0,
        pass.dt_offset,
    );
    let _ = pass.sender.try_send((Instant::now(), batch));
}

/// Trims whitespace at both ends: spaces and tabs (not line breaks).
pub(crate) fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            && !matches!(
                c,
                '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            )
    })
}

/// The engine's protocol number for a mode.
pub(crate) fn tone_protocol(mode: FtxMode) -> i32 {
    match mode {
        FtxMode::Ft8 => ffi::QS_FT8,
        FtxMode::Ft4 => ffi::QS_FT4,
        FtxMode::Ft2 => ffi::QS_FT2,
    }
}

/// A C string for the engine (`None` if it holds a NUL).
fn c_upper(s: &str) -> Option<CString> {
    CString::new(s.to_uppercase()).ok()
}

/// Decodes periods of 12 kHz audio.
///
/// Thread safety: each decoder owns all of its working state (spectrum, demodulators, worker
/// scratch); the engine's shared state (the callsign hash table) is behind a mutex, its per-thread
/// scratch is thread-local, and its settings are read once. So a decoder may be moved to another
/// thread (`Send`), and different decoders may decode at the same time. Decoding mutates the
/// decoder, so it takes `&mut self` (share one behind a `Mutex`).
pub struct FtxDecoder {
    mode: FtxMode,
    decoder: Decoder,
}

enum Decoder {
    Native(NativeDecoder),
    Ft2(Ft2Decoder),
}

impl FtxDecoder {
    pub fn new(mode: FtxMode) -> Self {
        let decoder = match mode {
            FtxMode::Ft8 | FtxMode::Ft4 => Decoder::Native(NativeDecoder::new(mode, 100.0, 3100.0)),
            FtxMode::Ft2 => Decoder::Ft2(Ft2Decoder::new()),
        };
        Self { mode, decoder }
    }

    pub fn mode(&self) -> FtxMode {
        self.mode
    }

    /// A-priori decoding, as WSJT-X does: replies to the station and the current contact.
    pub fn set_ap(&mut self, my_call: &str, dx_call: &str, dx_freq: Option<i32>) {
        match &mut self.decoder {
            Decoder::Native(d) => d.set_ap(my_call, dx_call, dx_freq),
            Decoder::Ft2(d) => d.set_ap(my_call, dx_call, dx_freq),
        }
    }

    /// Whether the station set by [Self::set_ap] should now send RR73, RRR or 73: FT8 and FT4 then
    /// also try exactly those messages near its frequency, as WSJT-X does. Setting AP clears this.
    pub fn expect_closing(&mut self, expected: bool) {
        if let Decoder::Native(d) = &mut self.decoder {
            // SAFETY: valid decoder reached through an exclusive reference.
            unsafe { ffi::qs_set_ap_closing(d.ptr, expected.into()) }
        }
    }

    /// A second decoder for the same slot. Only the primary updates the shared call cache.
    pub fn supplemental(mode: FtxMode) -> Self {
        let mut decoder = Self::new(mode);
        if let Decoder::Native(d) = &mut decoder.decoder {
            // SAFETY: the new decoder is exclusively owned, with a valid native handle.
            unsafe { ffi::qs_decoder_set_supplemental(d.ptr) }
        }
        decoder
    }

    /// Clears FT8/FT4 signal tracks after skipped periods or a change of receive source.
    pub fn clear_history(&mut self) {
        if let Decoder::Native(d) = &mut self.decoder {
            // SAFETY: valid decoder reached through an exclusive reference.
            unsafe { ffi::qs_decoder_clear_history(d.ptr) }
        }
    }

    /// 12000 Hz audio from the start of the period. Depth 1–3.
    /// Rows marked [Raw::NATIVE_HISTORY] are for display only.
    pub fn decode(&mut self, samples: &[f32], depth: i32) -> Vec<Raw> {
        match &mut self.decoder {
            Decoder::Native(d) => d.decode_with_frequency_scale(samples, depth, 1.0),
            Decoder::Ft2(d) => d.decode(samples, depth),
        }
    }

    /// Decode like [Self::decode] and also return every FT8/FT4 search candidate, for
    /// offline diagnostics. FT2 returns no candidates.
    pub fn decode_traced(&mut self, samples: &[f32], depth: i32) -> (Vec<Raw>, Vec<crate::diag::CandidateTrace>) {
        match &mut self.decoder {
            Decoder::Native(d) => {
                let mut traces = Vec::new();
                // SAFETY: valid decoder reached through an exclusive reference. The callback
                // runs only during the decode below, while `traces` is alive and otherwise
                // unborrowed, and the trace is removed before `traces` is used again.
                unsafe {
                    ffi::qs_decoder_set_trace(
                        d.ptr,
                        Some(crate::diag::collect_traces),
                        std::ptr::from_mut(&mut traces).cast(),
                    );
                }
                let rows = d.decode_with_frequency_scale(samples, depth, 1.0);
                // SAFETY: as above.
                unsafe { ffi::qs_decoder_set_trace(d.ptr, None, std::ptr::null_mut()) };
                (rows, traces)
            }
            Decoder::Ft2(d) => (d.decode(samples, depth), Vec::new()),
        }
    }

    /// Run Deep and offer completed FT8/FT4 passes without blocking the
    /// decoder. The return value includes all rows, even if the channel filled.
    pub fn decode_deep(&mut self, samples: &[f32], passes: &PassSender) -> Vec<Raw> {
        match &mut self.decoder {
            Decoder::Native(d) => d.decode_native(samples, 3, 1.0, Some(passes)),
            Decoder::Ft2(d) => d.decode(samples, 3),
        }
    }
}

/// Decodes a period still being received, for display only, as WSJT-X's early FT8 decode does.
///
/// It runs the Fast search with no a-priori hints on a supplemental decoder, so it never adds
/// to or ages the shared callsign cache and never feeds the main decoder's signal history.
/// The final decode of the whole period stays the only result that can be acted on.
pub struct EarlyDecoder {
    decoder: FtxDecoder,
}

impl EarlyDecoder {
    /// Seconds into the period: WSJT-X's first early FT8 decode, at half-symbol step 41 of
    /// 0.288 s (mainwindow.h `m_earlyDecode`). WSJT-X has no early FT4 or FT2 decode.
    pub fn at(mode: FtxMode) -> Option<f64> {
        (mode == FtxMode::Ft8).then_some(41.0 * 0.288)
    }

    /// None for a mode without an early decode.
    pub fn new(mode: FtxMode) -> Option<Self> {
        Self::at(mode).map(|_| Self { decoder: FtxDecoder::supplemental(mode) })
    }

    /// `samples` start at the period boundary and end at the newest audio received; pass only
    /// what arrived (not zero padding, which would lower the measured noise and SNR). Missing
    /// symbols at the end act as erasures, so mostly strong signals decode.
    pub fn decode(&mut self, samples: &[f32]) -> Vec<Raw> {
        // The first spectrum frame overlaps the end of the previous call's audio: clear it so
        // nothing from an earlier period is read.
        self.decoder.clear_history();
        let mut rows = self.decoder.decode(samples, 1);
        rows.retain(|r| r.ap == 0);
        rows
    }
}

pub(crate) struct NativeDecoder {
    ptr: *mut ffi::qs_decoder_t,
    /// Added to the engine's DT, which counts from the start of the whole waveform. WSJT-X
    /// counts FT4 DT from the first Costas symbol, one ramp symbol later (ft4_decode.f90:
    /// `xdt=ibest/666.67 - 0.5` over the sync and data symbols only).
    dt_offset: f64,
}

// SAFETY: see the type's documentation: the C decoder has no thread affinity, and every call that
// touches it goes through `&mut self`.
unsafe impl Send for NativeDecoder {}

impl NativeDecoder {
    pub(crate) fn new(mode: FtxMode, min_hz: f32, max_hz: f32) -> Self {
        // SAFETY: plain constructor; returns NULL only when out of memory.
        let ptr = unsafe { ffi::qs_decoder_new(tone_protocol(mode), min_hz, max_hz) };
        assert!(!ptr.is_null(), "qs_decoder_new: out of memory");
        // FT2 converts its half-rate DT itself (Ft2Decoder::decode).
        let dt_offset = match mode {
            FtxMode::Ft4 => FtxMode::TX_START - mode.tx_start(),
            FtxMode::Ft8 | FtxMode::Ft2 => 0.0,
        };
        Self { ptr, dt_offset }
    }

    /// A-priori hints for replies to this station and the current contact.
    pub(crate) fn set_ap(&mut self, my_call: &str, dx_call: &str, dx_freq: Option<i32>) {
        let my = c_upper(my_call).unwrap_or_default();
        let dx = c_upper(dx_call).unwrap_or_default();
        // SAFETY: valid decoder; both strings are NUL-terminated and outlive the call.
        unsafe {
            ffi::qs_set_ap(
                self.ptr,
                my.as_ptr(),
                dx.as_ptr(),
                dx_freq.unwrap_or(-1) as f32,
            )
        }
    }

    pub(crate) fn decode_with_frequency_scale(
        &mut self,
        samples: &[f32],
        depth: i32,
        frequency_scale: f32,
    ) -> Vec<Raw> {
        self.decode_native(samples, depth, frequency_scale, None)
    }

    fn decode_native(
        &mut self,
        samples: &[f32],
        depth: i32,
        frequency_scale: f32,
        passes: Option<&PassSender>,
    ) -> Vec<Raw> {
        let mut out = vec![ffi::qs_decode_t::default(); 200];
        let n = samples.len().min(i32::MAX as usize) as i32;
        let pass = passes.map(|sender| PassContext { sender, dt_offset: self.dt_offset });
        // SAFETY: valid decoder; `samples` has `n` floats and `out` has room for `out.len()`.
        // The pass context outlives every synchronous callback and is only read via context.
        let k = unsafe {
            let capacity = out.len() as i32;
            if let Some(pass) = &pass {
                ffi::qs_decode_with_progress(
                    self.ptr,
                    samples.as_ptr(),
                    n,
                    depth,
                    out.as_mut_ptr(),
                    capacity,
                    report_pass,
                    std::ptr::from_ref(pass).cast_mut().cast(),
                )
            } else {
                ffi::qs_decode(
                    self.ptr,
                    samples.as_ptr(),
                    n,
                    depth,
                    out.as_mut_ptr(),
                    capacity,
                )
            }
        };
        raw_rows(&out[..k.max(0) as usize], frequency_scale, self.dt_offset)
    }
}

impl Drop for NativeDecoder {
    fn drop(&mut self) {
        // SAFETY: created by qs_decoder_new, freed once.
        unsafe { ffi::qs_decoder_free(self.ptr) }
    }
}

/// A fixed C char buffer as text: up to the NUL, invalid UTF-8 repaired.
pub(crate) fn text_of(buf: &[c_char]) -> String {
    // c_char is i8 on x86 and macOS but u8 on ARM Linux, where the cast is a no-op.
    #[allow(clippy::unnecessary_cast)]
    let bytes: Vec<u8> = buf.iter().map(|&c| c as u8).collect();
    match CStr::from_bytes_until_nul(&bytes) {
        Ok(s) => s.to_string_lossy().into_owned(),
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

pub struct FtxEncoder;

impl FtxEncoder {
    /// Channel tones for a message, and the message as it will be received (None if it can't be
    /// sent).
    pub fn tones(text: &str, mode: FtxMode) -> Option<(Vec<u8>, String)> {
        let mut tones = [0u8; ffi::QS_FT4_TONES];
        let mut norm = [0 as c_char; ffi::QS_MAX_TEXT];
        let t = c_upper(text)?;
        // SAFETY: `tones` holds the longest (FT4) tone sequence, `norm` QS_MAX_TEXT bytes.
        let n = unsafe {
            ffi::qs_encode(
                tone_protocol(mode),
                t.as_ptr(),
                tones.as_mut_ptr(),
                norm.as_mut_ptr(),
            )
        };
        if n <= 0 {
            return None;
        }
        Some((tones[..n as usize].to_vec(), text_of(&norm)))
    }

    /// The transmit audio, amplitude 1 (scale it for the output level).
    pub fn audio(tones: &[u8], mode: FtxMode, base_hz: f64, sample_rate: f64) -> Vec<f32> {
        match mode {
            FtxMode::Ft8 => Self::synthesize(tones, ffi::QS_FT8, 0.16, base_hz, sample_rate),
            FtxMode::Ft4 => Self::synthesize(tones, ffi::QS_FT4, 0.048, base_hz, sample_rate),
            FtxMode::Ft2 => Ft2Encoder::audio(tones, base_hz, sample_rate),
        }
    }

    pub(crate) fn synthesize(
        tones: &[u8],
        protocol: i32,
        symbol_period: f64,
        base_hz: f64,
        sample_rate: f64,
    ) -> Vec<f32> {
        // Sized as qs_synth counts (whole samples per symbol, rounded): FT4 at 44.1 kHz has 2116.8,
        // rounded up to 2117, and a buffer of the exact length was too short (no audio at all).
        let max = tones.len() * ((sample_rate * symbol_period).round() as usize + 1) + 16;
        let mut out = vec![0f32; max];
        // SAFETY: `tones` has `tones.len()` entries; `out` has room for `max` samples.
        let n = unsafe {
            ffi::qs_synth(
                protocol,
                tones.as_ptr(),
                tones.len() as i32,
                base_hz as f32,
                sample_rate.round() as i32,
                out.as_mut_ptr(),
                max as i32,
            )
        };
        out.truncate(n.max(0) as usize);
        out
    }

    /// Whether standard FT8/FT4 messages carry `call` in full: a standard base call, optionally
    /// with /P or /R. A nonstandard call (`PJ4/K1ABC`, `YW18FIFA`) goes in full only in WSJT-X's
    /// type 4 messages (`CQ PJ4/K1ABC`, `<K1ABC> PJ4/K1ABC RR73`), hashed (`<PJ4/K1ABC>`) in the
    /// others.
    pub fn is_standard_call(call: &str) -> bool {
        // SAFETY: NUL-terminated string, only read.
        c_upper(call).is_some_and(|c| unsafe { ffi::qs_call_is_standard(c.as_ptr()) } != 0)
    }

    /// Lets hashed calls (`<K1ABC>`) be resolved and sent.
    pub fn remember(call: &str) {
        if let Some(c) = c_upper(call) {
            // SAFETY: NUL-terminated string; the engine copies what it keeps.
            unsafe { ffi::qs_remember_call(c.as_ptr()) }
        }
    }
}

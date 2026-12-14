//! Offline FT8/FT4 decoder diagnostics (Sources/FTX/qs_diag.h): candidate traces from
//! [crate::FtxDecoder::decode_traced] and known-message probes. Operation never uses them.

use std::ffi::CString;
use std::os::raw::{c_int, c_void};

use qso_common::FtxMode;

use crate::ffi;
use crate::ftx::{text_of, tone_protocol};

/// How far a candidate got (`QS_STAGE_*`).
pub mod stage {
    pub const NONE: i32 = 0;
    pub const SYNC: i32 = 1;
    pub const DECODE: i32 = 2;
    pub const DECODED: i32 = 3;
}

/// Which attempt produced a message (`QS_METHOD_*`).
pub mod method {
    pub const NONE: i32 = 0;
    pub const LDPC: i32 = 1;
    pub const WATERFALL: i32 = 2;
    pub const RETRY: i32 = 3;
    pub const OSD: i32 = 4;
    pub const AP: i32 = 5;
    pub const RECOVER: i32 = 6;
    pub const COHERENT: i32 = 7;
    pub const DRIFT: i32 = 8;
    pub const SYNC: i32 = 9;
}

/// One candidate of a search pass.
#[derive(Debug, Clone)]
pub struct CandidateTrace {
    pub pass: i32,
    /// 0 ordinary, 1 short-window overlap retry, 2 aligned overlap retry, 3 FT4 sync retry.
    pub kind: i32,
    pub rank: i32,
    pub score: i32,
    /// Tone-0 frequency handed to the demodulator, Hz.
    pub freq: f32,
    /// Start handed to the demodulator, seconds from the start of the audio.
    pub start: f32,
    pub stage: i32,
    pub method: i32,
    /// Skipped retries (`QS_GATE_*` bits): 1 rank, 2 OSD score, 4 refinement rank, 8 FT4 coherent score.
    pub gated: i32,
    /// 1 a new output row, 2 a repeat of an earlier message, 0 none.
    pub output: i32,
    pub rejected: i32,
    /// The decoded message, else the last rejected one, else empty.
    pub text: String,
}

/// # Safety
/// `context` must point to a live `Vec<CandidateTrace>` that nothing else is using, and
/// `rows` to `count` valid rows. The C engine guarantees the latter during a decode.
pub(crate) unsafe extern "C" fn collect_traces(context: *mut c_void, rows: *const ffi::qs_trace_t, count: c_int) {
    if rows.is_null() || count <= 0 {
        return;
    }
    // SAFETY: see the function's contract.
    let (traces, rows) = unsafe {
        (
            &mut *context.cast::<Vec<CandidateTrace>>(),
            std::slice::from_raw_parts(rows, count as usize),
        )
    };
    traces.extend(rows.iter().map(|r| CandidateTrace {
        pass: r.pass,
        kind: r.kind,
        rank: r.rank,
        score: r.score,
        freq: r.freq_hz,
        start: r.start_s,
        stage: r.stage,
        method: r.method,
        gated: r.gated,
        output: r.output,
        rejected: r.rejected,
        text: text_of(&r.text),
    }));
}

/// Where a known message best matches the audio, and whether the demodulator decodes it there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    /// Tone-0 frequency of the best alignment, Hz.
    pub freq: f32,
    /// Start of the transmission, seconds from the start of the audio.
    pub start: f32,
    /// Mean power of the expected tone over the mean of the others, Costas symbols.
    pub sync_contrast: f32,
    /// The same over the data symbols. About 1 when the message is absent.
    pub data_contrast: f32,
    pub sync_ok: bool,
    /// The [method] of the first unaided Deep attempt that decoded, else 0.
    pub level: i32,
    /// That decode is the probed message.
    pub same: bool,
    /// The soft bits where the demodulator synchronized, if it did.
    pub soft: Option<SoftBits>,
}

/// Soft bits of one metric against the true codeword.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftMetric {
    /// Wrong-sign bits of 174.
    pub hard_errors: i32,
    /// Wrong-sign bits in each data block between Costas arrays (FT8 uses two).
    pub block_errors: [i32; 3],
    /// Mean information per bit at the decoder's scale (1 is perfect, 0 none).
    pub info: f32,
    /// The scale that maximizes it, chosen knowing the codeword.
    pub best_scale: f32,
    pub best_info: f32,
    /// Belief propagation finds the codeword at that scale.
    pub rescaled_decodes: bool,
}

/// Soft-bit quality where the demodulator synchronized on a probed message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftBits {
    /// Where the demodulator synchronized, as [Probe].
    pub freq: f32,
    pub start: f32,
    /// Single-symbol, two-symbol, three-symbol (FT4: four), normalized single-symbol
    /// (FT8 only) and the mean of the single- and multi-symbol metrics.
    pub metrics: [Option<SoftMetric>; 5],
    /// FT4 only: decoding from exactly the probe's alignment, with no sync search.
    pub forced: Option<Forced>,
}

/// Decoding and soft-bit information at exactly a probe's alignment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Forced {
    /// The method that decodes the probed message there, as [method]; 0 if none.
    pub level: i32,
    /// Information per bit for each metric, at the decoder's scale and the best scale.
    pub info: [f32; 5],
    pub best_info: [f32; 5],
}

impl SoftBits {
    pub const NAMES: [&'static str; 5] = ["single", "two", "three/four", "normalized", "mean"];

    fn from_ffi(s: &ffi::qs_softbits_t) -> Option<Self> {
        (s.valid != 0).then(|| Self {
            freq: s.freq_hz,
            start: s.start_s,
            metrics: std::array::from_fn(|m| {
                (s.hard_errors[m] >= 0).then_some(SoftMetric {
                    hard_errors: s.hard_errors[m],
                    block_errors: s.block_errors[m],
                    info: s.info[m],
                    best_scale: s.best_scale[m],
                    best_info: s.best_info[m],
                    rescaled_decodes: s.rescaled_decodes[m] != 0,
                })
            }),
            forced: (s.forced_level >= 0).then_some(Forced {
                level: s.forced_level,
                info: s.forced_info,
                best_info: s.forced_best_info,
            }),
        })
    }
}

/// Known-message probes for one mode, on one loaded slot at a time.
pub struct Prober {
    ptr: *mut ffi::qs_prober_t,
}

impl Prober {
    /// FT8 or FT4 only.
    pub fn new(mode: FtxMode) -> Option<Self> {
        if !matches!(mode, FtxMode::Ft8 | FtxMode::Ft4) {
            return None;
        }
        // SAFETY: plain constructor; NULL for other protocols or when out of memory.
        let ptr = unsafe { ffi::qs_prober_new(tone_protocol(mode)) };
        (!ptr.is_null()).then_some(Self { ptr })
    }

    /// 12000 Hz audio from the start of the period.
    pub fn load(&mut self, samples: &[f32]) {
        let n = samples.len().min(i32::MAX as usize) as i32;
        // SAFETY: valid prober; `samples` holds `n` floats and is only read during the call.
        unsafe { ffi::qs_prober_load(self.ptr, samples.as_ptr(), n) }
    }

    /// Searches every start and `freq` ± `radius` Hz for `text`. Returns None without
    /// a nonempty slot, for a range outside 0..=6000 Hz or for unencodable text.
    pub fn probe(&mut self, text: &str, freq: f32, radius: f32) -> Option<Probe> {
        if !(radius >= 0.0 && freq - radius >= 0.0 && freq + radius <= 6000.0) {
            return None;
        }
        let text = CString::new(text).ok()?;
        let mut out = ffi::qs_probe_t::default();
        let mut soft = ffi::qs_softbits_t::default();
        // SAFETY: valid prober and NUL-terminated text; both outputs are writable for the call.
        let encoded =
            unsafe { ffi::qs_probe(self.ptr, text.as_ptr(), freq, radius, &mut out, &mut soft) };
        (encoded != 0).then_some(Probe {
            freq: out.freq_hz,
            start: out.start_s,
            sync_contrast: out.sync_contrast,
            data_contrast: out.data_contrast,
            sync_ok: out.sync_ok != 0,
            level: out.level,
            same: out.same != 0,
            soft: SoftBits::from_ffi(&soft),
        })
    }
}

impl Drop for Prober {
    fn drop(&mut self) {
        // SAFETY: created by qs_prober_new, freed once.
        unsafe { ffi::qs_prober_free(self.ptr) }
    }
}

// SAFETY: the prober has no thread affinity and every call goes through `&mut self`.
unsafe impl Send for Prober {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FtxDecoder, FtxEncoder};

    // One message starting 0.5 s into seeded Gaussian noise.
    fn slot(mode: FtxMode, text: &str, freq: f64, snr: f64) -> Vec<f32> {
        let len = (mode.decode_at() * 12_000.0) as usize;
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut uniform = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        let rms = 0.01;
        let mut samples: Vec<f32> = (0..len)
            .map(|_| {
                let (a, b) = (uniform().max(1e-12), uniform());
                (rms * (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()) as f32
            })
            .collect();
        let (tones, _) = FtxEncoder::tones(text, mode).unwrap();
        let wave = FtxEncoder::audio(&tones, mode, freq, 12_000.0);
        let gain = rms * (2.0_f64 * 2500.0 / 6000.0).sqrt() * 10.0_f64.powf(snr / 20.0);
        for (sample, v) in samples[6000..].iter_mut().zip(wave) {
            *sample += (gain * f64::from(v)) as f32;
        }
        samples
    }

    #[test]
    fn empty_load_invalidates_the_previous_slot() {
        for mode in [FtxMode::Ft8, FtxMode::Ft4] {
            let mut prober = Prober::new(mode).unwrap();
            let text = "CQ KD0TST DM79";
            assert!(prober.probe(text, 1000.0, 0.0).is_none());
            prober.load(&slot(mode, text, 1000.0, -12.0));
            assert!(prober.probe(text, f32::NAN, 0.0).is_none());
            assert!(prober.probe(text, 1000.0, f32::INFINITY).is_none());
            assert!(prober.probe(text, 1000.0, -1.0).is_none());
            assert!(prober.probe(text, 1000.0, 0.0).unwrap().same);
            prober.load(&[]);
            assert!(prober.probe(text, 1000.0, 0.0).is_none());
        }
    }

    #[test]
    fn probe_aligns_and_decodes_a_present_message_but_not_an_absent_one() {
        for mode in [FtxMode::Ft8, FtxMode::Ft4] {
            let samples = slot(mode, "CQ KD0TST DM79", 1000.0, -12.0);
            let mut prober = Prober::new(mode).unwrap();
            prober.load(&samples);
            let hit = prober.probe("CQ KD0TST DM79", 1002.0, 5.0).unwrap();
            assert!((hit.freq - 1000.0).abs() <= 1.0, "{mode}: {hit:?}");
            let symbol = if mode == FtxMode::Ft8 { 0.16 } else { 0.048 };
            assert!((hit.start - 0.5).abs() <= symbol / 4.0, "{mode}: {hit:?}");
            assert!(hit.sync_ok && hit.level == method::LDPC && hit.same, "{mode}: {hit:?}");
            assert!(hit.data_contrast > 3.0, "{mode}: {hit:?}");
            let soft = hit.soft.unwrap();
            assert!((soft.freq - hit.freq).abs() <= 1.0, "{mode}: {soft:?}");
            assert_eq!(soft.metrics[3].is_none(), mode == FtxMode::Ft4);
            assert_eq!(soft.forced.is_some(), mode == FtxMode::Ft4);
            if let Some(forced) = soft.forced {
                assert!(forced.level > 0 && forced.best_info[0] > 0.5, "{mode}: {forced:?}");
            }
            for metric in soft.metrics.iter().flatten() {
                assert!(metric.hard_errors <= 20 && metric.rescaled_decodes, "{mode}: {metric:?}");
                assert_eq!(metric.block_errors.iter().sum::<i32>(), metric.hard_errors);
                assert!(metric.best_info >= metric.info && metric.best_info > 0.5, "{mode}: {metric:?}");
            }

            let miss = prober.probe("CQ K1ABC FN42", 1800.0, 5.0).unwrap();
            assert!(!miss.same && miss.data_contrast < 2.0, "{mode}: {miss:?}");
            // Noise that passes the sync check still carries no information on the codeword.
            for metric in miss.soft.iter().flat_map(|s| s.metrics.iter().flatten()) {
                assert!(metric.best_info < 0.2 && !metric.rescaled_decodes, "{mode}: {metric:?}");
            }
            assert!(prober.probe("CQ <...> FN42", 1000.0, 5.0).is_none());
        }
    }

    #[test]
    fn traced_decode_reports_the_decoded_candidate_and_leaves_output_unchanged() {
        for mode in [FtxMode::Ft8, FtxMode::Ft4] {
            let samples = slot(mode, "CQ KD0TST DM79", 1000.0, -12.0);
            let plain = FtxDecoder::new(mode).decode(&samples, 3);
            let (rows, traces) = FtxDecoder::new(mode).decode_traced(&samples, 3);
            let text = |r: &[crate::Raw]| r.iter().map(|x| (x.text.clone(), x.freq)).collect::<Vec<_>>();
            assert_eq!(text(&rows), text(&plain), "{mode}");
            let first = traces
                .iter()
                .find(|t| t.output == 1)
                .unwrap_or_else(|| panic!("{mode}: no output candidate in {} traces", traces.len()));
            assert_eq!(first.text, "CQ KD0TST DM79");
            assert_eq!(first.stage, stage::DECODED);
            assert!((first.freq - 1000.0).abs() < 4.0, "{mode}: {first:?}");
            assert!(traces.iter().all(|t| t.stage == stage::DECODED || t.output == 0));
            assert_eq!(traces.iter().filter(|t| t.output == 1).count(), rows.len(), "{mode}");
        }
    }
}

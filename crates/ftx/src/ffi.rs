//! Hand-written bindings for Sources/FTX/qs_engine.h (QSO Studio's FT8/FT4 engine over ft8_lib).

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_float, c_int, c_void};

pub const QS_FT8: c_int = 0;
pub const QS_FT4: c_int = 1;
pub const QS_FT2: c_int = 2;
pub const QS_AP_HISTORY: c_int = 4;
pub const QS_MAX_TEXT: usize = 40;
#[allow(dead_code)]
pub const QS_FT8_TONES: usize = 79;
pub const QS_FT4_TONES: usize = 105;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct qs_decode_t {
    /// Decoded message, e.g. "CQ K1ABC FN42" (NUL-terminated).
    pub text: [c_char; QS_MAX_TEXT],
    /// Audio frequency of tone 0.
    pub freq_hz: c_float,
    /// Time offset from the slot start minus the nominal 0.5 s, seconds.
    pub dt: c_float,
    /// SNR in 2500 Hz, dB (WSJT-X convention).
    pub snr: c_int,
    /// Sync score of the candidate.
    pub score: c_int,
    pub ldpc_errors: c_int,
    /// 0 plain, 1 CQ, 2 own call, 3 both calls, 4 read-only history match.
    pub ap: c_int,
}

impl Default for qs_decode_t {
    fn default() -> Self {
        qs_decode_t {
            text: [0; QS_MAX_TEXT],
            freq_hz: 0.0,
            dt: 0.0,
            snr: 0,
            score: 0,
            ldpc_errors: 0,
            ap: 0,
        }
    }
}

/// Opaque decoder.
#[repr(C)]
pub struct qs_decoder_t {
    _private: [u8; 0],
}

/// One candidate of a search pass (Sources/FTX/qs_diag.h). Offline diagnostics only.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct qs_trace_t {
    pub pass: c_int,
    pub kind: c_int,
    pub rank: c_int,
    pub score: c_int,
    pub freq_hz: c_float,
    pub start_s: c_float,
    pub stage: c_int,
    pub method: c_int,
    pub gated: c_int,
    pub output: c_int,
    pub rejected: c_int,
    pub text: [c_char; QS_MAX_TEXT],
}

/// A known-message probe result (Sources/FTX/qs_diag.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct qs_probe_t {
    pub encoded: c_int,
    pub freq_hz: c_float,
    pub start_s: c_float,
    pub sync_contrast: c_float,
    pub data_contrast: c_float,
    pub sync_ok: c_int,
    pub level: c_int,
    pub same: c_int,
}

pub const QS_SOFT_METRICS: usize = 5;

/// Soft-bit quality against a probed message's codeword (Sources/FTX/qs_diag.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct qs_softbits_t {
    pub valid: c_int,
    pub freq_hz: c_float,
    pub start_s: c_float,
    pub hard_errors: [c_int; QS_SOFT_METRICS],
    pub block_errors: [[c_int; 3]; QS_SOFT_METRICS],
    pub info: [c_float; QS_SOFT_METRICS],
    pub best_scale: [c_float; QS_SOFT_METRICS],
    pub best_info: [c_float; QS_SOFT_METRICS],
    pub rescaled_decodes: [c_int; QS_SOFT_METRICS],
    pub forced_level: c_int,
    pub forced_info: [c_float; QS_SOFT_METRICS],
    pub forced_best_info: [c_float; QS_SOFT_METRICS],
}

/// Opaque known-message prober.
#[repr(C)]
pub struct qs_prober_t {
    _private: [u8; 0],
}

pub type qs_trace_fn = unsafe extern "C" fn(*mut c_void, *const qs_trace_t, c_int);

extern "C" {
    /// A decoder for 12000 Hz audio between f_min and f_max Hz.
    pub fn qs_decoder_new(protocol: c_int, f_min: c_float, f_max: c_float) -> *mut qs_decoder_t;
    pub fn qs_decoder_free(d: *mut qs_decoder_t);
    pub fn qs_decoder_set_supplemental(d: *mut qs_decoder_t);
    pub fn qs_decoder_clear_history(d: *mut qs_decoder_t);
    /// A-priori decoding: `mycall` enables weak messages to you (and weak CQs); `dxcall` (may be
    /// NULL or "") and `dx_freq` (<= 0: anywhere) add the station you're working.
    pub fn qs_set_ap(
        d: *mut qs_decoder_t,
        mycall: *const c_char,
        dxcall: *const c_char,
        dx_freq: c_float,
    );
    /// Also try the DX station's RR73, 73 and RRR near `dx_freq`. Call after `qs_set_ap`.
    pub fn qs_set_ap_closing(d: *mut qs_decoder_t, expected: c_int);
    /// Decodes one slot of 12000 Hz mono audio from the slot boundary. Returns the number of
    /// messages written to `out`.
    pub fn qs_decode(
        d: *mut qs_decoder_t,
        samples: *const c_float,
        n: c_int,
        depth: c_int,
        out: *mut qs_decode_t,
        max_out: c_int,
    ) -> c_int;
    pub fn qs_decode_with_progress(
        d: *mut qs_decoder_t,
        samples: *const c_float,
        n: c_int,
        depth: c_int,
        out: *mut qs_decode_t,
        max_out: c_int,
        progress: unsafe extern "C" fn(*mut c_void, *const qs_decode_t, c_int),
        context: *mut c_void,
    ) -> c_int;
    /// Encodes `text` to channel tones; writes the message as it will be received to
    /// `normalized` (QS_MAX_TEXT bytes). Returns the tone count, or a negative error.
    pub fn qs_encode(
        protocol: c_int,
        text: *const c_char,
        tones: *mut u8,
        normalized: *mut c_char,
    ) -> c_int;
    /// GFSK audio for `tones` at base frequency f0, amplitude 1. Returns the samples written.
    pub fn qs_synth(
        protocol: c_int,
        tones: *const u8,
        ntones: c_int,
        f0: c_float,
        sample_rate: c_int,
        out: *mut c_float,
        max_out: c_int,
    ) -> c_int;
    /// Reports every candidate after each search pass on the decoding thread. None removes it.
    pub fn qs_decoder_set_trace(d: *mut qs_decoder_t, trace: Option<qs_trace_fn>, context: *mut c_void);
    /// FT8 or FT4 known-message probes; NULL for another protocol or when out of memory.
    pub fn qs_prober_new(protocol: c_int) -> *mut qs_prober_t;
    pub fn qs_prober_free(p: *mut qs_prober_t);
    /// Takes one slot of 12000 Hz audio for the probes that follow.
    pub fn qs_prober_load(p: *mut qs_prober_t, samples: *const c_float, n: c_int);
    /// Aligns `text` near `freq_hz` ± `radius_hz` and runs the unassisted Deep attempts there.
    /// `soft` (may be NULL) receives the soft bits there against the message's codeword.
    pub fn qs_probe(
        p: *mut qs_prober_t,
        text: *const c_char,
        freq_hz: c_float,
        radius_hz: c_float,
        out: *mut qs_probe_t,
        soft: *mut qs_softbits_t,
    ) -> c_int;
    /// Remembers a full callsign so hashed references (<...>) to it can be resolved.
    pub fn qs_remember_call(call: *const c_char);
    /// 1 if standard (type 1/2) messages carry `call` in full (a standard base call, optionally
    /// /P or /R); 0 for a nonstandard call, which goes in full only in type 4 messages.
    pub fn qs_call_is_standard(call: *const c_char) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FtxEncoder, FtxMode};

    extern "C" {
        fn qs_osd174(
            llr: *const c_float,
            mask: *const u8,
            order2: c_int,
            cw: *mut u8,
            errors: *mut c_int,
            distance: *mut c_float,
        ) -> c_int;
    }

    #[test]
    fn osd_recovers_pairs_across_word_boundaries_and_respects_forced_bits() {
        // Invert the FT8 tone mapping to obtain an independent valid codeword.
        let (tones, _) = FtxEncoder::tones("CQ KD0TST DM79", FtxMode::Ft8).unwrap();
        let mut expected = [0u8; 174];
        let gray = [0, 1, 3, 2, 5, 6, 4, 7];
        let (symbols, _) = expected.as_chunks_mut::<3>();
        for (chunk, tone) in symbols
            .iter_mut()
            .zip(tones[7..36].iter().chain(&tones[43..72]))
        {
            let index = gray.iter().position(|x| x == tone).unwrap() as u8;
            *chunk = [index >> 2, (index >> 1) & 1, index & 1];
        }
        // Tied reliabilities leave the first 91 information columns in order.
        // Hard decisions on the parity bits are all correct.
        for (a, b) in [(63, 64), (22, 90), (76, 88)] {
            let mut llr = expected.map(|bit| if bit == 1 { 1.0 } else { -1.0 });
            llr[a] *= -1.0;
            llr[b] *= -1.0;
            for protected in [false, true] {
                let mut mask = [0u8; 77];
                mask[a] = u8::from(protected);
                let mut actual = [0u8; 174];
                let (mut errors, mut distance) = (0, 0.0);
                // SAFETY: qs_osd.h requires 174 finite weights and output bits,
                // a 77-bit mask, and writable integer and float outputs.
                let valid = unsafe {
                    qs_osd174(
                        llr.as_ptr(),
                        mask.as_ptr(),
                        76,
                        actual.as_mut_ptr(),
                        &mut errors,
                        &mut distance,
                    )
                };
                if protected {
                    assert_eq!(valid, 0);
                } else {
                    assert_eq!(valid, 1);
                    assert_eq!(actual, expected);
                    assert_eq!((errors, distance), (2, 2.0));
                }
            }
        }
    }
}

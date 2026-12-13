//! Hand-written bindings for Sources/FTX/qs_engine.h (QSO Studio's FT8/FT4 engine over ft8_lib).

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_float, c_int};

pub const QS_FT8: c_int = 0;
pub const QS_FT4: c_int = 1;
pub const QS_FT2_SYNTH: c_int = 2;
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
    /// 0: plain decode; 1: AP with CQ, 2: with your call, 3: with your call and theirs.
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

extern "C" {
    /// A decoder for 12000 Hz audio between f_min and f_max Hz.
    pub fn qs_decoder_new(protocol: c_int, f_min: c_float, f_max: c_float) -> *mut qs_decoder_t;
    pub fn qs_decoder_free(d: *mut qs_decoder_t);
    /// A-priori decoding: `mycall` enables weak messages to you (and weak CQs); `dxcall` (may be
    /// NULL or "") and `dx_freq` (<= 0: anywhere) add the station you're working.
    pub fn qs_set_ap(
        d: *mut qs_decoder_t,
        mycall: *const c_char,
        dxcall: *const c_char,
        dx_freq: c_float,
    );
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
    /// Remembers a full callsign so hashed references (<...>) to it can be resolved.
    pub fn qs_remember_call(call: *const c_char);
    /// 1 if standard (type 1/2) messages carry `call` in full (a standard base call, optionally
    /// /P or /R); 0 for a nonstandard call, which goes in full only in type 4 messages.
    pub fn qs_call_is_standard(call: *const c_char) -> c_int;
}

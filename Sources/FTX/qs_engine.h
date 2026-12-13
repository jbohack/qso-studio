// QSO Studio's FT8/FT4 engine: a thin layer over ft8_lib (MIT, see LICENSE-ft8_lib.txt) that
// decodes one receive slot, encodes a message to tones, and synthesizes the transmit audio.
#ifndef QS_ENGINE_H
#define QS_ENGINE_H

#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

enum { QS_FT8 = 0, QS_FT4 = 1 };
enum { QS_FT2_SYNTH = 2 }; ///< qs_synth only; FT2 decoding reuses FT4 at half speed.
enum { QS_MAX_TEXT = 40, QS_FT8_TONES = 79, QS_FT4_TONES = 105 };

typedef struct {
    char text[QS_MAX_TEXT]; ///< decoded message, e.g. "CQ K1ABC FN42"
    float freq_hz;          ///< audio frequency of tone 0
    float dt;               ///< time offset from the slot start minus the nominal 0.5 s, seconds
    int snr;                ///< SNR in 2500 Hz, dB (WSJT-X convention)
    int score;              ///< sync score of the candidate
    int ldpc_errors;
    int ap;                 ///< 0: plain decode; 1: AP with CQ, 2: with your call, 3: with your call and theirs
} qs_decode_t;

typedef struct qs_decoder qs_decoder_t;

/// A decoder for 12000 Hz audio between f_min and f_max Hz.
qs_decoder_t* qs_decoder_new(int protocol, float f_min, float f_max);
void qs_decoder_free(qs_decoder_t* d);

/// A-priori (AP) decoding, as WSJT-X does: what's known about messages worth hearing. `mycall`
/// enables decoding of weak messages to you (and weak CQs); `dxcall` (may be NULL or "") and
/// `dx_freq` (<= 0: anywhere) add the station you're working, near its frequency.
/// Both calls are also looked up first when hashed calls are resolved (by every decoder), so a
/// hash collision never turns a message to you into one to someone else.
void qs_set_ap(qs_decoder_t* d, const char* mycall, const char* dxcall, float dx_freq);

/// Decodes one slot: `samples` are 12000 Hz mono audio starting at the slot boundary. Returns the
/// number of messages written to `out` (strongest sync first, no duplicates). `depth` 1-3 trades
/// time for sensitivity (more candidates and LDPC iterations).
int qs_decode(qs_decoder_t* d, const float* samples, int n, int depth, qs_decode_t* out, int max_out);

/// Encodes `text` to channel tones (79 for FT8, 105 for FT4). Writes the message as it will be
/// received to `normalized` (QS_MAX_TEXT bytes). Returns the tone count, or a negative error.
int qs_encode(int protocol, const char* text, uint8_t* tones, char* normalized);

/// GFSK audio for `tones` at base frequency f0, amplitude 1. Returns the number of samples written
/// (at most max_out).
int qs_synth(int protocol, const uint8_t* tones, int ntones, float f0, int sample_rate, float* out, int max_out);

/// Remembers a full callsign so hashed references (<...>) to it can be resolved.
void qs_remember_call(const char* call);

/// 1 if standard messages (type 1/2) carry `call` in full: a standard base call, optionally with
/// /P or /R. Others (PJ4/K1ABC, YW18FIFA) go in full only in type 4 messages.
int qs_call_is_standard(const char* call);

#ifdef __cplusplus
}
#endif
#endif

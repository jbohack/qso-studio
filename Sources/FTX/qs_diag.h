// QSO Studio: offline FT8/FT4 decoder diagnostics. Candidate traces explain where a
// signal was lost, and the known-message probe checks a reference decode against the
// audio. Operation never sets a trace, so neither changes what the decoder reports.
#ifndef QS_DIAG_H
#define QS_DIAG_H

#include "qs_engine.h"

#ifdef __cplusplus
extern "C" {
#endif

/// How far one candidate got. Values only increase along the decode path.
enum {
    QS_STAGE_NONE = 0,     ///< not demodulated (no demodulator for this pass)
    QS_STAGE_SYNC = 1,     ///< the demodulator's Costas check failed
    QS_STAGE_DECODE = 2,   ///< synchronized, every attempted decode failed
    QS_STAGE_DECODED = 3,  ///< a validated message
};

/// The attempt that produced a candidate's message.
enum {
    QS_METHOD_NONE = 0, QS_METHOD_LDPC = 1, QS_METHOD_WATERFALL = 2, QS_METHOD_RETRY = 3,
    QS_METHOD_OSD = 4, QS_METHOD_AP = 5, QS_METHOD_RECOVER = 6, QS_METHOD_COHERENT = 7,
    QS_METHOD_DRIFT = 8, QS_METHOD_SYNC = 9,
};

/// Deeper attempts skipped by a budget or score gate (bit mask).
enum {
    QS_GATE_RANK = 1,      ///< beyond the candidates that get retries, OSD and AP
    QS_GATE_OSD_SCORE = 2, ///< sync score too low for OSD
    QS_GATE_REFINE = 4,    ///< beyond the candidates that get signal refinement
    QS_GATE_COHERENT = 8,  ///< FT4 sync score too low for the coherent retry
};

/// Search pass kinds.
enum { QS_PASS_ORDINARY = 0, QS_PASS_OVERLAP = 1, QS_PASS_ALIGNED = 2, QS_PASS_SYNC = 3 };

typedef struct {
    int pass;        ///< search pass index
    int kind;        ///< QS_PASS_*
    int rank;        ///< position in the pass's candidate list (strongest sync first)
    int score;       ///< waterfall sync score
    float freq_hz;   ///< tone-0 frequency handed to the demodulator
    float start_s;   ///< start handed to the demodulator, seconds from the start of the audio
    int stage;       ///< QS_STAGE_*
    int method;      ///< QS_METHOD_* when decoded
    int gated;       ///< QS_GATE_* bits
    int output;      ///< 1: a new output row, 2: a repeat of an earlier message, 0: none
    int rejected;    ///< codewords found but rejected by the message checks
    char text[QS_MAX_TEXT]; ///< the decoded message, else the last rejected one, else ""
} qs_trace_t;

/// Called on the decoding thread after each search pass with every candidate of that pass.
/// The callback must copy any rows it needs. NULL removes the trace.
typedef void (*qs_trace_fn)(void* context, const qs_trace_t* rows, int count);
void qs_decoder_set_trace(qs_decoder_t* d, qs_trace_fn trace, void* context);

/// Where a known message best matches the audio, and whether the demodulator decodes it there.
typedef struct {
    int encoded;          ///< 0 when the text cannot be encoded (e.g. an unresolved <...>)
    float freq_hz;        ///< tone-0 frequency of the best alignment
    float start_s;        ///< start of the transmission, seconds from the start of the audio
    float sync_contrast;  ///< expected-tone power over the mean of the other tones, Costas symbols
    float data_contrast;  ///< the same over the data symbols (about 1 when absent)
    int sync_ok;          ///< the demodulator's Costas check passed at that alignment
    int level;            ///< QS_METHOD_* of the first unaided attempt that decoded, else 0
    int same;             ///< that decode is the probed message
} qs_probe_t;

/// Soft-bit quality against the probed message's true codeword. Metrics: 0 single-symbol,
/// 1 two-symbol, 2 three-symbol (FT4: four-symbol), 3 normalized single-symbol (FT8 only;
/// FT4 reports -1 errors), 4 the mean of metrics 0 and 2.
enum { QS_SOFT_METRICS = 5 };
typedef struct {
    int valid;                         ///< the demodulator synchronized and measured soft bits
    float freq_hz;                     ///< where it synchronized: tone-0 frequency
    float start_s;                     ///< and start, as qs_probe_t
    int hard_errors[QS_SOFT_METRICS];  ///< wrong-sign bits of 174, or -1 if not measured
    int block_errors[QS_SOFT_METRICS][3]; ///< per data block between Costas arrays (FT8: 2)
    float info[QS_SOFT_METRICS];       ///< mean information per bit at the decoder's scale
    float best_scale[QS_SOFT_METRICS]; ///< the scale that maximizes it, knowing the codeword
    float best_info[QS_SOFT_METRICS];  ///< the information at that scale
    int rescaled_decodes[QS_SOFT_METRICS]; ///< LDPC finds the codeword at the best scale
    /// FT4 only: the same at exactly the probe's alignment, with no sync search. The method
    /// that decodes there (QS_METHOD_*, 0 none, -1 not measured), and the information.
    int forced_level;
    float forced_info[QS_SOFT_METRICS];
    float forced_best_info[QS_SOFT_METRICS];
} qs_softbits_t;

typedef struct qs_prober qs_prober_t;

/// FT8 or FT4 probes on 12000 Hz audio.
qs_prober_t* qs_prober_new(int protocol);
void qs_prober_free(qs_prober_t* p);
/// Takes one slot of audio. An empty load clears the previous slot.
void qs_prober_load(qs_prober_t* p, const float* samples, int n);
/// Searches the full start range and freq_hz ± radius_hz for `text`, then runs the
/// Deep unassisted decode attempts from that alignment. With `soft` (may be NULL), also
/// measures the soft bits there against the message's codeword. Returns 0 without
/// a loaded slot, otherwise `out->encoded`. Use a finite search range within 0..6000 Hz.
int qs_probe(qs_prober_t* p, const char* text, float freq_hz, float radius_hz, qs_probe_t* out,
             qs_softbits_t* soft);

#ifdef __cplusplus
}
#endif
#endif

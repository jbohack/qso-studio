// QSO Studio: WSJT-X-style FT4 demodulation of one candidate (see qs_ft4demod.c).
#ifndef QS_FT4DEMOD_H
#define QS_FT4DEMOD_H

#include <stdint.h>
#include <ft8/message.h>

typedef struct qs_ft4demod qs_ft4demod_t;

qs_ft4demod_t* qs_ft4demod_new(int ft2);
void qs_ft4demod_free(qs_ft4demod_t* d);

/// A demodulator for another thread that works on `parent`'s loaded slot (its own scratch).
qs_ft4demod_t* qs_ft4demod_new_worker(const qs_ft4demod_t* parent);

/// Takes up to 6.6 s of audio on the FT4 clock (6000 Hz for FT2, 12000 Hz for FT4) for the candidates that follow.
void qs_ft4demod_load(qs_ft4demod_t* d, const float* x, int n);

/// Demodulates the signal with tone 0 near f0 Hz starting near t0 s (from the start of the
/// audio): fine sync and soft bits. Returns 0 when the sync check fails.
int qs_ft4demod_prepare(qs_ft4demod_t* d, double f0, double t0);

/// Retry an FT4 candidate with frequency estimated at the coarse start.
int qs_ft4demod_prepare_fixed(qs_ft4demod_t* d, double f0, double t0);

/// Carrier estimate from the last successful synchronization.
double qs_ft4demod_frequency(const qs_ft4demod_t* d);

/// LDPC on the prepared signal. ap_bits/ap_mask (77 payload bits, may be NULL) are known bits
/// for AP decoding. On success fills msg (payload and hash), the hard errors among the non-AP
/// bits, and the refined frequency and start time; returns 1.
int qs_ft4demod_try(qs_ft4demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out);

/// Higher likelihood scale on the single- and four-symbol metrics.
int qs_ft4demod_retry(const qs_ft4demod_t* d, int iters, ftx_message_t* msg);

/// Ordered-statistics decoding of the prepared signal (after try fails): order 1, and order 2
/// over the `order2` least reliable bits. Also returns the weighted distance (dmin) to judge it.
int qs_ft4demod_try_osd(qs_ft4demod_t* d, int order2, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, float* dmin);

/// Coherent Deep retry on prepared FT4 symbols. Returns 1 for LDPC, 2 for OSD, 0 on failure.
int qs_ft4demod_try_coherent(const qs_ft4demod_t* d, int iters, int osd, ftx_message_t* msg);

/// Deep retry with LDPC-assisted ordered statistics. Requires successful preparation.
int qs_ft4demod_recover(const qs_ft4demod_t* d, ftx_message_t* msg);

/// Diagnostics: the 174 soft bits (positive: bit 1, after the FT4 scrambling) of the last
/// successful prepare. Metric 0 single-symbol, 1 two-symbol, 2 four-symbol.
const float* qs_ft4demod_metrics(const qs_ft4demod_t* d, int metric);
/// Diagnostics: prepare at exactly this tone-0 frequency and ramp start, with no search or
/// sync check.
int qs_ft4demod_prepare_at(qs_ft4demod_t* d, double f0, double t0);
/// Diagnostics: tone-0 frequency (Hz) and start of the ramp symbol (s) of the last prepare.
void qs_ft4demod_position(const qs_ft4demod_t* d, double* freq, double* start);

#endif

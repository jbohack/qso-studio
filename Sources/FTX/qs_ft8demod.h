// QSO Studio: WSJT-X-style FT8 demodulation of one candidate (see qs_ft8demod.c).
#ifndef QS_FT8DEMOD_H
#define QS_FT8DEMOD_H

#include <stdint.h>
#include <ft8/message.h>

typedef struct qs_ft8demod qs_ft8demod_t;

qs_ft8demod_t* qs_ft8demod_new(void);
void qs_ft8demod_free(qs_ft8demod_t* d);

/// A demodulator for another thread that works on `parent`'s loaded slot (its own scratch).
qs_ft8demod_t* qs_ft8demod_new_worker(const qs_ft8demod_t* parent);

/// Takes the slot's audio (12000 Hz, up to 16 s) for the candidates that follow.
void qs_ft8demod_load(qs_ft8demod_t* d, const float* x, int n);

/// Demodulates the signal with tone 0 near f0 Hz starting near t0 s (from the start of the
/// audio): fine sync and soft bits. Returns 0 when it doesn't look like an FT8 signal.
int qs_ft8demod_prepare(qs_ft8demod_t* d, double f0, double t0);

/// LDPC on the prepared signal. ap_bits/ap_mask (77 payload bits, may be NULL) are known bits
/// for AP decoding. On success fills msg (payload and hash), the hard errors among the non-AP
/// bits, and the refined frequency and start time; returns 1.
int qs_ft8demod_try(qs_ft8demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out);

/// Retry an unassisted decode at a higher likelihood scale after the standard attempts fail.
int qs_ft8demod_retry(const qs_ft8demod_t* d, int iters, ftx_message_t* msg);

/// Refine frequency and time from the phase of each seven-symbol sync block.
/// Returns 1 on ordinary LDPC success, 2 if the extended search needs message validation.
int qs_ft8demod_try_coherent(qs_ft8demod_t* d, int iters, int recover, ftx_message_t* msg);

/// After prepare, even if flat sync failed, try linear drift correction and
/// unassisted LDPC + CRC. On success midpoint is the center-time tone-0 Hz.
int qs_ft8demod_try_drift(qs_ft8demod_t* d, int iters, ftx_message_t* msg, double* midpoint);

/// Ordered-statistics decoding of the prepared signal (after try fails): order 1, and order 2
/// over the `order2` least reliable bits. Also returns the weighted distance (dmin) to judge it.
int qs_ft8demod_try_osd(qs_ft8demod_t* d, int order2, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, float* dmin);

/// Check a marginal FT8 OSD winner against the last prepared signal.
int qs_ft8demod_confirm_osd(const qs_ft8demod_t* d, const ftx_message_t* msg, int hard_errors, float distance);

/// Retry with LDPC-assisted ordered statistics. Requires successful preparation.
int qs_ft8demod_recover(const qs_ft8demod_t* d, ftx_message_t* msg);

/// Diagnostics: the 174 soft bits (positive: bit 1) of the last successful prepare.
/// Metric 0 single-symbol, 1 two-symbol, 2 three-symbol, 3 normalized single-symbol.
const float* qs_ft8demod_metrics(const qs_ft8demod_t* d, int metric);
/// Diagnostics: tone-0 frequency (Hz) and start (s) where the last prepare synchronized.
void qs_ft8demod_position(const qs_ft8demod_t* d, double* freq, double* start);

#endif

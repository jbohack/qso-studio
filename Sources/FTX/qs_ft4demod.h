// QSO Studio: WSJT-X-style FT4 demodulation of one candidate (see qs_ft4demod.c).
#ifndef QS_FT4DEMOD_H
#define QS_FT4DEMOD_H

#include <stdint.h>
#include <ft8/message.h>

typedef struct qs_ft4demod qs_ft4demod_t;

qs_ft4demod_t* qs_ft4demod_new(void);
void qs_ft4demod_free(qs_ft4demod_t* d);

/// A demodulator for another thread that works on `parent`'s loaded slot (its own scratch).
qs_ft4demod_t* qs_ft4demod_new_worker(const qs_ft4demod_t* parent);

/// Takes the slot's audio (12000 Hz, up to 6.3 s) for the candidates that follow.
void qs_ft4demod_load(qs_ft4demod_t* d, const float* x, int n);

/// Demodulates the signal with tone 0 near f0 Hz starting near t0 s (from the start of the
/// audio): fine sync and soft bits. Returns 0 when it doesn't look like an FT8 signal.
int qs_ft4demod_prepare(qs_ft4demod_t* d, double f0, double t0);

/// LDPC on the prepared signal. ap_bits/ap_mask (77 payload bits, may be NULL) are known bits
/// for AP decoding. On success fills msg (payload and hash), the hard errors among the non-AP
/// bits, and the refined frequency and start time; returns 1.
int qs_ft4demod_try(qs_ft4demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out);

/// Ordered-statistics decoding of the prepared signal (after try fails): order 1, and order 2
/// over the `order2` least reliable bits. Also returns the weighted distance (dmin) to judge it.
int qs_ft4demod_try_osd(qs_ft4demod_t* d, int order2, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, float* dmin);

#endif

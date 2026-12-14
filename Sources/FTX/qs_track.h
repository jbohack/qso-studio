// Targeted FT8/FT4 demodulation on the existing 32-sample symbol grids.
#ifndef QS_TRACK_H
#define QS_TRACK_H

#include <fft/kiss_fft.h>
#include "qs_ft8demod.h"
#include "qs_ft4demod.h"

// Borrow the current slot at baseband until the next demodulator use.
// f0 is updated to the actual mixing frequency and n counts complex samples.
const kiss_fft_cpx* qs_ft4demod_track(qs_ft4demod_t* d, double* f0, int* n);
const kiss_fft_cpx* qs_ft8demod_track(qs_ft8demod_t* d, double* f0, int* n);

typedef enum { QS_TRACK_PAIR, QS_TRACK_TX, QS_TRACK_CQ } qs_track_hint_t;

// On success, update the tone-zero frequency (Hz) and start (seconds).
int qs_ft4_sync_decode(const kiss_fft_cpx* samples, int n, double* freq, double* start, ftx_message_t* msg,
                       int* synced);
int qs_track_decode(const kiss_fft_cpx* samples, int n, int ft4, const uint8_t* bits,
                    qs_track_hint_t hint, double* freq, double* start, ftx_message_t* msg);

#endif

// QSO Studio: complex and real FFTs for the decoder's hot paths, four lanes at a time (see qs_fft.c).
#ifndef QS_FFT_H
#define QS_FFT_H

#include <fft/kiss_fft.h>

typedef struct qs_fft qs_fft_t;

/// A plan for n complex points; n must be a multiple of 4 (NULL otherwise, or out of memory).
/// Same definition and scaling as kiss_fft. The plan holds its own scratch: one thread at a time.
qs_fft_t* qs_fft_new(int n, int inverse);
void qs_fft_free(qs_fft_t* p);
/// `out` may be the same array as `in`.
void qs_fft(qs_fft_t* p, const kiss_fft_cpx* in, kiss_fft_cpx* out);

/// A forward plan for n real samples; n must be a multiple of 8. Same output as kiss_fftr.
qs_fft_t* qs_rfft_new(int n);
/// Writes bins 0 to n/2.
void qs_rfft(qs_fft_t* p, const float* in, kiss_fft_cpx* out);

#endif

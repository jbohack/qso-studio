#ifndef _INCLUDE_LDPC_H_
#define _INCLUDE_LDPC_H_

#include <stdint.h>
#include "constants.h"

#ifdef __cplusplus
extern "C"
{
#endif

// codeword is 174 log-likelihoods.
// plain is a return value, 174 ints, to be 0 or 1.
// iters is how hard to try.
// ok == 87 means success.
void ldpc_decode(float codeword[], int max_iters, uint8_t plain[], int* ok);

// If non-null, reliability accumulates the posterior log likelihood at each iteration.
// The caller provides 174 zeroed floats.
void bp_decode_soft(const float codeword[], int max_iters, uint8_t plain[], int* ok, float* reliability);
// Summed reliability and minimum errors at each requested positive round count.
typedef struct {
    int rounds;
    int errors;
    float reliability[FTX_LDPC_N];
} bp_soft_prefix_t;

// The caller sets the round counts in increasing order. One BP run fills all results.
void bp_decode_soft_prefixes(const float codeword[], bp_soft_prefix_t* prefixes, int count);
void bp_decode(float codeword[], int max_iters, uint8_t plain[], int* ok);

// Count errors outside the AP mask. Reject a whole-message guess if the
// original payload signs disagree, even when the CRC and parity look good.
int ftx_check_received(const float* received, const uint8_t* plain, const uint8_t* ap_mask, int* hard_errors);

// QSO Studio: decodes up to BP_LANES independent codewords in step, each exactly as bp_decode
// would. `accept` sees the converged ones in order. Returns the first lane it takes, or -1, so
// the result is the same as trying them one after another.
enum { BP_LANES = 4 };
typedef int (*bp_accept_fn)(void* context, int lane, const uint8_t plain[FTX_LDPC_N]);
int bp_decode_batch(const float* const codewords[], int count, int max_iters, bp_accept_fn accept, void* context);

#ifdef __cplusplus
}
#endif

#endif // _INCLUDE_LDPC_H_

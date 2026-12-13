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

#ifdef __cplusplus
}
#endif

#endif // _INCLUDE_LDPC_H_

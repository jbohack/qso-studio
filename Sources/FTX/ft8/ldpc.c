//
// LDPC decoder for FT8.
//
// given a 174-bit codeword as an array of log-likelihood of zero,
// return a 174-bit corrected codeword, or zero-length array.
// last 87 bits are the (systematic) plain-text.
// this is an implementation of the sum-product algorithm
// from Sarah Johnson's Iterative Error Correction book.
// codeword[i] = log ( P(x=0) / P(x=1) )
//

#include "ldpc.h"
#include "constants.h"
#include "../qs_port.h"

#include <stdio.h>
#include <math.h>
#include <stdlib.h>
#include <stdbool.h>
#include <string.h>

static int ldpc_check(uint8_t codeword[]);
static inline float fast_tanh(float x);
static inline float fast_atanh(float x);

// codeword is 174 log-likelihoods.
// plain is a return value, 174 ints, to be 0 or 1.
// max_iters is how hard to try.
// ok == 87 means success.
void ldpc_decode(float codeword[], int max_iters, uint8_t plain[], int* ok)
{
    float m[FTX_LDPC_M][FTX_LDPC_N]; // ~60 kB
    float e[FTX_LDPC_M][FTX_LDPC_N]; // ~60 kB
    int min_errors = FTX_LDPC_M;

    for (int j = 0; j < FTX_LDPC_M; j++)
    {
        for (int i = 0; i < FTX_LDPC_N; i++)
        {
            m[j][i] = codeword[i];
            e[j][i] = 0.0f;
        }
    }

    for (int iter = 0; iter < max_iters; iter++)
    {
        for (int j = 0; j < FTX_LDPC_M; j++)
        {
            for (int ii1 = 0; ii1 < kFTX_LDPC_Num_rows[j]; ii1++)
            {
                int i1 = kFTX_LDPC_Nm[j][ii1] - 1;
                float a = 1.0f;
                for (int ii2 = 0; ii2 < kFTX_LDPC_Num_rows[j]; ii2++)
                {
                    int i2 = kFTX_LDPC_Nm[j][ii2] - 1;
                    if (i2 != i1)
                    {
                        a *= fast_tanh(-m[j][i2] / 2.0f);
                    }
                }
                e[j][i1] = -2.0f * fast_atanh(a);
            }
        }

        for (int i = 0; i < FTX_LDPC_N; i++)
        {
            float l = codeword[i];
            for (int j = 0; j < 3; j++)
                l += e[kFTX_LDPC_Mn[i][j] - 1][i];
            plain[i] = (l > 0) ? 1 : 0;
        }

        int errors = ldpc_check(plain);

        if (errors < min_errors)
        {
            // Update the current best result
            min_errors = errors;

            if (errors == 0)
            {
                break; // Found a perfect answer
            }
        }

        for (int i = 0; i < FTX_LDPC_N; i++)
        {
            for (int ji1 = 0; ji1 < 3; ji1++)
            {
                int j1 = kFTX_LDPC_Mn[i][ji1] - 1;
                float l = codeword[i];
                for (int ji2 = 0; ji2 < 3; ji2++)
                {
                    if (ji1 != ji2)
                    {
                        int j2 = kFTX_LDPC_Mn[i][ji2] - 1;
                        l += e[j2][i];
                    }
                }
                m[j1][i] = l;
            }
        }
    }

    *ok = min_errors;
}

//
// does a 174-bit codeword pass the FT8's LDPC parity checks?
// returns the number of parity errors.
// 0 means total success.
//
static int ldpc_check(uint8_t codeword[])
{
    int errors = 0;

    for (int m = 0; m < FTX_LDPC_M; ++m)
    {
        const uint8_t* bits = kFTX_LDPC_Nm[m];
        // Every row has at least six edges. Zero marks a missing seventh.
        uint8_t x = codeword[bits[0] - 1] ^ codeword[bits[1] - 1]
                  ^ codeword[bits[2] - 1] ^ codeword[bits[3] - 1]
                  ^ codeword[bits[4] - 1] ^ codeword[bits[5] - 1];
        if (bits[6]) x ^= codeword[bits[6] - 1];
        errors += x != 0;
    }
    return errors;
}

// Each bit has three edges. The parity matrix is identical for every
// candidate, so build this map once for all decoder threads.
static uint16_t check_edges[FTX_LDPC_M][7];
static qs_once_t edges_once = QS_ONCE_INIT;

static void init_check_edges(void)
{
    for (int m = 0; m < FTX_LDPC_M; ++m)
    {
        for (int i = 0; i < kFTX_LDPC_Num_rows[m]; ++i)
        {
            const int n = kFTX_LDPC_Nm[m][i] - 1;
            const uint8_t* checks = kFTX_LDPC_Mn[n];
            const int slot = checks[0] == m + 1 ? 0 : (checks[1] == m + 1 ? 1 : 2);
            check_edges[m][i] = 3 * n + slot;
        }
    }
}

void bp_decode(float codeword[], int max_iters, uint8_t plain[], int* ok)
{
    bp_decode_soft(codeword, max_iters, plain, ok, NULL);
}

// Blend early belief propagation estimates to rank the information bits for
// OSD. Later iterations can be dominated by a small trapping set.
static void bp_decode_impl(const float codeword[], int max_iters, uint8_t plain[], int* ok, float* reliability,
                           bp_soft_prefix_t* prefixes, int count)
{
    float check_to_bit[FTX_LDPC_N * 3] = { 0 };

    int min_errors = FTX_LDPC_M;
    int last_errors = FTX_LDPC_M, stalled = 0;
    int saved = 0;

    for (int iter = 0; iter < max_iters; ++iter)
    {
        // Do a hard decision guess (all incoming messages are zero in iter 0).
        int plain_sum = 0;
        for (int n = 0; n < FTX_LDPC_N; ++n)
        {
            const float* incoming = &check_to_bit[3 * n];
            float estimate = codeword[n] + incoming[0] + incoming[1] + incoming[2];
            if (reliability) reliability[n] += estimate;
            plain[n] = (estimate > 0) ? 1 : 0;
            plain_sum += plain[n];
        }

        if (plain_sum == 0)
        {
            // message converged to all-zeros, which is prohibited
            break;
        }

        // Check to see if we have a codeword (check before we do any iter)
        int errors = ldpc_check(plain);

        // QSO Studio: WSJT-X's early stop. Give up once the unsatisfied parity checks haven't
        // gone down for 5 iterations (after the 10th), with more than 15 still failing.
        if (iter > 0)
        {
            if (errors < last_errors) stalled = 0;
            else ++stalled;
            if (stalled >= 5 && iter >= 10 && errors > 15)
            {
                if (errors < min_errors) min_errors = errors;
                break;
            }
        }
        last_errors = errors;

        if (errors < min_errors)
        {
            // we have a better guess - update the result
            min_errors = errors;

            if (errors == 0)
            {
                break; // Found a perfect answer
            }
        }

        if (saved < count && prefixes[saved].rounds == iter + 1) {
            memcpy(prefixes[saved].reliability, reliability, sizeof(prefixes[saved].reliability));
            prefixes[saved++].errors = min_errors;
        }
        // No next hard decision will consume the last round's messages.
        if (iter + 1 == max_iters) break;

        float bit_to_check[FTX_LDPC_N * 3];
        if (iter == 0)
        {
            qs_once(&edges_once, init_check_edges);

            // All three outgoing messages are equal in the first round.
            for (int n = 0; n < FTX_LDPC_N; ++n)
            {
                const float message = fast_tanh(-codeword[n] * 0.5f);
                float* outgoing = &bit_to_check[3 * n];
                outgoing[0] = outgoing[1] = outgoing[2] = message;
            }
        }
        else
        {
            // Use the other two incoming messages for each outgoing edge.
            // Finish this pass before updating the incoming messages.
            for (int n = 0; n < FTX_LDPC_N; ++n)
            {
                const float l = codeword[n];
                const float* incoming = &check_to_bit[3 * n];
                float* outgoing = &bit_to_check[3 * n];
                const float a = incoming[0];
                const float b = incoming[1];
                const float c = incoming[2];
                outgoing[0] = -(l + b + c) * 0.5f;
                outgoing[1] = -(l + a + c) * 0.5f;
                outgoing[2] = -(l + a + b) * 0.5f;
            }
            for (int e = 0; e < 3 * FTX_LDPC_N; ++e)
                bit_to_check[e] = fast_tanh(bit_to_check[e]);
        }

        for (int m = 0; m < FTX_LDPC_M; ++m)
        {
            const uint16_t* edges = check_edges[m];
            // FT8/FT4 parity checks connect to six or seven bits.
            const bool has_seventh_edge = kFTX_LDPC_Num_rows[m] == 7;
            const float a = bit_to_check[edges[0]];
            const float b = bit_to_check[edges[1]];
            const float c = bit_to_check[edges[2]];
            const float d = bit_to_check[edges[3]];
            const float e = bit_to_check[edges[4]];
            const float f = bit_to_check[edges[5]];
            const float g = has_seventh_edge ? bit_to_check[edges[6]] : 1.0f;
            // Each outgoing message excludes its own edge. Keep the product
            // in row order to preserve the original rounding.
            const float ab = a * b;
            const float abc = ab * c;
            const float abcd = abc * d;
            const float abcde = abcd * e;
            check_to_bit[edges[0]] = b * c * d * e * f * g;
            check_to_bit[edges[1]] = a * c * d * e * f * g;
            check_to_bit[edges[2]] = ab * d * e * f * g;
            check_to_bit[edges[3]] = abc * e * f * g;
            check_to_bit[edges[4]] = abcd * f * g;
            check_to_bit[edges[5]] = abcde * g;
            if (has_seventh_edge)
            {
                check_to_bit[edges[6]] = abcde * f;
            }
        }
        // Keep the nonlinear arithmetic contiguous for vectorization.
        for (int e = 0; e < 3 * FTX_LDPC_N; ++e)
            check_to_bit[e] = -2.0f * fast_atanh(check_to_bit[e]);
    }

    // On convergence or a stall, all later prefixes would stop here too.
    while (saved < count) {
        memcpy(prefixes[saved].reliability, reliability, sizeof(prefixes[saved].reliability));
        prefixes[saved++].errors = min_errors;
    }
    *ok = min_errors;
}

void bp_decode_soft(const float codeword[], int max_iters, uint8_t plain[], int* ok, float* reliability)
{
    bp_decode_impl(codeword, max_iters, plain, ok, reliability, NULL, 0);
}

void bp_decode_soft_prefixes(const float codeword[], bp_soft_prefix_t* prefixes, int count)
{
    if (count <= 0) return;
    uint8_t plain[FTX_LDPC_N];
    float reliability[FTX_LDPC_N] = { 0 };
    int errors;
    bp_decode_impl(codeword, prefixes[count - 1].rounds, plain, &errors, reliability, prefixes, count);
}

// Ideas for approximating tanh/atanh:
// * https://varietyofsound.wordpress.com/2011/02/14/efficient-tanh-computation-using-lamberts-continued-fraction/
// * http://functions.wolfram.com/ElementaryFunctions/ArcTanh/10/0001/
// * https://mathr.co.uk/blog/2017-09-06_approximating_hyperbolic_tangent.html
// * https://math.stackexchange.com/a/446411

static inline float fast_tanh(float x)
{
    float x2 = x * x;
    // float a = x * (135135.0f + x2 * (17325.0f + x2 * (378.0f + x2)));
    // float b = 135135.0f + x2 * (62370.0f + x2 * (3150.0f + x2 * 28.0f));
    // float a = x * (10395.0f + x2 * (1260.0f + x2 * 21.0f));
    // float b = 10395.0f + x2 * (4725.0f + x2 * (210.0f + x2));
    float a = x * (945.0f + x2 * (105.0f + x2));
    float b = 945.0f + x2 * (420.0f + x2 * 15.0f);
    // Apply saturation after the polynomial so the compiler can
    // evaluate a batch of bounded decoder messages in parallel.
    float result = a / b;
    if (x < -4.97f) result = -1.0f;
    if (x > 4.97f) result = 1.0f;
    return result;
}

static inline float fast_atanh(float x)
{
    float x2 = x * x;
    // float a = x * (-15015.0f + x2 * (19250.0f + x2 * (-5943.0f + x2 * 256.0f)));
    // float b = (-15015.0f + x2 * (24255.0f + x2 * (-11025.0f + x2 * 1225.0f)));
    // float a = x * (-1155.0f + x2 * (1190.0f + x2 * -231.0f));
    // float b = (-1155.0f + x2 * (1575.0f + x2 * (-525.0f + x2 * 25.0f)));
    float a = x * (945.0f + x2 * (-735.0f + x2 * 64.0f));
    float b = (945.0f + x2 * (-1050.0f + x2 * 225.0f));
    return a / b;
}

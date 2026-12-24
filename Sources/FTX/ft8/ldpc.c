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
#include "../qs_simd.h"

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
// The same with every row seven long, so batched decoding needs no branches: a row of six gets
// the spare edge or bit past the end, whose message is always 1 and whose value is always 0.
static uint16_t even_edges[FTX_LDPC_M][7];
static uint8_t even_bits[FTX_LDPC_M][7];
static qs_once_t edges_once = QS_ONCE_INIT;

static void init_check_edges(void)
{
    for (int m = 0; m < FTX_LDPC_M; ++m)
    {
        for (int i = 0; i < 7; ++i)
        {
            const uint8_t bit = kFTX_LDPC_Nm[m][i];
            even_edges[m][i] = 3 * FTX_LDPC_N;
            even_bits[m][i] = bit ? bit - 1 : FTX_LDPC_N;
        }
        for (int i = 0; i < kFTX_LDPC_Num_rows[m]; ++i)
        {
            const int n = kFTX_LDPC_Nm[m][i] - 1;
            const uint8_t* checks = kFTX_LDPC_Mn[n];
            const int slot = checks[0] == m + 1 ? 0 : (checks[1] == m + 1 ? 1 : 2);
            check_edges[m][i] = even_edges[m][i] = 3 * n + slot;
        }
    }
}

void bp_decode(float codeword[], int max_iters, uint8_t plain[], int* ok)
{
    bp_decode_soft(codeword, max_iters, plain, ok, NULL);
}

int ftx_check_received(const float* received, const uint8_t* plain, const uint8_t* ap_mask, int* hard_errors)
{
    int errors = 0, assumed = 0, disagreements = 0;
    for (int i = 0; i < FTX_LDPC_N; ++i) {
        const int wrong = (received[i] > 0) != (plain[i] != 0);
        if (ap_mask && i < 77 && ap_mask[i]) {
            ++assumed;
            disagreements += wrong;
        } else {
            errors += wrong;
        }
    }
    *hard_errors = errors;
    // A closing must meet the original 36/97 error limit on the CRC and
    // parity, and independently the same error rate on the supplied bits.
    enum { MAX_ERRORS = 36, MAX_PAYLOAD_ERRORS = 77 * MAX_ERRORS / (FTX_LDPC_N - 77) };
    return assumed != 77 || (errors <= MAX_ERRORS && disagreements <= MAX_PAYLOAD_ERRORS);
}

// fast_tanh(-x / 2) and -2 fast_atanh(x), one codeword per lane, with the factors folded into the
// coefficients. The first passes 1 near the input where fast_tanh cuts off, so limiting the
// result does the same.
static inline qs_v4 v4_tanh_half(qs_v4 x)
{
    const qs_v4 x2 = v4_mul(x, x);
    const qs_v4 a = v4_mul(x, v4_add(v4_set1(-472.5f), v4_mul(x2, v4_add(v4_set1(-13.125f), v4_mul(x2, v4_set1(-0.03125f))))));
    const qs_v4 b = v4_add(v4_set1(945.0f), v4_mul(x2, v4_add(v4_set1(105.0f), v4_mul(x2, v4_set1(0.9375f)))));
    return v4_clamp1(v4_ratio(a, b));
}

static inline qs_v4 v4_message(qs_v4 x)
{
    const qs_v4 x2 = v4_mul(x, x);
    const qs_v4 a = v4_mul(x, v4_add(v4_set1(-1890.0f), v4_mul(x2, v4_add(v4_set1(1470.0f), v4_mul(x2, v4_set1(-128.0f))))));
    const qs_v4 b = v4_add(v4_set1(945.0f), v4_mul(x2, v4_add(v4_set1(-1050.0f), v4_mul(x2, v4_set1(225.0f)))));
    return v4_ratio(a, b);
}

// Blend early belief propagation estimates to rank the information bits for
// OSD. Later iterations can be dominated by a small trapping set.
// `state` holds the messages, the round and the early-stop counters, so decoding can start midway.
enum { EDGES = (FTX_LDPC_N * 3 + 3) & ~3 };       // three per bit, padded to whole vectors
typedef struct {
    float check_to_bit[EDGES];
    int iter, last_errors, stalled;
} bp_state_t;

static void bp_decode_impl(const float codeword[], int max_iters, uint8_t plain[], int* ok, float* reliability,
                           bp_soft_prefix_t* prefixes, int count, bp_state_t* state)
{
    float* check_to_bit = state->check_to_bit;

    int min_errors = FTX_LDPC_M;
    int last_errors = state->last_errors, stalled = state->stalled;
    int saved = 0;

    for (int iter = state->iter; iter < max_iters; ++iter)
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

        float bit_to_check[EDGES] = { 0 };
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
                outgoing[0] = l + b + c;
                outgoing[1] = l + a + c;
                outgoing[2] = l + a + b;
            }
            for (int e = 0; e < EDGES; e += 4)
                v4_store(bit_to_check + e, v4_tanh_half(v4_load(bit_to_check + e)));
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
        for (int e = 0; e < EDGES; e += 4)
            v4_store(check_to_bit + e, v4_message(v4_load(check_to_bit + e)));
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
    bp_state_t state = { { 0 }, 0, FTX_LDPC_M, 0 };
    bp_decode_impl(codeword, max_iters, plain, ok, reliability, NULL, 0, &state);
}

void bp_decode_soft_prefixes(const float codeword[], bp_soft_prefix_t* prefixes, int count)
{
    if (count <= 0) return;
    uint8_t plain[FTX_LDPC_N];
    float reliability[FTX_LDPC_N] = { 0 };
    int errors;
    bp_state_t state = { { 0 }, 0, FTX_LDPC_M, 0 };
    bp_decode_impl(codeword, prefixes[count - 1].rounds, plain, &errors, reliability, prefixes, count, &state);
}

// Most candidates are noise, and fail with every soft-bit metric in turn. Decoding the metrics
// side by side needs no shuffling: each edge's message is a vector with one lane per codeword.
int bp_decode_batch(const float* const codewords[], int count, int max_iters, bp_accept_fn accept, void* context)
{
    qs_v4 llr[FTX_LDPC_N], check_to_bit[FTX_LDPC_N * 3 + 1], bit_to_check[FTX_LDPC_N * 3 + 1];
    uint8_t bits[FTX_LDPC_N + 1];                   // hard decisions, one bit per lane
    uint8_t plain[BP_LANES][FTX_LDPC_N];
    int last_errors[BP_LANES], stalled[BP_LANES] = { 0 };
    bool done[BP_LANES], converged[BP_LANES] = { false };
    int next = 0;                                  // the first lane not yet judged

    if (count > BP_LANES) count = BP_LANES;
    if (count <= 0) return -1;
    qs_once(&edges_once, init_check_edges);
    for (int k = 0; k < BP_LANES; ++k)
    {
        done[k] = k >= count;
        last_errors[k] = FTX_LDPC_M;
    }
    for (int n = 0; n < FTX_LDPC_N; ++n)
    {
        float lane[BP_LANES];
        for (int k = 0; k < BP_LANES; ++k) lane[k] = codewords[k < count ? k : 0][n];
        llr[n] = v4_load(lane);
    }
    for (int e = 0; e < FTX_LDPC_N * 3; ++e) check_to_bit[e] = v4_set1(0);
    bit_to_check[FTX_LDPC_N * 3] = v4_set1(1.0f);
    bits[FTX_LDPC_N] = 0;

    for (int iter = 0; iter < max_iters; ++iter)
    {
        int any = 0;
        for (int n = 0; n < FTX_LDPC_N; ++n)
        {
            const qs_v4* in = &check_to_bit[3 * n];
            bits[n] = (uint8_t)v4_positive(v4_add(v4_add(llr[n], in[0]), v4_add(in[1], in[2])));
            any |= bits[n];
        }
        // One byte per lane counts its failed checks, at most 83.
        uint32_t failed = 0;
        for (int m = 0; m < FTX_LDPC_M; ++m)
        {
            const uint8_t* row = even_bits[m];
            const uint32_t x = bits[row[0]] ^ bits[row[1]] ^ bits[row[2]] ^ bits[row[3]]
                             ^ bits[row[4]] ^ bits[row[5]] ^ bits[row[6]];
            failed += (x & 1) | (x & 2) << 7 | (x & 4) << 14 | (x & 8) << 21;
        }
        int active = 0, errors_before[BP_LANES], stalled_before[BP_LANES];
        for (int k = 0; k < count; ++k)
        {
            if (done[k]) continue;
            errors_before[k] = last_errors[k];
            stalled_before[k] = stalled[k];
            const int errors = (int)(failed >> (8 * k) & 255);
            if (!(any >> k & 1)) { done[k] = true; continue; }      // the prohibited all-zero word
            // The same early stop as bp_decode.
            if (iter > 0)
            {
                stalled[k] = errors < last_errors[k] ? 0 : stalled[k] + 1;
                if (stalled[k] >= 5 && iter >= 10 && errors > 15) { done[k] = true; continue; }
            }
            last_errors[k] = errors;
            if (errors == 0)
            {
                done[k] = converged[k] = true;
                for (int n = 0; n < FTX_LDPC_N; ++n) plain[k][n] = bits[n] >> k & 1;
            }
            else ++active;
        }
        for (; next < count && done[next]; ++next)
            if (converged[next] && accept(context, next, plain[next])) return next;
        if (next == count) return -1;
        if (iter + 1 == max_iters) break;
        // Finish a lone survivor on its own: that costs half as much per round as four lanes.
        if (iter > 0 && active == 1)
        {
            int k = next;
            while (done[k]) ++k;
            bp_state_t state = { .check_to_bit = { 0 }, .iter = iter, .last_errors = errors_before[k], .stalled = stalled_before[k] };
            for (int e = 0; e < FTX_LDPC_N * 3; ++e)
            {
                float lane[BP_LANES];
                v4_store(lane, check_to_bit[e]);
                state.check_to_bit[e] = lane[k];
            }
            int errors;
            bp_decode_impl(codewords[k], max_iters, plain[k], &errors, NULL, NULL, 0, &state);
            done[k] = true;
            converged[k] = errors == 0;
            break;
        }

        if (iter == 0)
        {
            for (int n = 0; n < FTX_LDPC_N; ++n)
            {
                qs_v4* out = &bit_to_check[3 * n];
                out[0] = out[1] = out[2] = v4_tanh_half(llr[n]);
            }
        }
        else
        {
            for (int n = 0; n < FTX_LDPC_N; ++n)
            {
                const qs_v4* in = &check_to_bit[3 * n];
                qs_v4* out = &bit_to_check[3 * n];
                const qs_v4 a = v4_add(llr[n], in[0]), bc = v4_add(in[1], in[2]);
                out[0] = v4_tanh_half(v4_add(llr[n], bc));
                out[1] = v4_tanh_half(v4_add(a, in[2]));
                out[2] = v4_tanh_half(v4_add(a, in[1]));
            }
        }
        for (int m = 0; m < FTX_LDPC_M; ++m)
        {
            // Each edge's message is the product of the other edges.
            const uint16_t* edges = even_edges[m];
            const qs_v4 a = bit_to_check[edges[0]], b = bit_to_check[edges[1]], c = bit_to_check[edges[2]];
            const qs_v4 d = bit_to_check[edges[3]], e = bit_to_check[edges[4]], f = bit_to_check[edges[5]];
            const qs_v4 g = bit_to_check[edges[6]];
            const qs_v4 ab = v4_mul(a, b), cd = v4_mul(c, d), ef = v4_mul(e, f);
            const qs_v4 abg = v4_mul(ab, g), cdef = v4_mul(cd, ef), efg = v4_mul(ef, g);
            const qs_v4 abcdg = v4_mul(abg, cd), abefg = v4_mul(ab, efg), cdefg = v4_mul(cdef, g);
            check_to_bit[edges[0]] = v4_message(v4_mul(b, cdefg));
            check_to_bit[edges[1]] = v4_message(v4_mul(a, cdefg));
            check_to_bit[edges[2]] = v4_message(v4_mul(d, abefg));
            check_to_bit[edges[3]] = v4_message(v4_mul(c, abefg));
            check_to_bit[edges[4]] = v4_message(v4_mul(f, abcdg));
            check_to_bit[edges[5]] = v4_message(v4_mul(e, abcdg));
            check_to_bit[edges[6]] = v4_message(v4_mul(ab, cdef));
        }
    }
    // The rounds ran out for the remaining lanes. Judge any converged ones behind them.
    for (; next < count; ++next)
        if (converged[next] && accept(context, next, plain[next])) return next;
    return -1;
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

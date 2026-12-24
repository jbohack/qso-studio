// QSO Studio: ordered-statistics decoding (OSD) of the (174,91) LDPC code, as WSJT-X's osd174_91
// does at its deeper decoding depths. When belief propagation gives up on a damaged signal (a
// neighbour on top of it, a fade, QRM), OSD takes the 91 most reliable bits as the message,
// re-encodes, and tries flipping the least certain of them. Check the 14-bit CRC only on
// the closest codeword. Searching farther alternatives for a passing CRC admits noise.
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <float.h>
#include <ft8/constants.h>
#include <ft8/crc.h>
#include "qs_osd.h"
#include <ft8/ldpc.h>
#include "qs_port.h"

enum { N = FTX_LDPC_N, K = FTX_LDPC_K, W = 3 };            // 174 bits in 3 64-bit words

typedef struct { uint64_t w[W]; } row_t;

static inline int getb(const row_t* r, int i) { return (int)((r->w[i >> 6] >> (i & 63)) & 1u); }
static inline void setb(row_t* r, int i) { r->w[i >> 6] |= (uint64_t)1 << (i & 63); }
static inline void xorr(row_t* a, const row_t* b) { for (int k = 0; k < W; ++k) a->w[k] ^= b->w[k]; }

/// The systematic generator: row j (message bit j) is e_j followed by its parity contributions.
static row_t g_gen[K];
static qs_once_t g_once = QS_ONCE_INIT;

static uint16_t crc_syndrome(uint8_t packed[FTX_LDPC_K_BYTES])
{
    const uint16_t received = ftx_extract_crc(packed);
    packed[9] &= 0xF8;
    packed[10] = 0;
    return received ^ ftx_compute_crc(packed, 96 - 14);
}

static void init_gen(void)
{
    memset(g_gen, 0, sizeof g_gen);
    for (int j = 0; j < K; ++j) {
        setb(&g_gen[j], j);
        // The high 18 bits of the last word are spare. Store the 14-bit
        // syndrome so each Gaussian-elimination XOR also updates the CRC.
        uint8_t packed[FTX_LDPC_K_BYTES] = { 0 };
        packed[j / 8] = (uint8_t)(0x80u >> (j % 8));
        g_gen[j].w[W - 1] = (uint64_t)crc_syndrome(packed) << (N % 64);
        for (int i = 0; i < FTX_LDPC_M; ++i)
            if (kFTX_LDPC_generator[i][j / 8] & (0x80u >> (j % 8))) setb(&g_gen[j], K + i);
    }
}

/// The bits from the most to the least reliable, ties in bit order. A nonnegative float sorts as
/// its bit pattern, so each key is one integer: the complement of the magnitude, then the index.
static void rank_bits(const float* llr, int order[N])
{
    uint64_t keys[2][N];
    for (int i = 0; i < N; ++i) {
        const float a = fabsf(llr[i]);
        uint32_t bits;
        memcpy(&bits, &a, sizeof bits);
        keys[0][i] = (uint64_t)(0x7FFFFFFFu - (bits & 0x7FFFFFFFu)) << 8 | (unsigned)i;
    }
    enum { RUN = 6 };                                    // short runs by insertion, then merge
    for (int lo = 0; lo < N; lo += RUN) {
        const int hi = lo + RUN < N ? lo + RUN : N;
        for (int i = lo + 1; i < hi; ++i) {
            const uint64_t key = keys[0][i];
            int j = i;
            for (; j > lo && keys[0][j - 1] > key; --j) keys[0][j] = keys[0][j - 1];
            keys[0][j] = key;
        }
    }
    int from = 0;
    for (int width = RUN; width < N; width *= 2, from ^= 1) {
        const uint64_t* x = keys[from];
        uint64_t* y = keys[from ^ 1];
        for (int lo = 0; lo < N; lo += 2 * width) {
            const int mid = lo + width < N ? lo + width : N, hi = lo + 2 * width < N ? lo + 2 * width : N;
            int a = lo, b = mid;
            for (int k = lo; k < hi; ++k) {
                const int left = b >= hi || (a < mid && x[a] < x[b]);
                y[k] = left ? x[a] : x[b];
                a += left;
                b += !left;
            }
        }
    }
    for (int k = 0; k < N; ++k) order[k] = (int)(keys[from][k] & 255);
}

/// Does this codeword (original bit order) carry a valid CRC, and not the all-zero message?
static int crc_ok(const uint8_t* cw)
{
    uint8_t a91[FTX_LDPC_K_BYTES];
    memset(a91, 0, sizeof a91);
    int nz = 0;
    for (int i = 0; i < K; ++i) if (cw[i]) { a91[i / 8] |= (uint8_t)(0x80u >> (i % 8)); nz = 1; }
    if (!nz) return 0;
    return crc_syndrome(a91) == 0;
}

static inline unsigned row_syndrome(const row_t* row)
{
    return (unsigned)(row->w[W - 1] >> (N % 64));
}

static int any_trial_has_crc(unsigned base, const row_t rows[K], const int* flip, int nflip, int n2)
{
    if (!base) return 1;
    for (int j = 0; j < nflip; ++j)
        if (row_syndrome(&rows[flip[j]]) == base) return 1;
    if (n2 < 2) return 0;

    uint64_t seen[(1 << FT8_CRC_WIDTH) / 64] = { 0 };
    for (int j = 0; j < n2; ++j) {
        const unsigned first = row_syndrome(&rows[flip[j]]);
        const unsigned needed = base ^ first;
        if ((seen[needed / 64] >> (needed % 64)) & 1u) return 1;
        // The matching row must be distinct and among the pair search positions.
        seen[first / 64] |= (uint64_t)1 << (first % 64);
    }
    return 0;
}

// Sum changed bits in reliability order. A tie always keeps the earlier trial.
static inline float distance(const row_t* a, const row_t* b, const float* wt, float best)
{
    float d = 0;
    for (int k = 0; k < W && d < best; ++k) {
        uint64_t x = a->w[k] ^ b->w[k];
        while (x) { int bit = qs_ctz64(x); d += wt[k * 64 + bit]; x &= x - 1; }
    }
    return d;
}

// Deep can test thousands of pairs against the same weights. Cache each
// byte's parity cost, ignoring the information bits in the first partial
// byte. A pair's only other costs are its two flipped information bits.
enum { FIRST_BYTE = K / 8, PARITY_BYTES = (N + 7) / 8 - FIRST_BYTE };
typedef float costs_t[PARITY_BYTES][256];

static void parity_costs(costs_t costs, const float* wt)
{
    for (int i = 0; i < PARITY_BYTES; ++i) {
        costs[i][0] = 0;
        for (int b = 0; b < 8; ++b) {
            int k = 8 * (FIRST_BYTE + i) + b;
            float w = k >= K && k < N ? wt[k] : 0;
            for (int j = 0; j < (1 << b); ++j)
                costs[i][j + (1 << b)] = costs[i][j] + w;
        }
    }
}

static inline float parity_distance(const row_t* a, const row_t* b, const costs_t costs)
{
    float d = 0;
    for (int i = 0; i < PARITY_BYTES; ++i) {
        int k = FIRST_BYTE + i;
        uint64_t bits = a->w[k / 8] ^ b->w[k / 8];
        d += costs[i][(bits >> (8 * (k % 8))) & 255];
    }
    return d;
}

int qs_osd174(const float* llr, const uint8_t* ap_mask, int order2, uint8_t* cw_out, int* hard_errors, float* dmin_out)
{
    row_t g[K];
    int perm[N];                  // permuted position -> original bit
    float wt[N];                  // reliability, permuted
    qs_once(&g_once, init_gen);

    rank_bits(llr, perm);

    // Reduce in place in the original bit order. Swapping the column indices
    // has the same effect as swapping those bits in every row.
    memcpy(g, g_gen, sizeof g);
    for (int c = 0; c < K; ++c) {
        int piv = -1;
        for (int col = c; col < N && piv < 0; ++col) {
            for (int r = c; r < K; ++r) if (getb(&g[r], perm[col])) { piv = r; break; }
            if (piv >= 0 && col != c) {
                // Bring that column to position c (the next most reliable independent one).
                int t = perm[c]; perm[c] = perm[col]; perm[col] = t;
            }
        }
        if (piv < 0) return 0;
        if (piv != c) { row_t t = g[c]; g[c] = g[piv]; g[piv] = t; }
        // List the other rows with the pivot bit, without a hard-to-predict branch, then clear
        // it in those. A message bit's column often still has just the pivot itself.
        const row_t basis = g[c];
        const int word = perm[c] / 64, bit = perm[c] % 64;
        uint8_t rows[K + 1];
        int count = 0;
        for (int r = 0; r < K; ++r) {
            rows[count] = (uint8_t)r;
            count += (int)((g[r].w[word] >> bit) & 1u);
        }
        for (int i = 0; i < count; ++i) xorr(&g[rows[i]], &basis);
        g[c] = basis;
    }
    // Flippable information positions: not AP-forced bits.
    int flip[K], nflip = 0;
    for (int j = K - 1; j >= 0; --j) {                       // least reliable first
        int orig = perm[j];
        if (ap_mask && orig < 77 && ap_mask[orig]) continue;
        flip[nflip++] = j;
    }
    int n2 = order2 < nflip ? order2 : nflip;

    unsigned base_syndrome = 0;
    for (int j = 0; j < K; ++j)
        if (llr[perm[j]] > 0) base_syndrome ^= row_syndrome(&g[j]);
    // If no trial can have a valid CRC, the closest one cannot pass.
    // Otherwise score every trial as before, then check only the winner.
    if (!any_trial_has_crc(base_syndrome, g, flip, nflip, n2)) return 0;

    // The K independent columns are now the identity. Only the remaining
    // parity columns need to be gathered into reliability order for scoring.
    for (int j = 0; j < K; ++j) {
        row_t row = { 0 };
        setb(&row, j);
        for (int k = K; k < N; ++k)
            row.w[k >> 6] |= (uint64_t)getb(&g[j], perm[k]) << (k & 63);
        g[j] = row;
    }
    row_t hard;
    memset(&hard, 0, sizeof hard);
    for (int k = 0; k < N; ++k) { wt[k] = fabsf(llr[perm[k]]); if (llr[perm[k]] > 0) setb(&hard, k); }

    // Order 0: the hard decisions on the information set, re-encoded.
    row_t c0;
    memset(&c0, 0, sizeof c0);
    for (int j = 0; j < K; ++j) if (getb(&hard, j)) xorr(&c0, &g[j]);

    row_t bestc = c0;
    float best = distance(&c0, &hard, wt, FLT_MAX);
    for (int a = 0; a < nflip; ++a) {
        row_t c = c0;
        xorr(&c, &g[flip[a]]);
        float d = distance(&c, &hard, wt, best);
        if (d < best) { best = d; bestc = c; }
    }
    // Reuse the first flip across its entire row of the triangular search.
    costs_t costs;
    if (n2 >= 32) parity_costs(costs, wt);
    for (int a = 0; a + 1 < n2; ++a) {
        row_t first = c0;
        xorr(&first, &g[flip[a]]);
        for (int b = a + 1; b < n2; ++b) {
            row_t c = first;
            xorr(&c, &g[flip[b]]);
            if (n2 >= 32) {
                float estimate = wt[flip[a]] + wt[flip[b]] + parity_distance(&c, &hard, costs);
                // Regrouping nonnegative terms can round differently. Allow
                // N rounding errors for each sum and rescore every close
                // contender in the original order, including possible ties.
                if (estimate > best * (1 + 2 * N * FLT_EPSILON) + N * FLT_MIN) continue;
            }
            float d = distance(&c, &hard, wt, best);
            if (d < best) { best = d; bestc = c; }
        }
    }
    int e = 0;
    for (int k = 0; k < N; ++k) {
        int b = getb(&bestc, k);
        cw_out[perm[k]] = (uint8_t)b;
        int orig = perm[k];
        if (ap_mask && orig < 77 && ap_mask[orig]) continue;
        if (b != getb(&hard, k)) ++e;
    }
    if (!crc_ok(cw_out)) return 0;
    if (hard_errors) *hard_errors = e;
    if (dmin_out) *dmin_out = best;
    return 1;
}

static int unpack(const uint8_t* cw, int ft4, ftx_message_t* msg)
{
    uint8_t packed[FTX_LDPC_K_BYTES] = { 0 };
    for (int i = 0; i < K; ++i) if (cw[i]) packed[i / 8] |= (uint8_t)(0x80u >> (i % 8));
    msg->hash = ftx_extract_crc(packed);
    packed[9] &= 0xf8;
    for (int i = 0; i < FTX_PAYLOAD_LENGTH_BYTES; ++i)
        msg->payload[i] = ft4 ? packed[i] ^ kFT4_XOR_sequence[i] : packed[i];
    return 1;
}

// Masked calls occupy the most reliable positions. Never flip one or
// accept a change to a forced bit. Both rankings use the original metric
// for the final distance test, excluding the assumed positions.
int qs_osd_track(const float* llr, const uint8_t* mask, int ft4, ftx_message_t* msg)
{
    uint8_t cw[N];
    if (!qs_osd174(llr, mask, 40, cw, NULL, NULL)) {
        int errors;
        float soft[N] = { 0 };
        bp_decode_soft(llr, 5, cw, &errors, soft);
        for (int i = 0; i < 77; ++i) if (mask[i]) soft[i] = 100.0f * llr[i];
        if (!qs_osd174(soft, mask, 40, cw, NULL, NULL)) return 0;
    }
    int hard = 0;
    float distance = 0;
    for (int i = 0; i < N; ++i) {
        if ((llr[i] > 0) == (cw[i] != 0)) continue;
        if (i < 77 && mask[i]) return 0;
        ++hard;
        distance += fabsf(llr[i]);
    }
    if (hard > 36 || hard + distance > 68) return 0;
    return unpack(cw, ft4, msg);
}

static int recover(const float* llr, int ft4, const bp_soft_prefix_t* prefix, ftx_message_t* msg)
{
    uint8_t cw[N];
    // Bound the search at 76 choose 2 pairs and skip poorly converging
    // candidates. No assumed message or callsign bits enter the search.
    if (!prefix->errors || prefix->errors > 36
        || !qs_osd174(prefix->reliability, NULL, 76, cw, NULL, NULL)) return 0;

    // The decoder's own confidence cannot stand in for evidence in the
    // original signal. Apply the distance gate to the unmodified metrics.
    float distance = 0;
    int hard = 0;
    for (int i = 0; i < N; ++i) {
        if ((llr[i] > 0) != (cw[i] != 0)) {
            distance += fabsf(llr[i]);
            ++hard;
        }
    }
    if (hard > 30 || hard + distance > 52) return 0;
    return unpack(cw, ft4, msg);
}

int qs_osd_recover(const float* llr, int ft4, ftx_message_t* msg)
{
    // Start with the most productive estimate. The shorter and longer
    // prefixes give different rankings for fades and interfering tones.
    bp_soft_prefix_t prefixes[3] = { { .rounds = 2 }, { .rounds = 5 }, { .rounds = 10 } };
    bp_decode_soft_prefixes(llr, prefixes, 3);
    return recover(llr, ft4, &prefixes[1], msg)
        || recover(llr, ft4, &prefixes[0], msg)
        || recover(llr, ft4, &prefixes[2], msg);
}

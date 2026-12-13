// QSO Studio: ordered-statistics decoding (OSD) of the (174,91) LDPC code, as WSJT-X's osd174_91
// does at its deeper decoding depths. When belief propagation gives up on a damaged signal (a
// neighbour on top of it, a fade, QRM), OSD takes the 91 most reliable bits as the message,
// re-encodes, and tries flipping the least certain of them. Check the 14-bit CRC only on
// the closest codeword. Searching farther alternatives for a passing CRC admits noise.
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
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

static void init_gen(void)
{
    memset(g_gen, 0, sizeof g_gen);
    for (int j = 0; j < K; ++j) {
        setb(&g_gen[j], j);
        for (int i = 0; i < FTX_LDPC_M; ++i)
            if (kFTX_LDPC_generator[i][j / 8] & (0x80u >> (j % 8))) setb(&g_gen[j], K + i);
    }
}

typedef struct { float a; int i; } rel_t;
static int by_rel(const void* x, const void* y)
{
    float a = ((const rel_t*)x)->a, b = ((const rel_t*)y)->a;
    return a > b ? -1 : a < b ? 1 : ((const rel_t*)x)->i - ((const rel_t*)y)->i;
}

/// Does this codeword (original bit order) carry a valid CRC, and not the all-zero message?
static int crc_ok(const uint8_t* cw)
{
    uint8_t a91[FTX_LDPC_K_BYTES];
    memset(a91, 0, sizeof a91);
    int nz = 0;
    for (int i = 0; i < K; ++i) if (cw[i]) { a91[i / 8] |= (uint8_t)(0x80u >> (i % 8)); nz = 1; }
    if (!nz) return 0;
    uint16_t rx = ftx_extract_crc(a91);
    a91[9] &= 0xF8;
    a91[10] = 0;
    return rx == ftx_compute_crc(a91, 96 - 14);
}

int qs_osd174(const float* llr, const uint8_t* ap_mask, int order2, uint8_t* cw_out, int* hard_errors, float* dmin_out)
{
    static QS_TLS row_t g[K];                              // permuted, then reduced
    static QS_TLS rel_t rel[N];
    static QS_TLS int perm[N];                             // permuted position -> original bit
    static QS_TLS float wt[N];                             // reliability, permuted
    qs_once(&g_once, init_gen);

    for (int i = 0; i < N; ++i) { rel[i].a = fabsf(llr[i]); rel[i].i = i; }
    qsort(rel, N, sizeof rel[0], by_rel);
    for (int k = 0; k < N; ++k) perm[k] = rel[k].i;

    // Columns in reliability order.
    for (int j = 0; j < K; ++j) {
        memset(&g[j], 0, sizeof g[j]);
        for (int k = 0; k < N; ++k) if (getb(&g_gen[j], perm[k])) setb(&g[j], k);
    }
    // Gaussian elimination: identity on the first K (most reliable, independent) columns.
    for (int c = 0; c < K; ++c) {
        int piv = -1;
        for (int col = c; col < N && piv < 0; ++col) {
            for (int r = c; r < K; ++r) if (getb(&g[r], col)) { piv = r; break; }
            if (piv >= 0 && col != c) {
                // Bring that column to position c (the next most reliable independent one).
                for (int r = 0; r < K; ++r) {
                    int a = getb(&g[r], c), b = getb(&g[r], col);
                    if (a != b) { g[r].w[c >> 6] ^= (uint64_t)1 << (c & 63); g[r].w[col >> 6] ^= (uint64_t)1 << (col & 63); }
                }
                int t = perm[c]; perm[c] = perm[col]; perm[col] = t;
            }
        }
        if (piv < 0) return 0;
        if (piv != c) { row_t t = g[c]; g[c] = g[piv]; g[piv] = t; }
        for (int r = 0; r < K; ++r) if (r != c && getb(&g[r], c)) xorr(&g[r], &g[c]);
    }
    row_t hard;
    memset(&hard, 0, sizeof hard);
    for (int k = 0; k < N; ++k) { wt[k] = fabsf(llr[perm[k]]); if (llr[perm[k]] > 0) setb(&hard, k); }

    // Order 0: the hard decisions on the information set, re-encoded.
    row_t c0;
    memset(&c0, 0, sizeof c0);
    for (int j = 0; j < K; ++j) if (getb(&hard, j)) xorr(&c0, &g[j]);

    // Flippable information positions: not AP-forced bits.
    int flip[K], nflip = 0;
    for (int j = K - 1; j >= 0; --j) {                       // least reliable first
        int orig = perm[j];
        if (ap_mask && orig < 77 && ap_mask[orig]) continue;
        flip[nflip++] = j;
    }
    int n2 = order2 < nflip ? order2 : nflip;

    float best = 1e30f;
    row_t bestc;
    int found = 0;
    // Test patterns: none, each single flip, and pairs among the n2 least reliable.
    int total = 1 + nflip + n2 * (n2 - 1) / 2;
    for (int t = 0; t < total; ++t) {
        row_t c = c0;
        if (t >= 1 && t <= nflip) xorr(&c, &g[flip[t - 1]]);
        else if (t > nflip) {
            int p = t - 1 - nflip, a = 0;
            while (p >= n2 - 1 - a) { p -= n2 - 1 - a; ++a; }
            xorr(&c, &g[flip[a]]); xorr(&c, &g[flip[a + 1 + p]]);
        }
        // Weighted distance to what was received.
        float d = 0;
        for (int k = 0; k < W && d < best; ++k) {
            uint64_t x = c.w[k] ^ hard.w[k];
            while (x) { int b = qs_ctz64(x); d += wt[k * 64 + b]; x &= x - 1; }
        }
        if (d >= best) continue;
        best = d; bestc = c; found = 1;
    }
    if (!found) return 0;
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

static int recover(const float* llr, int ft4, int rounds, ftx_message_t* msg)
{
    // The first few rounds expose weak bits that agree with their parity
    // checks. Summing avoids relying on one noisy iteration or a late stall.
    float soft[N] = { 0 };
    uint8_t cw[N];
    int errors;
    bp_decode_soft(llr, rounds, cw, &errors, soft);
    // Bound the search at 76 choose 2 pairs and skip poorly converging
    // candidates. No assumed message or callsign bits enter the search.
    if (!errors || errors > 36 || !qs_osd174(soft, NULL, 76, cw, NULL, NULL)) return 0;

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
    uint8_t packed[FTX_LDPC_K_BYTES] = { 0 };
    for (int i = 0; i < K; ++i) if (cw[i]) packed[i / 8] |= (uint8_t)(0x80u >> (i % 8));
    msg->hash = ftx_extract_crc(packed);
    packed[9] &= 0xf8;
    for (int i = 0; i < FTX_PAYLOAD_LENGTH_BYTES; ++i)
        msg->payload[i] = ft4 ? packed[i] ^ kFT4_XOR_sequence[i] : packed[i];
    return 1;
}

int qs_osd_recover(const float* llr, int ft4, ftx_message_t* msg)
{
    // Start with the most productive estimate. The shorter and longer
    // prefixes give different rankings for fades and interfering tones.
    return recover(llr, ft4, 5, msg) || recover(llr, ft4, 2, msg) || recover(llr, ft4, 10, msg);
}

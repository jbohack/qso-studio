// QSO Studio: FT8 demodulation the way WSJT-X's ft8b does it, for each candidate the waterfall
// search finds:
//   1. Downsample: the slot's spectrum (one 192000-point FFT) is cut to 200 Hz around the
//      candidate and brought back to the time domain at 200 samples/s (32 per symbol).
//   2. Fine sync: time (5 ms steps) and frequency (0.5 Hz steps) that best match the Costas arrays.
//   3. Symbol spectra: an exact 32-point DFT for each of the 79 symbols.
//   4. Soft bits from single symbols, and from 2 and 3 symbols combined coherently, plus a
//      normalized single-symbol metric; each is tried with LDPC in turn.
// This recovers about 2 dB over decoding straight from the waterfall.
#include <math.h>
#include <stdlib.h>
#include <string.h>
#include <fft/kiss_fft.h>
#include "qs_port.h"
#include "qs_simd.h"
#include "qs_fft.h"
#include <ft8/constants.h>
#include <ft8/crc.h>
#include <ft8/encode.h>
#include <ft8/ldpc.h>
#include <ft8/message.h>
#include "qs_osd.h"
#include "qs_metrics.h"
#include "qs_ft8demod.h"
#include "qs_track.h"

enum { NFFT1 = 192000, NFFT2 = 3200, NSPS2 = 32, NN = 79 };
enum { DRIFT_CENTER_STEPS = 12, DRIFT_SHIFT_STEPS = 12, TWEAK_ZERO = DRIFT_CENTER_STEPS + DRIFT_SHIFT_STEPS };

static const int kCostas[7] = { 3, 1, 4, 0, 6, 5, 2 };
static const int kGray[8] = { 0, 1, 3, 2, 5, 6, 4, 7 };

// All candidates share the Costas references, including the frequency offsets.
static qs_once_t sync_once = QS_ONCE_INIT;
static float sync_ref[2 * TWEAK_ZERO + 1][7][2 * NSPS2];     // real parts, then imaginary
static float dft[2][NSPS2 / 2][8];      // even and odd tones: e^(-2 pi i t j / 32), four real, four imaginary
static kiss_fft_cpx rotation[21][7];

static void init_sync(void)
{
    for (int f = 0; f <= 2 * TWEAK_ZERO; ++f)
        for (int i = 0; i < 7; ++i)
            for (int k = 0; k < NSPS2; ++k) {
                double phi = 2 * M_PI * (kCostas[i] / (double)NSPS2 + (f - TWEAK_ZERO) * 0.5 / 200.0) * k;
                sync_ref[f][i][k] = (float)cos(phi); sync_ref[f][i][NSPS2 + k] = (float)sin(phi);
            }
    for (int t = 0; t < 8; ++t)
        for (int j = 0; j < NSPS2 / 2; ++j) {
            double a = -2 * M_PI * t * j / NSPS2;
            dft[t & 1][j][t / 2] = (float)cos(a);
            dft[t & 1][j][4 + t / 2] = (float)sin(a);
        }
    for (int f = 0; f < 21; ++f)
        for (int k = 0; k < 7; ++k) {
            double phi = 2 * M_PI * (f - 10) * 0.25 * k * NSPS2 / 200.0;
            rotation[f][k].r = (float)cos(phi); rotation[f][k].i = (float)sin(phi);
        }
}

struct qs_ft8demod {
    const struct qs_ft8demod* parent; // a worker: uses the parent's slot spectrum
    qs_fft_t *fwd, *inv;
    float* in;
    kiss_fft_cpx* X;              // spectrum of the slot, NFFT1/2+1 bins
    kiss_fft_cpx* c1;             // NFFT2 scratch
    kiss_fft_cpx* cd;             // downsampled signal, NFFT2 samples at 200 Hz
    float taper[101];
    // The candidate prepared last: soft bits and where it was found.
    float bmet[4][FTX_LDPC_N];
    double f1, t1;
};

static qs_ft8demod_t* make(const qs_ft8demod_t* parent)
{
    qs_ft8demod_t* d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->parent = parent;
    if (!parent) {
        d->fwd = qs_rfft_new(NFFT1);
        d->in = malloc(sizeof(float) * NFFT1);
        d->X = malloc(sizeof(kiss_fft_cpx) * (NFFT1 / 2 + 1));
    }
    d->inv = qs_fft_new(NFFT2, 1);
    d->c1 = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    d->cd = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    if ((!parent && (!d->fwd || !d->in || !d->X)) || !d->inv || !d->c1 || !d->cd) { qs_ft8demod_free(d); return NULL; }
    for (int i = 0; i <= 100; ++i) d->taper[i] = 0.5f * (1.0f + cosf(i * (float)M_PI / 100));
    qs_once(&sync_once, init_sync);
    return d;
}

qs_ft8demod_t* qs_ft8demod_new(void) { return make(NULL); }

qs_ft8demod_t* qs_ft8demod_new_worker(const qs_ft8demod_t* parent) { return parent ? make(parent) : NULL; }

void qs_ft8demod_free(qs_ft8demod_t* d)
{
    if (!d) return;
    qs_fft_free(d->fwd); qs_fft_free(d->inv);
    free(d->in); free(d->X); free(d->c1); free(d->cd);
    free(d);
}

void qs_ft8demod_load(qs_ft8demod_t* d, const float* x, int n)
{
    if (d->parent) return;
    if (n > NFFT1) n = NFFT1;
    memcpy(d->in, x, sizeof(float) * n);
    memset(d->in + n, 0, sizeof(float) * (NFFT1 - n));
    qs_rfft(d->fwd, d->in, d->X);
}

/// The band around tone 0 at f0, at 200 samples/s, tone 0 at DC.
static void downsample(qs_ft8demod_t* d, double f0)
{
    const double df = 12000.0 / NFFT1, baud = 12000.0 / 1920;
    int i0 = (int)lround(f0 / df);
    int it = (int)lround((f0 + 8.5 * baud) / df), ib = (int)lround((f0 - 1.5 * baud) / df);
    if (it > NFFT1 / 2) it = NFFT1 / 2;
    if (ib < 1) ib = 1;
    memset(d->c1, 0, sizeof(kiss_fft_cpx) * NFFT2);
    int k = 0;
    const kiss_fft_cpx* X = d->parent ? d->parent->X : d->X;
    for (int i = ib; i <= it && k < NFFT2; ++i) d->c1[k++] = X[i];
    if (k > 202) {
        for (int i = 0; i <= 100; ++i) {
            float a = d->taper[100 - i], b = d->taper[i];
            d->c1[i].r *= a; d->c1[i].i *= a;
            d->c1[k - 101 + i].r *= b; d->c1[k - 101 + i].i *= b;
        }
    }
    // Circular shift so bin i0 (tone 0) lands on index 0.
    int sh = ((i0 - ib) % NFFT2 + NFFT2) % NFFT2;
    kiss_fft_cpx* tmp = d->cd;
    for (int i = 0; i < NFFT2; ++i) tmp[i] = d->c1[(i + sh) % NFFT2];
    memcpy(d->c1, tmp, sizeof(kiss_fft_cpx) * NFFT2);
    qs_fft(d->inv, d->c1, d->cd);
    const float fac = 1.0f / sqrtf((float)NFFT1 * NFFT2);
    for (int i = 0; i < NFFT2; ++i) { d->cd[i].r *= fac; d->cd[i].i *= fac; }
}

const kiss_fft_cpx* qs_ft8demod_track(qs_ft8demod_t* d, double* f0, int* n)
{
    downsample(d, *f0);
    *f0 = round(*f0 * NFFT1 / 12000.0) * 12000.0 / NFFT1;
    *n = NFFT2;
    return d->cd;
}

/// Costas correlation power for one seven-symbol block.
static float block_sync(const kiss_fft_cpx* samples, int i0, int f)
{
    float sync = 0;
    for (int i = 0; i < 7; ++i) {
        int start = i0 + i * NSPS2;
        if (start < 0 || start + NSPS2 > NFFT2) continue;
        float zr, zi;
        qs_correlate32(samples + start, sync_ref[f][i], &zr, &zi);
        sync += zr * zr + zi * zi;
    }
    return sync;
}

static float sync8d(const kiss_fft_cpx* samples, int i0, int f)
{
    float sync = 0;
    for (int m = 0; m < 3; ++m) sync += block_sync(samples, i0 + 36 * m * NSPS2, f);
    return sync;
}

static void normalize(float* b, int n)
{
    double s = 0, s2 = 0;
    for (int i = 0; i < n; ++i) { s += b[i]; s2 += (double)b[i] * b[i]; }
    s /= n; s2 /= n;
    double var = s2 - s * s;
    double sig = var > 0 ? sqrt(var) : sqrt(s2);
    if (sig <= 0) return;
    for (int i = 0; i < n; ++i) b[i] = (float)(b[i] / sig);
}

typedef struct {
    const uint8_t* ap_mask;
    const float* received;        // the unmodified single-symbol metric, for hard_errors
    ftx_message_t* msg;
    int* hard_errors;
} accept_t;

/// Takes a converged codeword if its CRC is right, and writes the message.
static int accept_codeword(void* context, int lane, const uint8_t plain[FTX_LDPC_N])
{
    const accept_t* a = (const accept_t*)context;
    (void)lane;
    uint8_t a91[FTX_LDPC_K_BYTES];
    memset(a91, 0, sizeof(a91));
    for (int i = 0; i < FTX_LDPC_K; ++i) if (plain[i]) a91[i / 8] |= (uint8_t)(0x80u >> (i % 8));
    uint16_t crc_rx = ftx_extract_crc(a91);
    a91[9] &= 0xF8;
    a91[10] = 0;
    if (crc_rx != ftx_compute_crc(a91, 96 - 14)) return 0;
    // An all-zero payload is the classic false decode.
    int nz = 0;
    for (int i = 0; i < 10; ++i) nz |= a91[i];
    if (!nz) return 0;
    a->msg->hash = crc_rx;
    for (int i = 0; i < 10; ++i) a->msg->payload[i] = a91[i];
    return !a->hard_errors || ftx_check_received(a->received, plain, a->ap_mask, a->hard_errors);
}

/// LDPC on up to four sets of soft bits. The first in order that decodes wins.
static int try_ldpc(const float* const metrics[], int count, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    const float* received, ftx_message_t* msg, int* hard_errors)
{
    accept_t a = { ap_bits ? ap_mask : NULL, received, msg, hard_errors };
    if (!ap_bits || !ap_mask) return bp_decode_batch(metrics, count, iters, accept_codeword, &a) >= 0;
    float llr[BP_LANES][FTX_LDPC_N];
    const float* forced[BP_LANES];
    for (int k = 0; k < count; ++k) {
        float apmag = 0;
        for (int i = 0; i < FTX_LDPC_N; ++i) apmag = fmaxf(apmag, fabsf(metrics[k][i]));
        apmag *= 1.01f;
        memcpy(llr[k], metrics[k], sizeof llr[k]);
        for (int i = 0; i < 77; ++i) if (ap_mask[i]) llr[k][i] = ap_bits[i] ? apmag : -apmag;
        forced[k] = llr[k];
    }
    return bp_decode_batch(forced, count, iters, accept_codeword, &a) >= 0;
}

/// The four metrics of one alignment, in WSJT-X's order: single-symbol, 2- and 3-symbol coherent,
/// normalized.
static int try_metrics(const float bmet[4][FTX_LDPC_N], int iters, ftx_message_t* msg)
{
    const float* const metrics[4] = { bmet[0], bmet[1], bmet[2], bmet[3] };
    return try_ldpc(metrics, 4, iters, NULL, NULL, bmet[0], msg, NULL);
}

static int try_one(const float* llr, int iters, ftx_message_t* msg)
{
    accept_t a = { NULL, llr, msg, NULL };
    uint8_t plain[FTX_LDPC_N];
    int errors = 0;
    bp_decode_soft(llr, iters, plain, &errors, NULL);
    return errors == 0 && accept_codeword(&a, 0, plain);
}

// Evaluate a single symbol and return the strongest tone. An incomplete
// symbol outside the recording contributes zero to all soft bits.
static int symbol_spectrum(const kiss_fft_cpx* samples, int start,
                    kiss_fft_cpx tones[8])
{
    if (start < 0 || start + NSPS2 > NFFT2) {
        memset(tones, 0, 8 * sizeof(*tones));
        return 0;
    }
    // Half a symbol later an even tone has the same phase and an odd tone the opposite one, so
    // add or subtract the halves first. Each vector then carries four tones.
    const kiss_fft_cpx* x = samples + start;
    float re[2][4], im[2][4];
    for (int odd = 0; odd < 2; ++odd) {
        qs_v4 zr = v4_set1(0), zi = v4_set1(0);
        for (int j = 0; j < NSPS2 / 2; ++j) {
            const kiss_fft_cpx a = x[j], b = x[j + NSPS2 / 2];
            const qs_v4 r = v4_set1(odd ? a.r - b.r : a.r + b.r), i = v4_set1(odd ? a.i - b.i : a.i + b.i);
            const qs_v4 c = v4_load(dft[odd][j]), s = v4_load(dft[odd][j] + 4);
            zr = v4_add(zr, v4_sub(v4_mul(r, c), v4_mul(i, s)));
            zi = v4_add(zi, v4_add(v4_mul(r, s), v4_mul(i, c)));
        }
        v4_store(re[odd], zr);
        v4_store(im[odd], zi);
    }
    float peak = -1;
    int best = 0;
    for (int t = 0; t < 8; ++t) {
        const float zr = re[t & 1][t / 2], zi = im[t & 1][t / 2];
        tones[t].r = zr; tones[t].i = zi;
        float p = zr * zr + zi * zi;
        if (p > peak) { peak = p; best = t; }
    }
    return best;
}

static int symbol_metrics(const kiss_fft_cpx* samples, int ibest,
                   float bmet[4][FTX_LDPC_N])
{
    // 2. Test the 21 Costas symbols before computing 58 data spectra.
    kiss_fft_cpx cs[NN][8];
    int nsync = 0;
    for (int m = 0; m < 3; ++m)
        for (int k = 0; k < 7; ++k) {
            int sym = k + 36 * m;
            int best = symbol_spectrum(samples, ibest + sym * NSPS2, cs[sym]);
            if (best == kCostas[k]) nsync++;
        }
    if (nsync <= 6) return 0;
    for (int m = 0; m < 2; ++m)
        for (int sym = 7 + m * 36; sym < (m + 1) * 36; ++sym)
            symbol_spectrum(samples, ibest + sym * NSPS2, cs[sym]);

    // 3. Soft bits.
    float *bmeta = bmet[0], *bmetb = bmet[1], *bmetc = bmet[2], *bmetd = bmet[3];
    memset(bmet, 0, 4 * FTX_LDPC_N * sizeof(float));
    double power[512];
    for (int nsym = 1; nsym <= 3; ++nsym) {
        int nt = 1 << (3 * nsym);
        for (int ihalf = 0; ihalf < 2; ++ihalf) {
            for (int k = 0; k < 29; k += nsym) {
                int ks = k + (ihalf == 0 ? 7 : 43);
                for (int i = 0; i < nt; ++i) {
                    int i1 = i / 64, i2b = (i & 63) / 8, i3 = i & 7;
                    double r, im;
                    if (nsym == 1) { r = cs[ks][kGray[i3]].r; im = cs[ks][kGray[i3]].i; }
                    else if (nsym == 2) {
                        r = cs[ks][kGray[i2b]].r + cs[ks + 1][kGray[i3]].r;
                        im = cs[ks][kGray[i2b]].i + cs[ks + 1][kGray[i3]].i;
                    } else {
                        r = cs[ks][kGray[i1]].r + cs[ks + 1][kGray[i2b]].r + cs[ks + 2][kGray[i3]].r;
                        im = cs[ks][kGray[i1]].i + cs[ks + 1][kGray[i2b]].i + cs[ks + 2][kGray[i3]].i;
                    }
                    power[i] = r * r + im * im;
                }
                int i32 = k * 3 + ihalf * 87;
                float bits[9];
                double peak_power = qs_power_bit_metrics(power, 3 * nsym, bits);
                float peak = nsym == 1 ? (float)sqrt(peak_power) : 0;
                // A final partial group includes a sync symbol. Keep only data bits.
                for (int ib = 0; ib < 3 * nsym && i32 + ib < (ihalf + 1) * 87; ++ib) {
                    bmet[nsym - 1][i32 + ib] = bits[ib];
                    if (nsym == 1) bmetd[i32 + ib] = peak > 0 ? bits[ib] / peak : 0;
                }
            }
        }
    }
    normalize(bmeta, FTX_LDPC_N); normalize(bmetb, FTX_LDPC_N);
    normalize(bmetc, FTX_LDPC_N); normalize(bmetd, FTX_LDPC_N);
    const float scalefac = 2.83f;
    for (int i = 0; i < FTX_LDPC_N; ++i) { bmeta[i] *= scalefac; bmetb[i] *= scalefac; bmetc[i] *= scalefac; bmetd[i] *= scalefac; }

    return 1;
}

int qs_ft8demod_prepare(qs_ft8demod_t* d, double f0, double t0)
{
    // 1. Downsample and find the best start time (±50 ms) and frequency (±2.5 Hz).
    downsample(d, f0);
    int ic = (int)lround(t0 * 200.0);
    int ibest = ic;
    float smax = -1;
    for (int i = ic - 12; i <= ic + 12; ++i) {
        float s = sync8d(d->cd, i, TWEAK_ZERO);
        if (s > smax) { smax = s; ibest = i; }
    }
    double delbest = 0;
    smax = -1;
    for (int k = 0; k <= 10; ++k) {
        float s = sync8d(d->cd, ibest, TWEAK_ZERO + k - 5);
        if (s > smax) { smax = s; delbest = (k - 5) * 0.5; }
    }
    double f1 = f0 + delbest;
    if (delbest != 0) downsample(d, f1);
    smax = -1;
    int i2 = ibest;
    for (int i = ibest - 4; i <= ibest + 4; ++i) {
        float s = sync8d(d->cd, i, TWEAK_ZERO);
        if (s > smax) { smax = s; i2 = i; }
    }
    ibest = i2;

    d->f1 = f1;
    d->t1 = ibest / 200.0;
    return symbol_metrics(d->cd, ibest, d->bmet);
}

int qs_ft8demod_try(qs_ft8demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out)
{
    // WSJT-X's order: single-symbol, 2- and 3-symbol coherent, normalized; with AP, the
    // single-symbol and 3-symbol metrics.
    const float* const plain[4] = { d->bmet[0], d->bmet[1], d->bmet[2], d->bmet[3] };
    const float* const ap[2] = { d->bmet[0], d->bmet[2] };
    if (!try_ldpc(ap_bits ? ap : plain, ap_bits ? 2 : 4, iters, ap_bits, ap_mask, d->bmet[0], msg, hard_errors)) return 0;
    if (f_out) *f_out = d->f1;
    if (t_out) *t_out = d->t1;
    return 1;
}

// A few loud symbols in a fading signal can depress the normalized likelihoods
// of the rest. Retry the single- and three-symbol metrics at twice the scale.
// These are ordinary LDPC + CRC attempts, with no assumed message bits.
int qs_ft8demod_retry(const qs_ft8demod_t* d, int iters, ftx_message_t* msg)
{
    float llr[2][FTX_LDPC_N];
    for (int k = 0; k < 2; ++k)
        for (int i = 0; i < FTX_LDPC_N; ++i) llr[k][i] = 2.0f * d->bmet[2 * k][i];
    const float* const metrics[2] = { llr[0], llr[1] };
    return try_ldpc(metrics, 2, iters, NULL, NULL, d->bmet[0], msg, NULL);
}

// Refined searches always recompute the Costas check. Never mix in AP bits.
static int try_refined(qs_ft8demod_t* d, int aligned, int iters, ftx_message_t* msg)
{
    float bmet[4][FTX_LDPC_N];
    return symbol_metrics(d->c1, aligned, bmet) && try_metrics(bmet, iters, msg);
}

enum { WINDOW_PHASES = 16 };
typedef struct {
    kiss_fft_cpx spectra[NN][8];
    float projection[WINDOW_PHASES][NN][8];
    float peak[WINDOW_PHASES][NN];
    int strongest[NN];
    int sync_blocks;
} window_t;

// Reuse the symbol spectra and phase projections across all window lengths.
static int prepare_window(const qs_ft8demod_t* d, int start, window_t* window)
{
    kiss_fft_cpx (*cs)[8] = window->spectra;
    int hits[3] = { 0 };
    for (int i = 0; i < NN; ++i) {
        int t = symbol_spectrum(d->c1, start + i * NSPS2, cs[i]);
        window->strongest[i] = (cs[i][t].r || cs[i][t].i) ? t : -1;
        if (i % 36 < 7 && t == kCostas[i % 36]) ++hits[i / 36];
    }
    if (hits[0] + hits[1] + hits[2] < 5) return 0;
    window->sync_blocks = (hits[0] >= 3) + (hits[1] >= 3) + (hits[2] >= 3);
    for (int p = 0; p < WINDOW_PHASES; ++p) {
        float c = (float)cos(2 * M_PI * p / WINDOW_PHASES);
        float s = (float)sin(2 * M_PI * p / WINDOW_PHASES);
        for (int i = 0; i < NN; ++i) {
            float peak = -1e30f;
            for (int j = 0; j < 8; ++j) {
                float projection = cs[i][j].r * c + cs[i][j].i * s;
                window->projection[p][i][j] = projection;
                if (projection > peak) peak = projection;
            }
            window->peak[p][i] = i % 36 < 7 ? window->projection[p][i][kCostas[i % 36]] : peak;
        }
    }
    return 1;
}

// Confirm correlated metrics against the original per-symbol peaks. At
// least a third of data tones must agree (chance is one eighth), and a
// strong fragment cannot stand in for an absent data block.
static int data_matches(const int strongest[NN], const ftx_message_t* msg, int both_halves)
{
    uint8_t tones[NN];
    ft8_encode(msg->payload, tones);
    int matches[2] = { 0 };
    for (int i = 0; i < NN; ++i)
        if (i % 36 >= 7 && strongest[i] == tones[i]) ++matches[i / 36];
    if ((matches[0] + matches[1]) * 3 < 58) return 0;
    return !both_halves || (matches[0] * 4 >= 29 && matches[1] * 4 >= 29);
}

// Check only marginal CRC-valid OSD winners. Use the original signal at
// the alignment that produced the soft bits, before coherent refinement.
int qs_ft8demod_confirm_osd(const qs_ft8demod_t* d, const ftx_message_t* msg, int hard_errors, float distance)
{
    if (hard_errors > 35 || hard_errors + distance >= 50) return 0;
    const int start = (int)lround(d->t1 * 200.0);
    int strongest[NN], hits[3] = { 0 };
    for (int i = 0; i < NN; ++i) {
        kiss_fft_cpx row[8];
        int k = symbol_spectrum(d->cd, start + i * NSPS2, row);
        strongest[i] = (row[k].r || row[k].i) ? k : -1;
        if (i % 36 < 7 && strongest[i] == kCostas[i % 36]) ++hits[i / 36];
    }
    int blocks = (hits[0] >= 3) + (hits[1] >= 3) + (hits[2] >= 3);
    return blocks >= 2 && data_matches(strongest, msg, 1);
}

// With the carrier aligned, adjacent FT8 symbols share a slowly varying phase.
// At each trial phase, combine the strongest neighboring tones with each
// possible center tone. This approximates a coherent sequence search without
// enumerating every sequence in the window.
static int try_window(const window_t* window, int iters, int radius, int confirm_data, int both_halves,
                      ftx_message_t* msg)
{
    float best[58][8];
    for (int k = 0; k < 58; ++k)
        for (int j = 0; j < 8; ++j) best[k][j] = -1e30f;
    for (int p = 0; p < WINDOW_PHASES; ++p) {
        const float (*proj)[8] = window->projection[p];
        const float* peak = window->peak[p];
        for (int k = 0; k < 58; ++k) {
            int i = k + (k < 29 ? 7 : 14);
            float neighbors = 0;
            for (int t = 1; t <= radius; ++t) neighbors += peak[i - t] + peak[i + t];
            for (int j = 0; j < 8; ++j) {
                float value = neighbors + proj[i][kGray[j]];
                if (value > best[k][j]) best[k][j] = value;
            }
        }
    }
    float llr[FTX_LDPC_N];
    for (int k = 0; k < 58; ++k) {
        for (int j = 0; j < 8; ++j) best[k][j] = fmaxf(0, best[k][j]);
        qs_bit_metrics(best[k], 3, llr + 3 * k);
    }
    normalize(llr, FTX_LDPC_N);
    for (int i = 0; i < FTX_LDPC_N; ++i) llr[i] *= 2.83f;
    if (!try_one(llr, iters, msg) && !qs_osd_recover(llr, 0, msg)) return 0;
    return !confirm_data || data_matches(window->strongest, msg, both_halves);
}

// Use the Costas phases at the ends of each data block to estimate
// the carrier phase. The endpoint phases constrain the residual offset
// modulo one turn between blocks, so use the data to choose an unwrapping.
static int try_pilot_phase(const window_t* window, int iters, ftx_message_t* msg)
{
    double phase[3];
    for (int block = 0; block < 3; ++block) {
        float r = 0, im = 0;
        for (int i = 0; i < 7; ++i) {
            kiss_fft_cpx tone = window->spectra[36 * block + i][kCostas[i]];
            r += tone.r;
            im += tone.i;
        }
        phase[block] = atan2(im, r);
    }
    float llr[FTX_LDPC_N];
    for (int half = 0; half < 2; ++half) {
        double delta = remainder(phase[half + 1] - phase[half], 2 * M_PI);
        float best = -1e30f;
        for (int turn = -1; turn <= 1; ++turn) {
            double step = (delta + turn * 2 * M_PI) / 36;
            double angle = phase[half] + 4 * step;
            double c = cos(step), s = sin(step), x = cos(angle), y = sin(angle);
            float score = 0;
            float candidate[87];
            for (int k = 0; k < 29; ++k) {
                const kiss_fft_cpx* tones = window->spectra[36 * half + 7 + k];
                float projection[8], floor = 0;
                for (int j = 0; j < 8; ++j) {
                    kiss_fft_cpx a = tones[kGray[j]];
                    projection[j] = (float)(x * a.r + y * a.i);
                    if (projection[j] < floor) floor = projection[j];
                }
                for (int j = 0; j < 8; ++j) projection[j] -= floor;
                score += qs_bit_metrics(projection, 3, candidate + 3 * k) + floor;
                double next = x * c - y * s;
                y = x * s + y * c;
                x = next;
            }
            if (turn == -1 || score > best) {
                best = score;
                memcpy(llr + 87 * half, candidate, sizeof candidate);
            }
        }
    }
    normalize(llr, FTX_LDPC_N);
    for (int i = 0; i < FTX_LDPC_N; ++i) llr[i] *= 2.83f;
    if (!try_one(llr, iters, msg) && !qs_osd_recover(llr, 0, msg)) return 0;
    return data_matches(window->strongest, msg, 1);
}

// The usual sync search sums individual tone powers. For a weaker signal,
// sum the seven complex correlations before taking power. Each of the three
// blocks can have its own phase, but they must agree on frequency and time.
int qs_ft8demod_try_coherent(qs_ft8demod_t* d, int iters, int recover, ftx_message_t* msg)
{
    int start = (int)lround(d->t1 * 200.0), aligned = start, shift = 0;
    float best = 0, power = 0;
    for (int t = start - 12; t <= start + 12; ++t) {
        float sum[21] = { 0 }, energy = 0;
        for (int m = 0; m < 3; ++m) {
            kiss_fft_cpx corr[7] = { 0 };
            for (int i = 0; i < 7; ++i) {
                int off = t + (36 * m + i) * NSPS2;
                if (off < 0 || off + NSPS2 > NFFT2) continue;
                float r, im;
                qs_correlate32(d->cd + off, sync_ref[TWEAK_ZERO][i], &r, &im);
                corr[i].r = r; corr[i].i = im;
                energy += r * r + im * im;
            }
            for (int f = 0; f < 21; ++f) {
                float r = 0, im = 0;
                for (int i = 0; i < 7; ++i) {
                    kiss_fft_cpx a = corr[i], b = rotation[f][i];
                    r += a.r * b.r + a.i * b.i;
                    im += a.i * b.r - a.r * b.i;
                }
                sum[f] += r * r + im * im;
            }
        }
        for (int f = 0; f < 21; ++f) {
            if (sum[f] > best) { best = sum[f]; aligned = t; shift = f - 10; power = energy; }
        }
    }
    if (best < 2.1f * power) return 0;
    double angle = -2 * M_PI * shift * 0.25 / 200.0;
    double c = cos(angle), s = sin(angle), x = 1, y = 0;
    for (int i = 0; i < NFFT2; ++i) {
        d->c1[i].r = (float)(d->cd[i].r * x - d->cd[i].i * y);
        d->c1[i].i = (float)(d->cd[i].r * y + d->cd[i].i * x);
        double tmp = x * c - y * s;
        y = x * s + y * c;
        x = tmp;
    }
    float metrics[4][FTX_LDPC_N];
    int synced = symbol_metrics(d->c1, aligned, metrics);
    if (synced && (shift || aligned != start) && try_metrics(metrics, iters, msg)) return 1;
    if (!recover) return 0;
    window_t window;
    int have_window = prepare_window(d, aligned, &window);
    // This window can accept a codeword without a separate data-tone check.
    // If the first sync block is clipped, require support from two blocks
    // so that one noise peak cannot supply all the synchronization evidence.
    if (have_window && (aligned >= 0 || window.sync_blocks >= 2) &&
        try_window(&window, iters, 3, 0, 0, msg)) return 2;
    if (synced)
        for (int j = 0; j < 4; ++j)
            if (qs_osd_recover(metrics[j], 0, msg)) return 2;
    // Interference and fading can change how many nearby symbols still
    // contribute useful phase information. Keep the original attempts first.
    if (have_window && try_window(&window, iters, 6, 1, 0, msg)) return 2;
    // The additional windows require evidence in at least two Costas blocks
    // and the correlation expected when a quarter of sync power is coherent.
    if (have_window && window.sync_blocks >= 2 && best >= 2.5f * power
        && (try_window(&window, iters, 2, 1, 1, msg) || try_window(&window, iters, 4, 1, 1, msg)
            || try_pilot_phase(&window, iters, msg))) return 2;
    return 0;
}

int qs_ft8demod_try_drift(qs_ft8demod_t* d, int iters, ftx_message_t* msg, double* midpoint)
{
    const int start = (int)lround(d->t1 * 200.0);
    float sync[3][2 * TWEAK_ZERO + 1];
    for (int m = 0; m < 3; ++m)
        for (int f = 0; f <= 2 * TWEAK_ZERO; ++f)
            sync[m][f] = block_sync(d->cd, start + 36 * m * NSPS2, f);

    // Score a linear track across the three Costas blocks. The hypotheses
    // adjust the middle block center by up to 6 Hz and the outer centers by
    // another 6 Hz (1.04 Hz/s over the 5.76 s between blocks).
    float flat = 0, best = 0;
    for (int f = 0; f <= 2 * TWEAK_ZERO; ++f)
        flat = fmaxf(flat, sync[0][f] + sync[1][f] + sync[2][f]);
    int center = 0, shift = 0;
    for (int f = TWEAK_ZERO - DRIFT_CENTER_STEPS; f <= TWEAK_ZERO + DRIFT_CENTER_STEPS; ++f) {
        for (int df = -DRIFT_SHIFT_STEPS; df <= DRIFT_SHIFT_STEPS; ++df) {
            if (abs(df) < 2) continue;
            float score = sync[0][f - df] + sync[1][f] + sync[2][f + df];
            if (score > best) { best = score; center = f - TWEAK_ZERO; shift = df; }
        }
    }
    // Constant-frequency candidates already had their decode attempts.
    if (best <= 1.10f * flat) return 0;

    // Remove the winning track, including its accumulated phase so that the
    // coherent multi-symbol metrics still apply. Keep cd and bmet intact.
    const double slope = shift * 0.5 * 200.0 / (36 * NSPS2);
    const double hz = center * 0.5;
    for (int i = 0; i < NFFT2; ++i) {
        double t = (i - start - 0.5 * NN * NSPS2) / 200.0;
        double phase = -2 * M_PI * t * (hz + 0.5 * slope * t);
        float c = (float)cos(phase), s = (float)sin(phase);
        d->c1[i].r = d->cd[i].r * c - d->cd[i].i * s;
        d->c1[i].i = d->cd[i].r * s + d->cd[i].i * c;
    }
    int aligned = start;
    best = -1;
    for (int i = start - 4; i <= start + 4; ++i) {
        float score = sync8d(d->c1, i, TWEAK_ZERO);
        if (score > best) { best = score; aligned = i; }
    }
    if (!try_refined(d, aligned, iters, msg)) return 0;
    *midpoint = d->f1 + hz;
    return 1;
}

/// OSD on soft bits that BP couldn't decode (deep decoding). Same results as try.
int qs_ft8demod_try_osd(qs_ft8demod_t* d, int order2, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, float* dmin)
{
    for (int j = 0; j < 2; ++j) {
        float llr[FTX_LDPC_N];
        memcpy(llr, d->bmet[j == 0 ? 0 : 2], sizeof llr);
        if (ap_bits && ap_mask) {
            float apmag = 0;
            for (int i = 0; i < FTX_LDPC_N; ++i) apmag = fmaxf(apmag, fabsf(llr[i]));
            apmag *= 1.01f;
            for (int i = 0; i < 77; ++i) if (ap_mask[i]) llr[i] = (ap_bits[i]) ? apmag : -apmag;
        }
        uint8_t cw[FTX_LDPC_N];
        int herr = 0;
        float dm = 0;
        if (!qs_osd174(llr, ap_bits ? ap_mask : NULL, order2, cw, &herr, &dm)) continue;
        uint8_t a91[FTX_LDPC_K_BYTES];
        memset(a91, 0, sizeof a91);
        for (int i = 0; i < FTX_LDPC_K; ++i) if (cw[i]) a91[i / 8] |= (uint8_t)(0x80u >> (i % 8));
        msg->hash = ftx_extract_crc(a91);
        a91[9] &= 0xF8;
        for (int i = 0; i < 10; ++i) msg->payload[i] = a91[i];
        if (hard_errors) *hard_errors = herr;
        if (dmin) *dmin = dm;
        return 1;
    }
    return 0;
}

int qs_ft8demod_recover(const qs_ft8demod_t* d, ftx_message_t* msg)
{
    for (int j = 0; j < 3; ++j)
        if (qs_osd_recover(d->bmet[j], 0, msg)) return 1;
    return 0;
}

const float* qs_ft8demod_metrics(const qs_ft8demod_t* d, int metric)
{
    return metric >= 0 && metric < 4 ? d->bmet[metric] : NULL;
}

void qs_ft8demod_position(const qs_ft8demod_t* d, double* freq, double* start)
{
    *freq = d->f1;
    *start = d->t1;
}

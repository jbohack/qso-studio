// QSO Studio: FT4 demodulation the way WSJT-X's ft4_decode does it, for each candidate the
// waterfall search finds:
//   1. Downsample (ft4_downsample): the slot's spectrum is cut to tones 0-3 (plus margins) around
//      the candidate and brought back to the time domain at 666.7 samples/s (32 per symbol).
//   2. Fine sync (sync4d): time (1.5 ms steps) and frequency (0.5 Hz steps) that best match the
//      four Costas arrays. FT4 searches time and frequency together.
//   3. Symbol spectra: an exact 32-point DFT, tones 0-3, for each of the 103 symbols.
//   4. Soft bits (get_ft4_bitmetrics) from single symbols and from 2 and 4 symbols combined
//      coherently; each is tried with LDPC in turn.
// ft8_lib's own FT4 decoder reads tone power off a 10 Hz waterfall grid and misses even very
// strong signals that are off the grid or fading; this is what WSJT-X decodes them with.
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
#include "qs_ft4demod.h"
#include "qs_track.h"

// 6.6 s of audio (what the app decodes: DT up to about +1 s) at 12 kHz; downsampled by 18 to 666.7 Hz.
enum { NFFT1 = 79200, NDOWN = 18, NFFT2 = NFFT1 / NDOWN, NSS = 32, NN = 103, NF = 25, INPUT_SYMBOL = NDOWN * NSS };
static const double FS2 = 12000.0 / NDOWN;              // 666.67 samples/s
static const double BAUD = 12000.0 / INPUT_SYMBOL;               // 20.833 Hz

static const int kCostas4[4][4] = { { 0, 1, 3, 2 }, { 1, 0, 2, 3 }, { 2, 3, 1, 0 }, { 3, 2, 0, 1 } };
enum { SYNC_SPACING = 33, WIN_BEFORE = NFFT1 / INPUT_SYMBOL, WIN_AFTER = 4 * NFFT1 / INPUT_SYMBOL };
static const int kSyncAt[4] = { 0, SYNC_SPACING, 2 * SYNC_SPACING, 3 * SYNC_SPACING };
static const int kGray4[4] = { 0, 1, 3, 2 };

struct qs_ft4demod {
    const struct qs_ft4demod* parent; // a worker: uses the parent's slot spectrum
    int valid_samples;            // captured samples on the baseband grid
    int nfft;                     // FT2 uses half the input FFT; the baseband geometry is shared
    qs_fft_t *fwd, *inv;
    float* in;
    kiss_fft_cpx* X;              // spectrum of the slot, NFFT1/2+1 bins
    kiss_fft_cpx* c1;             // NFFT2 scratch
    kiss_fft_cpx* cd;             // downsampled signal, NFFT2 samples at 666.7 Hz
    float window[WIN_BEFORE + WIN_AFTER + 1]; // passband, indexed by bin offset plus WIN_BEFORE
    float bmet[3][FTX_LDPC_N];
    double f1, t1;
    kiss_fft_cpx symbols[NN][4];
    kiss_fft_cpx tone[4][NSS];    // e^(+2 pi i t j / 32): tone t over one symbol
    float tone_ref[4][2 * NSS];   // the same, real parts then imaginary
};

static qs_once_t sync_once = QS_ONCE_INIT, joint_once = QS_ONCE_INIT;
static void init_joint_twist(void);
static float sync_tone[NF][4][4][2 * NSS];                // real parts, then imaginary

static void init_sync_tones(void)
{
    // Cache the reference for every frequency tweak and Costas symbol.
    // Both FT4 and FT2 use the same downsampled search geometry.
    for (int f = 0; f < NF; ++f) {
        for (int m = 0; m < 4; ++m) {
            for (int s = 0; s < 4; ++s) {
                for (int j = 0; j < NSS; ++j) {
                    double a = 2 * M_PI * kCostas4[m][s] * j / NSS;
                    double b = 2 * M_PI * (f - (NF - 1) / 2) * 0.5 / FS2 * (s * NSS + j);
                    float ar = (float)cos(a), ai = (float)sin(a);
                    float br = (float)cos(b), bi = (float)sin(b);
                    sync_tone[f][m][s][j] = ar * br - ai * bi;
                    sync_tone[f][m][s][NSS + j] = ar * bi + ai * br;
                }
            }
        }
    }
}

static qs_ft4demod_t* make(const qs_ft4demod_t* parent, int nfft)
{
    qs_ft4demod_t* d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->parent = parent;
    d->nfft = nfft;
    if (!parent) {
        d->fwd = qs_rfft_new(nfft);
        d->in = malloc(sizeof(float) * nfft);
        d->X = malloc(sizeof(kiss_fft_cpx) * (nfft / 2 + 1));
    }
    d->inv = qs_fft_new(NFFT2, 1);
    d->c1 = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    d->cd = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    if ((!parent && (!d->fwd || !d->in || !d->X)) || !d->inv || !d->c1 || !d->cd) { qs_ft4demod_free(d); return NULL; }
    // Pass band: flat from -0.5 to 3.5 tone spacings, raised-cosine edges half a spacing wide.
    const double df = 12000.0 / NFFT1;
    for (int i = -WIN_BEFORE; i <= WIN_AFTER; ++i) {
        double f = i * df / BAUD;   // in tone spacings from tone 0
        double w;
        if (f < -1.0 || f > 4.0) w = 0;
        else if (f < -0.5) w = 0.5 * (1 - cos(M_PI * (f + 1.0) / 0.5));
        else if (f <= 3.5) w = 1;
        else w = 0.5 * (1 + cos(M_PI * (f - 3.5) / 0.5));
        d->window[i + WIN_BEFORE] = (float)w;
    }
    for (int t = 0; t < 4; ++t)
        for (int j = 0; j < NSS; ++j) {
            double a = 2 * M_PI * t * j / NSS;
            d->tone_ref[t][j] = d->tone[t][j].r = (float)cos(a);
            d->tone_ref[t][NSS + j] = d->tone[t][j].i = (float)sin(a);
        }
    qs_once(&sync_once, init_sync_tones);
    if (nfft == NFFT1) qs_once(&joint_once, init_joint_twist);
    return d;
}

qs_ft4demod_t* qs_ft4demod_new(int ft2) { return make(NULL, ft2 ? NFFT1 / 2 : NFFT1); }

qs_ft4demod_t* qs_ft4demod_new_worker(const qs_ft4demod_t* parent) { return parent ? make(parent, parent->nfft) : NULL; }

void qs_ft4demod_free(qs_ft4demod_t* d)
{
    if (!d) return;
    qs_fft_free(d->fwd); qs_fft_free(d->inv);
    free(d->in); free(d->X); free(d->c1); free(d->cd);
    free(d);
}

void qs_ft4demod_load(qs_ft4demod_t* d, const float* x, int n)
{
    if (d->parent) return;
    if (n > d->nfft) n = d->nfft;
    d->valid_samples = d->nfft == NFFT1 ? NFFT2 : (n + NDOWN / 2 - 1) / (NDOWN / 2);
    memcpy(d->in, x, sizeof(float) * n);
    memset(d->in + n, 0, sizeof(float) * (d->nfft - n));
    qs_rfft(d->fwd, d->in, d->X);
}

/// The band around tone 0 at f0, at 666.7 samples/s, tone 0 at DC.
static void downsample(qs_ft4demod_t* d, double f0)
{
    const double df = 12000.0 / NFFT1;
    const kiss_fft_cpx* X = d->parent ? d->parent->X : d->X;
    int i0 = (int)lround(f0 / df);
    const int last_bin = d->nfft / 2;
    memset(d->c1, 0, sizeof(kiss_fft_cpx) * NFFT2);
    const int lo = i0 < WIN_BEFORE ? -i0 : -WIN_BEFORE;
    const int hi = last_bin - i0 < WIN_AFTER ? last_bin - i0 : WIN_AFTER;
    for (int i = lo; i <= hi; ++i) {
        const float w = d->window[i + WIN_BEFORE];
        const kiss_fft_cpx x = X[i0 + i];
        d->c1[i < 0 ? NFFT2 + i : i] = (kiss_fft_cpx){ x.r * w, x.i * w };
    }
    qs_fft(d->inv, d->c1, d->cd);
    const float fac = (NFFT1 / d->nfft) / sqrtf((float)NFFT1 * NFFT2);
    for (int i = 0; i < NFFT2; ++i) { d->cd[i].r *= fac; d->cd[i].i *= fac; }
}

const kiss_fft_cpx* qs_ft4demod_track(qs_ft4demod_t* d, double* f0, int* n)
{
    downsample(d, *f0);
    *f0 = round(*f0 * NFFT1 / 12000.0) * 12000.0 / NFFT1;
    *n = NFFT2;
    return d->cd;
}

/// One symbol of tone t at sample i, correlated: |sum cd * conj(tone)|.
static inline void sym_corr(const qs_ft4demod_t* d, int i, const float* tone, float* zr_out, float* zi_out)
{
    qs_correlate32(d->cd + i, tone, zr_out, zi_out);
}

/// Sync at sample i0 (start of the first Costas symbol). f < 0: per symbol, magnitudes summed
/// (tolerates a frequency error); else coherent over each 4-symbol array with tweak f.
static float sync4d(const qs_ft4demod_t* d, int i0, int f)
{
    float sync = 0;
    for (int m = 0; m < 4; ++m) {
        int start = i0 + kSyncAt[m] * NSS;
        if (start < 0 || start + 4 * NSS > NFFT2) continue;
        float br = 0, bi = 0;
        for (int s = 0; s < 4; ++s) {
            float zr, zi;
            const float* tone = f < 0 ? d->tone_ref[kCostas4[m][s]] : sync_tone[f][m][s];
            sym_corr(d, start + s * NSS, tone, &zr, &zi);
            if (f < 0) sync += sqrtf(zr * zr + zi * zi);
            else { br += zr; bi += zi; }
        }
        if (f >= 0) sync += sqrtf(br * br + bi * bi);
    }
    return sync;
}

// The joint search's coarse grid: ±JOINT_SPAN samples in steps of 2, and every other
// frequency tweak (1 Hz steps). Each Costas symbol is correlated in PARTS pieces once per
// start; a tweak then only rotates the pieces by the phase at their centers.
enum { JOINT_SPAN = 8, PARTS = 4, PART = NSS / PARTS, NJ = (NF + 1) / 2 };
static kiss_fft_cpx joint_twist[NJ][4][PARTS];

static void init_joint_twist(void)
{
    for (int f = 0; f < NJ; ++f)
        for (int s = 0; s < 4; ++s)
            for (int h = 0; h < PARTS; ++h) {
                const double b = -2 * M_PI * (2 * f - (NF - 1) / 2) * 0.5 / FS2 * (s * NSS + h * PART + (PART - 1) / 2.0);
                joint_twist[f][s][h].r = (float)cos(b);
                joint_twist[f][s][h].i = (float)sin(b);
            }
}

/// The coarse joint grid at start i0: sync for every other frequency tweak, approximately.
static void sync4_joint(const qs_ft4demod_t* d, int i0, float sync[NJ])
{
    kiss_fft_cpx part[4][4][PARTS];
    int used[4];
    for (int m = 0; m < 4; ++m) {
        const int start = i0 + kSyncAt[m] * NSS;
        used[m] = start >= 0 && start + 4 * NSS <= NFFT2;
        if (!used[m]) continue;
        for (int s = 0; s < 4; ++s) {
            const kiss_fft_cpx* tone = d->tone[kCostas4[m][s]];
            const kiss_fft_cpx* x = d->cd + start + s * NSS;
            for (int h = 0; h < PARTS; ++h) {
                float zr = 0, zi = 0;
                for (int j = h * PART; j < (h + 1) * PART; ++j) {
                    zr += x[j].r * tone[j].r + x[j].i * tone[j].i;
                    zi += x[j].i * tone[j].r - x[j].r * tone[j].i;
                }
                part[m][s][h] = (kiss_fft_cpx){ zr, zi };
            }
        }
    }
    for (int f = 0; f < NJ; ++f) {
        float total = 0;
        for (int m = 0; m < 4; ++m) {
            if (!used[m]) continue;
            float br = 0, bi = 0;
            for (int s = 0; s < 4; ++s)
                for (int h = 0; h < PARTS; ++h) {
                    const kiss_fft_cpx z = part[m][s][h], w = joint_twist[f][s][h];
                    br += z.r * w.r - z.i * w.i;
                    bi += z.r * w.i + z.i * w.r;
                }
            total += sqrtf(br * br + bi * bi);
        }
        sync[f] = total;
    }
}

enum { COARSE_BEFORE = 166, COARSE_AFTER = 100, COARSE_COUNT = (COARSE_BEFORE + COARSE_AFTER) / 2 + 1 };

/// FT4 and FT2 use the same coarse time grid after downsampling. Use a
/// sliding DFT for the overlapping windows at each Costas tone.
static void sync4_coarse(const qs_ft4demod_t* d, int first, float scores[COARSE_COUNT])
{
    for (int m = 0; m < 4; ++m) {
        int a = first + kSyncAt[m] * NSS;
        int lo = a < 0 ? (-a + 1) / 2 : 0;
        int hi = (NFFT2 - 4 * NSS - a) / 2;
        if (a > NFFT2 - 4 * NSS || lo >= COARSE_COUNT || lo > hi) continue;
        if (hi >= COARSE_COUNT) hi = COARSE_COUNT - 1;
        for (int s = 0; s < 4; ++s) {
            int t = kCostas4[m][s], i = a + 2 * lo + s * NSS;
            const kiss_fft_cpx u = d->tone[t][1], v = d->tone[t][2];
            float zr, zi;
            sym_corr(d, i, d->tone_ref[t], &zr, &zi);
            scores[lo] += sqrtf(zr * zr + zi * zi);
            for (int k = lo + 1; k <= hi; ++k, i += 2) {
                float dr = d->cd[i + NSS + 1].r - d->cd[i + 1].r;
                float di = d->cd[i + NSS + 1].i - d->cd[i + 1].i;
                float re = zr + d->cd[i + NSS].r - d->cd[i].r + dr * u.r + di * u.i;
                float im = zi + d->cd[i + NSS].i - d->cd[i].i + di * u.r - dr * u.i;
                zr = re * v.r - im * v.i;
                zi = re * v.i + im * v.r;
                scores[k] += sqrtf(zr * zr + zi * zi);
            }
        }
    }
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

static inline int xor_bit(int i) { return (kFT4_XOR_sequence[i / 8] >> (7 - i % 8)) & 1; }

typedef struct {
    const uint8_t* ap_mask;
    const float* const* metrics;  // as received, for hard_errors
    ftx_message_t* msg;
    int* hard_errors;
} accept_t;

/// Takes a converged codeword if its CRC is right, and writes the message.
static int accept_codeword(void* context, int lane, const uint8_t plain[FTX_LDPC_N])
{
    const accept_t* a = (const accept_t*)context;
    uint8_t a91[FTX_LDPC_K_BYTES];
    memset(a91, 0, sizeof(a91));
    for (int i = 0; i < FTX_LDPC_K; ++i) if (plain[i]) a91[i / 8] |= (uint8_t)(0x80u >> (i % 8));
    uint16_t crc_rx = ftx_extract_crc(a91);
    a91[9] &= 0xF8;
    a91[10] = 0;
    if (crc_rx != ftx_compute_crc(a91, 96 - 14)) return 0;
    int nz = 0;                                          // all-zero codeword: the classic false decode
    for (int i = 0; i < 10; ++i) nz |= a91[i];
    if (!nz) return 0;
    a->msg->hash = crc_rx;
    for (int i = 0; i < 10; ++i) a->msg->payload[i] = a91[i] ^ kFT4_XOR_sequence[i];
    return !a->hard_errors || ftx_check_received(a->metrics[lane], plain, a->ap_mask, a->hard_errors);
}

/// LDPC on up to four sets of soft bits. The first in order that decodes wins.
static int try_ldpc(const float* const metrics[], int count, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors)
{
    accept_t a = { ap_bits ? ap_mask : NULL, metrics, msg, hard_errors };
    if (!ap_bits || !ap_mask) return bp_decode_batch(metrics, count, iters, accept_codeword, &a) >= 0;
    float llr[BP_LANES][FTX_LDPC_N];
    const float* forced[BP_LANES];
    for (int k = 0; k < count; ++k) {
        float apmag = 0;
        for (int i = 0; i < FTX_LDPC_N; ++i) apmag = fmaxf(apmag, fabsf(metrics[k][i]));
        apmag *= 1.01f;
        memcpy(llr[k], metrics[k], sizeof llr[k]);
        // The known payload bits as sent: FT4 XORs the payload with a fixed sequence.
        for (int i = 0; i < 77; ++i) if (ap_mask[i]) llr[k][i] = (ap_bits[i] ^ xor_bit(i)) ? apmag : -apmag;
        forced[k] = llr[k];
    }
    return bp_decode_batch(forced, count, iters, accept_codeword, &a) >= 0;
}

static int try_one(const float* llr, int iters, ftx_message_t* msg)
{
    accept_t a = { NULL, &llr, msg, NULL };
    uint8_t plain[FTX_LDPC_N];
    int errors = 0;
    bp_decode_soft(llr, iters, plain, &errors, NULL);
    return errors == 0 && accept_codeword(&a, 0, plain);
}

static void symbol_spectrum(qs_ft4demod_t* d, int start, int valid, kiss_fft_cpx cs[4])
{
    if (start < 0 || start >= valid || start + NSS > NFFT2) {
        memset(cs, 0, sizeof(*cs) * 4);
        return;
    }
    for (int t = 0; t < 4; ++t)
        sym_corr(d, start, d->tone_ref[t], &cs[t].r, &cs[t].i);
}

static int measure(qs_ft4demod_t* d, double f1, int ibest, int check);

static int prepare(qs_ft4demod_t* d, double f0, double t0, int joint)
{
    // 1. Find a coarse start, refine sync within ±6 Hz, then refine time at the new frequency.
    downsample(d, f0);
    int ic = (int)lround(t0 * FS2) + NSS;             // t0: start of the ramp symbol before sync
    int ibest = ic;
    float smax = -1;
    const int first = ic - COARSE_BEFORE;
    float scores[COARSE_COUNT] = { 0 };
    sync4_coarse(d, first, scores);
    for (int k = 0; k < COARSE_COUNT; ++k) {
        if (scores[k] > smax) { smax = scores[k]; ibest = first + 2 * k; }
    }
    for (int i = ibest - 1; i <= ibest + 1; i += 2) {
        float s = sync4d(d, i, -1);
        if (s > smax) { smax = s; ibest = i; }
    }
    int kbest = (NF - 1) / 2;
    smax = -1;
    if (!joint) {
        // FT2 and the FT4 fallback hold the coarse start fixed during the frequency search.
        for (int k = 0; k < NF; ++k) {
            float score = sync4d(d, ibest, k);
            if (score > smax) { smax = score; kbest = k; }
        }
    } else {
        // Search frequency and time together: a frequency error shifts the coherent sync peak in
        // time, so fixing the time first can settle on a ridge away from the true alignment.
        // Coarsely (1 Hz, 2 samples), then around the best point finely (0.5 Hz, 1 sample).
        const int i1 = ibest;
        for (int i = i1 - JOINT_SPAN; i <= i1 + JOINT_SPAN; i += 2) {
            float sync[NJ];
            sync4_joint(d, i, sync);
            for (int f = 0; f < NJ; ++f)
                if (sync[f] > smax) { smax = sync[f]; kbest = 2 * f; ibest = i; }
        }
        // The fine grid uses the exact correlation, including at the coarse best point.
        const int i2c = ibest, k2c = kbest;
        smax = -1;
        for (int i = i2c - 2; i <= i2c + 2; ++i) {
            for (int k = k2c - 1; k <= k2c + 1; ++k) {
                if (k < 0 || k >= NF) continue;
                float s = sync4d(d, i, k);
                if (s > smax) { smax = s; kbest = k; ibest = i; }
            }
        }
    }
    const double delbest = (kbest - (NF - 1) / 2) * 0.5;
    double f1 = f0 + delbest;
    if (delbest != 0) downsample(d, f1);
    smax = -1;
    int i2 = ibest;
    for (int i = ibest - 6; i <= ibest + 6; ++i) {
        float s = sync4d(d, i, (NF - 1) / 2);
        if (s > smax) { smax = s; i2 = i; }
    }
    ibest = i2;
    return measure(d, f1, ibest, 1);
}

int qs_ft4demod_prepare_at(qs_ft4demod_t* d, double f0, double t0)
{
    downsample(d, f0);
    return measure(d, f0, (int)lround(t0 * FS2) + NSS, 0);
}

// Symbol spectra and soft bits with tone 0 at f1 (already downsampled) and the first Costas
// symbol at sample ibest. With `check`, fails unless the Costas symbols mostly agree.
static int measure(qs_ft4demod_t* d, double f1, int ibest, int check)
{
    // 2. Check the Costas symbols before computing the data spectra.
    kiss_fft_cpx (*cs)[4] = d->symbols;
    const int valid_samples = d->parent ? d->parent->valid_samples : d->valid_samples;
    // Sync quality: how many of the 16 Costas symbols are the strongest tone (WSJT-X: >= 8).
    int nsync = 0, available = 0;
    for (int m = 0; m < 4; ++m)
        for (int s = 0; s < 4; ++s) {
            int k = kSyncAt[m] + s, best = 0;
            const int start = ibest + k * NSS;
            symbol_spectrum(d, start, valid_samples, cs[k]);
            const int middle = start + NSS / 2;
            if (d->nfft != NFFT1 && (middle < 0 || middle >= valid_samples)) continue;
            ++available;
            float pb = -1;
            for (int t = 0; t < 4; ++t) {
                float p = cs[k][t].r * cs[k][t].r + cs[k][t].i * cs[k][t].i;
                if (p > pb) { pb = p; best = t; }
            }
            if (best == kCostas4[m][s]) nsync++;
        }
    if (check && (available < 12 || 2 * nsync < available)) return 0;
    for (int m = 0; m < 3; ++m)
        for (int k = kSyncAt[m] + 4; k < kSyncAt[m + 1]; ++k)
            symbol_spectrum(d, ibest + k * NSS, valid_samples, cs[k]);

    // 3. Soft bits for all 103 symbols (206 bits), from 1, 2 and 4 symbols at a time, as
    //    get_ft4_bitmetrics; the data bits are then taken out between the Costas arrays.
    float bm[3][2 * NN];
    double re[256], im[256];
    memset(bm, 0, sizeof bm);
    for (int seq = 0; seq < 3; ++seq) {
        int nsym = 1 << seq;
        for (int ks = 0; ks + nsym <= NN; ks += nsym) {
            // Build the coherent sums one symbol at a time. Patterns with
            // the same prefix share its sum. Expand backward in place.
            re[0] = im[0] = 0;
            int count = 1;
            for (int s = 0; s < nsym; ++s) {
                for (int i = count - 1; i >= 0; --i) {
                    const double r = re[i], q = im[i];
                    for (int t = 0; t < 4; ++t) {
                        const kiss_fft_cpx tone = cs[ks + s][kGray4[t]];
                        re[4 * i + t] = r + tone.r;
                        im[4 * i + t] = q + tone.i;
                    }
                }
                count *= 4;
            }
            for (int i = 0; i < count; ++i)
                re[i] = re[i] * re[i] + im[i] * im[i];
            qs_power_bit_metrics(re, 2 * nsym, bm[seq] + 2 * ks);
        }
    }
    // The last symbols don't fill a group of 2 or 4: single-symbol (and 2-symbol) values there.
    bm[1][204] = bm[0][204]; bm[1][205] = bm[0][205];
    for (int i = 200; i < 204; ++i) bm[2][i] = bm[1][i];
    bm[2][204] = bm[0][204]; bm[2][205] = bm[0][205];
    const float scalefac = 2.83f;
    for (int seq = 0; seq < 3; ++seq) {
        normalize(bm[seq], 2 * NN);
        float* out = d->bmet[seq];
        // Data symbols 4-32, 37-65, 70-98 (0-based): bits 8-65, 74-131, 140-197.
        for (int i = 0; i < 58; ++i) {
            out[i] = scalefac * bm[seq][8 + i];
            out[58 + i] = scalefac * bm[seq][74 + i];
            out[116 + i] = scalefac * bm[seq][140 + i];
        }
    }
    d->f1 = f1;
    d->t1 = (ibest - NSS) / FS2;                      // start of the transmission (ramp symbol)
    return 1;
}

int qs_ft4demod_prepare(qs_ft4demod_t* d, double f0, double t0)
{
    return prepare(d, f0, t0, d->nfft == NFFT1);
}

int qs_ft4demod_prepare_fixed(qs_ft4demod_t* d, double f0, double t0)
{
    return prepare(d, f0, t0, 0);
}

double qs_ft4demod_frequency(const qs_ft4demod_t* d)
{
    return d->f1;
}

int qs_ft4demod_try(qs_ft4demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out)
{
    const float* const metrics[3] = { d->bmet[0], d->bmet[1], d->bmet[2] };
    if (!try_ldpc(metrics, 3, iters, ap_bits, ap_mask, msg, hard_errors)) return 0;
    if (f_out) *f_out = d->f1;
    if (t_out) *t_out = d->t1;
    return 1;
}

int qs_ft4demod_retry(const qs_ft4demod_t* d, int iters, ftx_message_t* msg)
{
    float llr[2][FTX_LDPC_N];
    for (int k = 0; k < 2; ++k)
        for (int i = 0; i < FTX_LDPC_N; ++i) llr[k][i] = 2.0f * d->bmet[2 * k][i];
    const float* const metrics[2] = { llr[0], llr[1] };
    return try_ldpc(metrics, 2, iters, NULL, NULL, msg, NULL);
}

/// OSD on soft bits that BP couldn't decode (deep decoding). Same results as try.
int qs_ft4demod_try_osd(qs_ft4demod_t* d, int order2, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, float* dmin)
{
    for (int j = 0; j < 2; ++j) {
        float llr[FTX_LDPC_N];
        memcpy(llr, d->bmet[j == 0 ? 0 : 2], sizeof llr);
        if (ap_bits && ap_mask) {
            float apmag = 0;
            for (int i = 0; i < FTX_LDPC_N; ++i) apmag = fmaxf(apmag, fabsf(llr[i]));
            apmag *= 1.01f;
            for (int i = 0; i < 77; ++i) if (ap_mask[i]) llr[i] = (ap_bits[i] ^ xor_bit(i)) ? apmag : -apmag;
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
        for (int i = 0; i < 10; ++i) msg->payload[i] = a91[i] ^ kFT4_XOR_sequence[i];
        if (hard_errors) *hard_errors = herr;
        if (dmin) *dmin = dm;
        return 1;
    }
    return 0;
}

int qs_ft4demod_recover(const qs_ft4demod_t* d, ftx_message_t* msg)
{
    for (int j = 0; j < 3; ++j)
        if (qs_osd_recover(d->bmet[j], 1, msg)) return 1;
    return 0;
}

// Estimate a common carrier phase from the known Costas tones. The narrow
// frequency search removes the residual left by the 0.5 Hz sync grid.
static int try_pilot_phase(const qs_ft4demod_t* d, int iters, int osd, ftx_message_t* msg)
{
    kiss_fft_cpx pilots[16];
    float magnitude = 0;
    for (int m = 0; m < 4; ++m) {
        for (int j = 0; j < 4; ++j) {
            const kiss_fft_cpx z = d->symbols[kSyncAt[m] + j][kCostas4[m][j]];
            pilots[4 * m + j] = z;
            magnitude += sqrtf(z.r * z.r + z.i * z.i);
        }
    }

    float best_power = 0;
    float best_step = 0;
    kiss_fft_cpx best = { 0, 0 };
    for (int shift = -15; shift <= 15; ++shift) {
        const float step = (float)(2 * M_PI * 0.05 * shift / BAUD);
        const float block_r = cosf(step * SYNC_SPACING), block_i = sinf(step * SYNC_SPACING);
        const float symbol_r = cosf(step), symbol_i = sinf(step);
        float re = 0, im = 0;
        float r = 1, i = 0;
        for (int m = 0; m < 4; ++m) {
            float sr = r, si = i;
            for (int j = 0; j < 4; ++j) {
                const kiss_fft_cpx z = pilots[4 * m + j];
                re += z.r * sr + z.i * si;
                im += z.i * sr - z.r * si;
                const float next = sr * symbol_r - si * symbol_i;
                si = sr * symbol_i + si * symbol_r;
                sr = next;
            }
            const float next = r * block_r - i * block_i;
            i = r * block_i + i * block_r;
            r = next;
        }
        const float power = re * re + im * im;
        if (power > best_power) {
            best_power = power;
            best_step = step;
            best.r = re;
            best.i = im;
        }
    }
    // Use this model only if the Costas symbols mostly agree on the phase.
    const float min_coherent = 0.7f * magnitude;
    if (best_power <= min_coherent * min_coherent) return 0;

    const float norm = sqrtf(best_power);
    const float step_r = cosf(best_step), step_i = sinf(best_step);
    float r = best.r / norm, i = best.i / norm;
    float llr[FTX_LDPC_N];
    int bit = 0;
    for (int k = 0; k < NN; ++k) {
        if (k % SYNC_SPACING >= 4) {
            float scores[4];
            for (int t = 0; t < 4; ++t) {
                const kiss_fft_cpx z = d->symbols[k][kGray4[t]];
                scores[t] = z.r * r + z.i * i;
            }
            llr[bit++] = fmaxf(scores[2], scores[3]) - fmaxf(scores[0], scores[1]);
            llr[bit++] = fmaxf(scores[1], scores[3]) - fmaxf(scores[0], scores[2]);
        }
        const float next = r * step_r - i * step_i;
        i = r * step_i + i * step_r;
        r = next;
    }
    normalize(llr, FTX_LDPC_N);
    for (int k = 0; k < FTX_LDPC_N; ++k) llr[k] *= 2.83f;
    int result = try_one(llr, iters, msg);
    if (!result && osd && qs_osd_recover(llr, 1, msg)) result = 2;
    if (!result) return 0;

    // Check the data independently of the fitted carrier phase. Exclude the
    // pilots used in the fit and require at least 40% of the 87 data tones
    // to be strongest by power (one in four for an arbitrary sequence).
    uint8_t tones[FT4_NN];
    ft4_encode(msg->payload, tones);
    int matches = 0;
    for (int k = 0; k < NN; ++k) {
        if (k % SYNC_SPACING < 4) continue;
        float peak = 0;
        int strongest = -1;
        for (int t = 0; t < 4; ++t) {
            const kiss_fft_cpx z = d->symbols[k][t];
            float power = z.r * z.r + z.i * z.i;
            if (power > peak) { peak = power; strongest = t; }
        }
        if (strongest == tones[k + 1]) ++matches; // skip the initial ramp symbol
    }
    return 5 * matches >= 2 * FT4_ND ? result : 0;
}

// For a fixed carrier phase the most likely tone in each neighboring symbol
// can be chosen independently. Maximize over a small uniform phase grid to
// approximate the coherent window without enumerating the tone sequences.
int qs_ft4demod_try_coherent(const qs_ft4demod_t* d, int iters, int osd, ftx_message_t* msg)
{
    enum { PHASES = 16 };
    float proj[PHASES][NN][4], peak[PHASES][NN + 1];
    int known[NN];
    for (int k = 0; k < NN; ++k) known[k] = -1;
    for (int m = 0; m < 4; ++m)
        for (int j = 0; j < 4; ++j)
            known[kSyncAt[m] + j] = kGray4[kCostas4[m][j]];

    for (int q = 0; q < PHASES; ++q) {
        const kiss_fft_cpx u = d->tone[1][q * NSS / PHASES];
        peak[q][0] = 0;
        for (int k = 0; k < NN; ++k) {
            float* v = proj[q][k];
            for (int t = 0; t < 4; ++t) {
                const kiss_fft_cpx z = d->symbols[k][kGray4[t]];
                v[t] = z.r * u.r + z.i * u.i;
            }
            const float p = known[k] >= 0 ? v[known[k]]
                : fmaxf(fmaxf(v[0], v[1]), fmaxf(v[2], v[3]));
            peak[q][k + 1] = peak[q][k] + p;
        }
    }

    for (int radius = 3; radius <= 4; ++radius) {
        float llr[FTX_LDPC_N];
        for (int k = 0; k < FTX_LDPC_N / 2; ++k) {
            const int sym = 4 + k + 4 * (k / 29);
            const int a = sym - radius;
            const int b = sym + radius + 1;
            float scores[4] = { 0 };
            for (int q = 0; q < PHASES; ++q) {
                const float* v = proj[q][sym];
                const float other = peak[q][b] - peak[q][a] - (peak[q][sym + 1] - peak[q][sym]);
                for (int t = 0; t < 4; ++t)
                    scores[t] = fmaxf(scores[t], other + v[t]);
            }
            qs_bit_metrics(scores, 2, llr + 2 * k);
        }
        normalize(llr, FTX_LDPC_N);
        for (int k = 0; k < FTX_LDPC_N; ++k) llr[k] *= 3.5f;
        if (try_one(llr, iters, msg)) return 1;
        if (osd && qs_osd_recover(llr, 1, msg)) return 2;
    }
    return try_pilot_phase(d, iters, osd, msg);
}

const float* qs_ft4demod_metrics(const qs_ft4demod_t* d, int metric)
{
    return metric >= 0 && metric < 3 ? d->bmet[metric] : NULL;
}

void qs_ft4demod_position(const qs_ft4demod_t* d, double* freq, double* start)
{
    *freq = d->f1;
    *start = d->t1;
}

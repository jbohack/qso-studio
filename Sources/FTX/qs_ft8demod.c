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
#include <fft/kiss_fftr.h>
#include <ft8/constants.h>
#include <ft8/crc.h>
#include <ft8/ldpc.h>
#include <ft8/message.h>
#include "qs_osd.h"
#include "qs_ft8demod.h"

enum { NFFT1 = 192000, NFFT2 = 3200, NSPS2 = 32, NN = 79 };

static const int kCostas[7] = { 3, 1, 4, 0, 6, 5, 2 };
static const int kGray[8] = { 0, 1, 3, 2, 5, 6, 4, 7 };

struct qs_ft8demod {
    const struct qs_ft8demod* parent; // a worker: uses the parent's slot spectrum
    kiss_fftr_cfg fwd;
    kiss_fft_cfg inv;
    float* in;
    kiss_fft_cpx* X;              // spectrum of the slot, NFFT1/2+1 bins
    kiss_fft_cpx* c1;             // NFFT2 scratch
    kiss_fft_cpx* cd;             // downsampled signal, NFFT2 samples at 200 Hz
    float taper[101];
    // The candidate prepared last: soft bits and where it was found.
    float bmet[4][FTX_LDPC_N];
    double f1, t1;
    kiss_fft_cpx csync[7][NSPS2]; // Costas tone references
    kiss_fft_cpx twk[11][NSPS2];  // frequency tweaks, -2.5..2.5 Hz in 0.5 Hz steps
    kiss_fft_cpx dft[8][NSPS2];   // e^(-2 pi i t j / 32)
};

static qs_ft8demod_t* make(const qs_ft8demod_t* parent)
{
    qs_ft8demod_t* d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->parent = parent;
    if (!parent) {
        d->fwd = kiss_fftr_alloc(NFFT1, 0, NULL, NULL);
        d->in = malloc(sizeof(float) * NFFT1);
        d->X = malloc(sizeof(kiss_fft_cpx) * (NFFT1 / 2 + 1));
    }
    d->inv = kiss_fft_alloc(NFFT2, 1, NULL, NULL);
    d->c1 = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    d->cd = malloc(sizeof(kiss_fft_cpx) * NFFT2);
    if ((!parent && (!d->fwd || !d->in || !d->X)) || !d->inv || !d->c1 || !d->cd) { qs_ft8demod_free(d); return NULL; }
    for (int i = 0; i <= 100; ++i) d->taper[i] = 0.5f * (1.0f + cosf(i * (float)M_PI / 100));
    for (int i = 0; i < 7; ++i) {
        double phi = 0, dphi = 2 * M_PI * kCostas[i] / NSPS2;
        for (int k = 0; k < NSPS2; ++k) { d->csync[i][k].r = (float)cos(phi); d->csync[i][k].i = (float)sin(phi); phi += dphi; }
    }
    for (int f = 0; f < 11; ++f)
        for (int k = 0; k < NSPS2; ++k) {
            double phi = 2 * M_PI * (f - 5) * 0.5 / 200.0 * k;
            d->twk[f][k].r = (float)cos(phi); d->twk[f][k].i = (float)sin(phi);
        }
    for (int t = 0; t < 8; ++t)
        for (int j = 0; j < NSPS2; ++j) {
            double a = -2 * M_PI * t * j / NSPS2;
            d->dft[t][j].r = (float)cos(a); d->dft[t][j].i = (float)sin(a);
        }
    return d;
}

qs_ft8demod_t* qs_ft8demod_new(void) { return make(NULL); }

qs_ft8demod_t* qs_ft8demod_new_worker(const qs_ft8demod_t* parent) { return parent ? make(parent) : NULL; }

void qs_ft8demod_free(qs_ft8demod_t* d)
{
    if (!d) return;
    if (d->fwd) kiss_fftr_free(d->fwd);
    if (d->inv) kiss_fft_free(d->inv);
    free(d->in); free(d->X); free(d->c1); free(d->cd);
    free(d);
}

void qs_ft8demod_load(qs_ft8demod_t* d, const float* x, int n)
{
    if (d->parent) return;
    if (n > NFFT1) n = NFFT1;
    memcpy(d->in, x, sizeof(float) * n);
    memset(d->in + n, 0, sizeof(float) * (NFFT1 - n));
    kiss_fftr(d->fwd, d->in, d->X);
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
    kiss_fft(d->inv, d->c1, d->cd);
    const float fac = 1.0f / sqrtf((float)NFFT1 * NFFT2);
    for (int i = 0; i < NFFT2; ++i) { d->cd[i].r *= fac; d->cd[i].i *= fac; }
}

/// Costas correlation power at start sample i0, for frequency tweak f (0..10 = -2.5..2.5 Hz).
static float sync8d(const qs_ft8demod_t* d, int i0, int f)
{
    float sync = 0;
    for (int i = 0; i < 7; ++i) {
        for (int m = 0; m < 3; ++m) {
            int start = i0 + (i + 36 * m) * NSPS2;
            if (start < 0 || start + NSPS2 > NFFT2) continue;
            float zr = 0, zi = 0;
            for (int k = 0; k < NSPS2; ++k) {
                // reference = csync * tweak; accumulate cd * conj(reference)
                const kiss_fft_cpx a = d->csync[i][k], w = d->twk[f][k];
                float rr = a.r * w.r - a.i * w.i, ri = a.r * w.i + a.i * w.r;
                const kiss_fft_cpx c = d->cd[start + k];
                zr += c.r * rr + c.i * ri;
                zi += c.i * rr - c.r * ri;
            }
            sync += zr * zr + zi * zi;
        }
    }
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

static int try_ldpc(const float* llr_in, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    const float* received, ftx_message_t* msg, int* hard_errors)
{
    float llr[FTX_LDPC_N];
    memcpy(llr, llr_in, sizeof(llr));
    if (ap_bits && ap_mask) {
        float apmag = 0;
        for (int i = 0; i < FTX_LDPC_N; ++i) apmag = fmaxf(apmag, fabsf(llr[i]));
        apmag *= 1.01f;
        for (int i = 0; i < 77; ++i) if (ap_mask[i]) llr[i] = ap_bits[i] ? apmag : -apmag;
    }
    uint8_t plain[FTX_LDPC_N];
    int errors = 0;
    bp_decode(llr, iters, plain, &errors);
    if (errors > 0) return 0;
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
    msg->hash = crc_rx;
    for (int i = 0; i < 10; ++i) msg->payload[i] = a91[i];
    if (hard_errors) {
        int e = 0;
        for (int i = 0; i < FTX_LDPC_N; ++i) {
            if (ap_mask && i < 77 && ap_mask[i]) continue;
            if ((received[i] > 0) != (plain[i] != 0)) ++e;
        }
        *hard_errors = e;
    }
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
        float s = sync8d(d, i, 5);
        if (s > smax) { smax = s; ibest = i; }
    }
    double delbest = 0;
    smax = -1;
    for (int k = 0; k <= 10; ++k) {
        float s = sync8d(d, ibest, k);
        if (s > smax) { smax = s; delbest = (k - 5) * 0.5; }
    }
    double f1 = f0 + delbest;
    if (delbest != 0) downsample(d, f1);
    smax = -1;
    int i2 = ibest;
    for (int i = ibest - 4; i <= ibest + 4; ++i) {
        float s = sync8d(d, i, 5);
        if (s > smax) { smax = s; i2 = i; }
    }
    ibest = i2;

    // 2. Symbol spectra.
    static QS_TLS kiss_fft_cpx cs[NN][8];
    static QS_TLS float s8[NN][8];
    for (int k = 0; k < NN; ++k) {
        int i1 = ibest + k * NSPS2;
        for (int t = 0; t < 8; ++t) {
            float zr = 0, zi = 0;
            if (i1 >= 0 && i1 + NSPS2 <= NFFT2) {
                for (int j = 0; j < NSPS2; ++j) {
                    float c = d->dft[t][j].r, s = d->dft[t][j].i;
                    zr += d->cd[i1 + j].r * c - d->cd[i1 + j].i * s;
                    zi += d->cd[i1 + j].r * s + d->cd[i1 + j].i * c;
                }
            }
            cs[k][t].r = (float)zr; cs[k][t].i = (float)zi;
            s8[k][t] = sqrtf(zr * zr + zi * zi);
        }
    }
    // Sync quality: how many Costas symbols are the strongest tone (WSJT-X skips <= 6 of 21).
    int nsync = 0;
    for (int m = 0; m < 3; ++m)
        for (int k = 0; k < 7; ++k) {
            int sym = k + 36 * m, best = 0;
            for (int t = 1; t < 8; ++t) if (s8[sym][t] > s8[sym][best]) best = t;
            if (best == kCostas[k]) nsync++;
        }
    if (nsync <= 6) return 0;

    // 3. Soft bits.
    float *bmeta = d->bmet[0], *bmetb = d->bmet[1], *bmetc = d->bmet[2], *bmetd = d->bmet[3];
    memset(d->bmet, 0, sizeof d->bmet);
    static QS_TLS float s2[512];
    for (int nsym = 1; nsym <= 3; ++nsym) {
        int nt = 1 << (3 * nsym);
        int ibmax = nsym == 1 ? 2 : nsym == 2 ? 5 : 8;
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
                    s2[i] = (float)sqrt(r * r + im * im);
                }
                int i32 = k * 3 + ihalf * 87;
                for (int ib = 0; ib <= ibmax; ++ib) {
                    if (i32 + ib >= FTX_LDPC_N) continue;
                    int bit = ibmax - ib;
                    float m1 = -1e30f, m0 = -1e30f;
                    for (int i = 0; i < nt; ++i) {
                        if ((i >> bit) & 1) { if (s2[i] > m1) m1 = s2[i]; }
                        else if (s2[i] > m0) m0 = s2[i];
                    }
                    float bm = m1 - m0;
                    if (nsym == 1) {
                        bmeta[i32 + ib] = bm;
                        float den = fmaxf(m1, m0);
                        bmetd[i32 + ib] = den > 0 ? bm / den : 0;
                    } else if (nsym == 2) bmetb[i32 + ib] = bm;
                    else bmetc[i32 + ib] = bm;
                }
            }
        }
    }
    normalize(bmeta, FTX_LDPC_N); normalize(bmetb, FTX_LDPC_N);
    normalize(bmetc, FTX_LDPC_N); normalize(bmetd, FTX_LDPC_N);
    const float scalefac = 2.83f;
    for (int i = 0; i < FTX_LDPC_N; ++i) { bmeta[i] *= scalefac; bmetb[i] *= scalefac; bmetc[i] *= scalefac; bmetd[i] *= scalefac; }

    d->f1 = f1;
    d->t1 = ibest / 200.0;
    return 1;
}

int qs_ft8demod_try(qs_ft8demod_t* d, int iters, const uint8_t* ap_bits, const uint8_t* ap_mask,
                    ftx_message_t* msg, int* hard_errors, double* f_out, double* t_out)
{
    // WSJT-X's order: single-symbol, 2- and 3-symbol coherent, normalized; with AP, the
    // single-symbol and 3-symbol metrics.
    static const int order_plain[4] = { 0, 1, 2, 3 }, order_ap[2] = { 0, 2 };
    const int* order = ap_bits ? order_ap : order_plain;
    int norder = ap_bits ? 2 : 4;
    for (int j = 0; j < norder; ++j) {
        if (try_ldpc(d->bmet[order[j]], iters, ap_bits, ap_mask, d->bmet[0], msg, hard_errors)) {
            if (f_out) *f_out = d->f1;
            if (t_out) *t_out = d->t1;
            return 1;
        }
    }
    return 0;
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

// QSO Studio's FT8/FT4 engine over ft8_lib. See qs_engine.h.
#include "qs_engine.h"

#include <math.h>
#include <stdio.h>
#include <ctype.h>
#include <stdlib.h>
#include <string.h>

#include <common/monitor.h>
#include <ft8/constants.h>
#include <ft8/decode.h>
#include <ft8/encode.h>
#include "qs_ft8demod.h"
#include "qs_ft4demod.h"

// The WSJT-X-style demodulator for the protocol (FT8 or FT4), behind one interface.
static void* dm_new(int ft4) { return ft4 ? (void*)qs_ft4demod_new() : (void*)qs_ft8demod_new(); }
static void* dm_worker(int ft4, void* p) { return ft4 ? (void*)qs_ft4demod_new_worker(p) : (void*)qs_ft8demod_new_worker(p); }
static void dm_free(int ft4, void* d) { if (ft4) qs_ft4demod_free(d); else qs_ft8demod_free(d); }
static void dm_load(int ft4, void* d, const float* x, int n) { if (ft4) qs_ft4demod_load(d, x, n); else qs_ft8demod_load(d, x, n); }
static int dm_prepare(int ft4, void* d, double f, double t) { return ft4 ? qs_ft4demod_prepare(d, f, t) : qs_ft8demod_prepare(d, f, t); }
static int dm_try_osd(int ft4, void* d, int order2, const uint8_t* b, const uint8_t* m, ftx_message_t* msg, int* herr, float* dmin)
{
    return ft4 ? qs_ft4demod_try_osd(d, order2, b, m, msg, herr, dmin) : qs_ft8demod_try_osd(d, order2, b, m, msg, herr, dmin);
}
static int dm_try(int ft4, void* d, int iters, const uint8_t* b, const uint8_t* m, ftx_message_t* msg, int* herr)
{
    return ft4 ? qs_ft4demod_try(d, iters, b, m, msg, herr, NULL, NULL) : qs_ft8demod_try(d, iters, b, m, msg, herr, NULL, NULL);
}
#include "qs_port.h"
#include <ft8/message.h>
#include <fft/kiss_fftr.h>

// MARK: - Callsign hash table (resolves <...> references), shared by decoding and encoding

#define HASH_SIZE 1024
/// `seq`: when the call was last saved (a counter). A 10- or 12-bit hash matches several calls once
/// a few hundred are known; the latest one heard is the likely one (WSJT-X keeps the last writer).
typedef struct { char call[12]; uint32_t hash; uint32_t seq; } hash_entry_t;
static hash_entry_t g_hash[HASH_SIZE]; // hash: 8 MSB age, 22 LSB hash
static int g_hash_count = 0;
static uint32_t g_hash_seq = 0;
/// Our own call and the station we're working (qs_set_ap): looked up before the table, as WSJT-X
/// checks mycall13 and dxcall13 first, so an RR73 to us never reads as a colliding call.
typedef struct { char call[12]; uint32_t n22; } hash_pin_t;
static hash_pin_t g_pin_my, g_pin_dx;
static qs_mutex_t g_hash_lock = QS_MUTEX_INIT;

static int hash_home(uint32_t n22) { return (int)((((n22 >> 12) & 0x3FFu) * 23u) % HASH_SIZE); }

static void hash_save(const char* call, uint32_t hash)
{
    qs_mutex_lock(&g_hash_lock);
    int idx = hash_home(hash);
    for (int probes = 0; probes < HASH_SIZE && g_hash[idx].call[0] != '\0'; ++probes) {
        if ((g_hash[idx].hash & 0x3FFFFFu) == hash && strcmp(g_hash[idx].call, call) == 0) {
            g_hash[idx].hash &= 0x3FFFFFu; // seen again: age 0
            g_hash[idx].seq = ++g_hash_seq;
            qs_mutex_unlock(&g_hash_lock);
            return;
        }
        idx = (idx + 1) % HASH_SIZE;
    }
    if (g_hash[idx].call[0] == '\0' && g_hash_count < HASH_SIZE - 16) {
        strncpy(g_hash[idx].call, call, 11);
        g_hash[idx].call[11] = '\0';
        g_hash[idx].hash = hash & 0x3FFFFFu;
        g_hash[idx].seq = ++g_hash_seq;
        g_hash_count++;
    }
    qs_mutex_unlock(&g_hash_lock);
}

static bool hash_lookup(ftx_callsign_hash_type_t type, uint32_t hash, char* call)
{
    uint8_t shift = (type == FTX_CALLSIGN_HASH_10_BITS) ? 12 : (type == FTX_CALLSIGN_HASH_12_BITS ? 10 : 0);
    qs_mutex_lock(&g_hash_lock);
    const hash_pin_t* pins[2] = { &g_pin_my, &g_pin_dx };
    for (int k = 0; k < 2; ++k) {
        if (pins[k]->call[0] && (pins[k]->n22 >> shift) == hash) {
            strcpy(call, pins[k]->call);
            qs_mutex_unlock(&g_hash_lock);
            return true;
        }
    }
    // Every call with this hash has the same 10 top bits, so the same home slot: they're all in
    // the probe chain from there to the first empty slot. The most recently saved one wins.
    int idx = (int)((((hash >> (12 - shift)) & 0x3FFu) * 23u) % HASH_SIZE), best = -1;
    for (int probes = 0; probes < HASH_SIZE && g_hash[idx].call[0] != '\0'; ++probes) {
        if (((g_hash[idx].hash & 0x3FFFFFu) >> shift) == hash && (best < 0 || g_hash[idx].seq - g_hash[best].seq < 0x80000000u))
            best = idx;
        idx = (idx + 1) % HASH_SIZE;
    }
    if (best >= 0) strcpy(call, g_hash[best].call);
    else call[0] = '\0';
    qs_mutex_unlock(&g_hash_lock);
    return best >= 0;
}

/// Pins our call and the DX call (either may be NULL or "": none).
static void hash_pin(const char* mycall, const char* dxcall)
{
    hash_pin_t my = { { 0 }, 0 }, dx = { { 0 }, 0 };
    if (mycall && strlen(mycall) < sizeof my.call && ftx_callsign_hash22(mycall, &my.n22)) strcpy(my.call, mycall);
    if (dxcall && strlen(dxcall) < sizeof dx.call && ftx_callsign_hash22(dxcall, &dx.n22)) strcpy(dx.call, dxcall);
    qs_mutex_lock(&g_hash_lock);
    g_pin_my = my;
    g_pin_dx = dx;
    qs_mutex_unlock(&g_hash_lock);
}

/// Ages every entry by one slot; drops those not seen for max_age slots. The table is rebuilt
/// from the survivors: with linear probing, simply emptying a slot would cut the probe chain and
/// hide every call stored past it (a W1AW/4 reply would decode as <...>).
static void hash_age(uint8_t max_age)
{
    static hash_entry_t keep[HASH_SIZE];
    qs_mutex_lock(&g_hash_lock);
    int nkeep = 0;
    for (int i = 0; i < HASH_SIZE; ++i) {
        if (g_hash[i].call[0] == '\0') continue;
        uint8_t age = (uint8_t)(g_hash[i].hash >> 24);
        if (age > max_age) continue;
        keep[nkeep] = g_hash[i];
        keep[nkeep].hash = (((uint32_t)age + 1u) << 24) | (g_hash[i].hash & 0x3FFFFFu);
        nkeep++;
    }
    memset(g_hash, 0, sizeof g_hash);
    g_hash_count = 0;
    for (int k = 0; k < nkeep; ++k) {
        int idx = hash_home(keep[k].hash & 0x3FFFFFu);
        while (g_hash[idx].call[0] != '\0') idx = (idx + 1) % HASH_SIZE;
        g_hash[idx] = keep[k];
        g_hash_count++;
    }
    qs_mutex_unlock(&g_hash_lock);
}

static ftx_callsign_hash_interface_t g_hash_if = { .lookup_hash = hash_lookup, .save_hash = hash_save };

void qs_remember_call(const char* call)
{
    if (!call || !call[0]) return;
    char text[QS_MAX_TEXT];
    snprintf(text, sizeof(text), "CQ %s", call);
    ftx_message_t msg;
    ftx_message_init(&msg);
    ftx_message_encode(&msg, &g_hash_if, text); // saves the call's hash as a side effect
}

int qs_call_is_standard(const char* call)
{
    return call && ftx_callsign_is_standard(call);
}

// MARK: - Decoding

/// The STFT reports a signal this much later than it starts (measured against WSJT-X and synthesized
/// signals).
#define QS_DT_BIAS 0.13f
#ifndef QS_SNR_OFFSET
#define QS_SNR_OFFSET 0.0
#endif

struct qs_decoder {
    int protocol;
    monitor_t mon;
    void* demod;                  // WSJT-X-style demodulation, FT8 or FT4 (holds the slot's spectrum)
    int nworkers;                 // candidates are demodulated in parallel, one scratch each
    void* workers[16];
    // AP templates: [0] CQ, [1] my call, [2] my call + DX call.
    int ap_ok[3];
    uint8_t ap_bits[3][77], ap_mask[3][77];
    char ap_my[16], ap_dx[16];
    float ap_dx_freq;
};

static void payload_bits(const ftx_message_t* m, uint8_t* bits)
{
    for (int i = 0; i < 77; ++i) bits[i] = (m->payload[i / 8] >> (7 - i % 8)) & 1;
}

/// Builds one AP template from a sample message; mask covers bits [0, nbits) and i3.
static int ap_template(const char* text, int nbits, uint8_t* bits, uint8_t* mask)
{
    ftx_message_t m;
    ftx_message_init(&m);
    // No hash table: the placeholder calls (K1ABC) mustn't go into it. Hashes are still computed.
    if (ftx_message_encode(&m, NULL, text) != FTX_MESSAGE_RC_OK) return 0;
    if (ftx_message_get_i3(&m) != 1) return 0;            // standard messages only
    payload_bits(&m, bits);
    for (int i = 0; i < 77; ++i) mask[i] = (i < nbits || i >= 74) ? 1 : 0;
    return 1;
}

/// A call as type 1 messages carry it: in full if standard, else hashed ("<PJ4/K1ABC>").
static void ap_call(char* out, size_t size, const char* call)
{
    snprintf(out, size, ftx_callsign_is_standard(call) ? "%s" : "<%s>", call);
}

void qs_set_ap(qs_decoder_t* d, const char* mycall, const char* dxcall, float dx_freq)
{
    if (!d) return;
    char t[64], my[24], dx[24];
    memset(d->ap_ok, 0, sizeof(d->ap_ok));
    d->ap_my[0] = d->ap_dx[0] = 0;
    // Hashed calls to us (and from the DX) resolve to them first.
    hash_pin(mycall, dxcall);
    d->ap_ok[0] = ap_template("CQ K1ABC FN42", 29, d->ap_bits[0], d->ap_mask[0]);
    if (mycall && *mycall && strlen(mycall) < sizeof(d->ap_my)) {
        // A nonstandard call of ours reaches us hashed: "<KD0TST/4> K1ABC -05".
        ap_call(my, sizeof my, mycall);
        snprintf(t, sizeof t, "%s K1ABC FN42", my);
        if (strcmp(mycall, "K1ABC") == 0) snprintf(t, sizeof t, "%s W9XYZ FN42", my);
        d->ap_ok[1] = ap_template(t, 29, d->ap_bits[1], d->ap_mask[1]);
        if (d->ap_ok[1]) strcpy(d->ap_my, mycall);
        if (d->ap_ok[1] && dxcall && *dxcall && strlen(dxcall) < sizeof(d->ap_dx)) {
            ap_call(dx, sizeof dx, dxcall);
            snprintf(t, sizeof t, "%s %s FN42", my, dx);
            d->ap_ok[2] = ap_template(t, 58, d->ap_bits[2], d->ap_mask[2]);
            if (d->ap_ok[2]) strcpy(d->ap_dx, dxcall);
        }
    }
    d->ap_dx_freq = dx_freq;
}

/// `text` starts with `call`, bracketed or not (a nonstandard call is sent hashed and decodes as
/// <W1AW/4>), then a space or the end. Returns what follows it, or NULL.
static const char* starts_with_call(const char* text, const char* call)
{
    int br = *text == '<';
    const char* p = text + br;
    size_t m = strlen(call);
    if (m == 0 || strncmp(p, call, m) != 0) return NULL;
    p += m;
    if (br && *p++ != '>') return NULL;
    if (*p != ' ' && *p != 0) return NULL;
    return *p ? p + 1 : p;
}

/// The decoded text fits what AP assumed (guards against false AP decodes).
static int ap_consistent(int type, const char* text, const char* my, const char* dx)
{
    if (type == 1) return strncmp(text, "CQ ", 3) == 0;
    const char* p = starts_with_call(text, my);
    if (!p) return 0;
    if (type == 3 && !starts_with_call(p, dx)) return 0;
    return 1;
}

qs_decoder_t* qs_decoder_new(int protocol, float f_min, float f_max)
{
    qs_decoder_t* d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->protocol = protocol;
    monitor_config_t cfg = {
        .f_min = f_min, .f_max = f_max, .sample_rate = 12000, .time_osr = 2, .freq_osr = 2,
        .protocol = protocol == QS_FT4 ? FTX_PROTOCOL_FT4 : FTX_PROTOCOL_FT8,
    };
    monitor_init(&d->mon, &cfg);
    if (!getenv("QS_NO_DEMOD")) d->demod = dm_new(protocol == QS_FT4);
    int ncpu = qs_cpu_count();
    if (getenv("QS_THREADS")) ncpu = atoi(getenv("QS_THREADS"));
    d->nworkers = ncpu < 1 ? 1 : ncpu > 16 ? 16 : ncpu;
    if (d->demod)
        for (int w = 0; w < d->nworkers; ++w) d->workers[w] = dm_worker(protocol == QS_FT4, d->demod);
    return d;
}

void qs_decoder_free(qs_decoder_t* d)
{
    if (!d) return;
    monitor_free(&d->mon);
    for (int w = 0; w < d->nworkers; ++w) if (d->workers[w]) dm_free(d->protocol == QS_FT4, d->workers[w]);
    if (d->demod) dm_free(d->protocol == QS_FT4, d->demod);
    free(d);
}

// MARK: - SNR and DT (WSJT-X conventions)
//
// Signal: the power in each symbol's own tone, from a symbol-long DFT at the exact tone frequency
// (time and frequency refined around the candidate). Noise: WSJT-X's baseline, a 5th-degree
// polynomial through the lowest 10% of the slot's average spectrum in each tenth of 200-3000 Hz.
// SNR is referred to 2500 Hz.

typedef struct { double coef[6]; double i0, span, df; int ok; } qs_base_t;

static int cmp_float(const void* a, const void* b) { float x = *(const float*)a, y = *(const float*)b; return x < y ? -1 : x > y; }

static void rect_baseline(const float* x, int n, int nsym, float fa, float fb, qs_base_t* b)
{
    memset(b, 0, sizeof(*b));
    int nb = nsym / 2 + 1;
    double* spec = calloc(nb, sizeof(double));
    kiss_fftr_cfg cfg = kiss_fftr_alloc(nsym, 0, NULL, NULL);
    kiss_fft_cpx* out = malloc(sizeof(kiss_fft_cpx) * nb);
    float* in = malloc(sizeof(float) * nsym);
    float* tmp = malloc(sizeof(float) * nb);
    double* xs = malloc(sizeof(double) * nb);
    double* ys = malloc(sizeof(double) * nb);
    if (!spec || !cfg || !out || !in || !tmp || !xs || !ys) goto done;
    int frames = 0;
    for (int pos = 0; pos + nsym <= n; pos += nsym, ++frames) {
        memcpy(in, x + pos, sizeof(float) * nsym);
        kiss_fftr(cfg, in, out);
        for (int k = 0; k < nb; ++k) spec[k] += (double)out[k].r * out[k].r + (double)out[k].i * out[k].i;
    }
    if (frames == 0) goto done;
    b->df = 12000.0 / nsym;
    int ia = (int)(fa / b->df), ib = (int)(fb / b->df);
    if (ib > nb - 1) ib = nb - 1;
    for (int k = ia; k <= ib; ++k) spec[k] = 10 * log10(spec[k] / frames + 1e-30);
    int len = (ib - ia + 1) / 10, m = 0;
    if (len < 4) goto done;
    b->i0 = (ia + ib) / 2.0;
    b->span = ib - ia;
    for (int seg = 0; seg < 10; ++seg) {
        int ja = ia + seg * len;
        for (int i = 0; i < len; ++i) tmp[i] = (float)spec[ja + i];
        qsort(tmp, len, sizeof(float), cmp_float);
        float base = tmp[len / 10];
        for (int i = ja; i < ja + len; ++i)
            if (spec[i] <= base) { xs[m] = (i - b->i0) / b->span; ys[m] = spec[i]; m++; }
    }
    enum { T = 6 };
    double A[T][T + 1];
    memset(A, 0, sizeof(A));
    for (int k = 0; k < m; ++k) {
        double pw[T]; pw[0] = 1;
        for (int j = 1; j < T; ++j) pw[j] = pw[j - 1] * xs[k];
        for (int r = 0; r < T; ++r) { for (int c = 0; c < T; ++c) A[r][c] += pw[r] * pw[c]; A[r][T] += pw[r] * ys[k]; }
    }
    for (int col = 0; col < T; ++col) {
        int piv = col;
        for (int r = col + 1; r < T; ++r) if (fabs(A[r][col]) > fabs(A[piv][col])) piv = r;
        for (int c = 0; c <= T; ++c) { double t = A[col][c]; A[col][c] = A[piv][c]; A[piv][c] = t; }
        if (fabs(A[col][col]) < 1e-12) goto done;
        for (int r = 0; r < T; ++r) if (r != col) {
            double f = A[r][col] / A[col][col];
            for (int c = col; c <= T; ++c) A[r][c] -= f * A[col][c];
        }
    }
    for (int j = 0; j < T; ++j) b->coef[j] = A[j][T] / A[j][j];
    b->ok = 1;
done:
    free(spec); free(out); free(in); free(tmp); free(xs); free(ys);
    if (cfg) kiss_fftr_free(cfg);
}

static double baseline_power(const qs_base_t* b, double f)
{
    double x = (f / b->df - b->i0) / b->span, y = 0, p = 1;
    if (x < -0.5) x = -0.5;
    if (x > 0.5) x = 0.5;
    for (int j = 0; j < 6; ++j) { y += b->coef[j] * p; p *= x; }
    return pow(10.0, y / 10.0);
}

/// Mean tone power over the message for a start sample and tone-0 frequency.
static double tone_power(const float* x, int n, int start, double f0, const uint8_t* tones, int ntones, int nsym,
                         double spacing, int stride)
{
    double sum = 0;
    int count = 0;
    for (int i = 0; i < ntones; i += stride) {
        int a = start + i * nsym;
        if (a < 0 || a + nsym > n) continue;
        double w = 2 * M_PI * (f0 + tones[i] * spacing) / 12000.0;
        double cr = cos(w), ci = -sin(w), pr = 1, pi = 0, re = 0, im = 0;
        for (int k = 0; k < nsym; ++k) {
            double v = x[a + k];
            re += v * pr; im += v * pi;
            double t = pr * cr - pi * ci; pi = pr * ci + pi * cr; pr = t;
        }
        sum += re * re + im * im;
        count++;
    }
    return count ? sum / count : 0;
}

/// SNR (2500 Hz) and DT for a decode. `t` is the candidate's start time from the waterfall.
static void measure(int protocol, const float* x, int n, const qs_base_t* base, const ftx_message_t* msg,
                    double t, double f0, int* snr, float* dt, int* startOut, double* freqOut, uint8_t* tones)
{
    int ft4 = protocol == QS_FT4;
    int ntones = ft4 ? QS_FT4_TONES : QS_FT8_TONES;
    if (ft4) ft4_encode(msg->payload, tones); else ft8_encode(msg->payload, tones);
    int nsym = ft4 ? 576 : 1920;
    double spacing = 12000.0 / nsym;
    // FT4's tone list includes a ramp symbol at each end; it starts one symbol earlier.
    double center = t - QS_DT_BIAS * (ft4 ? 0.3 : 1.0);
    // Coarse (1/8 symbol, every 3rd symbol), then fine (1/48 symbol), then frequency (1/10 tone).
    int bestStart = (int)lround(center * 12000), c0 = bestStart;
    double bestP = -1;
    for (int k = -4; k <= 4; ++k) {
        int st = c0 + k * nsym / 8;
        double p = tone_power(x, n, st, f0, tones, ntones, nsym, spacing, 3);
        if (p > bestP) { bestP = p; bestStart = st; }
    }
    c0 = bestStart; bestP = -1;
    for (int k = -3; k <= 3; ++k) {
        int st = c0 + k * nsym / 48;
        double p = tone_power(x, n, st, f0, tones, ntones, nsym, spacing, 2);
        if (p > bestP) { bestP = p; bestStart = st; }
    }
    double bestF = f0;
    bestP = -1;
    for (int k = -3; k <= 3; ++k) {
        double f = f0 + k * spacing / 8;
        double p = tone_power(x, n, bestStart, f, tones, ntones, nsym, spacing, 2);
        if (p > bestP) { bestP = p; bestF = f; }
    }
    bestP = tone_power(x, n, bestStart, bestF, tones, ntones, nsym, spacing, 1);
    *dt = (float)((double)bestStart / 12000.0 - 0.5);    // DT 0: the signal starts 0.5 s in (as jt9)
    *startOut = bestStart;
    *freqOut = bestF;
    double noise = base && base->ok ? baseline_power(base, bestF + spacing * (ft4 ? 1.5 : 3.5)) : 0;
    if (noise <= 0) { *snr = -24; return; }
    // Calibrated against WSJT-X 3.x on live 40 m audio (23 decodes, rms 2.1 dB): WSJT-X's own
    // normalization behaves like half the measured (signal + noise) / noise ratio.
    double ratio = 0.5 * bestP / noise - 1.0;
    double v = ratio > 0 ? 10.0 * log10(ratio) + 10.0 * log10(spacing / 2500.0) + 8.2 + QS_SNR_OFFSET : -24;
    if (v < -24) v = -24;
    if (v > 49) v = 49;
    *snr = (int)lround(v);
}


static void gfsk_pulse(int n_spsym, float bt, int offset, float* pulse);

/// Moving average of a complex sequence over `w` samples (centered; shorter at the ends).
static void smooth(float* re, float* im, int n, int w, float* tr, float* ti)
{
    double sr = 0, si = 0;
    int h = w / 2, lo = 0, hi = -1;          // window [lo, hi]
    for (int k = 0; k < n; ++k) {
        int a = k - h < 0 ? 0 : k - h, b = k + h >= n ? n - 1 : k + h;
        while (hi < b) { ++hi; sr += re[hi]; si += im[hi]; }
        while (lo < a) { sr -= re[lo]; si -= im[lo]; ++lo; }
        int cnt = hi - lo + 1;
        tr[k] = (float)(sr / cnt); ti[k] = (float)(si / cnt);
    }
    memcpy(re, tr, sizeof(float) * n);
    memcpy(im, ti, sizeof(float) * n);
}

/// The phase of the transmitted GFSK waveform (as qs_synth makes it), tone 0 at f0.
static void gfsk_phase(int protocol, const uint8_t* tones, int ntones, int nsym, double f0, double* phase)
{
    float bt = protocol == QS_FT4 ? 1.0f : 2.0f;
    int n_wave = ntones * nsym, n_dphi = n_wave + 2 * nsym;
    double* dphi = malloc(sizeof(double) * n_dphi);
    float* pulse = malloc(sizeof(float) * 3 * nsym);
    if (!dphi || !pulse) { free(dphi); free(pulse); memset(phase, 0, sizeof(double) * n_wave); return; }
    double dphi_peak = 2 * M_PI / nsym;
    for (int i = 0; i < n_dphi; ++i) dphi[i] = 2 * M_PI * f0 / 12000.0;
    gfsk_pulse(nsym, bt, 0, pulse);
    for (int i = 0; i < ntones; ++i)
        for (int j = 0; j < 3 * nsym; ++j) dphi[j + i * nsym] += dphi_peak * tones[i] * pulse[j];
    for (int j = 0; j < 2 * nsym; ++j) {
        dphi[j] += dphi_peak * pulse[j + nsym] * tones[0];
        dphi[j + ntones * nsym] += dphi_peak * pulse[j] * tones[ntones - 1];
    }
    double phi = 0;
    for (int k = 0; k < n_wave; ++k) { phase[k] = phi; phi = fmod(phi + dphi[k + nsym], 2 * M_PI); }
    free(dphi);
    free(pulse);
}

/// Removes a decoded signal from the audio, as WSJT-X's subtractft8 does: the exact GFSK
/// waveform is rebuilt, its complex amplitude is followed through the slot with a slow filter
/// (about two symbols), and that is subtracted. The frequency is first refined from how the
/// amplitude's phase turns. Weaker signals under a strong one survive this.
static void subtract(float* x, int n, int start, double f0, const uint8_t* tones, int ntones, int nsym, double spacing, int protocol)
{
    (void)spacing;
    int nw = ntones * nsym;
    double* ph = malloc(sizeof(double) * nw);
    float *cr = malloc(sizeof(float) * nw), *ci = malloc(sizeof(float) * nw);
    float *tr = malloc(sizeof(float) * nw), *ti = malloc(sizeof(float) * nw);
    if (!ph || !cr || !ci || !tr || !ti) goto done;
    for (int round = 0; round < 2; ++round) {
        gfsk_phase(protocol, tones, ntones, nsym, f0, ph);
        for (int k = 0; k < nw; ++k) {
            int a = start + k;
            float v = (a >= 0 && a < n) ? x[a] : 0;
            cr[k] = v * (float)cos(ph[k]);
            ci[k] = -v * (float)sin(ph[k]);
        }
        if (round == 1) break;
        // Frequency error from the phase turn between amplitudes 4 symbols apart.
        smooth(cr, ci, nw, nsym, tr, ti);
        double zr = 0, zi = 0;
        int lag = 4 * nsym;
        for (int k = 0; k + lag < nw; k += nsym / 4) {
            zr += cr[k + lag] * cr[k] + ci[k + lag] * ci[k];
            zi += ci[k + lag] * cr[k] - cr[k + lag] * ci[k];
        }
        double df = atan2(zi, zr) / (2 * M_PI * lag / 12000.0);
        if (fabs(df) > 1.0) break;            // not trustworthy: keep f0 (camp is still valid)
        f0 += df;
    }
    {
        int w = protocol == QS_FT4 ? 700 : 2000;
        smooth(cr, ci, nw, w, tr, ti);
        smooth(cr, ci, nw, w, tr, ti);        // twice: a triangle about two symbols long
        for (int k = 0; k < nw; ++k) {
            int a = start + k;
            if (a < 0 || a >= n) continue;
            x[a] -= 2.0f * (cr[k] * (float)cos(ph[k]) - ci[k] * (float)sin(ph[k]));
        }
    }
done:
    free(ph); free(cr); free(ci); free(tr); free(ti);
}

typedef struct { int ok, ap, ldpc_errors, osd, osd_herr; float osd_dmin; ftx_message_t msg; } cand_res_t;

/// A callsign as the ITU allocates them: a prefix (letter-letter, letter-digit, digit-letter, or
/// one letter), a digit, 1-4 letters; optionally /P, /R, /QRP-style suffixes or a prefix/.
static int plausible_call(const char* s, size_t n)
{
    // A hashed call must resolve to one heard in full: <...> (unknown) is how OSD noise reads.
    if (n >= 2 && s[0] == '<' && s[n - 1] == '>') return !(n == 5 && !strncmp(s, "<...>", 5));
    char c[16];
    if (n == 0 || n >= sizeof c) return 0;
    memcpy(c, s, n); c[n] = 0;
    char* slash = strchr(c, '/');
    char* base = c;
    if (slash) {
        // The longer side is the call; the other a short prefix/suffix of letters and digits.
        size_t a = (size_t)(slash - c), b = n - a - 1;
        if (a == 0 || b == 0 || strchr(slash + 1, '/')) return 0;
        if (a >= b) { *slash = 0; } else base = slash + 1;
    }
    size_t m = strlen(base);
    if (m < 3 || m > 7) return 0;
    for (size_t i = 0; i < m; ++i) if (!isupper((unsigned char)base[i]) && !isdigit((unsigned char)base[i])) return 0;
    // The district digit: the last digit, followed only by 1-4 letters.
    int d = -1;
    for (int i = (int)m - 1; i >= 0; --i) if (isdigit((unsigned char)base[i])) { d = i; break; }
    if (d < 1 || d > 3 || (int)m - 1 - d < 1 || (int)m - 1 - d > 4) return 0;
    for (int i = 0; i < d; ++i) if (!isalnum((unsigned char)base[i])) return 0;
    if (d == 3 && (isdigit((unsigned char)base[0]) || isdigit((unsigned char)base[1]))) return 0;
    return isupper((unsigned char)base[0]) || isupper((unsigned char)base[1]);
}

/// A decode found by OSD must read as an ordinary QSO message: CQ/calls then a grid, report,
/// R-report or sign-off. OSD searches hard enough to find CRC-valid noise now and then; those
/// read as gibberish (free text, impossible calls) and are dropped.
static int plausible_osd(const char* text)
{
    char buf[64];
    strncpy(buf, text, sizeof buf - 1); buf[sizeof buf - 1] = 0;
    char* tok[8]; int nt = 0;
    for (char* t = strtok(buf, " "); t && nt < 8; t = strtok(NULL, " ")) tok[nt++] = t;
    if (nt < 2 || nt > 4) return 0;
    int i = 0;
    if (!strcmp(tok[0], "CQ")) {
        i = 1;
        if (nt == 4 && strlen(tok[1]) <= 4) { for (char* p = tok[1]; *p; ++p) if (!isupper((unsigned char)*p)) return 0; i = 2; }
        if (!plausible_call(tok[i], strlen(tok[i]))) return 0;
        ++i;
    } else {
        if (nt < 2 || !plausible_call(tok[0], strlen(tok[0])) || !plausible_call(tok[1], strlen(tok[1]))) return 0;
        i = 2;
    }
    if (i == nt) return 1;
    const char* x = tok[i];
    if (!strcmp(x, "R") && i + 1 < nt) x = tok[++i];
    if (i != nt - 1) return 0;
    if (!strcmp(x, "RR73") || !strcmp(x, "RRR") || !strcmp(x, "73")) return 1;
    size_t n = strlen(x);
    if (n == 4 && isupper((unsigned char)x[0]) && isupper((unsigned char)x[1]) && isdigit((unsigned char)x[2]) && isdigit((unsigned char)x[3]))
        return x[0] <= 'R' && x[1] <= 'R';                         // grid square
    const char* r = x[0] == 'R' ? x + 1 : x;
    return (r[0] == '+' || r[0] == '-') && isdigit((unsigned char)r[1]) && isdigit((unsigned char)r[2]) && r[3] == 0;
}

typedef struct {
    qs_decoder_t* d;
    monitor_t* mon;
    const ftx_candidate_t* cands;
    cand_res_t* res;
    int ldpc_iterations, depth, ap_limit, ap_max_hard_errors;
} cand_ctx_t;

static float osd_thr = -1, osd_herr = -1;
static int osd_order2 = -1;
static qs_once_t g_osd_once = QS_ONCE_INIT;
static void osd_settings(void)
{
    osd_thr = getenv("QS_OSD_THR") ? (float)atof(getenv("QS_OSD_THR")) : 50.0f;
    osd_herr = getenv("QS_OSD_HERR") ? (float)atof(getenv("QS_OSD_HERR")) : 36.0f;
    osd_order2 = getenv("QS_OSD_ORDER2") ? atoi(getenv("QS_OSD_ORDER2")) : -1;   // off: jt9 is the main decoder
}

/// Decodes candidate i into ctx->res[i]: WSJT-X-style demodulation, then ft8_lib's decoder, then
/// AP (strongest assumption first, for the better candidates only). Safe to run in parallel,
/// one demodulator each.
static void cand_work(const cand_ctx_t* ctx, int i, void* dm)
{
    qs_decoder_t* d = ctx->d;
    monitor_t* mon = ctx->mon;
    const ftx_candidate_t* c = &ctx->cands[i];
    cand_res_t* r = &ctx->res[i];
    memset(r, 0, sizeof *r);
    ftx_decode_status_t status;
    memset(&status, 0, sizeof status);
    float fc = (mon->min_bin + c->freq_offset + (float)c->freq_sub / mon->wf.freq_osr) / mon->symbol_period;
    double tc = (c->time_offset + (double)c->time_sub / mon->wf.time_osr) * mon->symbol_period;
    const int ft4 = d->protocol == QS_FT4;
    if (!ft4) tc -= QS_DT_BIAS;              // the waterfall's start times run late (FT4: searched)
    int prepared = 0;
    if (dm) {
        prepared = dm_prepare(ft4, dm, fc, tc);
        if (prepared) r->ok = dm_try(ft4, dm, ctx->ldpc_iterations, NULL, NULL, &r->msg, NULL);
    }
    if (!r->ok) {
        r->ok = ftx_decode_candidate(&mon->wf, c, ctx->ldpc_iterations, &r->msg, &status);
        r->ldpc_errors = status.ldpc_errors;
    }
    if (r->ok || ctx->depth < 2 || i >= ctx->ap_limit || (dm && !prepared)) return;
    // Deep: ordered-statistics decoding when BP failed (WSJT-X's osd174_91), accepted only when
    // close to what was received: hard errors plus weighted distance under a limit.
    qs_once(&g_osd_once, osd_settings);     // read once (candidates run on several threads)
    if (dm && ctx->depth >= 3 && osd_order2 >= 0) {
        int herr = 0;
        float dmin = 0;
        if (dm_try_osd(ft4, dm, osd_order2, NULL, NULL, &r->msg, &herr, &dmin) && herr <= osd_herr && herr + dmin < osd_thr) {
            r->ok = 1;
            r->osd = 1; r->osd_herr = herr; r->osd_dmin = dmin;
            return;
        }
    }
    for (int type = 3; type >= 1; --type) {
        if (!d->ap_ok[type - 1]) continue;
        if (type == 3 && d->ap_dx_freq > 0 && fabsf(fc - d->ap_dx_freq) > 60) continue;
        int herr = 0;
        int got = dm
            ? dm_try(ft4, dm, ctx->ldpc_iterations, d->ap_bits[type - 1], d->ap_mask[type - 1], &r->msg, &herr)
            : ftx_decode_candidate_ap(&mon->wf, c, ctx->ldpc_iterations, d->ap_bits[type - 1], d->ap_mask[type - 1],
                                      &r->msg, &status, &herr);
        if (!got || herr > ctx->ap_max_hard_errors) continue;
        char chk[FTX_MAX_MESSAGE_LENGTH + 8];
        ftx_message_offsets_t o;
        if (ftx_message_decode(&r->msg, &g_hash_if, chk, &o) != FTX_MESSAGE_RC_OK) continue;
        if (!ap_consistent(type, chk, d->ap_my, d->ap_dx)) continue;
        // "CQ" was assumed, the rest found: noise that passes the CRC reads as an impossible call
        // or exchange (as for OSD).
        if (type == 1 && !plausible_osd(chk)) continue;
        r->ok = 1;
        r->ap = type;
        return;
    }
}

/// Worker w of a parallel pass: candidates w, w + nw, w + 2 nw...
typedef struct { const cand_ctx_t* ctx; int ncand, nw; } cand_par_t;
static void cand_worker(void* p, size_t w)
{
    const cand_par_t* par = (const cand_par_t*)p;
    qs_decoder_t* d = par->ctx->d;
    for (int i = (int)w; i < par->ncand; i += par->nw) cand_work(par->ctx, i, d->demod ? d->workers[w] : NULL);
}

int qs_decode(qs_decoder_t* d, const float* samples, int n, int depth, qs_decode_t* out, int max_out)
{
    if (!d || !samples || !out || max_out <= 0 || n <= 0) return 0;
    monitor_t* mon = &d->mon;
    const int ft4 = d->protocol == QS_FT4;
    const int nsym = ft4 ? 576 : 1920, ntones = ft4 ? QS_FT4_TONES : QS_FT8_TONES;
    const double spacing = 12000.0 / nsym;
    const int max_candidates = depth >= 3 ? 700 : (depth == 2 ? 250 : 140);
    const int min_score = depth >= 3 ? 3 : (depth == 2 ? 7 : 10);
    const int ldpc_iterations = depth >= 3 ? 80 : (depth == 2 ? 30 : 20);
    const int passes = depth >= 3 ? 3 : (depth == 2 ? 2 : 1);
    const int ap_limit = depth >= 3 ? 300 : 120;           // candidates (by score) that get AP tries
    const int ap_max_hard_errors = getenv("QS_AP_HERR") ? atoi(getenv("QS_AP_HERR")) : 36;

    float* work = malloc(sizeof(float) * n);
    ftx_candidate_t* cands = malloc(sizeof(ftx_candidate_t) * max_candidates);
    cand_res_t* res = malloc(sizeof(cand_res_t) * max_candidates);
    if (!work || !cands || !res) { free(work); free(cands); free(res); return 0; }
    memcpy(work, samples, sizeof(float) * n);

    qs_base_t base;
    rect_baseline(samples, n, nsym, 200, 3000, &base);

    int found = 0;
    uint16_t seen_hash[256];
    uint8_t seen_payload[256][FTX_PAYLOAD_LENGTH_BYTES];
    int nseen = 0;
    // Decodes of the current pass, to subtract before the next.
    int sub_start[256];
    double sub_freq[256];
    uint8_t sub_tones[256][QS_FT4_TONES];

    for (int pass = 0; pass < passes && found < max_out; ++pass) {
        monitor_reset(mon);
        for (int pos = 0; pos + mon->block_size <= n; pos += mon->block_size) monitor_process(mon, work + pos);
        if (d->demod) dm_load(d->protocol == QS_FT4, d->demod, work, n);
        int ncand = ftx_find_candidates(&mon->wf, max_candidates, cands, min_score);
        int nsub = 0;
        // Demodulate and decode every candidate, in parallel; then take the results in order.
        cand_ctx_t ctx = { d, mon, cands, res, ldpc_iterations, depth, ap_limit, ap_max_hard_errors };
        // FT8 workers each have a demodulator; FT4 uses ft8_lib's decoder (thread-safe) in parallel.
        const int nw = d->nworkers;
        if (nw > 1) {
            cand_par_t par = { &ctx, ncand, nw };
            qs_parallel_apply((size_t)nw, &par, cand_worker);
        } else {
            for (int i = 0; i < ncand; ++i) cand_work(&ctx, i, d->demod);
        }
        for (int i = 0; i < ncand && found < max_out; ++i) {
            const ftx_candidate_t* c = &cands[i];
            if (!res[i].ok) continue;
            ftx_message_t msg = res[i].msg;
            int ap_used = res[i].ap;
            ftx_decode_status_t status;
            memset(&status, 0, sizeof status);
            status.ldpc_errors = res[i].ldpc_errors;
            bool dup = false;
            for (int k = 0; k < nseen; ++k) {
                if (seen_hash[k] == msg.hash && memcmp(seen_payload[k], msg.payload, FTX_PAYLOAD_LENGTH_BYTES) == 0) { dup = true; break; }
            }
            if (dup) continue;
            if (nseen < 256) {
                seen_hash[nseen] = msg.hash;
                memcpy(seen_payload[nseen], msg.payload, FTX_PAYLOAD_LENGTH_BYTES);
                nseen++;
            }
            char text[FTX_MAX_MESSAGE_LENGTH + 8];
            ftx_message_offsets_t offsets;
            if (ftx_message_decode(&msg, &g_hash_if, text, &offsets) != FTX_MESSAGE_RC_OK) continue;
            qs_decode_t* r = &out[found++];
            memset(r, 0, sizeof(*r));
            if (res[i].osd && !plausible_osd(text)) { found--; continue; }
            strncpy(r->text, text, QS_MAX_TEXT - 1);
            if (res[i].osd && getenv("QS_OSD_LOG"))
                fprintf(stderr, "OSD herr %2d dmin %5.1f sum %5.1f score %2d | %s\n", res[i].osd_herr, res[i].osd_dmin,
                        res[i].osd_herr + res[i].osd_dmin, c->score, text);
            float f0 = (mon->min_bin + c->freq_offset + (float)c->freq_sub / mon->wf.freq_osr) / mon->symbol_period;
            double t0 = (c->time_offset + (double)c->time_sub / mon->wf.time_osr) * mon->symbol_period;
            int st = 0;
            double fr = f0;
            uint8_t tones[QS_FT4_TONES];
            // SNR and DT are measured on the original audio (nothing subtracted from it yet at pass 0).
            measure(d->protocol, pass == 0 ? samples : work, n, &base, &msg, t0, f0, &r->snr, &r->dt, &st, &fr, tones);
            r->freq_hz = (float)fr;
            r->score = c->score;
            r->ldpc_errors = status.ldpc_errors;
            r->ap = ap_used;
            if (nsub < 256) {
                sub_start[nsub] = st; sub_freq[nsub] = fr;
                memcpy(sub_tones[nsub], tones, ntones);
                nsub++;
            }
        }
        if (nsub == 0) break;
        if (pass + 1 < passes)
            for (int k = 0; k < nsub; ++k) subtract(work, n, sub_start[k], sub_freq[k], sub_tones[k], ntones, nsym, spacing, d->protocol);
    }
    free(work);
    free(cands);
    free(res);
    hash_age(40); // about 10 minutes of FT8 slots
    return found;
}

// MARK: - Encoding and synthesis

int qs_encode(int protocol, const char* text, uint8_t* tones, char* normalized)
{
    if (!text || !tones) return -1;
    ftx_message_t msg;
    ftx_message_init(&msg);
    ftx_message_rc_t rc = ftx_message_encode(&msg, &g_hash_if, text);
    if (rc != FTX_MESSAGE_RC_OK) return -(int)rc - 1;
    if (normalized) {
        char back[FTX_MAX_MESSAGE_LENGTH + 8];
        ftx_message_offsets_t offsets;
        if (ftx_message_decode(&msg, &g_hash_if, back, &offsets) == FTX_MESSAGE_RC_OK) {
            strncpy(normalized, back, QS_MAX_TEXT - 1);
            normalized[QS_MAX_TEXT - 1] = '\0';
        } else {
            normalized[0] = '\0';
        }
    }
    if (protocol == QS_FT4) { ft4_encode(msg.payload, tones); return QS_FT4_TONES; }
    ft8_encode(msg.payload, tones);
    return QS_FT8_TONES;
}

static void gfsk_pulse(int n_spsym, float bt, int offset, float* pulse)
{
    const float k = 5.336446f; // pi * sqrt(2 / ln 2)
    for (int i = 0; i < 3 * n_spsym; ++i) {
        float t = (i + offset) / (float)n_spsym - 1.5f;
        pulse[i] = (erff(k * bt * (t + 0.5f)) - erff(k * bt * (t - 0.5f))) / 2;
    }
}

int qs_synth(int protocol, const uint8_t* tones, int ntones, float f0, int sample_rate, float* out, int max_out)
{
    if (!tones || ntones <= 0 || !out || sample_rate <= 0) return 0;
    const int ft2 = protocol == QS_FT2_SYNTH;
    const int ft4 = protocol == QS_FT4;
    float period = ft2 ? 0.5f * FT4_SYMBOL_PERIOD : (ft4 ? FT4_SYMBOL_PERIOD : FT8_SYMBOL_PERIOD);
    float bt = ft2 || ft4 ? 1.0f : 2.0f;
    int n_spsym = (int)(0.5f + sample_rate * period);
    int n_wave = ntones * n_spsym;
    if (n_wave > max_out) return 0;
    int n_dphi = n_wave + 2 * n_spsym;
    double* dphi = malloc(sizeof(double) * n_dphi);
    float* pulse = malloc(sizeof(float) * 3 * n_spsym);
    if (!dphi || !pulse) { free(dphi); free(pulse); return 0; }
    double dphi_peak = 2 * M_PI / n_spsym; // modulation index 1
    for (int i = 0; i < n_dphi; ++i) dphi[i] = 2 * M_PI * f0 / sample_rate;
    // The Decodium FT2 generator evaluates the pulse on one-based sample indices.
    gfsk_pulse(n_spsym, bt, ft2, pulse);
    for (int i = 0; i < ntones; ++i) {
        int ib = i * n_spsym;
        for (int j = 0; j < 3 * n_spsym; ++j) dphi[j + ib] += dphi_peak * tones[i] * pulse[j];
    }
    for (int j = 0; j < 2 * n_spsym; ++j) {         // first and last symbols extended
        dphi[j] += dphi_peak * pulse[j + n_spsym] * tones[0];
        dphi[j + ntones * n_spsym] += dphi_peak * pulse[j] * tones[ntones - 1];
    }
    double phi = 0;
    for (int k = 0; k < n_wave; ++k) {
        out[k] = (float)sin(phi);
        phi = fmod(phi + dphi[k + n_spsym], 2 * M_PI);
    }
    // Soft start and end: no key clicks. FT4 and FT2 shape their whole first and last (ramp)
    // symbols, as WSJT-X's gen_ft4wave does; FT8 the first and last eighth of a symbol.
    int whole = ft2 || ft4;
    int n_ramp = whole ? n_spsym : n_spsym / 8;
    for (int i = 0; i < n_ramp; ++i) {
        float env = (1 - cosf((float)(2 * M_PI * i / (2 * n_ramp)))) / 2;
        out[i] *= env;
        if (whole) {
            float end = (1 + cosf((float)(M_PI * i / n_ramp))) / 2;
            out[n_wave - n_ramp + i] *= end;
        } else {
            out[n_wave - 1 - i] *= env;
        }
    }
    free(dphi);
    free(pulse);
    return n_wave;
}

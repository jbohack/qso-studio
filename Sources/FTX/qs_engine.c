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
#include "qs_track.h"
#include "qs_diag.h"

// The WSJT-X-style demodulator for the protocol (FT8 or FT4), behind one interface.
static int uses_ft4(int protocol) { return protocol == QS_FT4 || protocol == QS_FT2; }

// Use FT4's search geometry for FT2 directly at half the effective input clock.
static int receive_clock(int protocol) { return protocol == QS_FT2 ? 6000 : 12000; }

static void* dm_new(int protocol)
{
    return uses_ft4(protocol) ? (void*)qs_ft4demod_new(protocol == QS_FT2) : (void*)qs_ft8demod_new();
}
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

// MARK: - Callsign hash table (resolves <...> references), shared by decoding and encoding

/// At most HASH_MAX calls are kept, then the oldest makes way. There are 1024 home slots, spread out.
enum { HASH_SIZE = 4096, HASH_MAX = 3072 };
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

/// From the 10 top bits, which every form of a call's hash includes.
static int hash_home(uint32_t n22) { return (int)(((n22 >> 12) & 0x3FFu) * (HASH_SIZE / 1024)); }

/// Drops the call saved longest ago. The entries after it move up where they can: with linear
/// probing, an empty slot would cut the probe chain and hide every call stored past it.
static void hash_evict(void)
{
    int gap = -1;
    for (int i = 0; i < HASH_SIZE; ++i)
        if (g_hash[i].call[0] != '\0' && (gap < 0 || g_hash_seq - g_hash[i].seq > g_hash_seq - g_hash[gap].seq)) gap = i;
    if (gap < 0) return;
    for (int i = (gap + 1) % HASH_SIZE; g_hash[i].call[0] != '\0'; i = (i + 1) % HASH_SIZE) {
        const int home = hash_home(g_hash[i].hash & 0x3FFFFFu);
        // It may fill the gap unless its home lies after the gap.
        if ((i - home + HASH_SIZE) % HASH_SIZE >= (i - gap + HASH_SIZE) % HASH_SIZE) {
            g_hash[gap] = g_hash[i];
            gap = i;
        }
    }
    memset(&g_hash[gap], 0, sizeof g_hash[gap]);
    g_hash_count--;
}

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
    if (g_hash_count >= HASH_MAX) {
        hash_evict();
        for (idx = hash_home(hash); g_hash[idx].call[0] != '\0'; ) idx = (idx + 1) % HASH_SIZE;
    }
    strncpy(g_hash[idx].call, call, 11);
    g_hash[idx].call[11] = '\0';
    g_hash[idx].hash = hash & 0x3FFFFFu;
    g_hash[idx].seq = ++g_hash_seq;
    g_hash_count++;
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
    int idx = hash_home(hash << shift), best = -1;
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

/// Ages every entry by one slot of `protocol` and drops those not seen for 10 minutes, whatever
/// the mode. The table is rebuilt from the survivors, to keep the probe chains whole.
static void hash_age(int protocol)
{
    // In units of 3.75 s, an FT2 slot.
    const uint32_t slot = protocol == QS_FT8 ? 4 : protocol == QS_FT4 ? 2 : 1, max_age = 160;
    static hash_entry_t keep[HASH_SIZE];
    qs_mutex_lock(&g_hash_lock);
    int nkeep = 0;
    for (int i = 0; i < HASH_SIZE; ++i) {
        if (g_hash[i].call[0] == '\0') continue;
        const uint32_t age = (g_hash[i].hash >> 24) + slot;
        if (age > max_age) continue;
        keep[nkeep] = g_hash[i];
        keep[nkeep].hash = (age << 24) | (g_hash[i].hash & 0x3FFFFFu);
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

typedef struct { double r, i; } phasor_t;

static inline phasor_t phasor(double angle)
{
    phasor_t p = { cos(angle), sin(angle) };
    return p;
}

static inline phasor_t rotate(phasor_t a, phasor_t b)
{
    phasor_t p = { a.r * b.r - a.i * b.i, a.r * b.i + a.i * b.r };
    return p;
}

enum { HISTORY_SIZE = 128, FT8_HISTORY_AGE = 4, FT8_HISTORY_TRIES = 32,
       GUIDED_AGE = 16, GUIDED_TRIES = 48 };

typedef struct {
    char call[16];
    uint8_t bits[77];             // calls and format only, never a report or grid
    float freq, start;
    unsigned slot;
} signal_track_t;

enum { AP_CLOSING = 3, AP_TEMPLATES = 6 };

struct qs_decoder {
    int protocol;
    monitor_t mon;
    monitor_t extra_mon[3];
    int nmon, high_guard;
    phasor_t* steps;              // lazy GFSK rotations for multi-pass subtraction
    void* demod;                  // WSJT-X-style demodulation, FT8 or FT4 (holds the slot's spectrum)
    int nworkers;                 // candidates are demodulated in parallel, one scratch each
    void* workers[16];
    // AP templates: [0] CQ, [1] my call, [2] my call + DX call, then the same with all of RR73,
    // 73 and RRR, used only while one is expected.
    int ap_ok[AP_TEMPLATES];
    uint8_t ap_bits[AP_TEMPLATES][77], ap_mask[AP_TEMPLATES][77];
    bool ap_closing;
    char ap_my[16], ap_dx[16];
    float ap_dx_freq;
    bool supplemental;
    unsigned history_slot;
    signal_track_t history[HISTORY_SIZE];
    signal_track_t guided[HISTORY_SIZE];
    qs_trace_fn trace;            // offline diagnostics only (qs_diag.h)
    void* trace_context;
};

void qs_decoder_set_trace(qs_decoder_t* d, qs_trace_fn trace, void* context)
{
    if (!d) return;
    d->trace = trace;
    d->trace_context = trace ? context : NULL;
}

void qs_decoder_set_supplemental(qs_decoder_t* d)
{
    if (d) d->supplemental = true;
}

void qs_decoder_clear_history(qs_decoder_t* d)
{
    if (d) {
        memset(d->mon.last_frame, 0, sizeof(float) * d->mon.nfft);
        d->history_slot = 0;
        memset(d->history, 0, sizeof d->history);
        memset(d->guided, 0, sizeof d->guided);
    }
}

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
    d->ap_closing = false;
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
            static const char* const closings[AP_TEMPLATES - AP_CLOSING] = { "RR73", "73", "RRR" };
            for (int k = AP_CLOSING; k < AP_TEMPLATES; ++k) {
                snprintf(t, sizeof t, "%s %s %s", my, dx, closings[k - AP_CLOSING]);
                d->ap_ok[k] = ap_template(t, 77, d->ap_bits[k], d->ap_mask[k]);
            }
        }
    }
    d->ap_dx_freq = dx_freq;
}

void qs_set_ap_closing(qs_decoder_t* d, int expected)
{
    if (d) d->ap_closing = expected != 0 && d->protocol != QS_FT2;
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
    if (type >= 3 && !starts_with_call(p, dx)) return 0;
    return 1;
}

qs_decoder_t* qs_decoder_new(int protocol, float f_min, float f_max)
{
    qs_decoder_t* d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->protocol = protocol;
    // f_max denotes tone zero. Keep all eight tones of an FT8 track near
    // the upper limit, while retaining the Fast/Normal candidate budget and
    // tie ordering over their original range. Leave the Nyquist bin unused.
    if (protocol == QS_FT8 && f_max + 8 / FT8_SYMBOL_PERIOD < 6000) d->high_guard = 7;
    monitor_config_t cfg = {
        .f_min = f_min, .f_max = f_max + d->high_guard / FT8_SYMBOL_PERIOD,
        .sample_rate = receive_clock(protocol), .time_osr = 2, .freq_osr = 2,
        .protocol = uses_ft4(protocol) ? FTX_PROTOCOL_FT4 : FTX_PROTOCOL_FT8,
    };
    if (!monitor_init(&d->mon, &cfg)) {
        monitor_free(&d->mon);
        free(d);
        return NULL;
    }
    if (!getenv("QS_NO_DEMOD")) d->demod = dm_new(protocol);
    int ncpu = qs_cpu_count();
    if (getenv("QS_THREADS")) ncpu = atoi(getenv("QS_THREADS"));
    d->nworkers = ncpu < 1 ? 1 : ncpu > 16 ? 16 : ncpu;
    d->nmon = 1;
    while (d->nmon <= 3 && d->nmon + (d->demod != NULL) < d->nworkers
           && monitor_init_worker(&d->extra_mon[d->nmon - 1], &d->mon))
        ++d->nmon;
    if (d->demod)
        for (int w = 0; w < d->nworkers; ++w) d->workers[w] = dm_worker(uses_ft4(protocol), d->demod);
    return d;
}

void qs_decoder_free(qs_decoder_t* d)
{
    if (!d) return;
    for (int i = 1; i < d->nmon; ++i) monitor_free_worker(&d->extra_mon[i - 1]);
    monitor_free(&d->mon);
    free(d->steps);
    for (int w = 0; w < d->nworkers; ++w) if (d->workers[w]) dm_free(uses_ft4(d->protocol), d->workers[w]);
    if (d->demod) dm_free(uses_ft4(d->protocol), d->demod);
    free(d);
}

// MARK: - SNR and DT (WSJT-X conventions)
//
// Estimate noise once on the original slot. Subsequent passes can measure a
// signal on the residual without treating the removed tracks as quieter noise.
typedef struct { double coef[6]; double i0, span, df; int ok; } qs_base_t;
typedef struct { qs_base_t legacy, report; } qs_noise_t;

static int cmp_float(const void* a, const void* b) { float x = *(const float*)a, y = *(const float*)b; return x < y ? -1 : x > y; }

// Fit the lower envelope in dB across ten frequency segments. FT8 and FT4
// reports use a quartic. Retain the original quintic for FT8 cancellation
// and FT2, whose thresholds were tuned with that estimate.
static void fit_baseline(double* spec, int nb, double df, int fa, int fb, int terms, qs_base_t* b)
{
    float* tmp = malloc(sizeof(float) * nb);
    double* xs = malloc(sizeof(double) * nb);
    double* ys = malloc(sizeof(double) * nb);
    if (!tmp || !xs || !ys) goto done;
    b->df = df;
    int ia = (int)(fa / b->df), ib = (int)(fb / b->df);
    if (ib > nb - 1) ib = nb - 1;
    for (int k = ia; k <= ib; ++k) spec[k] = 10 * log10(spec[k] + 1e-30);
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
    enum { MAX_TERMS = 6 };
    double A[MAX_TERMS][MAX_TERMS + 1];
    memset(A, 0, sizeof(A));
    for (int k = 0; k < m; ++k) {
        double pw[MAX_TERMS]; pw[0] = 1;
        for (int j = 1; j < terms; ++j) pw[j] = pw[j - 1] * xs[k];
        for (int r = 0; r < terms; ++r) {
            for (int c = 0; c < terms; ++c) A[r][c] += pw[r] * pw[c];
            A[r][terms] += pw[r] * ys[k];
        }
    }
    for (int col = 0; col < terms; ++col) {
        int piv = col;
        for (int r = col + 1; r < terms; ++r) if (fabs(A[r][col]) > fabs(A[piv][col])) piv = r;
        for (int c = 0; c <= terms; ++c) { double t = A[col][c]; A[col][c] = A[piv][c]; A[piv][c] = t; }
        if (fabs(A[col][col]) < 1e-12) goto done;
        for (int r = 0; r < terms; ++r) if (r != col) {
            double f = A[r][col] / A[col][col];
            for (int c = col; c <= terms; ++c) A[r][c] -= f * A[col][c];
        }
    }
    for (int j = 0; j < terms; ++j) b->coef[j] = A[j][terms] / A[j][j];
    b->ok = 1;
done:
    free(tmp); free(xs); free(ys);
}

static void rect_baseline(const float* x, int n, int nsym, int sample_rate, qs_base_t* b)
{
    int nb = nsym / 2 + 1;
    double* spec = calloc(nb, sizeof(double));
    qs_fft_t* cfg = qs_rfft_new(nsym);
    kiss_fft_cpx* out = malloc(sizeof(kiss_fft_cpx) * nb);
    float* in = malloc(sizeof(float) * nsym);
    if (!spec || !cfg || !out || !in) goto done;
    int frames = 0;
    for (int pos = 0; pos + nsym <= n; pos += nsym, ++frames) {
        memcpy(in, x + pos, sizeof(float) * nsym);
        qs_rfft(cfg, in, out);
        for (int k = 0; k < nb; ++k) spec[k] += (double)out[k].r * out[k].r + (double)out[k].i * out[k].i;
    }
    if (frames > 0) {
        for (int k = 0; k < nb; ++k) spec[k] /= frames;
        fit_baseline(spec, nb, (double)sample_rate / nsym, 200, 3000, 6, b);
    }
done:
    free(spec); free(out); free(in);
    qs_fft_free(cfg);
}

static bool stopband(const double* spec, int edge, int direction, int bins)
{
    // One 300 Hz segment spans 96 bins in FT8 and about 29 in FT4.
    enum { MAX_BINS = 96 };
    if (bins <= 0 || bins > MAX_BINS) return false;
    float outer[MAX_BINS], inner[MAX_BINS];
    for (int i = 0; i < bins; ++i) {
        outer[i] = (float)spec[edge + direction * i];
        inner[i] = (float)spec[edge + direction * (i + bins)];
    }
    qsort(outer, bins, sizeof(float), cmp_float);
    qsort(inner, bins, sizeof(float), cmp_float);
    return outer[bins / 10] * 16 < inner[bins / 10];
}

// Reuse the monitor's two-symbol FFT before the search workers start.
// A four-term Nuttall window suppresses leakage into the quiet bins.
// Half-overlapping frames give one spectrum per symbol in either mode.
static void windowed_baseline(monitor_t* mon, const float* x, int n, qs_base_t* b)
{
    const int size = mon->nfft, hop = mon->block_size, nb = size / 2 + 1;
    if (n < size || (size != 3840 && size != 1152)) return;
    double* spec = calloc(nb, sizeof(double));
    float* window = malloc(sizeof(float) * size);
    if (!spec || !window) goto done;
    double energy = 0;
    for (int i = 0; i < size; ++i) {
        double t = 2 * M_PI * i / size;
        window[i] = (float)(0.355768 - 0.487396 * cos(t) + 0.144232 * cos(2 * t) - 0.012604 * cos(3 * t));
        energy += (double)window[i] * window[i];
    }
    int frames = 0;
    for (int pos = 0; pos + size <= n; pos += hop, ++frames) {
        for (int i = 0; i < size; ++i) mon->timedata[i] = x[pos + i] * window[i];
        qs_rfft(mon->fft_cfg, mon->timedata, mon->freqdata);
        for (int k = 0; k < nb; ++k) {
            kiss_fft_cpx v = mon->freqdata[k];
            spec[k] += (double)v.r * v.r + (double)v.i * v.i;
        }
    }
    // Match the noise power of the rectangular, one-symbol tone DFT.
    double scale = hop / (frames * energy);
    for (int k = 0; k < nb; ++k) spec[k] *= scale;

    // A receiver filter skirt can dominate the lowest tenth of an edge
    // segment and bend the fit even in the middle of the passband. Discard
    // an edge if its quiet bins are over 12 dB below the next segment.
    int low = 100, high = 3100;
    double df = 12000.0 / size;
    int bins = (int)lround(300.0 / df);
    if (stopband(spec, (int)(low / df), 1, bins)) low += 300;
    if (stopband(spec, (int)(high / df), -1, bins)) high -= 300;
    fit_baseline(spec, nb, df, low, high, 5, b);

    // The lowest tenth of averaged white-noise bins is about 1.75
    // standard deviations below the mean. Convert that bias to dB.
    b->coef[0] += 1.75 * (10.0 / log(10.0)) / sqrt((double)frames);
done:
    free(spec); free(window);
}

static double baseline_power(const qs_base_t* b, double f)
{
    if (!b->ok) return 0;
    double x = (f / b->df - b->i0) / b->span, y = 0, p = 1;
    if (x < -0.5) x = -0.5;
    if (x > 0.5) x = 0.5;
    for (int j = 0; j < 6; ++j) { y += b->coef[j] * p; p *= x; }
    return pow(10.0, y / 10.0);
}

/// Mean tone power over the message for a start sample and tone-0 frequency.
static double tone_power(const float* x, int n, int start, double f0, const uint8_t* tones, int ntones, int nsym,
                         double spacing, int stride, int sample_rate)
{
    // Symbol lengths are multiples of the block size. Reuse a short oscillator
    // for every block of a tone, then combine the block DFTs from the end
    // of the symbol. The inner dot product has no oscillator dependency.
    enum { MAX_BLOCK = 64 };
    const int block = sample_rate == 6000 ? 32 : MAX_BLOCK;
    phasor_t wave[8][MAX_BLOCK], advance[8];
    int initialized = 0;
    double sum = 0;
    int count = 0;
    for (int i = 0; i < ntones; i += stride) {
        int a = start + i * nsym;
        if (a < 0 || a + nsym > n) continue;
        int tone = tones[i];
        if (!(initialized & (1 << tone))) {
            phasor_t step = phasor(-2 * M_PI * (f0 + tone * spacing) / sample_rate);
            phasor_t p = { 1, 0 };
            for (int k = 0; k < block; ++k) {
                wave[tone][k] = p;
                p = rotate(p, step);
            }
            advance[tone] = p;
            initialized |= 1 << tone;
        }
        const phasor_t* ref = wave[tone];
        phasor_t total = { 0, 0 };
        for (int end = a + nsym; end > a; end -= block) {
            double re = 0, im = 0;
            for (int k = 0; k < block; ++k) {
                double v = x[end - block + k];
                re += v * ref[k].r;
                im += v * ref[k].i;
            }
            total = rotate(total, advance[tone]);
            total.r += re;
            total.i += im;
        }
        sum += total.r * total.r + total.i * total.i;
        count++;
    }
    return count ? sum / count : 0;
}

static int rounded_snr(double ratio, double spacing, double offset)
{
    if (!(ratio > 0)) return -24;
    double v = 10.0 * log10(ratio) + 10.0 * log10(spacing / 2500.0) + offset + QS_SNR_OFFSET;
    if (v < -24) v = -24;
    if (v > 49) v = 49;
    return (int)lround(v);
}

/// Write the reported SNR and DT and return the independent cancellation score.
static int measure(int protocol, const float* x, int n, const qs_noise_t* base, const ftx_message_t* msg,
                    double center, double f0, int* snr, float* dt, int* startOut, double* freqOut, uint8_t* tones)
{
    int ft4 = uses_ft4(protocol);
    const int sample_rate = receive_clock(protocol);
    int ntones = ft4 ? QS_FT4_TONES : QS_FT8_TONES;
    if (ft4) ft4_encode(msg->payload, tones); else ft8_encode(msg->payload, tones);
    int nsym = ft4 ? sample_rate * 48 / 1000 : 1920;
    double spacing = (double)sample_rate / nsym;
    // Coarse (1/8 symbol, every 3rd symbol), then fine (1/48 symbol), then frequency (1/8 tone).
    int bestStart = (int)lround(center * sample_rate), c0 = bestStart;
    double bestP = -1;
    for (int k = -4; k <= 4; ++k) {
        int st = c0 + k * nsym / 8;
        double p = tone_power(x, n, st, f0, tones, ntones, nsym, spacing, 3, sample_rate);
        if (p > bestP) { bestP = p; bestStart = st; }
    }
    c0 = bestStart; bestP = -1;
    for (int k = -3; k <= 3; ++k) {
        int st = c0 + k * nsym / 48;
        double p = tone_power(x, n, st, f0, tones, ntones, nsym, spacing, 2, sample_rate);
        if (p > bestP) { bestP = p; bestStart = st; }
    }
    double bestF = f0;
    bestP = -1;
    for (int k = -3; k <= 3; ++k) {
        double f = f0 + k * spacing / 8;
        double p = tone_power(x, n, bestStart, f, tones, ntones, nsym, spacing, 2, sample_rate);
        if (p > bestP) { bestP = p; bestF = f; }
    }
    bestP = tone_power(x, n, bestStart, bestF, tones, ntones, nsym, spacing, 1, sample_rate);
    *dt = (float)((double)bestStart / sample_rate - 0.5);    // DT 0: the signal starts 0.5 s in (as jt9)
    *startOut = bestStart;
    *freqOut = bestF;
    double center_hz = bestF + spacing * (ft4 ? 1.5 : 3.5);
    double noise = baseline_power(&base->legacy, center_hz);
    // Preserve the score used to select Deep overlap tracks and subtraction
    // windows. FT2 also reports this value to its half-rate adapter.
    int legacy = noise > 0 ? rounded_snr(0.5 * bestP / noise - 1.0, spacing, 8.2) : -24;
    if (protocol == QS_FT2) {
        *snr = legacy;
    } else {
        // Each DFT bin contains signal plus one bin of noise. Remove that
        // noise before referring the remaining power to a 2500 Hz bandwidth.
        noise = baseline_power(&base->report, ft4 ? center_hz : bestF);
        *snr = noise > 0 ? rounded_snr(bestP / noise - 1.0, spacing, 0) : -24;
    }
    return legacy;
}


static void gfsk_pulse(int n_spsym, float bt, int offset, float* pulse);

/// Moving average of a complex sequence over a centered window, shorter at the ends.
static void smooth(const kiss_fft_cpx* in, kiss_fft_cpx* out, int n, int w, int stride)
{
    double sr = 0, si = 0;
    int h = w / 2, lo = 0, hi = 0;          // window [lo, hi)
    for (int k = 0; k < n; k += stride) {
        // Once the full window fits, slide it by one without edge checks.
        if (stride == 1 && k > h && k + h < n) {
            const double scale = 1.0 / (2 * h + 1);
            for (; k + h < n; ++k) {
                sr += in[hi].r; si += in[hi].i; ++hi;
                sr -= in[lo].r; si -= in[lo].i; ++lo;
                out[k].r = (float)(sr * scale);
                out[k].i = (float)(si * scale);
            }
            if (k == n) break;
        }
        int a = k - h < 0 ? 0 : k - h, b = k + h >= n ? n - 1 : k + h;
        while (hi <= b) { sr += in[hi].r; si += in[hi].i; ++hi; }
        while (lo < a) { sr -= in[lo].r; si -= in[lo].i; ++lo; }
        out[k].r = (float)(sr / (hi - lo));
        out[k].i = (float)(si / (hi - lo));
    }
}

// A GFSK pulse spans three symbols. Each tone's contribution to the phase
// increment is fixed, independent of the carrier and the surrounding tones.
// Keep the rotations in double precision over the full 12.64 s FT8 signal.
static phasor_t* gfsk_steps(int ft4, int nsym, int ft2)
{
    int len = 3 * nsym, count = ft4 ? 4 : 8;
    float* pulse = malloc(sizeof(float) * len);
    phasor_t* steps = malloc(sizeof(phasor_t) * count * len);
    if (!pulse || !steps) { free(pulse); free(steps); return NULL; }
    gfsk_pulse(nsym, ft4 ? 1.0f : 2.0f, ft2, pulse);
    for (int t = 0; t < count; ++t)
        for (int j = 0; j < len; ++j)
            steps[t * len + j] = phasor(2 * M_PI / nsym * t * pulse[j]);
    free(pulse);
    return steps;
}

/// Rebuild the GFSK phase as in qs_synth, including the extended
/// first and last tones. Adding phase increments multiplies their rotations.
static void gfsk_reference(const phasor_t* steps, const uint8_t* tones, int ntones, int nsym, double f0, int sample_rate, kiss_fft_cpx* ref)
{
    phasor_t carrier = phasor(2 * M_PI * f0 / sample_rate), p = { 1, 0 };
    for (int i = 0; i < ntones; ++i) {
        const phasor_t* prev = steps + (3 * tones[i > 0 ? i - 1 : i] + 2) * nsym;
        const phasor_t* cur = steps + (3 * tones[i] + 1) * nsym;
        const phasor_t* next = steps + 3 * tones[i + 1 < ntones ? i + 1 : i] * nsym;
        for (int j = 0; j < nsym; ++j) {
            ref->r = (float)p.r;
            ref->i = (float)p.i;
            ++ref;
            phasor_t step = rotate(rotate(carrier, cur[j]), rotate(prev[j], next[j]));
            p = rotate(p, step);
        }
    }
}

/// Refine FT4 or FT2 tone 0 against the decoded GFSK sequence. Eight-symbol coherent
/// sums separate the decoded signal from a nearby, stronger FSK transmission.
static double ft4_refine_frequency(const float* x, int n, int start, double f0, int rate,
                                   const uint8_t* tones, const phasor_t* steps)
{
    enum { NSUM = 32, NBLOCKS = QS_FT4_TONES * 4 };
    const int sps = rate * 48 / 1000, block = sps / 4;
    kiss_fft_cpx* ref = malloc(sizeof(*ref) * QS_FT4_TONES * sps);
    if (!ref) return f0;
    gfsk_reference(steps, tones, QS_FT4_TONES, sps, f0, rate, ref);
    phasor_t sums[NBLOCKS];
    for (int k = 0; k < NBLOCKS; ++k) {
        int lo = k * block, hi = lo + block;
        if (lo + start < 0) lo = -start;
        if (hi + start > n) hi = n - start;
        phasor_t sum = { 0, 0 };
        for (int i = lo; i < hi; ++i) {
            sum.r += x[start + i] * ref[i].r;
            sum.i -= x[start + i] * ref[i].i;
        }
        sums[k] = sum;
    }
    free(ref);

    double best = 0, best_power = -1;
    for (int i = -24; i <= 24; ++i) {
        double df = i * 0.5;
        phasor_t step = phasor(-2 * M_PI * df * block / rate);
        phasor_t rot[NSUM] = { { 1, 0 } };
        for (int k = 1; k < NSUM; ++k) rot[k] = rotate(rot[k - 1], step);
        double power = 0;
        for (int a = 0; a < NBLOCKS; a += NSUM) {
            phasor_t sum = { 0, 0 };
            for (int k = 0; k < NSUM && a + k < NBLOCKS; ++k) {
                phasor_t z = rotate(sums[a + k], rot[k]);
                sum.r += z.r;
                sum.i += z.i;
            }
            power += sum.r * sum.r + sum.i * sum.i;
        }
        if (power > best_power) { best_power = power; best = df; }
    }
    return f0 + best;
}

// A carrier correction changes only the phase ramp, so keep the original
// GFSK waveform. The waveform contains a whole number of blocks.
static void shift_reference(kiss_fft_cpx* ref, int n, double df, int sample_rate)
{
    enum { MAX_BLOCK = 64 };
    const int block_size = sample_rate == 6000 ? 32 : MAX_BLOCK;
    phasor_t step = phasor(2 * M_PI * df / sample_rate), p = { 1, 0 }, phase[MAX_BLOCK];
    for (int k = 0; k < block_size; ++k) {
        phase[k] = p;
        p = rotate(p, step);
    }
    phasor_t block = { 1, 0 };
    for (int i = 0; i < n; i += block_size) {
        for (int k = 0; k < block_size; ++k) {
            phasor_t a = { ref[i + k].r, ref[i + k].i };
            a = rotate(a, rotate(phase[k], block));
            ref[i + k].r = (float)a.r;
            ref[i + k].i = (float)a.i;
        }
        block = rotate(block, p);
    }
}

// First align the decoded modulation. Summing short coherent blocks
// accommodates fading and residual frequency error across the transmission.
static int ft8_subtraction_start(const float* x, int n, int start, const kiss_fft_cpx* ref)
{
    enum { NSYM = 1920, STRIDE = 19, STEP = NSYM / 24, RADIUS = 6 };
    float power[2 * RADIUS + 1];
    int best = RADIUS;
    int lo = start < RADIUS * STEP ? RADIUS * STEP - start : 0;
    int hi = n - start - RADIUS * STEP;
    if (hi > QS_FT8_TONES * NSYM) hi = QS_FT8_TONES * NSYM;
    if (hi <= lo) return start;
    for (int j = 0; j < 2 * RADIUS + 1; ++j) {
        const float* shifted = x + (start + (j - RADIUS) * STEP + lo);
        float total = 0;
        for (int b = lo; b < hi; b += 3 * NSYM) {
            int end = b + 3 * NSYM < hi ? b + 3 * NSYM : hi;
            float r = 0, i = 0;
            for (int k = b; k < end; k += STRIDE) {
                float v = shifted[k - lo];
                r += v * ref[k].r;
                i += v * ref[k].i;
            }
            total += r * r + i * i;
        }
        power[j] = total;
    }
    for (int j = 0; j < 2 * RADIUS + 1; ++j)
        if (power[j] > power[best]) best = j;
    if (best == 0 || best == 2 * RADIUS) return start;
    float side = power[best - 1] + power[best + 1] - 2 * power[best];
    float frac = side < 0 ? (power[best - 1] - power[best + 1]) / (2 * side) : 0;
    return start + (best - RADIUS) * STEP + (int)lroundf(frac * STEP);
}

/// Remove one decoded signal, following its complex amplitude through the slot.
/// Each amplitude estimate uses the residual left by the previous signal.
static void subtract(float* x, int n, int start, double f0, const uint8_t* tones, int ntones, int nsym,
                     int window, int sample_rate, const phasor_t* steps, kiss_fft_cpx* scratch, bool align_start)
{
    int nw = ntones * nsym;
    kiss_fft_cpx *ref = scratch, *amp = ref + nw, *tmp = amp + nw;
    gfsk_reference(steps, tones, ntones, nsym, f0, sample_rate, ref);
    if (align_start) start = ft8_subtraction_start(x, n, start, ref);
    for (int round = 0; round < 2; ++round) {
        for (int k = 0; k < nw; ++k) {
            int a = start + k;
            float v = (a >= 0 && a < n) ? x[a] : 0;
            amp[k].r = v * ref[k].r;
            amp[k].i = -v * ref[k].i;
        }
        if (round == 1) break;
        // Frequency error from the phase turn between amplitudes 4 symbols apart.
        smooth(amp, tmp, nw, nsym, nsym / 4);
        double zr = 0, zi = 0;
        int lag = 4 * nsym;
        for (int k = 0; k + lag < nw; k += nsym / 4) {
            zr += tmp[k + lag].r * tmp[k].r + tmp[k + lag].i * tmp[k].i;
            zi += tmp[k + lag].i * tmp[k].r - tmp[k + lag].r * tmp[k].i;
        }
        double df = atan2(zi, zr) / (2 * M_PI * lag / sample_rate);
        if (fabs(df) > 1.0) {
            // Untrustworthy correction: retain the original smoothed amplitude.
            smooth(amp, tmp, nw, nsym, 1);
            kiss_fft_cpx* swap = amp; amp = tmp; tmp = swap;
            break;
        }
        shift_reference(ref, nw, df, sample_rate);
    }
    smooth(amp, tmp, nw, window, 1);
    smooth(tmp, amp, nw, window, 1);    // two centered averages form a triangular window
    for (int k = 0; k < nw; ++k) {
        int a = start + k;
        if (a < 0 || a >= n) continue;
        x[a] -= 2.0f * (amp[k].r * ref[k].r - amp[k].i * ref[k].i);
    }
}

typedef struct {
    int ok, ap, ldpc_errors, osd, osd_herr;
    float osd_dmin;
    double drift_midpoint, demod_start;
    ftx_message_t msg;
    int start, cancellation_snr;
    double freq;
    uint8_t tones[QS_FT4_TONES];
    qs_decode_t* output;
    // Diagnostics (qs_diag.h): how far the candidate got and what the checks rejected.
    int stage, method, gated, rejected;
    ftx_message_t rejected_msg;
} cand_res_t;

static void decoded(cand_res_t* r, int method)
{
    r->ok = 1;
    r->stage = QS_STAGE_DECODED;
    r->method = method;
}

static void reject(cand_res_t* r)
{
    r->rejected++;
    r->rejected_msg = r->msg;
}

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

/// Check that a supplemental decode reads as an ordinary QSO message: CQ/calls then a
/// grid, report, R-report or sign-off. Drop CRC-valid gibberish that a wider search can find.
static int plausible_standard_message(const char* text)
{
    char buf[64];
    strncpy(buf, text, sizeof buf - 1); buf[sizeof buf - 1] = 0;
    char* tok[5]; int nt = 0;
    // Candidate workers run concurrently. Keep tokenization local to this stack.
    for (char* t = buf; *t && nt < 5; ) {
        t += strspn(t, " ");
        if (!*t) break;
        tok[nt++] = t;
        t += strcspn(t, " ");
        if (*t) *t++ = 0;
    }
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
    int ldpc_iterations, depth, ap_limit, ap_max_hard_errors, overlap_retry, sync_retry;
} cand_ctx_t;

// Validate before publishing a callsign or suppressing a later candidate.
static void ignore_hash(const char* call, uint32_t hash) { (void)call; (void)hash; }

static ftx_callsign_hash_interface_t lookup_only = { .lookup_hash = hash_lookup, .save_hash = ignore_hash };

static int valid_standard_message(const ftx_message_t* msg)
{
    int i3 = ftx_message_get_i3(msg);
    if (i3 != 1 && i3 != 2) return 0;
    char text[FTX_MAX_MESSAGE_LENGTH + 8];
    ftx_message_offsets_t offsets;
    return ftx_message_decode(msg, &lookup_only, text, &offsets) == FTX_MESSAGE_RC_OK && plausible_standard_message(text);
}

// The second field is the transmitting station, including for directed CQ.
static int history_call(const char* text, const ftx_message_offsets_t* offsets, char* call)
{
    int start = offsets->offsets[1];
    if (start < 0 || !plausible_standard_message(text)) return 0;
    const char* p = text + start;
    size_t len = strcspn(p, " ");
    // Require a fully transmitted callsign, rather than a possibly ambiguous hash lookup.
    if (*p == '<' || len >= sizeof(((signal_track_t*)0)->call) || !plausible_call(p, len)) return 0;
    memcpy(call, p, len);
    call[len] = 0;
    return 1;
}

static void remember_track(signal_track_t* tracks, unsigned slot, const char* call, const cand_res_t* sig)
{
    signal_track_t* target = tracks;
    for (int k = 0; k < HISTORY_SIZE; ++k) {
        signal_track_t* p = &tracks[k];
        if (!strcmp(p->call, call) && fabs(p->freq - sig->freq) < 8
            && (slot - p->slot) % 2 == 0) {
            target = p;
            break;
        }
        if (!p->call[0] || (target->call[0] && slot - p->slot > slot - target->slot))
            target = p;
    }
    strcpy(target->call, call);
    payload_bits(&sig->msg, target->bits);
    memset(target->bits + 58, 0, 16);
    target->start = (float)(sig->start / 12000.0);
    target->freq = (float)sig->freq;
    target->slot = slot;
}

static void history_remember(qs_decoder_t* d, const cand_res_t* sig)
{
    int i3 = ftx_message_get_i3(&sig->msg);
    if (!sig->output || sig->ap || sig->drift_midpoint || (i3 != 1 && i3 != 2)) return;
    char call[sizeof d->history[0].call], text[FTX_MAX_MESSAGE_LENGTH + 8];
    ftx_message_offsets_t offsets;
    if (ftx_message_decode(&sig->msg, &lookup_only, text, &offsets) != FTX_MESSAGE_RC_OK
        || !history_call(text, &offsets, call)) return;

    // A validated, unaided OSD result may guide the read-only pass. Keep
    // the original FT8 retry independent of those additional tracks.
    if (d->protocol == QS_FT8 && !sig->osd)
        remember_track(d->history, d->history_slot, call, sig);
    remember_track(d->guided, d->history_slot, call, sig);
}

enum { DEEP_OSD_MIN_SCORE = 8 };
static float osd_thr = -1, osd_herr = -1;
static int osd_order2 = -1;
static bool osd_custom_limits;
static qs_once_t g_osd_once = QS_ONCE_INIT;
static void osd_settings(void)
{
    const char* threshold = getenv("QS_OSD_THR");
    const char* errors = getenv("QS_OSD_HERR");
    osd_custom_limits = threshold || errors;
    osd_thr = threshold ? (float)atof(threshold) : 42.0f;
    osd_herr = errors ? (float)atof(errors) : 29.0f;
    osd_order2 = getenv("QS_OSD_ORDER2") ? atoi(getenv("QS_OSD_ORDER2")) : 8;
}

// A waterfall bin inside the window can synchronize to a station outside it.
// Check both before supplying an entire payload. Without a demodulator the
// waterfall bin is the only available frequency.
static bool closing_in_range(const qs_decoder_t* d, const void* dm, float bin)
{
    enum { CLOSING_MAX_HZ = 20 };
    if (!d->ap_closing || d->ap_dx_freq <= 0 || fabsf(bin - d->ap_dx_freq) > CLOSING_MAX_HZ) return false;
    if (!dm) return true;
    double freq, start;
    if (d->protocol == QS_FT4) freq = qs_ft4demod_frequency(dm);
    else qs_ft8demod_position(dm, &freq, &start);
    return fabs(freq - d->ap_dx_freq) <= CLOSING_MAX_HZ;
}

/// Decodes candidate i into ctx->res[i]: WSJT-X-style demodulation, then ft8_lib's decoder, then
/// AP (strongest assumption first, for the better candidates only). Safe to run in parallel,
/// one demodulator each.
static void cand_attempt(const cand_ctx_t* ctx, int i, void* dm, bool fixed_start)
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
    const int ft4 = uses_ft4(d->protocol);
    if (!ft4) tc -= QS_DT_BIAS;              // the waterfall's start times run late (FT4: searched)
    if (ctx->sync_retry) {
        if (!dm) return;
        double freq = fc, start = tc - QS_DT_BIAS * 0.3;
        int length;
        const kiss_fft_cpx* band = qs_ft4demod_track(dm, &freq, &length);
        int synced;
        int got = qs_ft4_sync_decode(band, length, &freq, &start, &r->msg, &synced);
        r->stage = synced ? QS_STAGE_DECODE : QS_STAGE_SYNC;
        if (got) {
            if (valid_standard_message(&r->msg)) {
                r->freq = freq;
                r->demod_start = start;
                decoded(r, QS_METHOD_SYNC);
                r->osd = 1;
            } else reject(r);
        }
        return;
    }
    if (ctx->overlap_retry) {
        int hard_errors = 0;
        if (!dm) return;
        if (!dm_prepare(ft4, dm, fc, tc)) {
            r->stage = QS_STAGE_SYNC;
            return;
        }
        r->stage = QS_STAGE_DECODE;
        if (!dm_try(ft4, dm, ctx->ldpc_iterations, NULL, NULL, &r->msg, &hard_errors)) return;
        if (hard_errors <= 30 && valid_standard_message(&r->msg)) decoded(r, QS_METHOD_LDPC);
        else reject(r);
        return;
    }
    int prepared = 0;
    if (dm) {
        prepared = fixed_start ? qs_ft4demod_prepare_fixed(dm, fc, tc) : dm_prepare(ft4, dm, fc, tc);
        r->stage = prepared ? QS_STAGE_DECODE : QS_STAGE_SYNC;
        if (prepared && d->protocol == QS_FT4 && ctx->depth >= 2)
            r->freq = qs_ft4demod_frequency(dm);
        if (prepared && d->protocol == QS_FT2)
            r->ok = qs_ft4demod_try(dm, ctx->ldpc_iterations, NULL, NULL, &r->msg, NULL, &r->freq, &r->demod_start);
        else if (prepared)
            r->ok = dm_try(ft4, dm, ctx->ldpc_iterations, NULL, NULL, &r->msg, NULL);
        if (r->ok) decoded(r, QS_METHOD_LDPC);
    }
    if (!r->ok && !fixed_start) {
        // By now the demodulator's soft bits have failed. The waterfall's coarser ones rarely
        // succeed, and never needed more rounds than this on recorded audio.
        enum { WATERFALL_ITERATIONS = 20 };
        const int rounds = ctx->ldpc_iterations < WATERFALL_ITERATIONS ? ctx->ldpc_iterations : WATERFALL_ITERATIONS;
        r->ok = ftx_decode_candidate(&mon->wf, c, rounds, &r->msg, &status);
        r->ldpc_errors = status.ldpc_errors;
        if (r->ok) decoded(r, QS_METHOD_WATERFALL);
    }
    if (r->ok || ctx->depth < 2) return;
    const int deep = ctx->depth >= 3;
    if (i >= ctx->ap_limit) {
        r->gated |= QS_GATE_RANK;
        // Normal can still refine the signal without assuming message bits.
        if (!deep) goto refine;
        return;
    }
    // A failed sync check leaves downsampled audio but no soft bits. Only
    // the searches that recompute sync and metrics can use that buffer.
    if (dm && !prepared) goto refine;
    // Only retry the better synchronized candidates, before assuming any AP bits.
    if (prepared && (ft4 ? qs_ft4demod_retry(dm, ctx->ldpc_iterations, &r->msg)
                         : qs_ft8demod_retry(dm, ctx->ldpc_iterations, &r->msg))) {
        decoded(r, QS_METHOD_RETRY);
        r->ldpc_errors = 0;
        return;
    }
    // Try single flips on well synchronized FT8 candidates at normal depth.
    // Deep also tries pairs among a small set of least reliable positions.
    qs_once(&g_osd_once, osd_settings);     // read once (candidates run on several threads)
    if (dm && osd_order2 >= 0 && (deep ? c->score >= DEEP_OSD_MIN_SCORE : !ft4 && c->score >= 10)) {
        int herr = 0;
        float dmin = 0;
        if (dm_try_osd(ft4, dm, deep ? osd_order2 : 0, NULL, NULL, &r->msg, &herr, &dmin)) {
            // Deep FT8 can verify a close CRC-valid winner against the actual tones.
            // Explicit diagnostic limits still take precedence.
            bool accepted = herr <= osd_herr && herr + dmin < osd_thr;
            if (!accepted && !ft4 && deep && !osd_custom_limits)
                accepted = qs_ft8demod_confirm_osd(dm, &r->msg, herr, dmin);
            if (accepted && valid_standard_message(&r->msg)) {
                decoded(r, QS_METHOD_OSD);
                r->osd = 1; r->osd_herr = herr; r->osd_dmin = dmin;
                return;
            }
            reject(r);
        }
    } else if (dm && osd_order2 >= 0) {
        r->gated |= QS_GATE_OSD_SCORE;
    }
    // ftx_check_received checks the received payload and parity separately for closings.
    const bool try_closing = closing_in_range(d, dm, fc);
    static const int8_t order[AP_TEMPLATES] = { 3, 4, 5, 6, 2, 1 };
    for (int a = 0; a < AP_TEMPLATES; ++a) {
        const int type = order[a], closing = type > AP_CLOSING;
        if (!d->ap_ok[type - 1]) continue;
        if (type == 3 && d->ap_dx_freq > 0 && fabsf(fc - d->ap_dx_freq) > 60) continue;
        if (closing && !try_closing) continue;
        int herr = 0;
        int got = dm
            ? dm_try(ft4, dm, ctx->ldpc_iterations, d->ap_bits[type - 1], d->ap_mask[type - 1], &r->msg, &herr)
            : ftx_decode_candidate_ap(&mon->wf, c, ctx->ldpc_iterations, d->ap_bits[type - 1], d->ap_mask[type - 1],
                                      &r->msg, &status, &herr);
        if (!got) continue;
        if (!closing && herr > ctx->ap_max_hard_errors) { reject(r); continue; }
        if (closing) {
            uint8_t bits[77];
            payload_bits(&r->msg, bits);
            if (memcmp(bits, d->ap_bits[type - 1], sizeof bits) != 0) { reject(r); continue; }
        }
        char chk[FTX_MAX_MESSAGE_LENGTH + 8];
        ftx_message_offsets_t o;
        if (ftx_message_decode(&r->msg, &lookup_only, chk, &o) != FTX_MESSAGE_RC_OK) { reject(r); continue; }
        if (!ap_consistent(type, chk, d->ap_my, d->ap_dx)) { reject(r); continue; }
        // "CQ" was assumed, the rest found: noise that passes the CRC reads as an impossible call
        // or exchange (as for OSD).
        if (type == 1 && !plausible_standard_message(chk)) { reject(r); continue; }
        decoded(r, QS_METHOD_AP);
        r->ap = closing ? 3 : type;
        return;
    }
refine:
    if (!dm || d->protocol == QS_FT2) return;
    if (i >= 240) {
        r->gated |= QS_GATE_REFINE;
        return;
    }
    qs_once(&g_osd_once, osd_settings);
    if (prepared && osd_order2 >= 0 && (ft4 ? qs_ft4demod_recover(dm, &r->msg)
                                          : qs_ft8demod_recover(dm, &r->msg))) {
        if (valid_standard_message(&r->msg)) {
            decoded(r, QS_METHOD_RECOVER);
            r->osd = 1;
            return;
        }
        reject(r);
    }
    if (ft4) {
        if (!prepared) return;
        if (c->score < 8) {
            r->gated |= QS_GATE_COHERENT;
            return;
        }
        int got = qs_ft4demod_try_coherent(dm, ctx->ldpc_iterations, osd_order2 >= 0, &r->msg);
        if (got && valid_standard_message(&r->msg)) {
            decoded(r, QS_METHOD_COHERENT);
            r->osd = got == 2;
        } else if (got) {
            reject(r);
        }
        return;
    }
    int coherent = qs_ft8demod_try_coherent(dm, ctx->ldpc_iterations, osd_order2 >= 0, &r->msg);
    if (coherent == 2 && !valid_standard_message(&r->msg)) {
        reject(r);
        coherent = 0;
    }
    if (coherent) {
        decoded(r, QS_METHOD_COHERENT);
        r->osd = coherent == 2;
        r->ldpc_errors = 0;
    } else if (i < (deep ? 128 : 32) &&
               qs_ft8demod_try_drift(dm, ctx->ldpc_iterations, &r->msg, &r->drift_midpoint)) {
        decoded(r, QS_METHOD_DRIFT);
        r->ldpc_errors = 0;
    }
}

static void cand_work(const cand_ctx_t* ctx, int i, void* dm)
{
    cand_attempt(ctx, i, dm, false);
    // A competing sync peak can pull the joint search off a weak track.
    // Give only the strongest failed FT4 candidates the original alignment
    // as a second chance. The waterfall result is independent of alignment.
    cand_res_t* r = &ctx->res[i];
    if (ctx->d->protocol == QS_FT4 && dm && ctx->depth >= 2 && !ctx->sync_retry
        && !r->ok && i < 30 && ctx->cands[i].score >= 8) {
        const cand_res_t first = *r;
        cand_attempt(ctx, i, dm, true);
        // Keep the diagnostics of both attempts when the retry also fails.
        if (!r->ok) {
            if (first.stage > r->stage) r->stage = first.stage;
            r->gated |= first.gated;
            if (first.rejected && !r->rejected) r->rejected_msg = first.rejected_msg;
            r->rejected += first.rejected;
        }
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

enum { MAX_CANDIDATES = 700 };

// Report every candidate of a pass with the coordinates cand_work demodulated.
static void trace_pass(const qs_decoder_t* d, const monitor_t* mon, const ftx_candidate_t* cands,
                       const cand_res_t* res, const int* output, int ncand, int pass, int kind)
{
    if (ncand <= 0) return;
    qs_trace_t* rows = calloc((size_t)ncand, sizeof *rows);
    if (!rows) return;
    const int ft4 = uses_ft4(d->protocol);
    for (int i = 0; i < ncand; ++i) {
        const ftx_candidate_t* c = &cands[i];
        const cand_res_t* r = &res[i];
        qs_trace_t* t = &rows[i];
        double start = (c->time_offset + (double)c->time_sub / mon->wf.time_osr) * mon->symbol_period;
        t->pass = pass;
        t->kind = kind;
        t->rank = i;
        t->score = c->score;
        t->freq_hz = (mon->min_bin + c->freq_offset + (float)c->freq_sub / mon->wf.freq_osr) / mon->symbol_period;
        t->start_s = (float)(ft4 ? start : start - QS_DT_BIAS);
        if (kind == QS_PASS_SYNC) t->start_s = (float)(start - QS_DT_BIAS * 0.3);
        t->stage = r->stage;
        t->method = r->method;
        t->gated = r->gated;
        t->output = output[i];
        t->rejected = r->rejected;
        const ftx_message_t* msg = r->ok ? &r->msg : r->rejected ? &r->rejected_msg : NULL;
        char text[FTX_MAX_MESSAGE_LENGTH + 8];
        ftx_message_offsets_t offsets;
        if (msg && ftx_message_decode(msg, &lookup_only, text, &offsets) == FTX_MESSAGE_RC_OK) {
            strncpy(t->text, text, QS_MAX_TEXT - 1);
        }
    }
    d->trace(d->trace_context, rows, ncand);
    free(rows);
}

// Measure accepted signals against the same read-only pass. Keep callsign
// resolution, output order and subtraction serial, since each depends on
// the previous signal's result.
typedef struct {
    const cand_ctx_t* ctx;
    const float* samples;
    const qs_noise_t* base;
    int n, count, nw;
    int index[MAX_CANDIDATES];
} measure_pass_t;

static void measure_worker(void* p, size_t w)
{
    const measure_pass_t* pass = p;
    const monitor_t* mon = pass->ctx->mon;
    for (int k = (int)w; k < pass->count; k += pass->nw) {
        int i = pass->index[k];
        const ftx_candidate_t* c = &pass->ctx->cands[i];
        cand_res_t* sig = &pass->ctx->res[i];
        qs_decode_t ignored;
        qs_decode_t* r = sig->output ? sig->output : &ignored;
        float f0 = (mon->min_bin + c->freq_offset + (float)c->freq_sub / mon->wf.freq_osr) / mon->symbol_period;
        double t0 = (c->time_offset + (double)c->time_sub / mon->wf.time_osr) * mon->symbol_period;
        double sync_freq = sig->freq;
        // Prefer the FT2 demodulator's refined coordinates when it decoded the signal.
        int protocol = pass->ctx->d->protocol;
        if ((protocol == QS_FT2 || pass->ctx->sync_retry) && sig->freq > 0) {
            f0 = (float)sig->freq;
            t0 = sig->demod_start;
        } else {
            // FT4's tone list includes a ramp symbol, so its start bias is smaller.
            t0 -= QS_DT_BIAS * (uses_ft4(protocol) ? 0.3 : 1.0);
        }
        sig->cancellation_snr = measure(protocol, pass->samples, pass->n, pass->base, &sig->msg,
                                        t0, f0, &r->snr, &r->dt, &sig->start, &sig->freq, sig->tones);
        if ((protocol == QS_FT2 || (protocol == QS_FT4 && pass->ctx->depth >= 3)) && pass->ctx->d->steps)
            sig->freq = ft4_refine_frequency(pass->samples, pass->n, sig->start, sig->freq, receive_clock(protocol),
                                            sig->tones, pass->ctx->d->steps);
        r->freq_hz = (float)(sig->drift_midpoint ? sig->drift_midpoint : sig->freq);
        // A strong neighbor can pull the frequency fit away from the sync peak.
        // Correct the displayed Normal result too. A matching Deep message
        // will be deduplicated and cannot revise that first measurement.
        // Fall back to the Costas estimate past half the FT4 sync search
        // radius, or to the original bin if the fit left that search range.
        if (protocol == QS_FT4 && pass->ctx->depth >= 2) {
            if (sync_freq > 0 && fabs(sig->freq - sync_freq) > 3.0)
                r->freq_hz = (float)sync_freq;
            else if (fabs(sig->freq - f0) > 6.0)
                r->freq_hz = f0;
        }
    }
}

// Each waterfall worker has its own FFT scratch and fills a contiguous
// range of rows. The demodulator can transform the whole slot concurrently.
typedef struct {
    qs_decoder_t* d;
    const float* samples;
    int n, blocks, groups;
} search_pass_t;

static void prepare_search(void* p, size_t w)
{
    search_pass_t* pass = p;
    qs_decoder_t* d = pass->d;
    if ((int)w == pass->groups) {
        dm_load(uses_ft4(d->protocol), d->demod, pass->samples, pass->n);
        return;
    }
    monitor_t* mon = w ? &d->extra_mon[w - 1] : &d->mon;
    int first = pass->blocks * (int)w / pass->groups;
    int end = pass->blocks * ((int)w + 1) / pass->groups;
    monitor_reset(mon);
    mon->wf.num_blocks = first;
    // The first group retains the existing overlap. Subsequent groups
    // begin with the same preceding samples as the serial sliding window.
    if (w) memcpy(mon->last_frame, pass->samples + first * mon->block_size - mon->nfft,
                  mon->nfft * sizeof(float));
    for (int i = first; i < end; ++i)
        monitor_process(mon, pass->samples + i * mon->block_size);
}

static void prepare_spectra(qs_decoder_t* d, const float* samples, int n)
{
    monitor_t* mon = &d->mon;
    int blocks = n / mon->block_size;
    if (blocks > mon->wf.max_blocks) blocks = mon->wf.max_blocks;
    int groups = blocks / d->nmon * mon->block_size >= mon->nfft ? d->nmon : 1;
    search_pass_t pass = { d, samples, n, blocks, groups };
    if (d->nworkers > 1) qs_parallel_apply(groups + (d->demod != NULL), &pass, prepare_search);
    else {
        prepare_search(&pass, 0);
        if (d->demod) prepare_search(&pass, 1);
    }
    if (groups > 1) {
        monitor_t* last = &d->extra_mon[groups - 2];
        memcpy(mon->last_frame, last->last_frame, mon->nfft * sizeof(float));
        mon->wf.num_blocks = blocks;
        for (int i = 0; i < groups - 1; ++i)
            if (d->extra_mon[i].max_mag > mon->max_mag) mon->max_mag = d->extra_mon[i].max_mag;
    }
}

enum { MAX_OVERLAP_TRACKS = 32, MAX_OVERLAP_CANDIDATES = 12 };

// Use the strongest failed Costas candidates from the last ordinary pass.
// A short amplitude window follows interference left behind by the default
// subtraction. Retain ordinary decodes before trying this alternative.
static int retry_overlaps(const monitor_t* mon, ftx_candidate_t* cands, const cand_res_t* res, int ncand,
                          const cand_res_t* tracks, int ntracks, float* work, int n, const phasor_t* steps,
                          kiss_fft_cpx* scratch)
{
    int removed[MAX_OVERLAP_TRACKS] = { 0 };
    const double symbol = mon->symbol_period, spacing = 1.0 / symbol;
    const int nsym = (int)lround(symbol * 12000);
    int count = 0;
    for (int i = 0; i < ncand && cands[i].score >= 11 && count < MAX_OVERLAP_CANDIDATES; ++i) {
        if (res[i].ok) continue;
        ftx_candidate_t c = cands[i];
        double f = (mon->min_bin + c.freq_offset + (double)c.freq_sub / mon->wf.freq_osr) / symbol;
        double t = (c.time_offset + (double)c.time_sub / mon->wf.time_osr) * symbol - QS_DT_BIAS;
        int overlap = 0;
        for (int k = 0; k < ntracks; ++k) {
            const cand_res_t* track = &tracks[k];
            double separation = fabs(track->freq - f);
            if (separation < 2 * spacing || separation > 7 * spacing
                || fabs(track->start / 12000.0 - t) > symbol) continue;
            overlap = 1;
            if (!removed[k]) {
                subtract(work, n, track->start, track->freq, track->tones,
                         QS_FT8_TONES, nsym, nsym / 3, 12000, steps, scratch, false);
                removed[k] = 1;
            }
        }
        if (overlap) cands[count++] = c;
    }
    return count;
}

// Try another cancellation fit from the original audio near decoded FT8
// tracks. Preserve the outputs from the ordinary and short-window passes.
static int select_aligned_overlaps(const monitor_t* mon, const ftx_candidate_t* cands,
                                   const cand_res_t* res, int ncand, const cand_res_t* tracks,
                                   int ntracks, ftx_candidate_t* selected, bool* tracks_to_cancel)
{
    int count = 0;
    const double symbol = mon->symbol_period, spacing = 1.0 / symbol;
    for (int i = 0; i < ncand && cands[i].score >= 8 && count < MAX_OVERLAP_CANDIDATES; ++i) {
        if (res[i].ok) continue;
        ftx_candidate_t c = cands[i];
        double f = (mon->min_bin + c.freq_offset + (double)c.freq_sub / mon->wf.freq_osr) / symbol;
        double t = (c.time_offset + (double)c.time_sub / mon->wf.time_osr) * symbol - QS_DT_BIAS;
        int overlap = 0;
        for (int k = 0; k < ntracks; ++k) {
            const cand_res_t* track = &tracks[k];
            if (fabs(track->freq - f) > 9 * spacing || fabs(track->start / 12000.0 - t) > 1.5 * symbol) continue;
            tracks_to_cancel[k] = true;
            overlap = 1;
        }
        if (overlap) selected[count++] = c;
    }
    return count;
}

// In the first FT8 retry, history only suggests where to listen. Each result still comes from the
// current audio with an unassisted LDPC/CRC or OSD decode. Checking the full
// transmitting callsign and physical track further constrains false decodes.
static int history_decode(qs_decoder_t* d, const float* samples, int n, const qs_noise_t* base,
                          int iters, qs_decode_t* out, int found, int max_out)
{
    int tries = 0;
    for (unsigned age = 2; age <= FT8_HISTORY_AGE && tries < FT8_HISTORY_TRIES; age += 2) {
        for (int k = 0; k < HISTORY_SIZE && tries < FT8_HISTORY_TRIES && found < max_out; ++k) {
            const signal_track_t* p = &d->history[k];
            if (!p->call[0] || d->history_slot - p->slot != age) continue;

            int occupied = 0;
            for (int i = 0; i < found; ++i)
                if (fabsf(out[i].freq_hz - p->freq) < 4 && fabsf(out[i].dt + 0.5f - p->start) < 0.09f) {
                    occupied = 1;
                    break;
                }
            if (occupied) continue;

            ++tries;
            qs_ft8demod_t* demod = d->demod;
            if (!qs_ft8demod_prepare(demod, p->freq, p->start)) continue;
            ftx_message_t msg;
            int hard_errors = 0;
            double freq = p->freq, start = p->start;
            if (!qs_ft8demod_try(demod, iters, NULL, NULL, &msg, &hard_errors, &freq, &start)) {
                float distance = 0;
                qs_once(&g_osd_once, osd_settings);
                if (osd_order2 < 0) continue;
                int ordinary = qs_ft8demod_try_osd(demod, osd_order2, NULL, NULL, &msg, &hard_errors, &distance)
                    && hard_errors <= osd_herr && hard_errors + distance < osd_thr;
                if (!ordinary && !qs_ft8demod_recover(demod, &msg)) continue;
            } else if (hard_errors > 30) continue;

            int i3 = ftx_message_get_i3(&msg);
            if (i3 != 1 && i3 != 2) continue;
            char text[FTX_MAX_MESSAGE_LENGTH + 8], call[sizeof p->call];
            ftx_message_offsets_t offsets;
            if (ftx_message_decode(&msg, &lookup_only, text, &offsets) != FTX_MESSAGE_RC_OK
                || !history_call(text, &offsets, call) || strcmp(p->call, call)) continue;
            int duplicate = 0;
            for (int i = 0; i < found; ++i)
                if (!strcmp(out[i].text, text)) { duplicate = 1; break; }
            if (duplicate) continue;

            qs_decode_t* result = &out[found];
            memset(result, 0, sizeof *result);
            int measured_start;
            double measured_freq;
            uint8_t tones[QS_FT8_TONES];
            measure(QS_FT8, samples, n, base, &msg, start, freq,
                    &result->snr, &result->dt, &measured_start, &measured_freq, tones);
            if (fabs(measured_freq - p->freq) > 5 || fabs(measured_start / 12000.0 - p->start) > 0.10)
                continue;
            if (ftx_message_decode(&msg, d->supplemental ? &lookup_only : &g_hash_if, text, &offsets) != FTX_MESSAGE_RC_OK) continue;
            strncpy(result->text, text, QS_MAX_TEXT - 1);
            result->freq_hz = (float)measured_freq;
            ++found;
        }
    }
    return found;
}

// Only the Deep display can use these AP results. They are never subtracted,
// put back into history, published as a pass, or added to the callsign cache.
static int guided_decode(qs_decoder_t* d, const float* samples, int n, const qs_noise_t* base,
                         qs_decode_t* out, int found, int max_out)
{
    qs_once(&g_osd_once, osd_settings);
    if (osd_order2 < 0) return found;
    const int ft4 = d->protocol == QS_FT4;
    uint8_t cq[77], mask[77];
    int have_cq = !ft4 && ap_template("CQ K1ABC FN42", 29, cq, mask);
    int tries = 0;
    for (unsigned age = 2; age <= GUIDED_AGE; age += 2) {
        for (int k = 0; k < HISTORY_SIZE; ++k) {
            if (tries >= GUIDED_TRIES || found >= max_out) return found;
            const signal_track_t* p = &d->guided[k];
            if (!p->call[0] || d->history_slot - p->slot != age) continue;
            int occupied = 0;
            for (int i = 0; i < found; ++i) {
                if (fabsf(out[i].freq_hz - p->freq) < (ft4 ? 7 : 4) && fabsf(out[i].dt + 0.5f - p->start) < 0.09f) {
                    occupied = 1;
                    break;
                }
            }
            if (occupied) continue;
            ++tries;
            double tuned = p->freq;
            int length;
            const kiss_fft_cpx* band = ft4 ? qs_ft4demod_track(d->demod, &tuned, &length)
                                           : qs_ft8demod_track(d->demod, &tuned, &length);
            // A station may still be on frequency after changing contacts.
            // Also try a return to CQ after a directed exchange. Only the
            // transmitter and type come from history, never the old grid.
            int was_cq = have_cq && !memcmp(p->bits, cq, 29);
            qs_track_hint_t hints[] = { was_cq ? QS_TRACK_CQ : QS_TRACK_PAIR, QS_TRACK_TX, QS_TRACK_CQ };
            int attempts = have_cq && !was_cq ? 3 : 2;
            for (int attempt = 0; attempt < attempts; ++attempt) {
                const uint8_t* bits = p->bits;
                if (attempt == 2) {
                    memcpy(cq + 29, p->bits + 29, 77 - 29);
                    bits = cq;
                }
                double freq = tuned, start = p->start;
                ftx_message_t msg;
                if (!qs_track_decode(band, length, ft4, bits, hints[attempt], &freq, &start, &msg)) continue;
                char text[FTX_MAX_MESSAGE_LENGTH + 8], call[sizeof p->call];
                ftx_message_offsets_t offsets;
                if (ftx_message_decode(&msg, &lookup_only, text, &offsets) != FTX_MESSAGE_RC_OK
                    || !history_call(text, &offsets, call) || strcmp(p->call, call)) continue;
                int duplicate = 0;
                for (int i = 0; i < found; ++i)
                    if (!strcmp(out[i].text, text)) { duplicate = 1; break; }
                if (duplicate) break;

                qs_decode_t* result = &out[found];
                memset(result, 0, sizeof *result);
                int measured_start;
                double measured_freq;
                uint8_t tones[QS_FT4_TONES];
                measure(d->protocol, samples, n, base, &msg, start, freq,
                        &result->snr, &result->dt, &measured_start, &measured_freq, tones);
                if (fabs(measured_freq - p->freq) > (ft4 ? 8 : 5)
                    || fabs(measured_start / 12000.0 - p->start) > 0.10) continue;
                strncpy(result->text, text, QS_MAX_TEXT - 1);
                result->freq_hz = (float)freq;
                result->ap = QS_AP_HISTORY;
                ++found;
                break;
            }
        }
    }
    return found;
}

int qs_decode(qs_decoder_t* d, const float* samples, int n, int depth, qs_decode_t* out, int max_out)
{
    return qs_decode_with_progress(d, samples, n, depth, out, max_out, NULL, NULL);
}

int qs_decode_with_progress(qs_decoder_t* d, const float* samples, int n, int depth,
                            qs_decode_t* out, int max_out, qs_pass_fn progress, void* context)
{
    if (!d || !samples || !out || max_out <= 0 || n <= 0) return 0;
    monitor_t* mon = &d->mon;
    const int ft4 = uses_ft4(d->protocol);
    const int sample_rate = receive_clock(d->protocol);
    const int nsym = ft4 ? sample_rate * 48 / 1000 : 1920, ntones = ft4 ? QS_FT4_TONES : QS_FT8_TONES;
    kiss_fft_cpx* scratch = NULL;
    const int max_candidates = depth >= 3 ? MAX_CANDIDATES : (depth == 2 ? 250 : 140);
    const int min_score = depth >= 3 ? 3 : (depth == 2 ? 7 : 10);
    const int ldpc_iterations = depth >= 3 ? 40 : (depth == 2 ? 30 : 20);
    enum { FT8_RESCAN_CANDIDATES = 120, FT8_CROWDED_SIGNALS = 10 };
    const int initial_passes = depth >= 3 ? (ft4 ? 3 : 4) : (depth == 2 ? 2 : 1);
    int passes = initial_passes;
    const int ap_limit = depth >= 3 ? 300 : 120;           // candidates (by score) that get AP tries
    const int ap_max_hard_errors = getenv("QS_AP_HERR") ? atoi(getenv("QS_AP_HERR")) : 36;

    float* work = malloc(sizeof(float) * n);
    ftx_candidate_t* cands = malloc(sizeof(ftx_candidate_t) * max_candidates);
    cand_res_t* res = malloc(sizeof(cand_res_t) * max_candidates);
    if (!work || !cands || !res) { free(work); free(cands); free(res); return 0; }
    memcpy(work, samples, sizeof(float) * n);

    qs_noise_t base = { 0 };
    if (d->protocol == QS_FT2 || (!ft4 && depth >= 3 && d->demod))
        rect_baseline(samples, n, nsym, sample_rate, &base.legacy);
    if (d->protocol != QS_FT2) windowed_baseline(mon, samples, n, &base.report);

    const int use_history = d->protocol != QS_FT2 && d->demod;
    if (use_history) ++d->history_slot;
    int found = 0;
    uint16_t seen_hash[256];
    uint8_t seen_payload[256][FTX_PAYLOAD_LENGTH_BYTES];
    int nseen = 0;

    cand_res_t tracks[MAX_OVERLAP_TRACKS];
    int ntracks = 0, ncand = 0;
    const int rescan_ft8 = !ft4 && depth >= 2 && d->demod;
    const int retry = rescan_ft8 && depth >= 3;
    const int retry_sync = d->protocol == QS_FT4 && depth >= 2 && d->demod;
    int naligned = 0;
    float* residual = NULL;
    bool tracks_to_cancel[MAX_OVERLAP_TRACKS] = { false };
    ftx_candidate_t aligned[MAX_OVERLAP_CANDIDATES];
    for (int pass = 0; pass < passes + 2 * retry + retry_sync && found < max_out; ++pass) {
        int first = found;
        const int overlap_retry = retry && pass >= passes;
        const int sync_retry = retry_sync && pass == passes;
        if (sync_retry) {
            // The last ordinary FT4 pass left this residual in the FFT.
            // Retry the strongest misses using the four sync blocks alone.
            qs_once(&g_osd_once, osd_settings);
            if (osd_order2 < 0) break;
            const int sync_limit = depth >= 3 ? 60 : 16;
            int count = 0;
            for (int i = 0; i < ncand && count < sync_limit; ++i)
                if (!res[i].ok) cands[count++] = cands[i];
            if (!count) break;
            ncand = count;
        } else if (pass == passes + 1) {
            if (!naligned) break;
            // The ordinary residual contains its first subtraction fit. Restart from
            // the original audio so the new fit can remove the entire selected track.
            // The targeted search needs the residual with all ordinary
            // tracks removed, even if this alternate fit removes just one.
            residual = malloc(sizeof(float) * n);
            if (residual) memcpy(residual, work, sizeof(float) * n);
            memcpy(work, samples, sizeof(float) * n);
            for (int k = 0; k < ntracks; ++k) {
                if (!tracks_to_cancel[k]) continue;
                const cand_res_t* track = &tracks[k];
                subtract(work, n, track->start, track->freq, track->tones,
                         QS_FT8_TONES, nsym, 2000, sample_rate, d->steps, scratch, true);
            }
            memcpy(cands, aligned, sizeof(*cands) * naligned);
            ncand = naligned;
            dm_load(ft4, d->demod, work, n);
        } else if (overlap_retry) {
            if (!ntracks) break;
            naligned = select_aligned_overlaps(mon, cands, res, ncand, tracks, ntracks,
                                               aligned, tracks_to_cancel);
            ncand = retry_overlaps(mon, cands, res, ncand, tracks, ntracks, work, n, d->steps, scratch);
            if (!ncand) continue;
            dm_load(ft4, d->demod, work, n);
        } else {
            prepare_spectra(d, work, n);
            // Include late FT2 starts with all data bits present at the 3.2 s cutoff.
            int limit = pass >= initial_passes ? FT8_RESCAN_CANDIDATES : max_candidates;
            ncand = ftx_find_candidates(&mon->wf, limit, cands, min_score,
                                        d->protocol == QS_FT2 ? 4 : 0, depth < 3 ? d->high_guard : 0);
            // Trim only after sorting to preserve tie order and every AP retry.
            // Crowded FT8 often buries a real signal deep in the first pass.
            // Keep that pass intact, along with Normal, FT2 and waterfall-only decoding.
            if (depth >= 3 && d->demod && d->protocol != QS_FT2 && (ft4 || pass > 0)) {
                while (ncand > ap_limit && cands[ncand - 1].score < DEEP_OSD_MIN_SCORE) --ncand;
            }
        }
        // Demodulate and decode every candidate, in parallel; then take the results in order.
        cand_ctx_t ctx = { d, mon, cands, res, ldpc_iterations, depth, ap_limit, ap_max_hard_errors,
                           overlap_retry, sync_retry };
        // Workers share the input spectrum but have independent demodulator scratch.
        const int nw = d->nworkers;
        if (nw > 1) {
            cand_par_t par = { &ctx, ncand, nw };
            qs_parallel_apply((size_t)nw, &par, cand_worker);
        } else {
            for (int i = 0; i < ncand; ++i) cand_work(&ctx, i, d->demod);
        }
        measure_pass_t batch = { &ctx, work, &base, n, 0, 1, { 0 } };
        int copies = 0;
        int* traced = d->trace ? calloc((size_t)(ncand > 0 ? ncand : 1), sizeof *traced) : NULL;
        for (int i = 0; i < ncand && found < max_out; ++i) {
            const ftx_candidate_t* c = &cands[i];
            if (!res[i].ok) continue;
            ftx_message_t msg = res[i].msg;
            bool dup = false;
            for (int k = 0; k < nseen; ++k) {
                if (seen_hash[k] == msg.hash && memcmp(seen_payload[k], msg.payload, FTX_PAYLOAD_LENGTH_BYTES) == 0) { dup = true; break; }
            }
            if (dup) {
                if (traced) traced[i] = 2;
                // A loud transmitter can leave several decodable copies across
                // the band. Report just one, but remove distant copies too so
                // they don't mask weaker neighbors on the next pass.
                if (ft4 || pass || passes == 1 || copies >= 4 || c->score < 10
                    || res[i].ap || res[i].osd || res[i].drift_midpoint) continue;
                int distinct = 1;
                for (int k = 0; k < batch.count; ++k) {
                    int j = batch.index[k];
                    if (res[j].msg.hash == msg.hash && abs(c->freq_offset - cands[j].freq_offset) < 8
                        && !memcmp(res[j].msg.payload, msg.payload, FTX_PAYLOAD_LENGTH_BYTES)) {
                        distinct = 0;
                        break;
                    }
                }
                if (distinct) { batch.index[batch.count++] = i; ++copies; }
                continue;
            }
            if (nseen < 256) {
                seen_hash[nseen] = msg.hash;
                memcpy(seen_payload[nseen], msg.payload, FTX_PAYLOAD_LENGTH_BYTES);
                nseen++;
            }
            char text[FTX_MAX_MESSAGE_LENGTH + 8];
            ftx_message_offsets_t offsets;
            if (ftx_message_decode(&msg, d->supplemental ? &lookup_only : &g_hash_if, text, &offsets) != FTX_MESSAGE_RC_OK) continue;
            qs_decode_t* r = &out[found++];
            memset(r, 0, sizeof(*r));
            strncpy(r->text, text, QS_MAX_TEXT - 1);
            if (res[i].osd && res[i].osd_herr && getenv("QS_OSD_LOG"))
                fprintf(stderr, "OSD herr %2d dmin %5.1f sum %5.1f score %2d | %s\n", res[i].osd_herr, res[i].osd_dmin,
                        res[i].osd_herr + res[i].osd_dmin, c->score, text);
            r->score = c->score;
            r->ldpc_errors = res[i].ldpc_errors;
            r->ap = res[i].ap;
            res[i].output = r;
            batch.index[batch.count++] = i;
            if (traced) traced[i] = 1;
        }
        if (traced) {
            int kind = sync_retry ? QS_PASS_SYNC
                : !overlap_retry ? QS_PASS_ORDINARY : pass == passes ? QS_PASS_OVERLAP : QS_PASS_ALIGNED;
            trace_pass(d, mon, cands, res, traced, ncand, pass, kind);
            free(traced);
        }
        if (!batch.count) {
            if (overlap_retry || sync_retry) continue;
            if (!ntracks && !retry_sync) break;
            pass = passes - 1;   // Skip to the targeted retry when ordinary subtraction stalls.
            continue;
        }
        if (ft4 && (d->protocol == QS_FT2 || depth >= 3) && !d->steps)
            d->steps = gfsk_steps(ft4, nsym, d->protocol == QS_FT2);
        batch.nw = batch.count < nw ? batch.count : nw;
        if (batch.nw > 1) qs_parallel_apply((size_t)batch.nw, &batch, measure_worker);
        else measure_worker(&batch, 0);
        // No later pass revises a published measurement. Duplicate copies
        // used only for subtraction have no output row.
        if (progress && found > first) progress(context, out + first, found - first);
        if (use_history && !overlap_retry)
            for (int k = 0; k < batch.count; ++k)
                history_remember(d, &res[batch.index[k]]);
        // If cancellation still exposed decodes on the last pass of a busy
        // FT8 slot, search the new residual with a smaller candidate budget.
        if (rescan_ft8 && pass == initial_passes - 1 && found >= FT8_CROWDED_SIGNALS)
            passes += depth >= 3 ? 2 : 1;
        if (pass + 1 < passes && found < max_out) {
            if (!d->steps) d->steps = gfsk_steps(ft4, nsym, d->protocol == QS_FT2);
            if (!scratch) scratch = malloc(sizeof(*scratch) * 3 * ntones * nsym);
            if (!d->steps || !scratch) break; // retain the decodes we already have
            int nsub = 0;
            for (int k = 0; k < batch.count; ++k) {
                const cand_res_t* sig = &res[batch.index[k]];
                // A flat reference would remove unrelated energy along a drifting track.
                if (sig->drift_midpoint) continue;
                bool unaided_ft8 = retry && !sig->ap && !sig->osd && sig->output;
                if (unaided_ft8 && sig->cancellation_snr >= -12 && pass == 0 && ntracks < MAX_OVERLAP_TRACKS)
                    tracks[ntracks++] = *sig;
                int window = ft4 ? 700 : 2000;
                // Align strong FT8 signals to their decoded waveform before fitting
                // the amplitude over three quarters of a symbol. A shorter window
                // also removes weaker stations underneath. Keep the longer,
                // fixed-start fit on weak tracks for the same reason.
                bool align = unaided_ft8 && sig->cancellation_snr >= -6;
                if (align) window = 3 * nsym / 4;
                // FT2 has half the samples per symbol. Average over two symbols
                // for weaker tracks so the fit follows less of a neighbor's energy.
                if (d->protocol == QS_FT2)
                    window = sig->output && sig->output->snr >= 2 ? 350 : 2 * nsym;
                subtract(work, n, sig->start, sig->freq, sig->tones, ntones, nsym, window, sample_rate, d->steps, scratch, align);
                ++nsub;
            }
            if (!nsub) {
                if (!retry || pass < initial_passes - 1) break;
                pass = passes - 1;
            }
        }
    }
    if (use_history && depth >= 3 && found < max_out) {
        if (!ft4) found = history_decode(d, work, n, &base, ldpc_iterations, out, found, max_out);
        if (residual) dm_load(ft4, d->demod, residual, n);
        found = guided_decode(d, residual ? residual : work, n, &base, out, found, max_out);
    }
    free(scratch);
    free(residual);
    free(work);
    free(cands);
    free(res);
    if (!d->supplemental) hash_age(d->protocol);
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
    if (uses_ft4(protocol)) { ft4_encode(msg.payload, tones); return QS_FT4_TONES; }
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
    const int ft2 = protocol == QS_FT2;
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

// QSO Studio: known-message probes for offline decoder diagnostics (see qs_diag.h).
//
// A probe encodes a reference message, finds the start and tone-0 frequency where its
// tones best stand out from the other tones, and then runs the unassisted Deep decode
// attempts from exactly there. A miss that decodes from this alignment was lost before
// demodulation (candidate search, budgets or subtraction), not by the demodulator.
#include <math.h>
#include <stdlib.h>
#include <string.h>
#include "qs_port.h"
#include <fft/kiss_fft.h>
#include <ft8/encode.h>
#include <ft8/message.h>
#include "qs_diag.h"
#include "qs_ft8demod.h"
#include "qs_ft4demod.h"
#include "qs_track.h"

enum { SPS = 32, MAX_TONES = 8, ITERATIONS = 80, OSD_ORDER2 = 8 };
// qs_engine.c's default OSD acceptance (QS_OSD_HERR, QS_OSD_THR).
static const float OSD_MAX_HARD_ERRORS = 29, OSD_MAX_SUM = 42;
static const double STEP_HZ = 0.5;

struct qs_prober {
    int ft4;
    void* demod;
};

qs_prober_t* qs_prober_new(int protocol)
{
    if (protocol != QS_FT8 && protocol != QS_FT4) return NULL;
    qs_prober_t* p = calloc(1, sizeof *p);
    if (!p) return NULL;
    p->ft4 = protocol == QS_FT4;
    p->demod = p->ft4 ? (void*)qs_ft4demod_new(0) : (void*)qs_ft8demod_new();
    if (!p->demod) {
        free(p);
        return NULL;
    }
    return p;
}

void qs_prober_free(qs_prober_t* p)
{
    if (!p) return;
    if (p->ft4) qs_ft4demod_free(p->demod);
    else qs_ft8demod_free(p->demod);
    free(p);
}

void qs_prober_load(qs_prober_t* p, const float* samples, int n)
{
    if (!p || !samples || n <= 0) return;
    if (p->ft4) qs_ft4demod_load(p->demod, samples, n);
    else qs_ft8demod_load(p->demod, samples, n);
}

static int same_payload(const ftx_message_t* a, const ftx_message_t* b)
{
    return !memcmp(a->payload, b->payload, FTX_PAYLOAD_LENGTH_BYTES - 1)
        && (a->payload[FTX_PAYLOAD_LENGTH_BYTES - 1] & 0xF8) == (b->payload[FTX_PAYLOAD_LENGTH_BYTES - 1] & 0xF8);
}

// Costas symbols in the tone list: FT8 0-6, 36-42, 72-78; FT4 (after the ramp) 4 at each 33.
static int is_sync(int ft4, int j)
{
    return ft4 ? (j - 1) % 33 < 4 : j % 36 < 7;
}

// Symbol-length DFT power at each tone bin for every start sample, by a sliding DFT that
// is recomputed directly every 256 samples to bound rounding drift.
static void tone_powers(const kiss_fft_cpx* x, int n, int ntone, float* power)
{
    const int starts = n - SPS + 1;
    for (int k = 0; k < ntone; ++k) {
        const double w = 2 * M_PI * k / SPS;
        const double cr = cos(w), ci = sin(w);
        double zr = 0, zi = 0;
        for (int s = 0; s < starts; ++s) {
            if (s % 256 == 0) {
                zr = zi = 0;
                for (int m = 0; m < SPS; ++m) {
                    const double a = -w * m, c = cos(a), sn = sin(a);
                    zr += x[s + m].r * c - x[s + m].i * sn;
                    zi += x[s + m].r * sn + x[s + m].i * c;
                }
            } else {
                // X(s) = (X(s - 1) - x[s - 1] + x[s + SPS - 1]) e^(+iw)
                const double ar = zr - x[s - 1].r + x[s + SPS - 1].r;
                const double ai = zi - x[s - 1].i + x[s + SPS - 1].i;
                zr = ar * cr - ai * ci;
                zi = ar * ci + ai * cr;
            }
            power[s * ntone + k] = (float)(zr * zr + zi * zi);
        }
    }
}

// Total power in the expected tones over the mean total in each of the others: about 1
// for noise. A ratio of sums, since per-symbol ratios are heavy-tailed and their maximum
// over many alignments is not. which: 0 all symbols, 1 Costas only, 2 data only.
// Returns 0 unless at least 3/4 of those symbols are inside the audio.
static float contrast(const float* power, int n, int ntone, const uint8_t* tones, int ft4, int pos, int which)
{
    const int first = ft4, count = ft4 ? 103 : 79;
    const int starts = n - SPS + 1;
    double expected = 0, others = 0;
    int used = 0, wanted = 0;
    for (int j = first; j < first + count; ++j) {
        const int sync = is_sync(ft4, j);
        if ((which == 1 && !sync) || (which == 2 && sync)) continue;
        ++wanted;
        const int s = pos + j * SPS;
        if (s < 0 || s >= starts) continue;
        const float* p = power + s * ntone;
        double sum = 0;
        for (int k = 0; k < ntone; ++k) sum += p[k];
        expected += p[tones[j]];
        others += sum - p[tones[j]];
        ++used;
    }
    if (4 * used < 3 * wanted || others <= 0) return 0;
    return (float)(expected / (others / (ntone - 1)));
}

static void rotate_band(const kiss_fft_cpx* in, kiss_fft_cpx* out, int n, double hz, double rate)
{
    const double step = -2 * M_PI * hz / rate;
    const double c = cos(step), s = sin(step);
    double x = 1, y = 0;
    for (int i = 0; i < n; ++i) {
        out[i].r = (float)(in[i].r * x - in[i].i * y);
        out[i].i = (float)(in[i].r * y + in[i].i * x);
        const double t = x * c - y * s;
        y = x * s + y * c;
        x = t;
        if (i % 1024 == 1023) {          // keep the oscillator on the unit circle
            const double m = sqrt(x * x + y * y);
            x /= m;
            y /= m;
        }
    }
}

// The unassisted Deep attempts in qs_engine.c's order. Returns the method that decoded.
static int decode_ladder(qs_prober_t* p, double freq, double start, ftx_message_t* msg, int* sync_ok)
{
    int herr = 0;
    float dmin = 0;
    if (p->ft4) {
        qs_ft4demod_t* d = p->demod;
        *sync_ok = qs_ft4demod_prepare(d, freq, start);
        if (!*sync_ok) return 0;
        if (qs_ft4demod_try(d, ITERATIONS, NULL, NULL, msg, NULL, NULL, NULL)) return QS_METHOD_LDPC;
        if (qs_ft4demod_retry(d, ITERATIONS, msg)) return QS_METHOD_RETRY;
        if (qs_ft4demod_try_osd(d, OSD_ORDER2, NULL, NULL, msg, &herr, &dmin)
            && herr <= OSD_MAX_HARD_ERRORS && herr + dmin < OSD_MAX_SUM) return QS_METHOD_OSD;
        if (qs_ft4demod_recover(d, msg)) return QS_METHOD_RECOVER;
        if (qs_ft4demod_try_coherent(d, ITERATIONS, 1, msg)) return QS_METHOD_COHERENT;
        return 0;
    }
    qs_ft8demod_t* d = p->demod;
    *sync_ok = qs_ft8demod_prepare(d, freq, start);
    if (*sync_ok) {
        if (qs_ft8demod_try(d, ITERATIONS, NULL, NULL, msg, NULL, NULL, NULL)) return QS_METHOD_LDPC;
        if (qs_ft8demod_retry(d, ITERATIONS, msg)) return QS_METHOD_RETRY;
        if (qs_ft8demod_try_osd(d, OSD_ORDER2, NULL, NULL, msg, &herr, &dmin)
            && herr <= OSD_MAX_HARD_ERRORS && herr + dmin < OSD_MAX_SUM) return QS_METHOD_OSD;
        if (qs_ft8demod_recover(d, msg)) return QS_METHOD_RECOVER;
    }
    // As in the engine, these retries resynchronize and also run after a failed check.
    if (qs_ft8demod_try_coherent(d, ITERATIONS, 1, msg)) return QS_METHOD_COHERENT;
    double midpoint = 0;
    if (qs_ft8demod_try_drift(d, ITERATIONS, msg, &midpoint)) return QS_METHOD_DRIFT;
    return 0;
}

int qs_probe(qs_prober_t* p, const char* text, float freq_hz, float radius_hz, qs_probe_t* out)
{
    if (!out) return 0;
    memset(out, 0, sizeof *out);
    if (!p || !text) return 0;
    ftx_message_t ref;
    ftx_message_init(&ref);
    // No hash table: probing must not add calls to the shared cache.
    if (ftx_message_encode(&ref, NULL, text) != FTX_MESSAGE_RC_OK) return 0;
    uint8_t tones[QS_FT4_TONES];
    if (p->ft4) ft4_encode(ref.payload, tones);
    else ft8_encode(ref.payload, tones);

    const int ft4 = p->ft4, ntone = ft4 ? 4 : 8;
    const double rate = ft4 ? 12000.0 / 18 : 200.0;
    // The waterfall's start range (decode.c): FT8 -10..20 symbols, FT4 -11..34 symbols.
    const double t_lo = ft4 ? -11 * 0.048 : -10 * 0.16, t_hi = ft4 ? 34 * 0.048 : 20 * 0.16;
    double f0 = freq_hz;
    int n = 0;
    const kiss_fft_cpx* band = ft4 ? qs_ft4demod_track(p->demod, &f0, &n) : qs_ft8demod_track(p->demod, &f0, &n);
    kiss_fft_cpx* base = malloc(sizeof *base * n);
    kiss_fft_cpx* shifted = malloc(sizeof *shifted * n);
    float* power = malloc(sizeof *power * (size_t)(n - SPS + 1) * ntone);
    if (!base || !shifted || !power) {
        free(base); free(shifted); free(power);
        return 0;
    }
    memcpy(base, band, sizeof *base * n);
    out->encoded = 1;

    const int lo = (int)floor(t_lo * rate), hi = (int)ceil(t_hi * rate);
    const int steps = (int)floor(radius_hz / STEP_HZ + 1e-6);
    float best = -1;
    double best_hz = freq_hz;
    int best_pos = 0;
    for (int k = -steps; k <= steps; ++k) {
        const double hz = freq_hz + k * STEP_HZ;
        rotate_band(base, shifted, n, hz - f0, rate);
        tone_powers(shifted, n, ntone, power);
        for (int pos = lo; pos <= hi; ++pos) {
            const float c = contrast(power, n, ntone, tones, ft4, pos, 0);
            if (c > best) { best = c; best_hz = hz; best_pos = pos; }
        }
    }
    rotate_band(base, shifted, n, best_hz - f0, rate);
    tone_powers(shifted, n, ntone, power);
    out->freq_hz = (float)best_hz;
    out->start_s = (float)(best_pos / rate);
    out->sync_contrast = contrast(power, n, ntone, tones, ft4, best_pos, 1);
    out->data_contrast = contrast(power, n, ntone, tones, ft4, best_pos, 2);
    free(base); free(shifted); free(power);

    ftx_message_t msg;
    memset(&msg, 0, sizeof msg);
    out->level = decode_ladder(p, best_hz, best_pos / rate, &msg, &out->sync_ok);
    out->same = out->level && same_payload(&msg, &ref);
    return 1;
}

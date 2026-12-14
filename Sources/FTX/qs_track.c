// Coherent FT8 and FT4 Deep retries on the residual after subtraction.
#include <math.h>
#include <ft8/constants.h>
#include <ft8/encode.h>
#include "qs_metrics.h"
#include "qs_osd.h"
#include "qs_port.h"
#include "qs_track.h"

enum { SPS = 32, OFFSETS = 9, BLOCK = 7 };
typedef kiss_fft_cpx z_t;
static qs_once_t once = QS_ONCE_INIT;
static z_t tone[8][SPS], rotation[2 * OFFSETS + 1][BLOCK];

static void init_tables(void)
{
    for (int t = 0; t < 8; ++t)
        for (int j = 0; j < SPS; ++j) {
            double a = -2 * M_PI * t * j / SPS;
            tone[t][j].r = (float)cos(a);
            tone[t][j].i = (float)sin(a);
        }
    for (int f = -OFFSETS; f <= OFFSETS; ++f)
        for (int j = 0; j < BLOCK; ++j) {
            double a = -2 * M_PI * f * j / 32;
            rotation[f + OFFSETS][j].r = (float)cos(a);
            rotation[f + OFFSETS][j].i = (float)sin(a);
        }
}

static inline float power(z_t a) { return a.r * a.r + a.i * a.i; }

static inline z_t product(z_t a, z_t b)
{
    z_t z = { a.r * b.r - a.i * b.i, a.r * b.i + a.i * b.r };
    return z;
}

static z_t correlate(const z_t* samples, int n, int at, int t)
{
    z_t z = { 0 };
    if (at < 0 || at + SPS > n) return z;
    for (int j = 0; j < SPS; ++j) {
        z_t v = product(samples[at + j], tone[t][j]);
        z.r += v.r;
        z.i += v.i;
    }
    return z;
}

static int data_symbol(int ft4, int k)
{
    return ft4 ? 5 + k + (k / 29) * 4 : 7 + k + (k / 29) * 7;
}

typedef struct { int first, len; } range_t;

// Fit a common frequency and time to short coherent groups of the known tones.
// The CRC, report and parity symbols never participate in synchronization.
static int align_track(const z_t* samples, int n, int ft4, const uint8_t* pilot, int lo, int* start, int* shift)
{
    range_t groups[10];
    int count = 0;
    for (int b = 0; b < (ft4 ? 4 : 3); ++b)
        groups[count++] = (range_t){ ft4 ? 1 + 33 * b : 36 * b, ft4 ? 4 : 7 };
    int hi = ft4 ? 29 : 19;
    int blocks = (hi - lo + BLOCK - 1) / BLOCK;
    for (int b = 0; b < blocks; ++b) {
        int k = lo + b * (hi - lo) / blocks;
        groups[count++] = (range_t){ data_symbol(ft4, k), lo + (b + 1) * (hi - lo) / blocks - k };
    }
    int center = *start;
    int radius = ft4 ? 28 : 14;
    float best = 0, mean = 0;
    for (int at = center - radius; at <= center + radius; ++at) {
        float scores[2 * OFFSETS + 1] = { 0 };
        for (int b = 0; b < count; ++b) {
            z_t z[BLOCK];
            int m = groups[b].len;
            for (int j = 0; j < m; ++j) {
                int i = groups[b].first + j;
                z[j] = correlate(samples, n, at + SPS * i, pilot[i]);
            }
            for (int f = 0; f <= 2 * OFFSETS; ++f) {
                z_t sum = { 0 };
                for (int j = 0; j < m; ++j) {
                    z_t v = product(z[j], rotation[f][j]);
                    sum.r += v.r;
                    sum.i += v.i;
                }
                scores[f] += power(sum) / m;
            }
        }
        for (int f = 0; f <= 2 * OFFSETS; ++f) {
            mean += scores[f];
            if (scores[f] > best) {
                best = scores[f];
                *start = at;
                *shift = f - OFFSETS;
            }
        }
    }
    // Reject a broad noise peak before computing the data spectra.
    return best * ((2 * radius + 1) * (2 * OFFSETS + 1)) > (ft4 ? 2.55f : 2.25f) * mean;
}

static void spectra(const z_t* samples, int n, int ft4, int start, int shift, z_t cs[FT4_NN][8])
{
    double a = -2 * M_PI * shift / (32 * SPS);
    z_t step = { (float)cos(a), (float)sin(a) }, p = { 1, 0 };
    for (int i = 0; i < (ft4 ? FT4_NN : FT8_NN); ++i) {
        z_t tmp[SPS];
        for (int j = 0; j < SPS; ++j) {
            int k = start + i * SPS + j;
            tmp[j] = k >= 0 && k < n ? product(samples[k], p) : (z_t){ 0 };
            p = product(p, step);
        }
        for (int t = 0; t < (ft4 ? 4 : 8); ++t) cs[i][t] = correlate(tmp, SPS, 0, t);
    }
}

// Energy in the re-encoded tones relative to all tones in the same symbols.
static float evidence(const z_t cs[FT4_NN][8], int ft4, const uint8_t* tones, int lo, int hi)
{
    float energy = 0, signal = 0;
    int nt = ft4 ? 4 : 8;
    for (int k = lo; k < hi; k += 6) {
        z_t sum = { 0 };
        int m = hi - k < 6 ? hi - k : 6;
        for (int j = 0; j < m; ++j) {
            int i = data_symbol(ft4, k + j);
            z_t z = cs[i][tones[i]];
            sum.r += z.r;
            sum.i += z.i;
            for (int t = 0; t < nt; ++t) energy += power(cs[i][t]);
        }
        signal += power(sum);
    }
    return energy > 0 ? nt * signal / energy : 0;
}

// Estimate the local phase from neighboring tones, using the known sync
// and calls where available. With radius zero use magnitudes alone.
// Each radius fits within the sync blocks on either side of each data run.
static void metrics(const z_t cs[FT4_NN][8], int ft4, const uint8_t* pilot, int first, int radius, float* llr)
{
    const int bits = ft4 ? 2 : 3, nt = 1 << bits;
    const uint8_t* gray = ft4 ? kFT4_Gray_map : kFT8_Gray_map;
    float scores[FT4_ND][8] = { 0 };
    int nd = ft4 ? FT4_ND : FT8_ND;
    if (!radius) {
        for (int k = 0; k < nd; ++k)
            for (int t = 0; t < nt; ++t)
                scores[k][t] = sqrtf(power(cs[data_symbol(ft4, k)][gray[t]]));
    } else {
        for (int phase = 0; phase < 16; ++phase) {
            // 16 directions from the 1/32-cycle offset table.
            z_t v = rotation[OFFSETS + phase - 8][2];
            float peak[FT4_NN], proj[FT4_NN][8];
            for (int i = 0; i < (ft4 ? FT4_NN : FT8_NN); ++i) {
                peak[i] = -1e30f;
                for (int t = 0; t < nt; ++t) {
                    proj[i][t] = cs[i][t].r * v.r + cs[i][t].i * v.i;
                    if (proj[i][t] > peak[i]) peak[i] = proj[i][t];
                }
                if ((ft4 ? (i > 0 && (i - 1) % 33 < 4) : i % 36 < 7)
                    || (i >= data_symbol(ft4, first) && i <= data_symbol(ft4, (ft4 ? 28 : 18))))
                    peak[i] = proj[i][pilot[i]];
            }
            for (int k = 0; k < nd; ++k) {
                int i = data_symbol(ft4, k);
                float neighbors = 0;
                for (int j = 1; j <= radius; ++j) neighbors += peak[i - j] + peak[i + j];
                for (int t = 0; t < nt; ++t)
                    scores[k][t] = fmaxf(scores[k][t], neighbors + proj[i][gray[t]]);
            }
        }
    }
    for (int k = 0; k < nd; ++k) qs_bit_metrics(scores[k], bits, llr + bits * k);
    float sum = 0;
    for (int i = 0; i < FTX_LDPC_N; ++i) sum += llr[i] * llr[i];
    if (sum > 0) {
        float scale = 2.83f * sqrtf(FTX_LDPC_N / sum);
        for (int i = 0; i < FTX_LDPC_N; ++i) llr[i] *= scale;
    }
}

// FT4 has short sync blocks. Align them jointly on a fine frequency grid
// and let each block have its own phase. No message bits enter this path.
int qs_ft4_sync_decode(const z_t* samples, int n, double* freq, double* start, ftx_message_t* msg,
                       int* synced)
{
    qs_once(&once, init_tables);
    const double baud = 1.0 / FT4_SYMBOL_PERIOD;
    int at = (int)lround(*start * baud * SPS), shift = 0;
    uint8_t pilot[FT4_NN] = { 0 };
    for (int b = 0; b < FT4_NUM_SYNC; ++b)
        for (int k = 0; k < FT4_LENGTH_SYNC; ++k)
            pilot[1 + FT4_SYNC_OFFSET * b + k] = kFT4_Costas_pattern[b][k];
    // Starting after all 29 call symbols leaves just the sync blocks.
    *synced = align_track(samples, n, 1, pilot, 29, &at, &shift);
    if (!*synced) return 0;
    z_t cs[FT4_NN][8];
    spectra(samples, n, 1, at, shift, cs);
    const int radii[3] = { 3, 0, 4 };
    for (int pass = 0; pass < 3; ++pass) {
        float llr[FTX_LDPC_N];
        metrics(cs, 1, pilot, 29, radii[pass], llr);
        if (!qs_osd_recover(llr, 1, msg)) continue;
        uint8_t tones[FT4_NN];
        ft4_encode(msg->payload, tones);
        if (evidence(cs, 1, tones, 0, FT4_ND) < 4.0f) continue;
        *freq += shift * baud / 32;
        *start = at / (baud * SPS);
        return 1;
    }
    return 0;
}

// For a directed exchange, try the shared high bits of standard FT8
// reports and acknowledgements (32401..32499). Leave the reply flag,
// low seven bits, CRC and parity entirely to the current signal.
static int try_report(float* llr, uint8_t* mask, ftx_message_t* msg)
{
    for (int i = 59; i < 67; ++i) {
        mask[i] = 1;
        llr[i] = (32401 >> (73 - i)) & 1 ? 25.0f : -25.0f;
    }
    int ok = qs_osd_track(llr, mask, 0, msg);
    for (int i = 59; i < 67; ++i) mask[i] = 0;
    if (!ok) return 0;
    int field = ((msg->payload[7] & 31) << 10) | (msg->payload[8] << 2) | (msg->payload[9] >> 6);
    return field >= 32401 && field <= 32499;
}

int qs_track_decode(const z_t* samples, int n, int ft4, const uint8_t* bits,
                    qs_track_hint_t hint, double* freq, double* start, ftx_message_t* msg)
{
    qs_once(&once, init_tables);
    double baud = 1.0 / (ft4 ? FT4_SYMBOL_PERIOD : FT8_SYMBOL_PERIOD);
    int at = (int)lround(*start * baud * SPS), shift = 0;
    uint8_t prefix[10] = { 0 }, pilot[FT4_NN];
    for (int i = 0; i < 58; ++i) if (bits[i]) prefix[i / 8] |= 0x80 >> (i % 8);
    if (ft4) ft4_encode(prefix, pilot); else ft8_encode(prefix, pilot);
    // Use only whole symbols contained within the assumed calls.
    int tx_only = hint == QS_TRACK_TX;
    int lo = tx_only ? (ft4 ? 15 : 10) : 0;
    if (!align_track(samples, n, ft4, pilot, lo, &at, &shift)) return 0;
    uint8_t mask[77];
    for (int i = 0; i < 77; ++i) mask[i] = (i >= (tx_only ? 29 : 0) && i < 58) || i >= 74;

    // On FT8 a one-bin frequency error can spoil coherence across a
    // window. Only try adjacent bins after a credible central peak.
    const int offsets[] = { 0, 1, -1 };
    const int radii[] = { 3, 0, ft4 ? 4 : 6, 1, 5 };
    for (int bin = 0; bin < (ft4 ? 1 : 3); ++bin) {
        int tuned = shift + offsets[bin];
        z_t cs[FT4_NN][8];
        spectra(samples, n, ft4, at, tuned, cs);
        float head = evidence(cs, ft4, pilot, lo, ft4 ? 29 : 19);
        if (head < (ft4 || bin ? 3.3f : 2.85f)) {
            if (!bin) return 0;
            continue;
        }
        int passes = ft4 ? 3 : (bin ? 2 : 5);
        for (int pass = 0; pass < passes; ++pass) {
            float llr[FTX_LDPC_N];
            metrics(cs, ft4, pilot, lo, radii[pass], llr);
            for (int i = 0; i < 77; ++i) if (mask[i]) {
                int x = ft4 ? (kFT4_XOR_sequence[i / 8] >> (7 - i % 8)) & 1 : 0;
                llr[i] = (bits[i] ^ x) ? 25.0f : -25.0f;
            }
            // Skip the assumed prefix, including the symbol straddling
            // its final bit. Check data energy separately from the calls.
            int first_free = ft4 ? 29 : 20;
            if (!qs_osd_track(llr, mask, ft4, msg)) {
                if (ft4 || hint != QS_TRACK_PAIR || !try_report(llr, mask, msg)) continue;
                first_free = 23;
            }
            uint8_t tones[FT4_NN];
            if (ft4) ft4_encode(msg->payload, tones); else ft8_encode(msg->payload, tones);
            float tail = evidence(cs, ft4, tones, first_free, ft4 ? FT4_ND : FT8_ND);
            if (tail < 3.5f || head + tail < 9.0f) continue;
            *freq += tuned * baud / 32;
            *start = at / (baud * SPS);
            return 1;
        }
    }
    return 0;
}

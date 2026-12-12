// Decodes WAV files (16-bit mono PCM, any rate: resampled to 12 kHz by simple linear
// interpolation) with the QSO Studio engine, and round-trips encode -> synth -> decode.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <time.h>
#include "qs_engine.h"

static float* load_wav(const char* path, int* n_out)
{
    FILE* f = fopen(path, "rb"); if (!f) return NULL;
    unsigned char h[44]; if (fread(h, 1, 44, f) != 44) { fclose(f); return NULL; }
    int rate = h[24] | h[25] << 8 | h[26] << 16 | h[27] << 24, ch = h[22], bits = h[34];
    fseek(f, 0, SEEK_END); long size = ftell(f) - 44; fseek(f, 44, SEEK_SET);
    int n = (int)(size / (bits / 8) / ch);
    short* raw = malloc(size); fread(raw, 1, size, f); fclose(f);
    // Widen before multiplying because Windows long is only 32 bits.
    int64_t resampled = (int64_t)n * 12000 / rate;
    int m = resampled < 15 * 12000 ? (int)resampled : 15 * 12000;
    float* out = calloc(15 * 12000, sizeof(float));
    for (int i = 0; i < m; ++i) {
        double x = (double)i * rate / 12000; int k = (int)x; double fr = x - k;
        float a = raw[k * ch] / 32768.0f, b = (k + 1 < n) ? raw[(k + 1) * ch] / 32768.0f : a;
        out[i] = a + (b - a) * fr;
    }
    free(raw); *n_out = m; return out;
}

int main(int argc, char** argv)
{
    qs_decoder_t* d = qs_decoder_new(QS_FT8, 100, 3100);
    // MYCALL / DXCALL turn on AP decoding, as the app does.
    if (getenv("MYCALL")) qs_set_ap(d, getenv("MYCALL"), getenv("DXCALL") ? getenv("DXCALL") : "", -1);
    qs_decode_t res[200];
    for (int a = 1; a < argc; ++a) {
        int n; float* s = load_wav(argv[a], &n); if (!s) { printf("can't read %s\n", argv[a]); continue; }
        int depth = getenv("DEPTH") ? atoi(getenv("DEPTH")) : 2;
        struct timespec t0, t1; clock_gettime(CLOCK_MONOTONIC, &t0);
        int k = qs_decode(d, s, n, depth, res, 200);
        clock_gettime(CLOCK_MONOTONIC, &t1);
        printf("== %s: %d decodes (%.0f ms)\n", argv[a], k, (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
        if (getenv("VERBOSE")) for (int i = 0; i < k; ++i) printf("%4d %5.1f %5.0f  %s%s\n", res[i].snr, res[i].dt, res[i].freq_hz, res[i].text, res[i].ap == 1 ? "  a1" : res[i].ap == 2 ? "  a2" : res[i].ap == 3 ? "  a3" : "");
        free(s);
    }
    // Round trip: synthesize two messages at known SNRs into noise, decode them back.
    const char* msgs[2] = { "CQ KD0TST DM79", "K1ABC KD0TST R-07" };
    float freqs[2] = { 1295, 2010 }, snrs[2] = { -10, -18 };
    float* mix = calloc(15 * 12000, sizeof(float)); srand(7);
    float sigma = 1.0f;
    for (int i = 0; i < 15 * 12000; ++i) { // gaussian noise, power sigma^2 over 6 kHz
        float u1 = (rand() + 1.0f) / (RAND_MAX + 2.0f), u2 = (rand() + 1.0f) / (RAND_MAX + 2.0f);
        mix[i] = sigma * sqrtf(-2 * logf(u1)) * cosf(2 * M_PI * u2);
    }
    for (int m = 0; m < 2; ++m) {
        uint8_t tones[QS_FT8_TONES]; char norm[QS_MAX_TEXT];
        int nt = qs_encode(QS_FT8, msgs[m], tones, norm);
        float* w = calloc(15 * 12000, sizeof(float));
        int nw = qs_synth(QS_FT8, tones, nt, freqs[m], 12000, w, 15 * 12000);
        // noise in 2500 Hz = sigma^2 * 2500/6000; sine power = A^2/2
        float A = sqrtf(2 * sigma * sigma * 2500.0f / 6000.0f * powf(10, snrs[m] / 10));
        for (int i = 0; i < nw && i + 6000 < 15 * 12000; ++i) mix[i + 6000] += A * w[i]; // starts 0.5 s in
        printf("encoded [%s] -> %d tones, normalized [%s], synth %d samples\n", msgs[m], nt, norm, nw);
        free(w);
    }
    int k = qs_decode(d, mix, 15 * 12000, 2, res, 200);
    for (int i = 0; i < k; ++i) printf("roundtrip: %4d dB (true %s) dt %5.2f  %5.0f Hz  %s\n", res[i].snr,
        strstr(res[i].text, "CQ") ? "-10" : "-18", res[i].dt, res[i].freq_hz, res[i].text);
    qs_decoder_free(d);
    return 0;
}

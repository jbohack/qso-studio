// AP decoding checks: false decodes on noise, and the sensitivity gained on weak signals.
//   ap_test noise N            N periods of pure noise with AP on: prints any decode (should be none)
//   ap_test sweep              decode rate vs SNR for a reply to us, AP off / AP my call / AP my+dx
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include "qs_engine.h"

static unsigned long long rng = 88172645463325252ULL;
static double urand(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return ((rng >> 11) + 0.5) / 9007199254740992.0; }
static double gauss(void) { return sqrt(-2 * log(urand())) * cos(2 * M_PI * urand()); }

enum { N = 15 * 12000 };

// Noise with unit variance in each sample; a signal at `snr` dB in 2500 Hz (WSJT-X convention).
static void make(float* x, const char* msg, double snr, float f0, int proto)
{
    for (int i = 0; i < N; ++i) x[i] = (float)gauss();
    if (!msg) return;
    uint8_t tones[QS_FT4_TONES]; char norm[QS_MAX_TEXT];
    int nt = qs_encode(proto, msg, tones, norm);
    static float sig[N];
    int ns = qs_synth(proto, tones, nt, f0, 12000, sig, N);
    // Noise power in 2500 Hz = 2500/6000 of the total (unit variance over 6 kHz); sine power = A^2/2.
    double a = sqrt(2 * pow(10, snr / 10) * 2500.0 / 6000.0);
    int start = (int)(0.5 * 12000);
    for (int i = 0; i < ns && start + i < N; ++i) x[start + i] += (float)(a * sig[i]);
}

int main(int argc, char** argv)
{
    int proto = getenv("FT4") ? QS_FT4 : QS_FT8;
    qs_decoder_t* d = qs_decoder_new(proto, 100, 3100);
    static float x[N];
    qs_decode_t res[200];
    if (argc > 4 && strcmp(argv[1], "wav") == 0) {           // wav DIR SNR COUNT: 16-bit files for jt9
        double snr = atof(argv[3]);
        for (int k = 0; k < atoi(argv[4]); ++k) {
            make(x, "KD0TST W1AW R-15", snr, 1200 + 13 * (k % 7), proto);
            char path[512]; snprintf(path, sizeof path, "%s/s%+03d_%02d.wav", argv[2], (int)snr, k);
            FILE* f = fopen(path, "wb");
            int bytes = N * 2; unsigned char h[44] = "RIFF....WAVEfmt ";
            h[4] = (bytes + 36) & 255; h[5] = (bytes + 36) >> 8 & 255; h[6] = (bytes + 36) >> 16 & 255; h[7] = 0;
            h[16] = 16; h[17] = h[18] = h[19] = 0; h[20] = 1; h[21] = 0; h[22] = 1; h[23] = 0;
            h[24] = 12000 & 255; h[25] = 12000 >> 8; h[26] = h[27] = 0;
            h[28] = 24000 & 255; h[29] = 24000 >> 8 & 255; h[30] = h[31] = 0; h[32] = 2; h[33] = 0; h[34] = 16; h[35] = 0;
            memcpy(h + 36, "data", 4); h[40] = bytes & 255; h[41] = bytes >> 8 & 255; h[42] = bytes >> 16 & 255; h[43] = 0;
            fwrite(h, 1, 44, f);
            for (int i = 0; i < N; ++i) { float v = x[i] * 800; short q = v > 32767 ? 32767 : v < -32768 ? -32768 : (short)v; fwrite(&q, 2, 1, f); }
            fclose(f);
        }
        return 0;
    }
    if (argc > 2 && strcmp(argv[1], "noise") == 0) {
        int n = atoi(argv[2]), total = 0;
        qs_set_ap(d, "KD0TST", "W1AW", -1);
        for (int k = 0; k < n; ++k) {
            make(x, NULL, 0, 0, proto);
            int m = qs_decode(d, x, N, 3, res, 200);
            for (int i = 0; i < m; ++i) { printf("FALSE: %s (ap %d)\n", res[i].text, res[i].ap); total++; }
        }
        printf("%d noise periods, %d false decodes\n", n, total);
        return 0;
    }
    const char* msg = "KD0TST W1AW R-15";
    int trials = argc > 2 ? atoi(argv[2]) : 40;
    printf(" SNR   plain  AP-my  AP-my+dx\n");
    for (int snr = -18; snr >= -28; snr -= 1) {
        int ok[3] = {0};
        for (int t = 0; t < trials; ++t) {
            make(x, msg, snr, 1200 + 13 * (t % 7), proto);
            for (int mode = 0; mode < 3; ++mode) {
                qs_set_ap(d, mode >= 1 ? "KD0TST" : "", mode == 2 ? "W1AW" : "", -1);
                if (mode == 0) qs_set_ap(d, "", "", -1);
                int m = qs_decode(d, x, N, 3, res, 200);
                for (int i = 0; i < m; ++i) if (strcmp(res[i].text, msg) == 0) { ok[mode]++; break; }
            }
        }
        printf("%4d   %3d%%   %3d%%   %3d%%\n", snr, 100 * ok[0] / trials, 100 * ok[1] / trials, 100 * ok[2] / trials);
    }
    return 0;
}

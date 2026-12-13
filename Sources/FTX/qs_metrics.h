#ifndef QS_METRICS_H
#define QS_METRICS_H

// Input: magnitudes indexed by the n-bit pattern. Compare even and odd
// maxima for the low bit, then discard it by collapsing each pair in place.
// The next bit needs only half as many comparisons. Output is MSB first.
static inline float qs_bit_metrics(float* s, int n, float* out)
{
    while (n > 0) {
        int count = 1 << --n;
        float zero = 0, one = 0;
        for (int i = 0; i < count; ++i) {
            float a = s[2 * i], b = s[2 * i + 1];
            if (a > zero) zero = a;
            if (b > one) one = b;
            s[i] = a > b ? a : b;
        }
        out[n] = one - zero;
    }
    return s[0];
}

#endif

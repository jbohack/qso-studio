#ifndef QS_METRICS_H
#define QS_METRICS_H

#include <math.h>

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

// Magnitude is monotone in power. Reduce the powers first, then round the
// square roots of the two maxima to float before subtracting. Return peak power.
static inline double qs_power_bit_metrics(double* power, int n, float* out)
{
    while (n > 0) {
        int count = 1 << --n;
        double zero = 0, one = 0;
        for (int i = 0; i < count; ++i) {
            const double a = power[2 * i], b = power[2 * i + 1];
            if (a > zero) zero = a;
            if (b > one) one = b;
            power[i] = a > b ? a : b;
        }
        out[n] = (float)sqrt(one) - (float)sqrt(zero);
    }
    return power[0];
}

#endif

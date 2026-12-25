// QSO Studio: the FFTs the decoder spends its time in, four lanes at a time.
//
// An n-point transform is split into four n/4-point transforms, whose outputs are bins 4m, 4m+1,
// 4m+2 and 4m+3. One lane computes each, so all four run in step without any shuffling between
// lanes until the results are stored. The n/4-point transform is a Stockham transform: radix 4,
// then 2, 3, 5 and any other prime factor (FT4's 4400 and 79200 points contain 11).
#include <math.h>
#include <stdlib.h>
#include <string.h>
#include "qs_port.h"
#include "qs_simd.h"
#include "qs_fft.h"

enum { MAX_STAGES = 24, MAX_RADIX = 64 };

typedef struct { qs_v4 r, i; } cv4;

struct qs_fft {
    int n, m;                     // points, and points per lane (n / 4)
    int stages, radix[MAX_STAGES];
    float sign;                   // -1 forward, +1 inverse
    float* split;                 // per input k: e^(sign 2 pi i k r / n) for lanes r = 0..3 (4 re, 4 im)
    float* twiddle;               // stage twiddles, in the order they're used (re, im)
    float* roots;                 // cos and sin of 2 pi j / p for the odd radices, MAX_RADIX pairs a stage
    float *a, *b;                 // scratch, 8 m floats each
    kiss_fft_cpx* real_twiddle;   // real transforms: e^(-pi i (k / n + 1/2)) for k = 1..n/2
    kiss_fft_cpx* spectrum;
};

static inline cv4 c_add(cv4 a, cv4 b) { cv4 o = { v4_add(a.r, b.r), v4_add(a.i, b.i) }; return o; }
static inline cv4 c_sub(cv4 a, cv4 b) { cv4 o = { v4_sub(a.r, b.r), v4_sub(a.i, b.i) }; return o; }
static inline cv4 c_mul(cv4 a, qs_v4 r, qs_v4 i)
{
    cv4 o = { v4_sub(v4_mul(a.r, r), v4_mul(a.i, i)), v4_add(v4_mul(a.r, i), v4_mul(a.i, r)) };
    return o;
}
/// a + i s b, with s the sign of the transform as a vector.
static inline cv4 c_addi(cv4 a, cv4 b, qs_v4 s)
{
    cv4 o = { v4_sub(a.r, v4_mul(s, b.i)), v4_add(a.i, v4_mul(s, b.r)) };
    return o;
}
/// a - i s b.
static inline cv4 c_subi(cv4 a, cv4 b, qs_v4 s)
{
    cv4 o = { v4_add(a.r, v4_mul(s, b.i)), v4_sub(a.i, v4_mul(s, b.r)) };
    return o;
}
static inline cv4 c_scale(cv4 a, qs_v4 k) { cv4 o = { v4_mul(a.r, k), v4_mul(a.i, k) }; return o; }
static inline cv4 c_load(const float* p) { cv4 o = { v4_load(p), v4_load(p + 4) }; return o; }
static inline void c_store(float* p, cv4 a) { v4_store(p, a.r); v4_store(p + 4, a.i); }

static inline void radix4(cv4* a, cv4* b, cv4* c, cv4* d, qs_v4 s)
{
    const cv4 p = c_add(*a, *c), q = c_sub(*a, *c), u = c_add(*b, *d), v = c_sub(*b, *d);
    *a = c_add(p, u);
    *b = c_addi(q, v, s);
    *c = c_sub(p, u);
    *d = c_subi(q, v, s);
}

/// An odd radix, pairing inputs t and p - t.
static inline void radix_odd(int p, const cv4* x, cv4* y, qs_v4 s, const float* roots)
{
    const int h = p / 2;
    cv4 sum[MAX_RADIX / 2], dif[MAX_RADIX / 2];
    y[0] = x[0];
    for (int t = 1; t <= h; ++t) {
        sum[t - 1] = c_add(x[t], x[p - t]);
        dif[t - 1] = c_sub(x[t], x[p - t]);
        y[0] = c_add(y[0], sum[t - 1]);
    }
    for (int k = 1; k <= h; ++k) {
        cv4 even = x[0], odd = { v4_set1(0), v4_set1(0) };
        for (int t = 1; t <= h; ++t) {
            const float* w = roots + 2 * (k * t % p);
            const qs_v4 c = v4_set1(w[0]), q = v4_set1(w[1]);
            even.r = v4_add(even.r, v4_mul(c, sum[t - 1].r));
            even.i = v4_add(even.i, v4_mul(c, sum[t - 1].i));
            odd.r = v4_add(odd.r, v4_mul(q, dif[t - 1].r));
            odd.i = v4_add(odd.i, v4_mul(q, dif[t - 1].i));
        }
        y[k] = c_addi(even, odd, s);
        y[p - k] = c_subi(even, odd, s);
    }
}

// One Stockham pass each: `m` groups of radix p at stride `step`, from x to y. Input t of a group
// is `in` floats after the last, output t is `out` floats after the last times its twiddle.
#define EACH_BUTTERFLY(p) \
    const size_t in = 8 * (size_t)step * m, out = 8 * (size_t)step; \
    for (int q = 0; q < m; ++q, w += 2 * ((p) - 1), y += out * ((p) - 1)) \
        for (int k = 0; k < step; ++k, x += 8, y += 8)
#define TWIDDLE(z, t) c_mul(z, v4_set1(w[2 * (t) - 2]), v4_set1(w[2 * (t) - 1]))

static void pass4(int m, int step, const float* x, float* y, const float* w, qs_v4 s)
{
    EACH_BUTTERFLY(4) {
        cv4 a = c_load(x), b = c_load(x + in), c = c_load(x + 2 * in), d = c_load(x + 3 * in);
        radix4(&a, &b, &c, &d, s);
        c_store(y, a);
        c_store(y + out, TWIDDLE(b, 1));
        c_store(y + 2 * out, TWIDDLE(c, 2));
        c_store(y + 3 * out, TWIDDLE(d, 3));
    }
}

static void pass2(int m, int step, const float* x, float* y, const float* w)
{
    EACH_BUTTERFLY(2) {
        const cv4 a = c_load(x), b = c_load(x + in);
        c_store(y, c_add(a, b));
        c_store(y + out, TWIDDLE(c_sub(a, b), 1));
    }
}

static void pass3(int m, int step, const float* x, float* y, const float* w, qs_v4 s)
{
    const qs_v4 half = v4_set1(-0.5f), sine = v4_mul(s, v4_set1(0.866025404f));
    EACH_BUTTERFLY(3) {
        const cv4 a = c_load(x), b = c_load(x + in), c = c_load(x + 2 * in);
        const cv4 sum = c_add(b, c), dif = c_sub(b, c), even = c_add(a, c_scale(sum, half));
        c_store(y, c_add(a, sum));
        c_store(y + out, TWIDDLE(c_addi(even, dif, sine), 1));
        c_store(y + 2 * out, TWIDDLE(c_subi(even, dif, sine), 2));
    }
}

static void pass5(int m, int step, const float* x, float* y, const float* w, qs_v4 s)
{
    const qs_v4 c1 = v4_set1(0.309016994f), c2 = v4_set1(-0.809016994f);
    const qs_v4 s1 = v4_set1(0.951056516f), s2 = v4_set1(0.587785252f);
    EACH_BUTTERFLY(5) {
        const cv4 a = c_load(x), b = c_load(x + in), c = c_load(x + 2 * in), d = c_load(x + 3 * in), e = c_load(x + 4 * in);
        const cv4 p = c_add(b, e), q = c_sub(b, e), u = c_add(c, d), v = c_sub(c, d);
        const cv4 r1 = c_add(a, c_add(c_scale(p, c1), c_scale(u, c2)));
        const cv4 r2 = c_add(a, c_add(c_scale(p, c2), c_scale(u, c1)));
        const cv4 i1 = c_add(c_scale(q, s1), c_scale(v, s2)), i2 = c_sub(c_scale(q, s2), c_scale(v, s1));
        c_store(y, c_add(a, c_add(p, u)));
        c_store(y + out, TWIDDLE(c_addi(r1, i1, s), 1));
        c_store(y + 2 * out, TWIDDLE(c_addi(r2, i2, s), 2));
        c_store(y + 3 * out, TWIDDLE(c_subi(r2, i2, s), 3));
        c_store(y + 4 * out, TWIDDLE(c_subi(r1, i1, s), 4));
    }
}

static inline void pass_odd(int p, int m, int step, const float* x, float* y, const float* w, qs_v4 s, const float* roots)
{
    EACH_BUTTERFLY(p) {
        cv4 a[MAX_RADIX], b[MAX_RADIX];
        for (int t = 0; t < p; ++t) a[t] = c_load(x + in * t);
        radix_odd(p, a, b, s, roots);
        c_store(y, b[0]);
        for (int t = 1; t < p; ++t) c_store(y + out * t, TWIDDLE(b[t], t));
    }
}

static float* transform(qs_fft_t* p)
{
    float *x = p->a, *y = p->b;
    const float* w = p->twiddle;
    const qs_v4 s = v4_set1(p->sign);
    int len = p->m, step = 1;
    for (int i = 0; i < p->stages; ++i) {
        const int r = p->radix[i], m = len / r;
        const float* roots = p->roots + 2 * MAX_RADIX * i;
        switch (r) {
        case 4: pass4(m, step, x, y, w, s); break;
        case 2: pass2(m, step, x, y, w); break;
        case 3: pass3(m, step, x, y, w, s); break;
        case 5: pass5(m, step, x, y, w, s); break;
        case 11: pass_odd(11, m, step, x, y, w, s, roots); break;   // a constant, so it unrolls
        default: pass_odd(r, m, step, x, y, w, s, roots); break;
        }
        w += 2 * (size_t)m * (r - 1);
        len = m;
        step *= r;
        float* t = x; x = y; y = t;
    }
    return x;
}

// A real transform uses even/odd float pairs. Keep the two input types distinct.
static inline cv4 load_input(const kiss_fft_cpx* in, const float* pairs, size_t k)
{
    cv4 x;
    if (in) v4_load_complex(in + k, &x.r, &x.i);
    else v4_load2(pairs + 2 * k, &x.r, &x.i);
    return x;
}

static void fft_pairs(qs_fft_t* p, const kiss_fft_cpx* in, const float* pairs, kiss_fft_cpx* out)
{
    const int m = p->m;
    const qs_v4 s = v4_set1(p->sign);
    // The first radix-4 step, four inputs k at a time. Turn the results so each lane holds one
    // of the four sub-transforms.
    int k = 0;
    for (; k + 4 <= m; k += 4) {
        cv4 a = load_input(in, pairs, k), b = load_input(in, pairs, k + m);
        cv4 c = load_input(in, pairs, k + 2 * m), d = load_input(in, pairs, k + 3 * m);
        radix4(&a, &b, &c, &d, s);
        v4_transpose(&a.r, &b.r, &c.r, &d.r);
        v4_transpose(&a.i, &b.i, &c.i, &d.i);
        const float* w = p->split + 8 * (size_t)k;
        float* y = p->a + 8 * (size_t)k;
        c_store(y, c_mul(a, v4_load(w), v4_load(w + 4)));
        c_store(y + 8, c_mul(b, v4_load(w + 8), v4_load(w + 12)));
        c_store(y + 16, c_mul(c, v4_load(w + 16), v4_load(w + 20)));
        c_store(y + 24, c_mul(d, v4_load(w + 24), v4_load(w + 28)));
    }
    for (; k < m; ++k) {
        cv4 q[4];
        for (int j = 0; j < 4; ++j) {
            const size_t idx = k + j * m;
            q[j].r = v4_set1(in ? in[idx].r : pairs[2 * idx]);
            q[j].i = v4_set1(in ? in[idx].i : pairs[2 * idx + 1]);
        }
        radix4(&q[0], &q[1], &q[2], &q[3], s);
        float lane[8], one[4];
        for (int j = 0; j < 4; ++j) {
            v4_store(one, q[j].r); lane[j] = one[0];
            v4_store(one, q[j].i); lane[4 + j] = one[0];
        }
        const float* w = p->split + 8 * (size_t)k;
        c_store(p->a + 8 * (size_t)k, c_mul(c_load(lane), v4_load(w), v4_load(w + 4)));
    }
    const float* y = transform(p);
    for (k = 0; k < m; ++k) v4_store_complex(out + 4 * (size_t)k, v4_load(y + 8 * (size_t)k), v4_load(y + 8 * (size_t)k + 4));
}

void qs_fft(qs_fft_t* p, const kiss_fft_cpx* in, kiss_fft_cpx* out)
{
    fft_pairs(p, in, NULL, out);
}

void qs_fft_free(qs_fft_t* p)
{
    if (!p) return;
    free(p->split); free(p->twiddle); free(p->roots); free(p->a); free(p->b);
    free(p->real_twiddle); free(p->spectrum);
    free(p);
}

qs_fft_t* qs_fft_new(int n, int inverse)
{
    if (n < 4 || n % 4) return NULL;
    qs_fft_t* p = calloc(1, sizeof *p);
    if (!p) return NULL;
    p->n = n;
    p->m = n / 4;
    p->sign = inverse ? 1.0f : -1.0f;
    size_t twiddles = 0;
    for (int len = p->m; len > 1;) {
        int r = 4;
        if (len % 4) for (r = 2; len % r; ++r) {}
        if (r > MAX_RADIX - 1 || p->stages == MAX_STAGES) { qs_fft_free(p); return NULL; }
        p->radix[p->stages++] = r;
        len /= r;
        twiddles += 2 * (size_t)len * (r - 1);
    }
    p->split = malloc(sizeof(float) * 8 * p->m);
    p->a = malloc(sizeof(float) * 8 * p->m);
    p->b = malloc(sizeof(float) * 8 * p->m);
    p->twiddle = malloc(sizeof(float) * (twiddles + 1));
    p->roots = calloc((size_t)p->stages + 1, sizeof(float) * 2 * MAX_RADIX);
    if (!p->split || !p->a || !p->b || !p->twiddle || !p->roots) { qs_fft_free(p); return NULL; }
    for (int k = 0; k < p->m; ++k)
        for (int r = 0; r < 4; ++r) {
            const double a = p->sign * 2 * M_PI * k * r / n;
            p->split[8 * k + r] = (float)cos(a);
            p->split[8 * k + 4 + r] = (float)sin(a);
        }
    float* w = p->twiddle;
    for (int i = 0, len = p->m; i < p->stages; ++i) {
        const int r = p->radix[i], m = len / r;
        for (int q = 0; q < m; ++q)
            for (int t = 1; t < r; ++t) {
                const double a = p->sign * 2 * M_PI * q * t / len;
                *w++ = (float)cos(a);
                *w++ = (float)sin(a);
            }
        for (int j = 0; j < r; ++j) {
            p->roots[2 * (MAX_RADIX * i + j)] = (float)cos(2 * M_PI * j / r);
            p->roots[2 * (MAX_RADIX * i + j) + 1] = (float)sin(2 * M_PI * j / r);
        }
        len = m;
    }
    return p;
}

qs_fft_t* qs_rfft_new(int n)
{
    qs_fft_t* p = n % 8 ? NULL : qs_fft_new(n / 2, 0);
    if (!p) return NULL;
    const int half = n / 2;
    p->real_twiddle = malloc(sizeof(kiss_fft_cpx) * (half / 2 + 1));
    p->spectrum = malloc(sizeof(kiss_fft_cpx) * half);
    if (!p->real_twiddle || !p->spectrum) { qs_fft_free(p); return NULL; }
    for (int k = 1; k <= half / 2; ++k) {
        const double a = -M_PI * ((double)k / half + 0.5);
        p->real_twiddle[k].r = (float)cos(a);
        p->real_twiddle[k].i = (float)sin(a);
    }
    return p;
}

void qs_rfft(qs_fft_t* p, const float* in, kiss_fft_cpx* out)
{
    // Even samples as the real part and odd samples as the imaginary part, then separate.
    const int half = p->n;
    const kiss_fft_cpx* z = p->spectrum;
    fft_pairs(p, NULL, in, p->spectrum);
    out[0].r = z[0].r + z[0].i;
    out[half].r = z[0].r - z[0].i;
    out[0].i = out[half].i = 0;
    for (int k = 1; k <= half / 2; ++k) {
        const kiss_fft_cpx a = z[k], b = { z[half - k].r, -z[half - k].i }, w = p->real_twiddle[k];
        const float er = a.r + b.r, ei = a.i + b.i, dr = a.r - b.r, di = a.i - b.i;
        const float tr = dr * w.r - di * w.i, ti = dr * w.i + di * w.r;
        out[k].r = 0.5f * (er + tr);
        out[k].i = 0.5f * (ei + ti);
        out[half - k].r = 0.5f * (er - tr);
        out[half - k].i = 0.5f * (ti - ei);
    }
}

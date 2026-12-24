// QSO Studio: four floats at a time, on the instructions every supported processor has (SSE2 on
// x86-64, NEON on 64-bit ARM), so no build flags or run-time checks are needed. Elsewhere the
// same operations run one lane at a time.
#ifndef QS_SIMD_H
#define QS_SIMD_H

#include <fft/kiss_fft.h>
#include <string.h>

#if defined(__SSE2__) || defined(_M_X64)
#include <emmintrin.h>
typedef __m128 qs_v4;
static inline qs_v4 v4_load(const float* p) { return _mm_loadu_ps(p); }
static inline void v4_store(float* p, qs_v4 a) { _mm_storeu_ps(p, a); }
static inline qs_v4 v4_set1(float x) { return _mm_set1_ps(x); }
static inline qs_v4 v4_add(qs_v4 a, qs_v4 b) { return _mm_add_ps(a, b); }
static inline qs_v4 v4_sub(qs_v4 a, qs_v4 b) { return _mm_sub_ps(a, b); }
static inline qs_v4 v4_mul(qs_v4 a, qs_v4 b) { return _mm_mul_ps(a, b); }
/// a / b to about 22 bits: an estimate and one Newton step, several times faster than a division.
static inline qs_v4 v4_ratio(qs_v4 a, qs_v4 b)
{
    const __m128 e = _mm_rcp_ps(b);
    return _mm_mul_ps(a, _mm_mul_ps(e, _mm_sub_ps(_mm_set1_ps(2.0f), _mm_mul_ps(b, e))));
}
/// Limits each lane to [-1, 1].
static inline qs_v4 v4_clamp1(qs_v4 a) { return _mm_max_ps(_mm_min_ps(a, _mm_set1_ps(1.0f)), _mm_set1_ps(-1.0f)); }
/// Bit i is set when lane i is above zero.
static inline int v4_positive(qs_v4 a) { return _mm_movemask_ps(_mm_cmpgt_ps(a, _mm_setzero_ps())); }
/// (r0 i0 r1 i1) (r2 i2 r3 i3) <-> (r0 r1 r2 r3) (i0 i1 i2 i3)
static inline void v4_load2(const float* p, qs_v4* r, qs_v4* i)
{
    const __m128 a = _mm_loadu_ps(p), b = _mm_loadu_ps(p + 4);
    *r = _mm_shuffle_ps(a, b, _MM_SHUFFLE(2, 0, 2, 0));
    *i = _mm_shuffle_ps(a, b, _MM_SHUFFLE(3, 1, 3, 1));
}
static inline void v4_store2(float* p, qs_v4 r, qs_v4 i)
{
    _mm_storeu_ps(p, _mm_unpacklo_ps(r, i));
    _mm_storeu_ps(p + 4, _mm_unpackhi_ps(r, i));
}
static inline void v4_transpose(qs_v4* a, qs_v4* b, qs_v4* c, qs_v4* d) { _MM_TRANSPOSE4_PS(*a, *b, *c, *d); }

#elif defined(__aarch64__) || defined(_M_ARM64)
#include <arm_neon.h>
typedef float32x4_t qs_v4;
static inline qs_v4 v4_load(const float* p) { return vld1q_f32(p); }
static inline void v4_store(float* p, qs_v4 a) { vst1q_f32(p, a); }
static inline qs_v4 v4_set1(float x) { return vdupq_n_f32(x); }
static inline qs_v4 v4_add(qs_v4 a, qs_v4 b) { return vaddq_f32(a, b); }
static inline qs_v4 v4_sub(qs_v4 a, qs_v4 b) { return vsubq_f32(a, b); }
static inline qs_v4 v4_mul(qs_v4 a, qs_v4 b) { return vmulq_f32(a, b); }
static inline qs_v4 v4_ratio(qs_v4 a, qs_v4 b)
{
    // NEON's estimate has 8 bits, so it takes two steps.
    float32x4_t e = vrecpeq_f32(b);
    e = vmulq_f32(e, vrecpsq_f32(b, e));
    return vmulq_f32(a, vmulq_f32(e, vrecpsq_f32(b, e)));
}
static inline qs_v4 v4_clamp1(qs_v4 a) { return vmaxq_f32(vminq_f32(a, vdupq_n_f32(1.0f)), vdupq_n_f32(-1.0f)); }
static inline int v4_positive(qs_v4 a)
{
    static const uint32_t bit[4] = { 1, 2, 4, 8 };
    return (int)vaddvq_u32(vandq_u32(vcgtq_f32(a, vdupq_n_f32(0)), vld1q_u32(bit)));
}
static inline void v4_load2(const float* p, qs_v4* r, qs_v4* i)
{
    const float32x4x2_t v = vld2q_f32(p);
    *r = v.val[0]; *i = v.val[1];
}
static inline void v4_store2(float* p, qs_v4 r, qs_v4 i)
{
    float32x4x2_t v;
    v.val[0] = r; v.val[1] = i;
    vst2q_f32(p, v);
}
static inline void v4_transpose(qs_v4* a, qs_v4* b, qs_v4* c, qs_v4* d)
{
    const float32x4x2_t p = vtrnq_f32(*a, *b), q = vtrnq_f32(*c, *d);
    *a = vcombine_f32(vget_low_f32(p.val[0]), vget_low_f32(q.val[0]));
    *b = vcombine_f32(vget_low_f32(p.val[1]), vget_low_f32(q.val[1]));
    *c = vcombine_f32(vget_high_f32(p.val[0]), vget_high_f32(q.val[0]));
    *d = vcombine_f32(vget_high_f32(p.val[1]), vget_high_f32(q.val[1]));
}

#else
typedef struct { float v[4]; } qs_v4;
#define QS_V4_EACH(expr) qs_v4 o; for (int k = 0; k < 4; ++k) o.v[k] = (expr); return o
static inline qs_v4 v4_load(const float* p) { QS_V4_EACH(p[k]); }
static inline void v4_store(float* p, qs_v4 a) { for (int k = 0; k < 4; ++k) p[k] = a.v[k]; }
static inline qs_v4 v4_set1(float x) { QS_V4_EACH(x); }
static inline qs_v4 v4_add(qs_v4 a, qs_v4 b) { QS_V4_EACH(a.v[k] + b.v[k]); }
static inline qs_v4 v4_sub(qs_v4 a, qs_v4 b) { QS_V4_EACH(a.v[k] - b.v[k]); }
static inline qs_v4 v4_mul(qs_v4 a, qs_v4 b) { QS_V4_EACH(a.v[k] * b.v[k]); }
static inline qs_v4 v4_ratio(qs_v4 a, qs_v4 b) { QS_V4_EACH(a.v[k] / b.v[k]); }
static inline qs_v4 v4_clamp1(qs_v4 a) { QS_V4_EACH(a.v[k] > 1.0f ? 1.0f : a.v[k] < -1.0f ? -1.0f : a.v[k]); }
static inline int v4_positive(qs_v4 a)
{
    int bits = 0;
    for (int k = 0; k < 4; ++k) bits |= (a.v[k] > 0) << k;
    return bits;
}
static inline void v4_load2(const float* p, qs_v4* r, qs_v4* i)
{
    for (int k = 0; k < 4; ++k) { r->v[k] = p[2 * k]; i->v[k] = p[2 * k + 1]; }
}
static inline void v4_store2(float* p, qs_v4 r, qs_v4 i)
{
    for (int k = 0; k < 4; ++k) { p[2 * k] = r.v[k]; p[2 * k + 1] = i.v[k]; }
}
static inline void v4_transpose(qs_v4* a, qs_v4* b, qs_v4* c, qs_v4* d)
{
    const qs_v4 in[4] = { *a, *b, *c, *d };
    for (int k = 0; k < 4; ++k) { a->v[k] = in[k].v[0]; b->v[k] = in[k].v[1]; c->v[k] = in[k].v[2]; d->v[k] = in[k].v[3]; }
}
#endif

static inline float v4_sum(qs_v4 a)
{
    float x[4];
    v4_store(x, a);
    return (x[0] + x[1]) + (x[2] + x[3]);
}

// Keep pointer arithmetic within the actual array type. The real member of a
// complex sample isn't the start of a float array spanning its neighbors.
typedef char qs_packed_complex[sizeof(kiss_fft_cpx) == 2 * sizeof(float) ? 1 : -1];
static inline void v4_load_complex(const kiss_fft_cpx* p, qs_v4* r, qs_v4* i)
{
    float pairs[8];
    memcpy(pairs, p, sizeof pairs);
    v4_load2(pairs, r, i);
}
static inline void v4_store_complex(kiss_fft_cpx* p, qs_v4 r, qs_v4 i)
{
    float pairs[8];
    v4_store2(pairs, r, i);
    memcpy(p, pairs, sizeof pairs);
}

/// One symbol of 32 interleaved complex samples times the conjugate of a reference (32 real
/// parts, then 32 imaginary parts), summed.
static inline void qs_correlate32(const kiss_fft_cpx* x, const float* ref, float* re, float* im)
{
    qs_v4 zr = v4_set1(0), zi = v4_set1(0);
    for (int j = 0; j < 32; j += 4) {
        qs_v4 r, i;
        v4_load_complex(x + j, &r, &i);
        const qs_v4 c = v4_load(ref + j), s = v4_load(ref + 32 + j);
        zr = v4_add(zr, v4_add(v4_mul(r, c), v4_mul(i, s)));
        zi = v4_add(zi, v4_sub(v4_mul(i, c), v4_mul(r, s)));
    }
    *re = v4_sum(zr);
    *im = v4_sum(zi);
}

#endif // QS_SIMD_H

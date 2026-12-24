//! The engine's vectorized kernels against the plain C ones they stand in for.

use qso_ftx::{FtxEncoder, FtxMode};
use std::ffi::{c_int, c_void};

const N: usize = 174;
type Accept = extern "C" fn(*mut c_void, c_int, *const u8) -> c_int;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Cpx {
    r: f32,
    i: f32,
}

// Compiled into qso_ftx (Sources/FTX): qs_fft.h, fft/kiss_fft.h, fft/kiss_fftr.h and ft8/ldpc.h.
extern "C" {
    fn qs_fft_new(n: c_int, inverse: c_int) -> *mut c_void;
    fn qs_rfft_new(n: c_int) -> *mut c_void;
    fn qs_fft_free(plan: *mut c_void);
    fn qs_fft(plan: *mut c_void, x: *const Cpx, out: *mut Cpx);
    fn qs_rfft(plan: *mut c_void, x: *const f32, out: *mut Cpx);
    fn kiss_fft_alloc(n: c_int, inverse: c_int, mem: *mut c_void, len: *mut usize) -> *mut c_void;
    fn kiss_fft(plan: *mut c_void, x: *const Cpx, out: *mut Cpx);
    fn kiss_fftr_alloc(n: c_int, inverse: c_int, mem: *mut c_void, len: *mut usize) -> *mut c_void;
    fn kiss_fftr(plan: *mut c_void, x: *const f32, out: *mut Cpx);
    fn bp_decode(codeword: *mut f32, max_iters: c_int, plain: *mut u8, ok: *mut c_int);
    fn bp_decode_batch(codewords: *const *const f32, count: c_int, max_iters: c_int, accept: Accept, context: *mut c_void) -> c_int;
}

struct Rng(u64);
impl Rng {
    fn gauss(&mut self) -> f32 {
        let mut uniform = || {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
        };
        let (a, b) = (uniform(), uniform());
        ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32
    }
}

fn assert_close(got: &[Cpx], want: &[Cpx], what: &str) {
    let power = |x: &[Cpx]| x.iter().map(|c| f64::from(c.r).powi(2) + f64::from(c.i).powi(2)).sum::<f64>();
    let error: Vec<_> = got.iter().zip(want).map(|(a, b)| Cpx { r: a.r - b.r, i: a.i - b.i }).collect();
    let relative = (power(&error) / power(want)).sqrt();
    assert!(relative < 2e-6, "{what}: {relative:e}");
}

// Ask Kiss FFT for the required bytes and lend it pointer-aligned storage for
// the plan. Both reference implementations support this two-call interface.
type KissAlloc = unsafe extern "C" fn(c_int, c_int, *mut c_void, *mut usize) -> *mut c_void;

fn kiss_plan(alloc: KissAlloc, n: usize, inverse: c_int) -> Vec<usize> {
    let n = c_int::try_from(n).unwrap();
    let mut bytes = 0;
    // SAFETY: a null buffer with a length pointer only queries the plan size.
    unsafe { alloc(n, inverse, std::ptr::null_mut(), &mut bytes) };
    assert!(bytes > 0);
    let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
    let ptr = storage.as_mut_ptr().cast();
    // SAFETY: the allocation covers the requested bytes and is aligned for the
    // scalar C plan's pointers, ints and floats. The backing buffer never moves.
    assert_eq!(unsafe { alloc(n, inverse, ptr, &mut bytes) }, ptr);
    storage
}

#[test]
fn ffts_match_kiss_fft() {
    let mut rng = Rng(3);
    // Every radix the decoder uses, alone and mixed, then its own sizes.
    for n in [4, 8, 12, 20, 28, 44, 60, 72, 144, 1152, 3200, 4400] {
        let x: Vec<_> = (0..n).map(|_| Cpx { r: rng.gauss(), i: rng.gauss() }).collect();
        for inverse in [0, 1] {
            let (mut got, mut want) = (x.clone(), vec![Cpx::default(); n]);
            let mut kiss = kiss_plan(kiss_fft_alloc, n, inverse);
            // SAFETY: both plans are for n points, as long as the buffers. qs_fft works in place.
            unsafe {
                let plan = qs_fft_new(n as c_int, inverse);
                assert!(!plan.is_null());
                qs_fft(plan, got.as_ptr(), got.as_mut_ptr());
                kiss_fft(kiss.as_mut_ptr().cast(), x.as_ptr(), want.as_mut_ptr());
                qs_fft_free(plan);
            }
            assert_close(&got, &want, &format!("{n} points, inverse {inverse}"));
        }
    }
    for n in [8, 24, 288, 576, 1152, 1920, 3840, 39_600, 79_200, 192_000] {
        let x: Vec<f32> = (0..n).map(|_| rng.gauss()).collect();
        let (mut got, mut want) = (vec![Cpx::default(); n / 2 + 1], vec![Cpx::default(); n / 2 + 1]);
        let mut kiss = kiss_plan(kiss_fftr_alloc, n, 0);
        // SAFETY: n real points in, n / 2 + 1 bins out for both.
        unsafe {
            let plan = qs_rfft_new(n as c_int);
            assert!(!plan.is_null());
            qs_rfft(plan, x.as_ptr(), got.as_mut_ptr());
            kiss_fftr(kiss.as_mut_ptr().cast(), x.as_ptr(), want.as_mut_ptr());
            qs_fft_free(plan);
        }
        assert_close(&got, &want, &format!("{n} real points"));
    }
}

/// A real message's 174 bits, from its FT8 tones without the three sync blocks.
fn codeword() -> Vec<bool> {
    const GRAY: [u8; 8] = [0, 1, 3, 2, 5, 6, 4, 7]; // the tone for each three bits
    let (tones, _) = FtxEncoder::tones("CQ KD0TST DM79", FtxMode::Ft8).unwrap();
    let data = [&tones[7..36], &tones[43..72]].concat();
    data.iter().flat_map(|tone| {
        let bits = GRAY.iter().position(|g| g == tone).unwrap();
        [bits & 4 != 0, bits & 2 != 0, bits & 1 != 0]
    }).collect()
}

/// The lanes offered, and which offer to take.
struct Offers {
    seen: Vec<(usize, [u8; N])>,
    take: usize,
}

extern "C" fn offer(context: *mut c_void, lane: c_int, plain: *const u8) -> c_int {
    // SAFETY: `context` is the Offers of the running call, and `plain` has N bits.
    let (offers, plain) = unsafe { (&mut *context.cast::<Offers>(), std::slice::from_raw_parts(plain, N)) };
    offers.seen.push((lane as usize, plain.try_into().unwrap()));
    c_int::from(offers.seen.len() == offers.take)
}

#[test]
fn batched_ldpc_matches_one_codeword_at_a_time() {
    let mut rng = Rng(5);
    let sent = codeword();
    let (mut solved, mut failed) = (0, 0);
    for round in 0..400 {
        let count = 1 + round % 4;
        // From easy to hopeless.
        let words: Vec<Vec<f32>> = (0..count)
            .map(|k| {
                let level = 0.6 + 0.25 * ((round + k) % 4) as f32;
                sent.iter().map(|&one| 2.0 * (rng.gauss() + if one { level } else { -level })).collect()
            })
            .collect();
        let alone: Vec<_> = words
            .iter()
            .enumerate()
            .filter_map(|(k, w)| {
                let (mut w, mut plain, mut errors) = (w.clone(), [0u8; N], 0);
                // SAFETY: N likelihoods in, N bits out.
                unsafe { bp_decode(w.as_mut_ptr(), 40, plain.as_mut_ptr(), &mut errors) };
                (errors == 0).then_some((k, plain))
            })
            .collect();
        solved += alone.len();
        failed += count - alone.len();
        let pointers: Vec<_> = words.iter().map(|w| w.as_ptr()).collect();
        for take in 0..=alone.len() {
            let mut offers = Offers { seen: Vec::new(), take };
            // SAFETY: `count` pointers to N likelihoods each. `offers` outlives the call.
            let lane = unsafe {
                bp_decode_batch(pointers.as_ptr(), count as c_int, 40, offer, std::ptr::from_mut(&mut offers).cast())
            };
            // Offered in order until one is taken, or all of them.
            let expected = if take == 0 { &alone[..] } else { &alone[..take] };
            assert_eq!(offers.seen, expected, "round {round}, taking {take}");
            assert_eq!(lane, if take == 0 { -1 } else { alone[take - 1].0 as c_int });
        }
    }
    assert!(solved > 100 && failed > 100, "{solved} solved, {failed} failed");
}

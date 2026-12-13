// Portability for QSO Studio's engine: the same C builds with clang on macOS,
// gcc on Linux, and gcc (MinGW) or MSVC on Windows. On macOS everything here is what the engine
// used before (pthreads, sysctl, Grand Central Dispatch).
#ifndef QS_PORT_H
#define QS_PORT_H

#include <math.h>
#include <stddef.h>
#include <stdint.h>

#ifndef M_PI // MSVC's math.h has it only with _USE_MATH_DEFINES
#define M_PI 3.14159265358979323846
#endif

// Thread-local storage.
#if defined(_MSC_VER)
#define QS_TLS __declspec(thread)
#else
#define QS_TLS __thread
#endif

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#if defined(_MSC_VER)
#include <intrin.h>
#endif
#else
#include <pthread.h>
#if defined(__APPLE__)
#include <dispatch/dispatch.h>
#include <sys/sysctl.h>
#else
#include <unistd.h>
#endif
#endif

/// Index of the lowest set bit of x (x != 0).
static inline int qs_ctz64(uint64_t x)
{
#if defined(_MSC_VER)
    unsigned long i;
    if (_BitScanForward(&i, (unsigned long)(x & 0xFFFFFFFFu))) return (int)i;
    _BitScanForward(&i, (unsigned long)(x >> 32));
    return (int)i + 32;
#else
    return __builtin_ctzll(x);
#endif
}

// A statically initialized mutex.
#if defined(_WIN32)
typedef SRWLOCK qs_mutex_t;
#define QS_MUTEX_INIT SRWLOCK_INIT
static inline void qs_mutex_lock(qs_mutex_t* m) { AcquireSRWLockExclusive(m); }
static inline void qs_mutex_unlock(qs_mutex_t* m) { ReleaseSRWLockExclusive(m); }
#else
typedef pthread_mutex_t qs_mutex_t;
#define QS_MUTEX_INIT PTHREAD_MUTEX_INITIALIZER
static inline void qs_mutex_lock(qs_mutex_t* m) { pthread_mutex_lock(m); }
static inline void qs_mutex_unlock(qs_mutex_t* m) { pthread_mutex_unlock(m); }
#endif

// Run-once initialization.
#if defined(_WIN32)
typedef INIT_ONCE qs_once_t;
#define QS_ONCE_INIT INIT_ONCE_STATIC_INIT
typedef struct { void (*fn)(void); } qs_once_fn_t;
static inline BOOL CALLBACK qs_once_cb(PINIT_ONCE once, PVOID param, PVOID* ctx)
{
    (void)once; (void)ctx;
    ((const qs_once_fn_t*)param)->fn();
    return TRUE;
}
static inline void qs_once(qs_once_t* o, void (*fn)(void))
{
    qs_once_fn_t f = { fn };
    InitOnceExecuteOnce(o, qs_once_cb, &f, NULL);
}
#else
typedef pthread_once_t qs_once_t;
#define QS_ONCE_INIT PTHREAD_ONCE_INIT
static inline void qs_once(qs_once_t* o, void (*fn)(void)) { pthread_once(o, fn); }
#endif

/// CPU cores to decode on: on Apple silicon the performance cores (physical); elsewhere the
/// logical processors the OS reports.
static inline int qs_cpu_count(void)
{
    int ncpu = 4;
#if defined(__APPLE__)
    size_t len = sizeof ncpu;
    if (sysctlbyname("hw.perflevel0.physicalcpu", &ncpu, &len, NULL, 0) != 0) sysctlbyname("hw.physicalcpu", &ncpu, &len, NULL, 0);
#elif defined(_WIN32)
    SYSTEM_INFO si;
    GetSystemInfo(&si);
    if (si.dwNumberOfProcessors > 0) ncpu = (int)si.dwNumberOfProcessors;
#else
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    if (n > 0) ncpu = (int)n;
#endif
    return ncpu;
}

/// Calls work(ctx, i) for i in [0, n), in parallel, and returns once all are done.
typedef void (*qs_apply_fn)(void* ctx, size_t i);
#if defined(__APPLE__)
static inline void qs_parallel_apply(size_t n, void* ctx, qs_apply_fn work)
{
    dispatch_apply_f(n, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ctx, work);
}
#elif defined(_WIN32)
typedef struct { void* ctx; qs_apply_fn work; volatile LONG next; } qs_pool_job_t;
static inline void CALLBACK qs_pool_worker(PTP_CALLBACK_INSTANCE instance, void* p, PTP_WORK item)
{
    (void)instance; (void)item;
    qs_pool_job_t* job = (qs_pool_job_t*)p;
    job->work(job->ctx, (size_t)InterlockedIncrement(&job->next));
}
static inline void qs_parallel_apply(size_t n, void* ctx, qs_apply_fn work)
{
    // Reuse Windows pool threads across the multiple passes of each slot.
    // A worker index owns its demodulator scratch until all callbacks finish.
    qs_pool_job_t job = { ctx, work, 0 };
    PTP_WORK item = n > 1 ? CreateThreadpoolWork(qs_pool_worker, &job, NULL) : NULL;
    if (!item) {
        for (size_t i = 0; i < n; ++i) work(ctx, i);
        return;
    }
    for (size_t i = 1; i < n; ++i) SubmitThreadpoolWork(item);
    work(ctx, 0);
    WaitForThreadpoolWorkCallbacks(item, FALSE);
    CloseThreadpoolWork(item);
}
#else
typedef struct { void* ctx; qs_apply_fn work; size_t i; } qs_apply_job_t;
static inline void* qs_apply_thread(void* p)
{
    qs_apply_job_t* j = (qs_apply_job_t*)p;
    j->work(j->ctx, j->i);
    return NULL;
}
enum { QS_MAX_APPLY = 64 };
static inline void qs_parallel_apply(size_t n, void* ctx, qs_apply_fn work)
{
    // Index 0 runs on the calling thread; a thread that can't be started runs its index here too.
    qs_apply_job_t jobs[QS_MAX_APPLY];
    pthread_t th[QS_MAX_APPLY];
    int started[QS_MAX_APPLY];
    size_t nt = n < QS_MAX_APPLY ? n : QS_MAX_APPLY;
    for (size_t i = 1; i < nt; ++i) {
        jobs[i].ctx = ctx; jobs[i].work = work; jobs[i].i = i;
        started[i] = pthread_create(&th[i], NULL, qs_apply_thread, &jobs[i]) == 0;
        if (!started[i]) work(ctx, i);
    }
    if (n > 0) work(ctx, 0);
    for (size_t i = nt; i < n; ++i) work(ctx, i);
    for (size_t i = 1; i < nt; ++i) {
        if (!started[i]) continue;
        pthread_join(th[i], NULL);
    }
}
#endif

#endif // QS_PORT_H

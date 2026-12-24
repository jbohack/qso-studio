// QSO Studio: a small pool of POSIX threads for the decoder's parallel passes. A decode makes
// about a dozen passes; starting and joining up to 15 threads for each one wasted time on Linux.
// The threads are started on first use, sleep between passes, and last as long as the process.
#ifndef QS_POOL_H
#define QS_POOL_H

#include <pthread.h>
#include <stddef.h>

typedef struct qs_pool_job {
    void* ctx;
    void (*work)(void* ctx, size_t i);
    size_t n, next, running;      // indices in all, handed out, and still at work
    struct qs_pool_job* link;
} qs_pool_job_t;

enum { QS_POOL_MAX = 63 };
static struct {
    pthread_mutex_t lock;
    pthread_cond_t wake, finished;
    qs_pool_job_t* jobs;          // those with indices left to hand out
    size_t threads;
} qs_pool = { PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, PTHREAD_COND_INITIALIZER, NULL, 0 };

/// Takes and runs one index of `job`, which has some left. Called and returns with the lock held.
static inline void qs_pool_step(qs_pool_job_t* job)
{
    const size_t i = job->next++;
    if (job->next == job->n) {
        qs_pool_job_t** p = &qs_pool.jobs;
        while (*p != job) p = &(*p)->link;
        *p = job->link;
    }
    ++job->running;
    pthread_mutex_unlock(&qs_pool.lock);
    job->work(job->ctx, i);
    pthread_mutex_lock(&qs_pool.lock);
    // The job is on its caller's stack: don't touch it after the last index is reported.
    if (--job->running == 0 && job->next == job->n) pthread_cond_broadcast(&qs_pool.finished);
}

static inline void* qs_pool_thread(void* unused)
{
    (void)unused;
    pthread_mutex_lock(&qs_pool.lock);
    for (;;) {
        if (qs_pool.jobs) qs_pool_step(qs_pool.jobs);
        else pthread_cond_wait(&qs_pool.wake, &qs_pool.lock);
    }
    return NULL;
}

/// The caller works too, so this finishes even if no thread can be started or all are busy.
static inline void qs_pool_apply(size_t n, void* ctx, void (*work)(void* ctx, size_t i))
{
    if (n == 0) return;
    if (n == 1) { work(ctx, 0); return; }
    qs_pool_job_t job = { ctx, work, n, 0, 0, NULL };
    pthread_mutex_lock(&qs_pool.lock);
    while (qs_pool.threads < n - 1 && qs_pool.threads < QS_POOL_MAX) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, qs_pool_thread, NULL) != 0) break;
        pthread_detach(thread);
        ++qs_pool.threads;
    }
    job.link = qs_pool.jobs;
    qs_pool.jobs = &job;
    pthread_cond_broadcast(&qs_pool.wake);
    while (job.next < job.n) qs_pool_step(&job);
    while (job.running) pthread_cond_wait(&qs_pool.finished, &qs_pool.lock);
    pthread_mutex_unlock(&qs_pool.lock);
}

#endif // QS_POOL_H

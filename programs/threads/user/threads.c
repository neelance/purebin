// threads: pthreads on purebin. Checks that each thread's FP/SIMD registers
// and thread pointer (TLS) survive switches between threads, and exercises
// pthread_create/join, a mutex, a condition variable and nanosleep.
#include <pthread.h>
#include <stdio.h>
#include <time.h>

#define THREADS 4
#define ROUNDS 200

static __thread unsigned long tls_tag;
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static int counter, ready, go;
static int fp_bad[THREADS], tls_bad[THREADS];

// Puts `tag` into v0, v16 and v31 (both halves) and FPCR's rounding mode,
// yields with a raw syscall (another thread runs and does the same with its
// own tag), and returns 1 if all of it is still there.
static int fp_survives_yield(unsigned long tag, unsigned long rmode) {
    unsigned long lo0, lo16, lo31, hi31, fpcr;
    __asm__ volatile(
        "mrs x9, fpcr\n"
        "bic x9, x9, #(3 << 22)\n"
        "orr x9, x9, %[rm]\n"
        "msr fpcr, x9\n"
        "dup v0.2d, %[t]\n"
        "dup v16.2d, %[t]\n"
        "dup v31.2d, %[t]\n"
        "mov x8, #124\n"  // sched_yield
        "svc #0\n"
        "fmov %[lo0], d0\n"
        "fmov %[lo16], d16\n"
        "fmov %[lo31], d31\n"
        "mov %[hi31], v31.d[1]\n"
        "mrs %[fpcr], fpcr\n"
        : [lo0] "=&r"(lo0), [lo16] "=&r"(lo16), [lo31] "=&r"(lo31), [hi31] "=&r"(hi31), [fpcr] "=&r"(fpcr)
        : [t] "r"(tag), [rm] "r"(rmode << 22)
        : "x0", "x8", "x9", "v0", "v16", "v31", "memory");
    return lo0 == tag && lo16 == tag && lo31 == tag && hi31 == tag && ((fpcr >> 22) & 3) == rmode;
}

static void *worker(void *arg) {
    int id = (int)(long)arg;
    tls_tag = 0x1000 + id;

    pthread_mutex_lock(&mu);
    ready++;
    pthread_cond_broadcast(&cv);
    while (!go) pthread_cond_wait(&cv, &mu);
    pthread_mutex_unlock(&mu);

    for (int i = 0; i < ROUNDS; i++) {
        if (!fp_survives_yield(0x0123456789abcdefUL * (id + 1) + i, id & 3)) fp_bad[id]++;
        if (tls_tag != 0x1000 + (unsigned long)id) tls_bad[id]++;
        pthread_mutex_lock(&mu);
        counter++;
        pthread_mutex_unlock(&mu);
    }
    struct timespec ts = {0, 1000000 * (id + 1)};
    nanosleep(&ts, 0);
    return (void *)(long)(id * 10);
}

int main(void) {
    pthread_t t[THREADS];
    for (long i = 0; i < THREADS; i++) pthread_create(&t[i], 0, worker, (void *)i);

    pthread_mutex_lock(&mu);
    while (ready < THREADS) pthread_cond_wait(&cv, &mu);
    go = 1;
    pthread_cond_broadcast(&cv);
    pthread_mutex_unlock(&mu);

    long sum = 0;
    for (int i = 0; i < THREADS; i++) {
        void *ret;
        pthread_join(t[i], &ret);
        sum += (long)ret;
    }
    int fp = 0, tls = 0;
    for (int i = 0; i < THREADS; i++) fp += fp_bad[i], tls += tls_bad[i];
    printf("threads joined: %d, sum of results: %ld\n", THREADS, sum);
    printf("counter: %d\n", counter);
    printf("FP/SIMD registers lost: %d\n", fp);
    printf("TLS mix-ups: %d\n", tls);
    return 0;
}

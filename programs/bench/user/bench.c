// Micro-benchmarks for comparing CPU emulation and hardware acceleration.
// Prints timings (not deterministic), so this program has no expected.txt.
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000u + (uint64_t)ts.tv_nsec;
}

static _Atomic int turn;
static long passes;

static void futex_wait(_Atomic int *a, int v) { syscall(SYS_futex, a, FUTEX_WAIT_PRIVATE, v, 0); }
static void futex_wake(_Atomic int *a) { syscall(SYS_futex, a, FUTEX_WAKE_PRIVATE, 1); }

// Takes turns with the main thread: waits for `turn` to be 1, sets it 0.
static void *pong(void *arg) {
    (void)arg;
    for (long i = 0; i < passes; i++) {
        int t;
        while ((t = atomic_load(&turn)) != 1) futex_wait(&turn, t);
        atomic_store(&turn, 0);
        futex_wake(&turn);
    }
    return 0;
}

static _Atomic int parked_word;
static void *parked(void *arg) {
    (void)arg;
    while (atomic_load(&parked_word) == 0) futex_wait(&parked_word, 0);
    return 0;
}

static _Atomic int yielding = 1;
static void *yielder(void *arg) {
    (void)arg;
    while (atomic_load(&yielding)) sched_yield();
    return 0;
}

// Threads: a futex ping-pong between two (a wake and a wait each way per
// pass), and sched_yield while another thread yields too.
static void threads(const char *label, long scale) {
    passes = 20000 * scale;
    atomic_store(&turn, 0);
    pthread_t t;
    pthread_create(&t, 0, pong, 0);
    uint64_t t0 = now_ns();
    for (long i = 0; i < passes; i++) {
        atomic_store(&turn, 1);
        futex_wake(&turn);
        int v;
        while ((v = atomic_load(&turn)) != 0) futex_wait(&turn, v);
    }
    uint64_t t1 = now_ns();
    pthread_join(t, 0);
    printf("futex:    %s%ld passes, %.0f ns/pass\n", label, passes, (double)(t1 - t0) / passes);

    long n = 100000 * scale;
    atomic_store(&yielding, 1);
    pthread_create(&t, 0, yielder, 0);
    t0 = now_ns();
    for (long i = 0; i < n; i++) sched_yield();
    t1 = now_ns();
    atomic_store(&yielding, 0);
    pthread_join(t, 0);
    printf("yield:    %s%ld calls, %.0f ns/call\n", label, n, (double)(t1 - t0) / n);

    n = 200000 * scale;
    long sum = 0;
    t0 = now_ns();
    for (long i = 0; i < n; i++) sum += syscall(SYS_getpid);
    t1 = now_ns();
    printf("syscall:  %s%ld getpid calls, %.1f ns/call (check %ld)\n", label, n, (double)(t1 - t0) / n, sum);
}

int main(int argc, char **argv) {
    long scale = argc > 1 ? atol(argv[1]) : 1;
    uint64_t freq;
    __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(freq));
    printf("counter frequency: %llu Hz\n", (unsigned long long)freq);

    // 1. Syscall round trip: getpid through the raw syscall (no libc caching).
    long n = 200000 * scale;
    uint64_t t0 = now_ns();
    long sum = 0;
    for (long i = 0; i < n; i++) sum += syscall(SYS_getpid);
    uint64_t t1 = now_ns();
    printf("syscall:  %ld getpid calls, %.1f ns/call (check %ld)\n", n, (double)(t1 - t0) / n, sum);

    // 2. Pure computation: xorshift64* with no memory traffic.
    long iters = 50000000L * scale;
    uint64_t x = 0x9e3779b97f4a7c15ull, acc = 0;
    t0 = now_ns();
    for (long i = 0; i < iters; i++) {
        x ^= x >> 12; x ^= x << 25; x ^= x >> 27;
        acc += x * 0x2545f4914f6cdd1dull;
    }
    t1 = now_ns();
    printf("compute:  %ld iterations, %.2f ns/iter (check %llu)\n", iters, (double)(t1 - t0) / iters,
           (unsigned long long)(acc & 0xffff));

    // 3. Memory: allocate 32 MiB (the kernel maps and zeroes it up front), then touch it.
    size_t len = 32u << 20;
    t0 = now_ns();
    unsigned char *p = malloc(len);
    uint64_t t_alloc = now_ns();
    if (!p) { printf("malloc failed\n"); return 1; }
    memset(p, 0xab, len);
    uint64_t t_fill = now_ns();
    unsigned long s = 0;
    for (size_t i = 0; i < len; i += 4096) s += p[i];
    printf("memory:   32 MiB malloc %.2f ms, memset %.2f ms (%.2f GB/s) (check %lu)\n",
           (t_alloc - t0) / 1e6, (t_fill - t_alloc) / 1e6, len / (double)(t_fill - t_alloc), s);

    threads("", scale);
    // The same with 200 more threads, all waiting: what the scheduler's
    // look at its threads costs.
    enum { PARKED = 200 };
    static pthread_t park[PARKED];
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, 16384);
    for (int i = 0; i < PARKED; i++) pthread_create(&park[i], &attr, parked, 0);
    threads("200 parked: ", scale);
    atomic_store(&parked_word, 1);
    syscall(SYS_futex, &parked_word, FUTEX_WAKE_PRIVATE, PARKED);
    for (int i = 0; i < PARKED; i++) pthread_join(park[i], 0);
    return 0;
}

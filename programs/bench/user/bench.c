// Micro-benchmarks for comparing CPU emulation and hardware acceleration.
// Prints timings (not deterministic), so this program has no expected.txt.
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
    return 0;
}

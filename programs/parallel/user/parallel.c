// Threads of one process on several cores at once. Two threads pass a
// turn back and forth without syscalls, which finishes only if they run at
// the same time (taking turns on one core, each pass would wait for the
// timer's slice). Then eight threads at once touch the same pages first
// (demand-zero faults), write the same shared pages of the binary's data
// (copy-on-write), and map, write and unmap memory of their own. Last, a
// buffer longer than any address space is refused at once (EFAULT).
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/uio.h>

#define ROUNDS 20000
#define THREADS 8
#define PAGE 4096
#define ZERO_PAGES 4096
#define DATA_PAGES 64
#define CHURN 200

static int turn;

static void *pong(void *arg) {
    (void)arg;
    for (int i = 0; i < ROUNDS; i++) {
        while (__atomic_load_n(&turn, __ATOMIC_ACQUIRE) != 1) {
        }
        __atomic_store_n(&turn, 0, __ATOMIC_RELEASE);
    }
    return 0;
}

static long *zero;
// Initialized, so in the binary's data: its pages are shared until written.
static long data[DATA_PAGES * PAGE / sizeof(long)] = {1};
static int start;

static void *toucher(void *arg) {
    long me = (long)arg;
    while (!__atomic_load_n(&start, __ATOMIC_ACQUIRE)) {
    }
    for (int p = 0; p < ZERO_PAGES; p++) {
        zero[p * (PAGE / sizeof(long)) + me] = me + 1;
    }
    for (int p = 0; p < DATA_PAGES; p++) {
        data[p * (PAGE / sizeof(long)) + 8 + me] = me + 1;
    }
    for (int i = 0; i < CHURN; i++) {
        long *m = mmap(0, 16 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        for (int p = 0; p < 16; p++) {
            m[p * (PAGE / sizeof(long))] = me;
        }
        for (int p = 0; p < 16; p++) {
            if (m[p * (PAGE / sizeof(long))] != me) {
                return (void *)1;
            }
        }
        munmap(m, 16 * PAGE);
    }
    return 0;
}

int main(void) {
    pthread_t t;
    pthread_create(&t, 0, pong, 0);
    for (int i = 0; i < ROUNDS; i++) {
        __atomic_store_n(&turn, 1, __ATOMIC_RELEASE);
        while (__atomic_load_n(&turn, __ATOMIC_ACQUIRE) != 0) {
        }
    }
    pthread_join(t, 0);
    printf("ping-pong: %d passes each way\n", ROUNDS);

    zero = mmap(0, ZERO_PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    pthread_t ts[THREADS];
    for (long i = 0; i < THREADS; i++) {
        pthread_create(&ts[i], 0, toucher, (void *)i);
    }
    __atomic_store_n(&start, 1, __ATOMIC_RELEASE);
    int bad = 0;
    for (int i = 0; i < THREADS; i++) {
        void *r;
        pthread_join(ts[i], &r);
        bad += r != 0;
    }
    int zero_ok = 0, data_ok = 0;
    for (int p = 0; p < ZERO_PAGES; p++) {
        int all = 1;
        for (long i = 0; i < THREADS; i++) {
            all &= zero[p * (PAGE / sizeof(long)) + i] == i + 1;
        }
        zero_ok += all;
    }
    for (int p = 0; p < DATA_PAGES; p++) {
        int all = 1;
        for (long i = 0; i < THREADS; i++) {
            all &= data[p * (PAGE / sizeof(long)) + 8 + i] == i + 1;
        }
        data_ok += all;
    }
    printf("demand-zero pages with every thread's write: %d of %d\n", zero_ok, ZERO_PAGES);
    printf("copy-on-write pages with every thread's write: %d of %d\n", data_ok, DATA_PAGES);
    printf("threads whose own mappings held their writes: %d of %d\n", THREADS - bad, THREADS);
    fflush(stdout);

    struct iovec huge = {.iov_base = data, .iov_len = (size_t)1 << 60};
    ssize_t n = writev(1, &huge, 1);
    printf("writev of 2^60 bytes: %s\n", n == -1 && errno == EFAULT ? "EFAULT" : "something else");
    return 0;
}

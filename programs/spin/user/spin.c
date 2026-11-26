// Two threads that wait for each other by spinning on a flag, without a
// syscall in the loop: only preemption by the timer lets the other one run.
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <time.h>

static atomic_int go, done;
static long worker_spins, main_spins;

static void *worker(void *arg) {
    (void)arg;
    // The main thread sleeps, then sets `go`: its deadline must interrupt
    // this loop.
    while (!atomic_load_explicit(&go, memory_order_acquire)) worker_spins++;
    atomic_store_explicit(&done, 1, memory_order_release);
    return 0;
}

int main(void) {
    pthread_t t;
    pthread_create(&t, 0, worker, 0);
    struct timespec ms5 = {0, 5 * 1000 * 1000};
    nanosleep(&ms5, 0); // the worker starts spinning
    atomic_store_explicit(&go, 1, memory_order_release);
    // The worker sets `done` once it runs again: the end of this thread's
    // slice must interrupt this loop.
    while (!atomic_load_explicit(&done, memory_order_acquire)) main_spins++;
    pthread_join(t, 0);
    printf("the worker saw go after spinning: %s\n", worker_spins > 0 ? "yes" : "no");
    printf("main saw done: yes\n");
    return 0;
}

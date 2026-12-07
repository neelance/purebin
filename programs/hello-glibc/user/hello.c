// Dynamically linked C test program (glibc): the kernel loads the dynamic
#define _GNU_SOURCE
// loader, which loads libc.so.6 and libm.so.6 from the files it is given.
#include <dlfcn.h>
#include <execinfo.h>
#include <math.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

// A SIGCHLD handler. glibc gives it no restorer on AArch64: it returns
// through the vDSO, whose unwind table lets its backtrace reach main.
static volatile int handled, through_vdso, reaches_main;
int main(int argc, char **argv);

static void on_sigchld(int sig) {
    (void)sig;
    void *frames[32];
    int n = backtrace(frames, 32);
    for (int i = 0; i < n; i++) {
        Dl_info d;
        if (!dladdr(frames[i], &d)) continue;
        if (d.dli_fname && strstr(d.dli_fname, "linux-vdso")) through_vdso = 1;
        if (d.dli_saddr == (void *)main) reaches_main = 1;
    }
    handled++;
}

int main(int argc, char **argv) {
    printf("Hello from C (glibc, dynamically linked)!\n");
    for (int i = 0; i < argc; i++)
        printf("argv[%d] = %s\n", i, argv[i]);
    const char *greeting = getenv("GREETING");
    printf("GREETING = %s\n", greeting ? greeting : "(unset)");

    // Small and large allocations: glibc's malloc uses brk, and mmap above 128 KiB.
    size_t sizes[] = {16, 4096, 300000};
    unsigned long sum = 0;
    for (int i = 0; i < 3; i++) {
        unsigned char *p = malloc(sizes[i]);
        if (!p) { perror("malloc"); return 1; }
        memset(p, i + 1, sizes[i]);
        for (size_t j = 0; j < sizes[i]; j++) sum += p[j];
        free(p);
    }
    printf("heap checksum = %lu\n", sum);

    // A second shared library (libm), called through the PLT.
    volatile double x = 2.0;
    printf("sqrt(2) = %.6f, pow(2, 10) = %.0f\n", sqrt(x), pow(x, 10));

    // A child that exits: its SIGCHLD runs the handler.
    struct sigaction sa = {0};
    sa.sa_handler = on_sigchld;
    sa.sa_flags = SA_RESTART;
    if (sigaction(SIGCHLD, &sa, NULL) != 0) { perror("sigaction"); return 1; }
    pid_t pid = fork();
    if (pid < 0) { perror("fork"); return 1; }
    if (pid == 0) _exit(3);
    int st;
    if (waitpid(pid, &st, 0) != pid) { perror("waitpid"); return 1; }
    printf("SIGCHLD: handled %d time(s), backtrace through the vDSO: %s, reaching main: %s; "
           "the child's exit code %d\n",
           handled, through_vdso ? "yes" : "no", reaches_main ? "yes" : "no", WEXITSTATUS(st));

    // Where libc came from, as the dynamic loader recorded it.
    Dl_info info;
    if (dladdr((void *)printf, &info))
        printf("printf is in %s\n", info.dli_fname);
    return 0;
}

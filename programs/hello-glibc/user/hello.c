// Dynamically linked C test program (glibc): the kernel loads the dynamic
#define _GNU_SOURCE
// loader, which loads libc.so.6 and libm.so.6 from the files it is given.
#include <dlfcn.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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

    // Where libc came from, as the dynamic loader recorded it.
    Dl_info info;
    if (dladdr((void *)printf, &info))
        printf("printf is in %s\n", info.dli_fname);
    return 0;
}

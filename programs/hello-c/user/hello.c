// Static C test program: stdio, argv/envp, and heap allocation via musl.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(int argc, char **argv) {
    printf("Hello from C (musl)!\n");
    for (int i = 0; i < argc; i++)
        printf("argv[%d] = %s\n", i, argv[i]);
    const char *greeting = getenv("GREETING");
    printf("GREETING = %s\n", greeting ? greeting : "(unset)");

    // Small and large allocations exercise both brk and mmap in musl's malloc.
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

    // zig's malloc only uses mmap, so test the program break directly.
    char *start = (char *)syscall(SYS_brk, 0);
    char *end = (char *)syscall(SYS_brk, start + 100000);
    if (end != start + 100000) { printf("brk failed\n"); return 1; }
    memset(start, 'x', 100000);
    printf("brk grew by %ld bytes, last byte '%c'\n", (long)(end - start), end[-1]);
    return 0;
}

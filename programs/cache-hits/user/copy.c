// The cached action: copies /src/in.txt to /out/copy.txt, after sleeping
// 50 ms (its run is in flight meanwhile: the kernel is idle and the
// scheduler takes steps; a sleep under 10 ms isn't idle).
#include <stdio.h>
#include <time.h>

int main(void) {
    struct timespec ms50 = {0, 50 * 1000 * 1000};
    nanosleep(&ms50, 0);
    char s[256];
    FILE *in = fopen("/src/in.txt", "r");
    size_t n = fread(s, 1, sizeof s, in);
    fclose(in);
    FILE *out = fopen("/out/copy.txt", "w");
    fwrite(s, 1, n, out);
    fclose(out);
    printf("copied: %.*s", (int)n, s);
    return 0;
}

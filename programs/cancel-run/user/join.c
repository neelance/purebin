// The tool "join": reads /src/a.txt, says so on stderr, sleeps 500 ms (the
// harness edits an input meanwhile; long enough for an emulated kernel on a
// busy host), then reads
// /src/b.txt and writes both to /out.txt.
#include <stdio.h>
#include <time.h>

static size_t slurp(const char *path, char *s, size_t len) {
    FILE *f = fopen(path, "r");
    size_t n = fread(s, 1, len, f);
    fclose(f);
    return n;
}

int main(void) {
    char a[64], b[64];
    size_t na = slurp("/src/a.txt", a, sizeof a);
    fprintf(stderr, "read a\n");
    struct timespec ms500 = {0, 500 * 1000 * 1000};
    nanosleep(&ms500, 0);
    size_t nb = slurp("/src/b.txt", b, sizeof b);
    FILE *out = fopen("/out.txt", "w");
    fwrite(a, 1, na, out);
    fwrite(b, 1, nb, out);
    fclose(out);
    return 0;
}

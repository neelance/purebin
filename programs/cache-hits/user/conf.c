// A labelled tool's action: copies /etc/conf.txt (in its scratch root,
// from the harness) to /out/conf.txt, after sleeping 50 ms (its run is in
// flight meanwhile: runs with its key wait for it).
#include <stdio.h>
#include <time.h>

int main(void) {
    struct timespec ms50 = {0, 50 * 1000 * 1000};
    nanosleep(&ms50, 0);
    char s[256];
    FILE *in = fopen("/etc/conf.txt", "r");
    size_t n = fread(s, 1, sizeof s, in);
    fclose(in);
    FILE *out = fopen("/out/conf.txt", "w");
    fwrite(s, 1, n, out);
    fclose(out);
    return 0;
}

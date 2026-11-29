// slowcopy <label> <ms> <src> <dst>: sleeps <ms> milliseconds (the run is
// in flight meanwhile: the scheduler takes steps), then copies <src> to
// /out<dst>. <label> only orders the runs (the map keeps its jobs sorted
// by their arguments).
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

int main(int argc, char **argv) {
    if (argc != 5) {
        fprintf(stderr, "usage: slowcopy <label> <ms> <src> <dst>\n");
        return 2;
    }
    long ms = atol(argv[2]);
    struct timespec t = {ms / 1000, (ms % 1000) * 1000 * 1000};
    nanosleep(&t, 0);
    char s[256];
    FILE *in = fopen(argv[3], "r");
    if (!in) {
        return 1;
    }
    size_t n = fread(s, 1, sizeof s, in);
    fclose(in);
    char out_path[300];
    snprintf(out_path, sizeof out_path, "/out%s", argv[4]);
    FILE *out = fopen(out_path, "w");
    if (!out) {
        return 1;
    }
    fwrite(s, 1, n, out);
    fclose(out);
    return 0;
}

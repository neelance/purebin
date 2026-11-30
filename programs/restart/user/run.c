// One run: count the runs in a file (each run gets the last one's /state),
// allocate about a megabyte, print the run number, exit.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    int n = 0;
    FILE *f = fopen("/state/count.txt", "r");
    if (f) {
        if (fscanf(f, "%d", &n) != 1) n = 0;
        fclose(f);
    }
    n++;
    enum { STRINGS = 20000 };
    char **t = malloc(STRINGS * sizeof *t);
    for (int i = 0; i < STRINGS; i++) {
        t[i] = malloc(48);
        snprintf(t[i], 48, "%.40s%d", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", i + 1);
    }
    f = fopen("/state/count.txt", "w");
    fprintf(f, "%d", n);
    fclose(f);
    printf("run %d, %d strings\n", n, STRINGS);
    return 0;
}

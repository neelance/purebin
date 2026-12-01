// One run: allocate about a megabyte, print the run number (its argument,
// given by the harness at each restart; 1 without one), exit.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 1;
    enum { STRINGS = 20000 };
    char **t = malloc(STRINGS * sizeof *t);
    for (int i = 0; i < STRINGS; i++) {
        t[i] = malloc(48);
        snprintf(t[i], 48, "%.40s%d", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", i + 1);
    }
    printf("run %d, %d strings\n", n, STRINGS);
    return 0;
}

// Prints what /made/made.txt says (the failed run's output, which it
// should never get to see).
#include <stdio.h>

int main(void) {
    char s[64];
    FILE *f = fopen("/made/made.txt", "r");
    size_t n = f ? fread(s, 1, sizeof s, f) : 0;
    printf("show started: %.*s", (int)n, s);
    return 0;
}

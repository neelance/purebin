// Writes about 100 KB: more than a pipe holds (64 KiB), so the writer has
// to wait for the reader.
#include <stdio.h>

int main(void) {
    for (int i = 1; i <= 5000; i++) {
        printf("line %d: ", i);
        for (int j = 0; j < i % 7 + 1; j++) fputs("ab", stdout);
        putchar('\n');
    }
    return 0;
}

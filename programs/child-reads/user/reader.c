// Prints in.txt of its working directory (inherited from the parent).
#include <stdio.h>

int main(void) {
    FILE *f = fopen("in.txt", "r");
    if (!f) { perror("in.txt"); return 1; }
    char buf[64];
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    buf[n] = 0;
    printf("reader: %s", buf);
    fflush(stdout);
    return 0;
}

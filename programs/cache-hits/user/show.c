// Shows what b published (/b/copy.txt).
#include <stdio.h>

int main(void) {
    char s[256];
    FILE *f = fopen("/b/copy.txt", "r");
    size_t n = fread(s, 1, sizeof s, f);
    fclose(f);
    printf("b published: %.*s", (int)n, s);
    return 0;
}

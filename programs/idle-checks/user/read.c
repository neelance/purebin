// Prints /src/in.txt.
#include <stdio.h>

int main(void) {
    char s[256];
    FILE *f = fopen("/src/in.txt", "r");
    size_t n = fread(s, 1, sizeof s, f);
    fclose(f);
    fwrite(s, 1, n, stdout);
    return 0;
}

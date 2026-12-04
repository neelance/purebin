// The tool "copy": the file argv[1] to /copy.txt.
#include <stdio.h>

int main(int argc, char **argv) {
    char s[4096];
    FILE *f = fopen(argv[1], "r");
    if (!f) { perror(argv[1]); return 2; }
    size_t n = fread(s, 1, sizeof s, f);
    fclose(f);
    FILE *o = fopen("/copy.txt", "w");
    fwrite(s, 1, n, o);
    fclose(o);
    return 0;
}

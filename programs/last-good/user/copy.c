// The tool "copy": the file argv[1] to /out/in.txt; fails (exit 1) if it
// says "fail".
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    char s[4096];
    FILE *f = fopen(argv[1], "r");
    if (!f) { perror(argv[1]); return 2; }
    size_t n = fread(s, 1, sizeof s - 1, f);
    fclose(f);
    s[n] = 0;
    if (strstr(s, "fail")) {
        fputs("copy: failing on purpose\n", stderr);
        return 1;
    }
    FILE *o = fopen("/out/in.txt", "w");
    fwrite(s, 1, n, o);
    fclose(o);
    return 0;
}

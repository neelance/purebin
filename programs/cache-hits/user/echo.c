// The tool "echo": its argument into /out/said.txt.
#include <stdio.h>

int main(int argc, char **argv) {
    FILE *out = fopen("/out/said.txt", "w");
    fprintf(out, "%s\n", argc > 1 ? argv[1] : "");
    fclose(out);
    return 0;
}

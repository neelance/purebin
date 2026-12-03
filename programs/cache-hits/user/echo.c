// The tool "echo": its argument into /said.txt.
#include <stdio.h>

int main(int argc, char **argv) {
    FILE *out = fopen("/said.txt", "w");
    fprintf(out, "%s\n", argc > 1 ? argv[1] : "");
    fclose(out);
    return 0;
}

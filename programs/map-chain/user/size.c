// The second step: `size /dir/name.h` writes /out/name.size, the size of
// the header gen wrote and its first field.
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    static char s[1 << 16];
    const char *path = argv[1];
    FILE *f = fopen(path, "r");
    if (!f) { perror(path); return 1; }
    size_t n = fread(s, 1, sizeof s - 1, f);
    fclose(f);
    s[n] = 0;
    // name: the last component without ".h".
    const char *base = strrchr(path, '/');
    base = base ? base + 1 : path;
    char name[256];
    snprintf(name, sizeof name, "%.*s", (int)(strlen(base) - 2), base);
    // field: what follows "// FIELD " up to the end of its line.
    char field[256] = "-";
    const char *at = strstr(s, "// FIELD ");
    if (at) {
        at += strlen("// FIELD ");
        snprintf(field, sizeof field, "%.*s", (int)strcspn(at, "\n"), at);
    }
    char out[300];
    snprintf(out, sizeof out, "/out/%s.size", name);
    FILE *o = fopen(out, "w");
    fprintf(o, "%zu bytes, first field %s\n", n, field);
    fclose(o);
    return 0;
}

// The tool "show": the first lines of /src/README and
// /src/CONTRIBUTING.md ("missing" if absent), into /out/result.txt.
#include <stdio.h>
#include <string.h>

static const char *first_line(const char *path, char *buf, int len) {
    FILE *f = fopen(path, "r");
    if (!f) return "missing";
    if (!fgets(buf, len, f)) buf[0] = 0;
    fclose(f);
    buf[strcspn(buf, "\n")] = 0;
    return buf;
}

int main(void) {
    char a[256], b[256];
    FILE *out = fopen("/out/result.txt", "w");
    fprintf(out, "README: %s\n", first_line("/src/README", a, sizeof a));
    fprintf(out, "CONTRIBUTING.md: %s\n", first_line("/src/CONTRIBUTING.md", b, sizeof b));
    fclose(out);
    return 0;
}

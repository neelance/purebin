// The tool "version": the "version" line of /src/package.json, into
// /out/result.txt.
#include <stdio.h>
#include <string.h>

int main(void) {
    char line[1024], version[256] = "missing";
    FILE *f = fopen("/src/package.json", "r");
    while (f && fgets(line, sizeof line, f)) {
        const char *p = line + strspn(line, " \t");
        if (strncmp(p, "\"version\":", 10) != 0) continue;
        p += 10;
        p += strspn(p, " \t");
        if (*p != '"') continue;
        p++;
        snprintf(version, sizeof version, "%.*s", (int)strcspn(p, "\""), p);
        break;
    }
    if (f) fclose(f);
    FILE *out = fopen("/out/result.txt", "w");
    fprintf(out, "npm %s\n", version);
    fclose(out);
    return 0;
}

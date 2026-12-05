// Prints files of the mounted tree, of a file mounted and of nothing
// mounted, then reads /src/a.txt twice with an edit of the source in between: the harness edits it in this program's
// unlinkat of /edit-the-source, and the run keeps the tree it was given.
#include <stdio.h>
#include <unistd.h>

static void show(const char *p) {
    char s[256];
    FILE *f = fopen(p, "r");
    if (!f) { printf("%s: missing\n", p); return; }
    size_t n = fread(s, 1, sizeof s, f);
    fclose(f);
    printf("%s: %.*s", p, (int)n, s);
}

int main(void) {
    setvbuf(stdout, 0, _IONBF, 0); // in order with the harness's prints
    const char *paths[] = {"/data/src/a.txt", "/data/src/b.txt", "/data/link", "/data/src/c.txt", "/one.txt", "/none"};
    for (int i = 0; i < 6; i++) show(paths[i]);
    show("/src/a.txt");
    unlink("/edit-the-source");
    show("/src/a.txt");
    return 0;
}

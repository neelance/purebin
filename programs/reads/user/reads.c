// Reads some of /src (a file system the kernel tracks): files, a listing,
// a stat, a followed link, misses. The harness then checks which edits
// of /src count as changes (see ../src/main.rs).
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

static void cat(const char *path) {
    char buf[128];
    int fd = open(path, O_RDONLY);
    ssize_t n = fd < 0 ? -1 : read(fd, buf, sizeof buf - 1);
    buf[n < 0 ? 0 : n] = 0;
    printf("%s: %s", path, n < 0 ? "(missing)\n" : buf);
    if (fd >= 0) close(fd);
}

int main(void) {
    cat("/src/a.js");
    cat("/src/lib/c.js");
    cat("/src/link");
    DIR *d = opendir("/src/lib");
    int entries = 0;
    while (readdir(d)) entries++;
    closedir(d);
    printf("/src/lib: %d entries\n", entries);
    struct stat st;
    stat("/src/meta.txt", &st);
    printf("/src/meta.txt: %lld bytes\n", (long long)st.st_size);
    printf("/src/missing.js: %s\n", access("/src/missing.js", R_OK) == 0 ? "found" : "missing");
    printf("/src/none/x.js: %s\n", stat("/src/none/x.js", &st) == 0 ? "found" : "missing");
    return 0;
}

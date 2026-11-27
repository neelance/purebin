// Reads /gen/a.h, sleeps (the map publishes a new tree meanwhile), then
// reads /gen/b.h: both must come from the tree its run started with.
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

// The second line of `path` (gen's first line names its source).
static void show(const char *path) {
    char buf[256] = {0};
    int fd = open(path, O_RDONLY);
    if (fd < 0) { printf("%s: missing\n", path); return; }
    read(fd, buf, sizeof buf - 1);
    close(fd);
    char *line = strchr(buf, '\n');
    line = line ? line + 1 : buf;
    char *end = strchr(line, '\n');
    if (end) *end = 0;
    printf("%s: %s\n", path, line);
}

int main(void) {
    show("/gen/a.h");
    struct timespec ts = {0, 300 * 1000 * 1000};
    nanosleep(&ts, NULL);
    show("/gen/b.h");
    return 0;
}

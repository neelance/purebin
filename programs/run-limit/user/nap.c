// Sleeps 20 ms (its thread blocks, so the kernel may start another
// execution meanwhile), then writes out/<argv[1]> (in its working
// directory).
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    struct timespec nap = {0, 20 * 1000 * 1000};
    nanosleep(&nap, 0);
    mkdir("out", 0755);
    char path[64];
    snprintf(path, sizeof path, "out/%s", argv[1]);
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) return 1;
    write(fd, "done\n", 5);
    return close(fd) != 0;
}

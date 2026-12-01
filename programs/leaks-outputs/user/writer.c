// Writes 20 KiB to /out/data, a link /out/link to it and a copy of
// /in/n to /out/n, and exits: a tool's run, executed again whenever the
// harness changes /in/n.
#include <fcntl.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    static char buf[20 << 10];
    char n[16];
    int in = open("/in/n", O_RDONLY);
    if (in < 0) return 5;
    ssize_t len = read(in, n, sizeof n);
    if (len < 0 || close(in) != 0) return 6;
    int copy = open("/out/n", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (copy < 0 || write(copy, n, len) != len || close(copy) != 0) return 7;
    memset(buf, 'x', sizeof buf);
    int fd = open("/out/data", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) return 1;
    if (write(fd, buf, sizeof buf) != sizeof buf) return 2;
    if (close(fd) != 0) return 3;
    return symlink("data", "/out/link") == 0 ? 0 : 4;
}

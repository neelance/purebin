// Writes 20 KiB to /out/data and exits: the harness publishes /out as a
// tree after each run and reruns it.
#include <fcntl.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    static char buf[20 << 10];
    memset(buf, 'x', sizeof buf);
    int fd = open("/out/data", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) return 1;
    if (write(fd, buf, sizeof buf) != sizeof buf) return 2;
    return close(fd) == 0 ? 0 : 3;
}

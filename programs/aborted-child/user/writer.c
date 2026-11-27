// Writes 1 MiB to /tmp/big, more than its file system may hold: the
// kernel aborts it (it never sees the error).
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    static char buf[64 << 10];
    memset(buf, 'x', sizeof buf);
    int fd = open("/tmp/big", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) { perror("open"); return 1; }
    for (int i = 0; i < 16; i++) {
        if (write(fd, buf, sizeof buf) != sizeof buf) { perror("write"); return 2; }
    }
    printf("writer: wrote it all\n");
    return 0;
}

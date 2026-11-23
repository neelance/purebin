// Writes an empty file and a line, then reads from a pipe whose write end
// it holds itself: nothing can ever wake it (a deadlock, on purpose).
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

int main(void) {
    int fd = open("/out/empty", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    close(fd);
    printf("waiting forever\n");
    fflush(stdout);
    int p[2];
    pipe(p);
    char c;
    read(p[0], &c, 1);
    printf("woken?\n");
    return 0;
}

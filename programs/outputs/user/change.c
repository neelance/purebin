// A run that changes its input at / in every way: appends to /a.txt,
// deletes /b.txt, makes an empty directory and a file in /tmp, and
// writes its result into /out.
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void put(const char *path, int flags, const char *s) {
    int fd = open(path, flags, 0644);
    write(fd, s, strlen(s));
    close(fd);
}

int main(void) {
    put("/a.txt", O_WRONLY | O_APPEND, "and more\n");
    unlink("/b.txt");
    mkdir("/empty", 0755);
    put("/tmp/scratch.txt", O_WRONLY | O_CREAT, "scratch\n");
    put("/out/result.txt", O_WRONLY | O_CREAT, "result\n");
    return 0;
}

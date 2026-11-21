// Exercises writable files: create, append, O_EXCL, holes, truncate, large
// writes, rename, unlink-while-open, stdio, editing an existing file.
// argv[1] is the base directory ("/" in the kernel; a temp dir on a host),
// <base>/data/in.txt must exist with the line "original contents", and
// <base>/out/ must exist on a host (the kernel has no directories).
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *base;
static char *at(const char *rel) {
    static char bufs[4][512];
    static int i;
    char *b = bufs[i++ % 4];
    snprintf(b, 512, "%s/%s", base, rel);
    return b;
}

static void show(const char *rel) {
    char buf[256];
    int fd = open(at(rel), O_RDONLY);
    if (fd < 0) { printf("  %s: %s\n", rel, strerror(errno)); return; }
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    buf[n < 0 ? 0 : n] = 0;
    for (char *p = buf; *p; p++) if (*p == '\n') *p = '|';
    printf("  %s = \"%s\" (%zd bytes)\n", rel, buf, n);
}

static long size_of(const char *rel) {
    struct stat st;
    return stat(at(rel), &st) == 0 ? (long)st.st_size : -errno;
}

int main(int argc, char **argv) {
    base = argc > 1 ? argv[1] : "/";

    printf("1. create and write\n");
    int fd = open(at("tmp_a.txt"), O_CREAT | O_WRONLY | O_TRUNC, 0644);
    write(fd, "hello\n", 6);
    close(fd);
    show("tmp_a.txt");

    printf("2. append\n");
    fd = open(at("tmp_a.txt"), O_WRONLY | O_APPEND);
    write(fd, "world\n", 6);
    close(fd);
    show("tmp_a.txt");

    printf("3. O_EXCL on an existing file\n");
    fd = open(at("tmp_a.txt"), O_CREAT | O_EXCL | O_WRONLY, 0644);
    printf("  open: %s\n", fd < 0 ? strerror(errno) : "succeeded");

    printf("4. pwrite past the end leaves zeros\n");
    fd = open(at("tmp_a.txt"), O_RDWR);
    pwrite(fd, "X", 1, 20);
    char buf[32];
    ssize_t n = pread(fd, buf, sizeof buf, 0);
    int zeros = 0;
    for (ssize_t i = 0; i < n; i++) zeros += buf[i] == 0;
    printf("  size %ld, read %zd, zeros %d, last '%c'\n", size_of("tmp_a.txt"), n, zeros, buf[n - 1]);

    printf("5. ftruncate shrinks\n");
    ftruncate(fd, 5);
    close(fd);
    show("tmp_a.txt");

    printf("6. 1 MiB file in 4 KiB writes\n");
    fd = open(at("tmp_big.bin"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    unsigned char chunk[4096];
    for (int i = 0; i < 256; i++) {
        for (int j = 0; j < 4096; j++) chunk[j] = (unsigned char)(i * 31 + j);
        write(fd, chunk, sizeof chunk);
    }
    unsigned long sum = 0;
    lseek(fd, 0, SEEK_SET);
    while ((n = read(fd, chunk, sizeof chunk)) > 0)
        for (ssize_t j = 0; j < n; j++) sum = sum * 31 + chunk[j];
    printf("  size %ld, end %ld, checksum %lu\n", size_of("tmp_big.bin"), (long)lseek(fd, 0, SEEK_END), sum);
    close(fd);

    printf("7. rename\n");
    rename(at("tmp_a.txt"), at("tmp_b.txt"));
    show("tmp_a.txt");
    show("tmp_b.txt");

    printf("8. unlink while open\n");
    fd = open(at("tmp_b.txt"), O_RDONLY);
    unlink(at("tmp_b.txt"));
    n = read(fd, buf, sizeof buf);
    printf("  read after unlink: %zd bytes\n", n);
    close(fd);
    show("tmp_b.txt");

    printf("9. stdio\n");
    FILE *f = fopen(at("tmp_log.txt"), "w");
    for (int i = 1; i <= 3; i++) fprintf(f, "line %d of %d\n", i, 3);
    fclose(f);
    f = fopen(at("tmp_log.txt"), "a");
    fputs("appended\n", f);
    fclose(f);
    show("tmp_log.txt");

    printf("10. edit an existing file in place\n");
    fd = open(at("data/in.txt"), O_RDWR);
    write(fd, "ORIGINAL", 8);
    close(fd);
    show("data/in.txt");

    printf("11. cleanup\n");
    unlink(at("tmp_big.bin"));
    unlink(at("tmp_log.txt"));
    printf("  tmp_big.bin: %ld, tmp_log.txt: %ld\n", size_of("tmp_big.bin"), size_of("tmp_log.txt"));

    printf("12. leave a report file\n");
    f = fopen(at("out/report.txt"), "w");
    fprintf(f, "files test report\n");
    for (int i = 1; i <= 5; i++) fprintf(f, "%d squared is %d\n", i, i * i);
    fclose(f);
    printf("  out/report.txt: %ld bytes\n", size_of("out/report.txt"));
    return 0;
}

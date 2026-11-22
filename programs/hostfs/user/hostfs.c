// Reads a host directory mounted read-only at /app (programs/hostfs/share):
// files, listings, symbolic links, a deep path, a big file, and the
// errors of a read-only mount. Prints what happened, so the output can be
// compared with Linux (a read-only bind mount of the same directory).
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void cat(const char *path) {
    char buf[256];
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("open %s: %s\n", path, strerror(errno));
        return;
    }
    ssize_t n = read(fd, buf, sizeof buf - 1);
    buf[n < 0 ? 0 : n] = 0;
    printf("%s: %s", path, buf);
    close(fd);
}

static int cmp(const void *a, const void *b) {
    return strcmp(*(char *const *)a, *(char *const *)b);
}

static void list(const char *path) {
    DIR *d = opendir(path);
    if (!d) {
        printf("opendir %s: %s\n", path, strerror(errno));
        return;
    }
    char *names[64];
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)) && n < 64) {
        char type = e->d_type == DT_DIR ? 'd' : e->d_type == DT_LNK ? 'l' : e->d_type == DT_REG ? 'f' : '?';
        names[n] = malloc(strlen(e->d_name) + 3);
        sprintf(names[n++], "%c %s", type, e->d_name);
    }
    closedir(d);
    // Sort by name (after the type letter): orders differ between file systems.
    qsort(names, n, sizeof *names, cmp);
    printf("listing of %s:", path);
    for (int i = 0; i < n; i++) printf(" [%s]", names[i]);
    printf("\n");
}

static void stat_of(const char *path, int follow) {
    struct stat st;
    int r = follow ? stat(path, &st) : lstat(path, &st);
    if (r < 0) {
        printf("%s %s: %s\n", follow ? "stat" : "lstat", path, strerror(errno));
        return;
    }
    const char *kind = S_ISREG(st.st_mode) ? "file" : S_ISDIR(st.st_mode) ? "dir" : S_ISLNK(st.st_mode) ? "link" : "other";
    if (S_ISDIR(st.st_mode))
        printf("%s %s: %s mode %o\n", follow ? "stat" : "lstat", path, kind, st.st_mode & 07777);
    else
        printf("%s %s: %s mode %o size %lld\n", follow ? "stat" : "lstat", path, kind, st.st_mode & 07777, (long long)st.st_size);
}

static void try_errno(const char *what, int r) {
    printf("%s: %s\n", what, r < 0 ? strerror(errno) : "ok");
}

int main(void) {
    cat("/app/hello.txt");
    stat_of("/app/hello.txt", 1);
    stat_of("/app/run.sh", 1);
    stat_of("/app/sub", 1);
    list("/app");
    list("/app/sub/dir");

    // Symbolic links: read, followed, through a directory, dangling.
    char target[64];
    ssize_t n = readlink("/app/link", target, sizeof target - 1);
    target[n < 0 ? 0 : n] = 0;
    printf("readlink /app/link: %s\n", n < 0 ? strerror(errno) : target);
    stat_of("/app/link", 0);
    stat_of("/app/link", 1);
    cat("/app/link");
    cat("/app/sublink/deep.txt");
    stat_of("/app/dangling", 0);
    stat_of("/app/dangling", 1);

    // More than 16 names: several walks.
    cat("/app/deep/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/leaf.txt");

    // A file bigger than one 9P message, read in small pieces.
    int fd = open("/app/big.txt", O_RDONLY);
    unsigned long sum = 0, len = 0;
    char buf[1000];
    ssize_t r;
    while ((r = read(fd, buf, sizeof buf)) > 0) {
        for (ssize_t i = 0; i < r; i++) sum = sum * 31 + (unsigned char)buf[i];
        len += r;
    }
    close(fd);
    printf("big.txt: %lu bytes, hash %lx\n", len, sum & 0xffffffff);
    fd = open("/app/big.txt", O_RDONLY);
    lseek(fd, 92950, SEEK_SET);
    r = read(fd, buf, 100);
    buf[r < 0 ? 0 : r] = 0;
    printf("big.txt from 92950: %s", buf);
    close(fd);

    // Errors.
    try_errno("open missing", open("/app/missing", O_RDONLY));
    try_errno("open through a file", open("/app/hello.txt/x", O_RDONLY));
    try_errno("open for writing", open("/app/hello.txt", O_WRONLY));
    try_errno("create", open("/app/new.txt", O_WRONLY | O_CREAT, 0644));
    try_errno("mkdir", mkdir("/app/newdir", 0755));
    try_errno("unlink", unlink("/app/hello.txt"));
    try_errno("access W_OK", access("/app/hello.txt", W_OK));
    try_errno("access R_OK", access("/app/hello.txt", R_OK));
    return 0;
}

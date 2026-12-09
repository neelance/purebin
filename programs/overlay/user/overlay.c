// What a program sees when it changes its inputs: a variable's tree at
// /in, a read-only tree at /store, and the root. Its changes go to its own
// layer; the second run ("again") checks that they're gone and that the
// inputs are as they were.
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *name(int e) {
    switch (e) {
    case 0: return "ok";
    case ENOENT: return "ENOENT";
    case EEXIST: return "EEXIST";
    case EXDEV: return "EXDEV";
    case EROFS: return "EROFS";
    case ENOTEMPTY: return "ENOTEMPTY";
    case EISDIR: return "EISDIR";
    case ENOTDIR: return "ENOTDIR";
    default: return "other";
    }
}

static const char *res(int r) { return name(r == 0 ? 0 : errno); }

static void cat(const char *path) {
    char buf[64];
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("  %s: %s\n", path, name(errno));
        return;
    }
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    buf[n < 0 ? 0 : n] = 0;
    if (n > 0 && buf[n - 1] == '\n') buf[n - 1] = 0;
    printf("  %s: \"%s\"\n", path, buf);
}

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void ls(const char *path) {
    DIR *d = opendir(path);
    if (!d) {
        printf("  ls %s: %s\n", path, name(errno));
        return;
    }
    char *names[64];
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)) && n < 64)
        if (strcmp(e->d_name, ".") && strcmp(e->d_name, "..")) names[n++] = strdup(e->d_name);
    closedir(d);
    qsort(names, n, sizeof *names, cmp);
    printf("  ls %s:", path);
    for (int i = 0; i < n; i++) printf(" %s", names[i]);
    printf("\n");
}

static void put(const char *path, int flags, const char *data) {
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        printf("  write %s: %s\n", path, name(errno));
        return;
    }
    write(fd, data, strlen(data));
    close(fd);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "again")) {
        printf("the next run: an empty layer, the inputs as they were\n");
        cat("/tmp/run1.txt");
        cat("/in/a.txt");
        cat("/in/b.txt");
        cat("/in/dir/x.txt");
        cat("/etc/greeting");
        ls("/in");
        return 0;
    }

    printf("the inputs\n");
    ls("/");
    ls("/in");

    printf("a file written in place (copied up)\n");
    struct stat before, after;
    stat("/in/a.txt", &before);
    put("/in/a.txt", O_WRONLY | O_APPEND, "one more\n");
    stat("/in/a.txt", &after);
    printf("  same st_dev and st_ino: %s\n", before.st_dev == after.st_dev && before.st_ino == after.st_ino ? "yes" : "no");
    cat("/in/a.txt");

    printf("a file deleted, then made again\n");
    printf("  unlink: %s\n", res(unlink("/in/b.txt")));
    cat("/in/b.txt");
    ls("/in");
    put("/in/b.txt", O_WRONLY | O_CREAT | O_EXCL, "a new b\n");
    cat("/in/b.txt");

    printf("a directory deleted, then made again (empty)\n");
    printf("  rmdir with a file in it: %s\n", res(rmdir("/in/dir")));
    printf("  unlink dir/x.txt: %s, rmdir: %s\n", res(unlink("/in/dir/x.txt")), res(rmdir("/in/dir")));
    printf("  a link to sub in its place: %s\n", res(symlink("sub", "/in/dir")));
    cat("/in/dir/y.txt");
    printf("  unlink the link: %s\n", res(unlink("/in/dir")));
    printf("  mkdir: %s\n", res(mkdir("/in/dir", 0755)));
    ls("/in/dir");
    cat("/in/dir/x.txt");

    printf("renames\n");
    printf("  c.txt -> d.txt: %s\n", res(rename("/in/c.txt", "/in/d.txt")));
    cat("/in/c.txt");
    cat("/in/d.txt");
    printf("  a directory with entries below: %s\n", res(rename("/in/sub", "/in/sub2")));
    printf("  into a new directory: %s\n", res(mkdir("/in/new", 0755) || rename("/in/sub/y.txt", "/in/new/y.txt")));
    ls("/in/sub");
    ls("/in/new");

    printf("a file mapped shared and written\n");
    int fd = open("/in/e.txt", O_RDWR);
    char *m = mmap(0, 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    m[0] = 'F';
    munmap(m, 4);
    close(fd);
    cat("/in/e.txt");

    printf("the read-only mount\n");
    cat("/store/s.txt");
    put("/store/s.txt", O_WRONLY | O_APPEND, "x");
    printf("  mkdir: %s, unlink: %s\n", res(mkdir("/store/d", 0755)), res(unlink("/store/s.txt")));

    printf("the root\n");
    put("/etc/greeting", O_WRONLY | O_TRUNC, "bye\n");
    cat("/etc/greeting");
    put("/tmp/run1.txt", O_WRONLY | O_CREAT, "written\n");
    ls("/in");
    return 0;
}

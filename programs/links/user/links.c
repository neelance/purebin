// links: symbolic links, checked against Linux. Each line prints what
// happened (an errno name, a target, file contents), so expected.txt comes
// from running this binary on a real Linux kernel in a temporary directory
// (paths are relative). See ../NOTES.md.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *err(int e) {
    switch (e) {
    case ENOENT: return "ENOENT";
    case EEXIST: return "EEXIST";
    case EINVAL: return "EINVAL";
    case ELOOP: return "ELOOP";
    case ENOTDIR: return "ENOTDIR";
    case EISDIR: return "EISDIR";
    default: return "other";
    }
}
static const char *res(long r) { return r < 0 ? err(errno) : "ok"; }

static void put(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, text, strlen(text));
    close(fd);
}
static const char *get(const char *path) {
    static char buf[64];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return err(errno);
    ssize_t n = read(fd, buf, sizeof buf - 1);
    buf[n < 0 ? 0 : n] = 0;
    close(fd);
    return buf;
}
static const char *link_of(const char *path) {
    static char buf[64];
    ssize_t n = readlink(path, buf, sizeof buf - 1);
    if (n < 0) return err(errno);
    buf[n] = 0;
    return buf;
}
static const char *kind(const char *path, int follow) {
    struct stat st;
    if ((follow ? stat(path, &st) : lstat(path, &st)) < 0) return err(errno);
    return S_ISLNK(st.st_mode) ? "link" : S_ISDIR(st.st_mode) ? "dir" : S_ISREG(st.st_mode) ? "file" : "other";
}
static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

int main(void) {
    put("target.txt", "the target");
    printf("symlink: %s\n", res(symlink("target.txt", "link1")));
    printf("readlink: %s\n", link_of("link1"));
    printf("read through it: %s\n", get("link1"));
    struct stat st;
    lstat("link1", &st);
    printf("lstat: %s, size %ld; stat: %s\n", kind("link1", 0), (long)st.st_size, kind("link1", 1));
    printf("symlink over it: %s\n", res(symlink("x", "link1")));
    printf("readlink of a file: %s, of nothing: %s\n", link_of("target.txt"), link_of("none"));

    printf("dangling: symlink %s, stat %s, lstat %s, readlink %s\n", res(symlink("missing.txt", "dangle")),
           kind("dangle", 1), kind("dangle", 0), link_of("dangle"));
    int fd = open("dangle", O_WRONLY | O_CREAT, 0644);
    printf("create through it: %s, missing.txt now: %s\n", res(fd), kind("missing.txt", 1));
    close(fd);
    printf("create through it with O_EXCL: %s\n", res(open("link1", O_WRONLY | O_CREAT | O_EXCL, 0644)));

    mkdir("d", 0755);
    put("d/f.txt", "in d");
    symlink("d", "dlink");
    printf("through a directory link: %s; stat dlink: %s\n", get("dlink/f.txt"), kind("dlink", 1));
    printf("dlink/../target.txt: %s\n", get("dlink/../target.txt"));
    symlink("b", "a");
    symlink("c", "b");
    symlink("target.txt", "c");
    printf("chain a->b->c->target: %s\n", get("a"));
    symlink("loop2", "loop1");
    symlink("loop1", "loop2");
    printf("loop: open %s, stat %s, lstat %s\n", res(open("loop1", O_RDONLY)), kind("loop1", 1), kind("loop1", 0));
    printf("O_NOFOLLOW on a link: %s, on a file: %s\n", res(open("link1", O_RDONLY | O_NOFOLLOW)),
           res(open("target.txt", O_RDONLY | O_NOFOLLOW)));
    mkdir("sub", 0755);
    symlink("../target.txt", "sub/up");
    printf("relative ../ target: %s\n", get("sub/up"));
    symlink("/nonexistent/x", "abs");
    printf("absolute dangling: stat %s, readlink %s\n", kind("abs", 1), link_of("abs"));
    printf("trailing slash: link to file %s, link to dir %s\n", kind("link1/", 1), kind("dlink/", 1));
    printf("lstat dlink/f.txt: %s\n", kind("dlink/f.txt", 0));
    printf("mkdir over a link: %s\n", res(mkdir("dlink", 0755)));
    printf("empty target: %s\n", res(symlink("", "empty")));

    printf("rename a link: %s, readlink new: %s, old: %s\n", res(rename("dlink", "dlink2")), link_of("dlink2"), kind("dlink", 0));
    printf("unlink a link: %s, link %s, target %s\n", res(unlink("link1")), kind("link1", 0), kind("target.txt", 0));
    printf("rmdir a link to a dir: %s\n", res(rmdir("dlink2")));

    // Directory listing types (sorted: Linux lists in hash order).
    DIR *dir = opendir(".");
    char *names[64];
    int n = 0;
    struct dirent *e;
    while ((e = readdir(dir)) && n < 64) {
        if (e->d_name[0] == '.' || !strcmp(e->d_name, "links")) continue;
        char *s = malloc(80);
        snprintf(s, 80, "%s:%s", e->d_name, e->d_type == DT_LNK ? "lnk" : e->d_type == DT_DIR ? "dir" : e->d_type == DT_REG ? "reg" : "?");
        names[n++] = s;
    }
    closedir(dir);
    qsort(names, n, sizeof names[0], cmp);
    printf("listing:");
    for (int i = 0; i < n; i++) printf(" %s", names[i]);
    printf("\n");
    return 0;
}

// mounts: path behavior across a mount point. The kernel mounts a second
// file system at /mnt; on Linux, a tmpfs is mounted at ./mnt. Each line
// prints what happened, so expected.txt comes from Linux. See ../NOTES.md.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *res(int r) {
    if (r >= 0) return "ok";
    switch (errno) {
    case ENOENT: return "ENOENT";
    case EXDEV: return "EXDEV";
    case EBUSY: return "EBUSY";
    case ENOTDIR: return "ENOTDIR";
    case EISDIR: return "EISDIR";
    case EEXIST: return "EEXIST";
    default: return "other";
    }
}

static void put(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    write(fd, text, strlen(text));
    close(fd);
}

static void get(const char *path, char *buf, size_t n) {
    int fd = open(path, O_RDONLY);
    ssize_t got = fd < 0 ? -1 : read(fd, buf, n - 1);
    buf[got < 0 ? 0 : got] = 0;
    if (fd >= 0) close(fd);
}

static int listed(const char *dir, const char *name) {
    DIR *d = opendir(dir);
    if (!d) return 0;
    struct dirent *e;
    int found = 0;
    while ((e = readdir(d))) found |= strcmp(e->d_name, name) == 0;
    closedir(d);
    return found;
}

int main(void) {
    char buf[64];
    struct stat top, mnt;
    put("top.txt", "on the root");
    put("mnt/a.txt", "on the mount");
    get("mnt/a.txt", buf, sizeof buf);
    printf("file on the mount: \"%s\"\n", buf);
    get("mnt/../top.txt", buf, sizeof buf);
    printf("mnt/../top.txt: \"%s\"\n", buf);
    stat(".", &top);
    stat("mnt", &mnt);
    printf("mount point is a directory: %s\n", S_ISDIR(mnt.st_mode) ? "yes" : "no");
    printf("different st_dev: %s\n", top.st_dev != mnt.st_dev ? "yes" : "no");
    printf("root lists mnt: %s\n", listed(".", "mnt") ? "yes" : "no");
    printf("mnt lists a.txt: %s, top.txt: %s\n", listed("mnt", "a.txt") ? "yes" : "no", listed("mnt", "top.txt") ? "yes" : "no");
    printf("rename root -> mount: %s\n", res(rename("top.txt", "mnt/top.txt")));
    printf("rename mount -> root: %s\n", res(rename("mnt/a.txt", "a.txt")));
    printf("rename within the mount: %s\n", res(rename("mnt/a.txt", "mnt/b.txt")));
    printf("mnt lists b.txt: %s, a.txt: %s\n", listed("mnt", "b.txt") ? "yes" : "no", listed("mnt", "a.txt") ? "yes" : "no");
    printf("rmdir the mount point: %s\n", res(rmdir("mnt")));
    printf("mkdir on the mount: %s, again: %s\n", res(mkdir("mnt/sub", 0755)), res(mkdir("mnt/sub", 0755)));
    printf("create mnt/sub/: %s\n", res(open("mnt/sub/", O_WRONLY | O_CREAT, 0644)));
    printf("open mnt/b.txt/: %s\n", res(open("mnt/b.txt/", O_RDONLY)));
    printf("unlink on the mount: %s, then stat: %s\n", res(unlink("mnt/b.txt")), res(stat("mnt/b.txt", &mnt)));
    rmdir("mnt/sub");
    unlink("top.txt");
    return 0;
}

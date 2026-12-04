// Reads every file under /in but /in/bin (directories in name order) and prints how
// many there are, their bytes and an FNV-1a hash over their paths and
// contents.
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static unsigned long files, bytes;
static unsigned long long fnv = 1469598103934665603ULL;

static void mix(const unsigned char *p, size_t n) {
    for (size_t i = 0; i < n; i++) fnv = (fnv ^ p[i]) * 1099511628211ULL;
}

static int walk(const char *dir) {
    DIR *d = opendir(dir);
    if (!d) {
        printf("sum: can't open %s\n", dir);
        return 1;
    }
    struct dirent *e;
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        char path[512];
        snprintf(path, sizeof path, "%s/%s", dir, e->d_name);
        if (!strcmp(path, "/in/bin")) continue; // itself: its bytes are the compiler's
        struct stat st;
        if (lstat(path, &st) < 0) return printf("sum: can't stat %s\n", path), 1;
        if (S_ISDIR(st.st_mode)) {
            if (walk(path)) return 1;
        } else if (S_ISREG(st.st_mode)) {
            int fd = open(path, O_RDONLY);
            if (fd < 0) return printf("sum: can't open %s\n", path), 1;
            mix((const unsigned char *)path, strlen(path));
            static unsigned char buf[65536];
            ssize_t n;
            while ((n = read(fd, buf, sizeof buf)) > 0) {
                mix(buf, n);
                bytes += n;
            }
            close(fd);
            files++;
        }
    }
    closedir(d);
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1) { // writes `argv[1]` instead
        int fd = open(argv[1], O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd < 0 || write(fd, "written\n", 8) != 8) return printf("sum: can't write %s\n", argv[1]), 1;
        return close(fd), 0;
    }
    if (walk("/in")) return 1;
    printf("sum: %lu files, %lu bytes, fnv %016llx\n", files, bytes, fnv);
    return 0;
}

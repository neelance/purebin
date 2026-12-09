// edgecases: Linux behaviors purebin got wrong, found by comparing it with
// gVisor and Starnix. Each line prints what the kernel actually did, so
// expected.txt comes from running this binary on a real Linux kernel (in a
// temporary directory: paths are relative). See ../NOTES.md.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <dirent.h>
#include <stdlib.h>
#include <sys/auxv.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

static const char *err(int e) {
    switch (e) {
    case 0: return "ok";
    case EPERM: return "EPERM";
    case ENOENT: return "ENOENT";
    case EBUSY: return "EBUSY";
    case ESPIPE: return "ESPIPE";
    case EPIPE: return "EPIPE";
    case EBADF: return "EBADF";
    case EAGAIN: return "EAGAIN";
    case EFAULT: return "EFAULT";
    case EEXIST: return "EEXIST";
    case ENOTDIR: return "ENOTDIR";
    case EISDIR: return "EISDIR";
    case EINVAL: return "EINVAL";
    case ENOSYS: return "ENOSYS";
    case ENAMETOOLONG: return "ENAMETOOLONG";
    case ENOTEMPTY: return "ENOTEMPTY";
    case ETIMEDOUT: return "ETIMEDOUT";
    default: return "other";
    }
}

/* Result of a raw syscall-style call: "ok" or the errno's name. */
static const char *res(long r) { return r < 0 ? err(errno) : "ok"; }

static long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void slurp(const char *path, char *buf, size_t n) {
    int fd = open(path, O_RDONLY);
    ssize_t got = read(fd, buf, n - 1);
    buf[got < 0 ? 0 : got] = 0;
    close(fd);
}

/* --- futex: condition variable broadcast (musl uses FUTEX_REQUEUE) --- */
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static int go_flag, waiting, woke;

static void *waiter(void *arg) {
    (void)arg;
    pthread_mutex_lock(&mu);
    waiting++;
    while (!go_flag) pthread_cond_wait(&cv, &mu);
    woke++;
    pthread_mutex_unlock(&mu);
    return 0;
}

static void cond_broadcast(void) {
    pthread_t t[4];
    for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, waiter, 0);
    for (;;) {
        pthread_mutex_lock(&mu);
        int w = waiting;
        pthread_mutex_unlock(&mu);
        if (w == 4) break;
        usleep(1000);
    }
    usleep(5000); // let all four reach pthread_cond_wait
    pthread_mutex_lock(&mu);
    go_flag = 1;
    pthread_cond_broadcast(&cv);
    pthread_mutex_unlock(&mu);
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    printf("cond broadcast: %d of 4 woke\n", woke);
}

/* --- futex: FUTEX_WAIT_BITSET with an absolute CLOCK_MONOTONIC deadline --- */
static void futex_bitset(void) {
    int word = 0;
    struct timespec dl;
    clock_gettime(CLOCK_MONOTONIC, &dl);
    long start = now_ms();
    dl.tv_nsec += 20 * 1000000;
    if (dl.tv_nsec >= 1000000000) { dl.tv_sec++; dl.tv_nsec -= 1000000000; }
    long r = syscall(SYS_futex, &word, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, &dl, 0, FUTEX_BITSET_MATCH_ANY);
    long waited = now_ms() - start;
    printf("futex wait_bitset timeout: %s, waited >= 20ms: %s, < 1s: %s\n", res(r), waited >= 20 ? "yes" : "no",
           waited < 1000 ? "yes" : "no");
    r = syscall(SYS_futex, &word, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 1, &dl, 0, FUTEX_BITSET_MATCH_ANY);
    printf("futex wait_bitset value mismatch: %s\n", res(r));
}

/* --- epoll --- */
static int efd_noise;
static void *noise(void *arg) {
    (void)arg;
    for (int i = 0; i < 60; i++) {
        uint64_t one = 1;
        write(efd_noise, &one, 8);
        usleep(5000);
    }
    return 0;
}

static void epoll_checks(void) {
    int ep = epoll_create1(0);
    int f = open("epollfile", O_RDWR | O_CREAT | O_TRUNC, 0644);
    struct epoll_event ev = {.events = EPOLLIN};
    long r = epoll_ctl(ep, EPOLL_CTL_ADD, f, &ev);
    printf("epoll_ctl on a regular file: %s\n", res(r));
    close(f);

    // Writes to an eventfd the epoll set doesn't watch must not extend the timeout.
    int watched = eventfd(0, EFD_NONBLOCK);
    efd_noise = eventfd(0, EFD_NONBLOCK);
    epoll_ctl(ep, EPOLL_CTL_ADD, watched, &ev);
    pthread_t t;
    pthread_create(&t, 0, noise, 0);
    usleep(1000);
    long start = now_ms();
    struct epoll_event out;
    int n = epoll_wait(ep, &out, 1, 50);
    long waited = now_ms() - start;
    printf("epoll_wait 50ms with unrelated eventfd writes: %d events, waited >= 50ms: %s, < 200ms: %s\n", n,
           waited >= 50 ? "yes" : "no", waited < 200 ? "yes" : "no");
    pthread_join(t, 0);

    // Edge-triggered: reported once per change, not while it stays ready.
    int et = eventfd(0, EFD_NONBLOCK), ep2 = epoll_create1(0);
    struct epoll_event eev = {.events = EPOLLIN | EPOLLET};
    epoll_ctl(ep2, EPOLL_CTL_ADD, et, &eev);
    uint64_t one = 1;
    write(et, &one, 8);
    int a = epoll_wait(ep2, &out, 1, 0), b = epoll_wait(ep2, &out, 1, 0);
    write(et, &one, 8);
    int c = epoll_wait(ep2, &out, 1, 0);
    printf("EPOLLET eventfd: after a write %d, again %d, after another write %d\n", a, b, c);
    // One-shot: reported once, then off until EPOLL_CTL_MOD.
    struct epoll_event oev = {.events = EPOLLIN | EPOLLONESHOT};
    epoll_ctl(ep2, EPOLL_CTL_DEL, et, 0);
    epoll_ctl(ep2, EPOLL_CTL_ADD, et, &oev);
    a = epoll_wait(ep2, &out, 1, 0);
    write(et, &one, 8);
    b = epoll_wait(ep2, &out, 1, 0);
    epoll_ctl(ep2, EPOLL_CTL_MOD, et, &oev);
    c = epoll_wait(ep2, &out, 1, 0);
    printf("EPOLLONESHOT eventfd: first %d, after a write %d, after EPOLL_CTL_MOD %d\n", a, b, c);
}

/* --- memory --- */
static void mem_checks(void) {
    long page = 4096;
    char *p = mmap(0, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    p[0] = 'x';
    void *q = mmap(p, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    printf("mmap MAP_FIXED_NOREPLACE over a mapping: %s, old byte kept: %s\n", q == MAP_FAILED ? err(errno) : "ok",
           p[0] == 'x' ? "yes" : "no");

    uintptr_t cur = syscall(SYS_brk, 0);
    uintptr_t base = (cur + page - 1) & ~(page - 1);
    uintptr_t top = base + 3 * page;
    syscall(SYS_brk, top);
    memset((void *)base, 0xaa, 3 * page);
    syscall(SYS_brk, base);
    syscall(SYS_brk, top);
    int zero = 1;
    for (char *c = (char *)base; c < (char *)top; c++)
        if (*c) zero = 0;
    printf("brk shrink then grow: new pages zeroed: %s\n", zero ? "yes" : "no");
}

/* --- read/write --- */
static void io_checks(void) {
    char buf[64];
    int f = open("io.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    struct iovec iov[2] = {{"hello", 5}, {(void *)8, 5}};
    long r = writev(f, iov, 2);
    slurp("io.txt", buf, sizeof buf);
    printf("writev with a bad second buffer: returned %ld (%s), file \"%s\"\n", r, r < 0 ? err(errno) : "ok", buf);

    char a[3];
    struct iovec riov[2] = {{a, 3}, {(void *)8, 5}};
    lseek(f, 0, SEEK_SET);
    r = readv(f, riov, 2);
    printf("readv with a bad second buffer: returned %ld (%s)\n", r, r < 0 ? err(errno) : "ok");

    printf("pread negative offset: %s\n", res(pread(f, buf, 1, -1)));
    printf("pwrite negative offset: %s\n", res(pwrite(f, "z", 1, -1)));
    printf("read bad fd and bad buffer: %s\n", res(read(-1, (void *)8, 5)));
    printf("write bad fd and bad buffer: %s\n", res(write(-1, (void *)8, 5)));
    close(f);

    f = open("append.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    write(f, "abc", 3);
    lseek(f, 0, SEEK_SET);
    r = fcntl(f, F_SETFL, O_APPEND);
    write(f, "de", 2);
    int fl = fcntl(f, F_GETFL);
    slurp("append.txt", buf, sizeof buf);
    printf("F_SETFL O_APPEND: %s, F_GETFL has O_APPEND: %s, file \"%s\"\n", res(r), (fl & O_APPEND) ? "yes" : "no", buf);
    pwrite(f, "XY", 2, 0);
    slurp("append.txt", buf, sizeof buf);
    printf("pwrite at 0 on an O_APPEND fd: file \"%s\"\n", buf);
    close(f);
}

/* --- paths and stat --- */
static void path_checks(void) {
    int f = open("plain.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    close(f);
    printf("open existing file with trailing slash: %s\n", res(open("plain.txt/", O_RDONLY)));
    printf("create with trailing slash: %s\n", res(open("fresh/", O_WRONLY | O_CREAT, 0644)));
    printf("stat with trailing slash: ");
    struct stat st;
    printf("%s\n", res(stat("plain.txt/", &st)));

    static char longpath[5000];
    longpath[0] = 'a';
    memset(longpath + 1, 'a', sizeof longpath - 2);
    printf("open 5000-byte path: %s\n", res(open(longpath, O_RDONLY)));
    static char longname[302];
    longname[0] = 'b';
    memset(longname + 1, 'b', 300);
    printf("open 300-byte name: %s\n", res(open(longname, O_WRONLY | O_CREAT, 0644)));
    // Paths longer than 255 bytes whose names are each at most 255.
    static char deep[1024];
    char seg[256];
    memset(seg, 'c', 200);
    seg[200] = 0;
    strcpy(deep, seg);
    for (int i = 0; i < 3; i++) {
        mkdir(deep, 0755);
        strcat(deep, "/");
        strcat(deep, seg);
    }
    printf("mkdir at %zu bytes: %s\n", strlen(deep), res(mkdir(deep, 0755)));
    strcat(deep, "/f.txt");
    f = open(deep, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    printf("create at %zu bytes: %s\n", strlen(deep), res(f));
    write(f, "deep\n", 5);
    close(f);
    char back[8] = {0};
    f = open(deep, O_RDONLY);
    read(f, back, sizeof back - 1);
    close(f);
    printf("read back: %s", back);
    printf("stat: %s, size %ld\n", res(stat(deep, &st)), (long)st.st_size);
    memset(seg, 'd', 255);
    seg[255] = 0;
    printf("create 255-byte name: %s\n", res(f = open(seg, O_WRONLY | O_CREAT, 0644)));
    close(f);

    f = open("gone.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    fstat(f, &st);
    int before = st.st_nlink;
    unlink("gone.txt");
    fstat(f, &st);
    printf("st_nlink before/after unlink while open: %d/%d\n", before, (int)st.st_nlink);
    close(f);
}

/* --- directories --- */
static int cmp_str(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

/* Names in the directory, sorted (Linux lists in hash order), dirs with '/'. */
static void list_dir(const char *label, DIR *d) {
    static char names[16][32];
    char *sorted[16];
    int n = 0;
    struct dirent *e;
    while ((e = readdir(d)) && n < 16) {
        snprintf(names[n], sizeof names[n], "%s%s", e->d_name, e->d_type == DT_DIR ? "/" : "");
        sorted[n] = names[n];
        n++;
    }
    qsort(sorted, n, sizeof *sorted, cmp_str);
    printf("%s:", label);
    for (int i = 0; i < n; i++) printf(" %s", sorted[i]);
    printf("\n");
}

static void dir_checks(void) {
    struct stat st;
    const char *first = res(mkdir("d", 0755));
    printf("mkdir: %s, again: %s\n", first, res(mkdir("d", 0755)));
    close(open("d/f1", O_WRONLY | O_CREAT, 0644));
    printf("mkdir d/sub: %s\n", res(mkdir("d/sub", 0755)));
    int r = stat("d", &st);
    printf("stat dir: %s, S_ISDIR: %s; with trailing slash: %s\n", res(r), S_ISDIR(st.st_mode) ? "yes" : "no",
           res(stat("d/", &st)));
    r = stat(".", &st);
    printf("stat .: %s, S_ISDIR: %s\n", res(r), S_ISDIR(st.st_mode) ? "yes" : "no");
    printf("stat through a file (d/f1/x): %s\n", res(stat("d/f1/x", &st)));
    printf("open dir for writing: %s\n", res(open("d", O_WRONLY)));
    printf("open file with O_DIRECTORY: %s\n", res(open("d/f1", O_RDONLY | O_DIRECTORY)));
    int fd = open("d", O_RDONLY);
    char c;
    printf("read a dir fd: %s\n", res(read(fd, &c, 1)));
    char small[10];
    printf("getdents64 into 10 bytes: %s\n", res(syscall(SYS_getdents64, fd, small, sizeof small)));
    close(fd);

    DIR *d = opendir("d");
    list_dir("list d", d);
    rewinddir(d);
    list_dir("list d after rewinddir", d);
    closedir(d);

    printf("rmdir non-empty: %s\n", res(rmdir("d")));
    printf("unlink a dir: %s\n", res(unlink("d/sub")));
    printf("rmdir a file: %s\n", res(rmdir("d/f1")));
    unlink("d/f1");
    first = res(rmdir("d/sub"));
    printf("rmdir d/sub: %s, rmdir d: %s\n", first, res(rmdir("d")));
    printf("stat removed dir: %s\n", res(stat("d", &st)));
}

/* --- descriptors: dup, dup3, F_DUPFD, close-on-exec --- */
static void fd_checks(void) {
    char buf[16] = {0}, s[16], t[16];
    int a = open("dup.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    int b = dup(a);
    write(a, "abc", 3);
    printf("dup shares the offset: %s\n", lseek(b, 0, SEEK_CUR) == 3 ? "yes" : "no");
    printf("dup is the lowest free fd: %s\n", b == a + 1 ? "yes" : "no");
    printf("F_GETFD after dup: %d\n", fcntl(b, F_GETFD));
    close(a);
    lseek(b, 0, SEEK_SET);
    ssize_t n = read(b, buf, sizeof buf - 1);
    printf("read through the dup after closing the original: \"%.*s\"\n", (int)(n < 0 ? 0 : n), buf);

    printf("dup3 to itself: %s\n", res(dup3(b, b, 0)));
    printf("dup3 with bad flags: %s\n", res(dup3(b, 100, O_APPEND)));
    printf("dup3 from a bad fd: %s\n", res(dup3(-1, 100, 0)));
    int c = dup3(b, 100, O_CLOEXEC);
    printf("dup3 to 100 with O_CLOEXEC: %d, F_GETFD %d\n", c, fcntl(100, F_GETFD));
    int other = open("other.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    dup3(b, other, 0); /* closes other.txt silently */
    write(other, "XY", 2);
    slurp("dup.txt", s, sizeof s);
    slurp("other.txt", t, sizeof t);
    printf("dup3 onto an open fd: dup.txt \"%s\", other.txt \"%s\"\n", s, t);
    printf("dup2 to itself: %s\n", dup2(b, b) == b ? "ok" : err(errno));
    int d = fcntl(b, F_DUPFD, 50);
    printf("F_DUPFD from 50: %d, F_GETFD %d\n", d, fcntl(d, F_GETFD));
    int e = fcntl(b, F_DUPFD_CLOEXEC, 50);
    printf("F_DUPFD_CLOEXEC from 50: %d, F_GETFD %d\n", e, fcntl(e, F_GETFD));
    int g = open("dup.txt", O_RDONLY | O_CLOEXEC);
    int h = open("dup.txt", O_RDONLY);
    printf("F_GETFD after open with and without O_CLOEXEC: %d %d\n", fcntl(g, F_GETFD), fcntl(h, F_GETFD));
    printf("close: %s, again: %s\n", res(close(c)), res(close(c)));
    fflush(stdout);
    int out = dup(1);
    write(out, "written through dup(1)\n", 23);
    close(out);
    close(b); close(other); close(d); close(e); close(g); close(h);
}

/* Found comparing again (2026-11-23). */
static void more_checks(void) {
    printf("dup3(bad, bad): %s\n", res(dup3(77, 77, 0)));
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN};
    printf("epoll watching itself: %s\n", res(epoll_ctl(ep, EPOLL_CTL_ADD, ep, &ev)));
    close(ep);
    printf("rename /: %s\n", res(rename("/", "elsewhere")));

    // brk (raw: musl's sbrk only reports the break): shrinking and
    // growing again gives zeroed whole pages.
    char *top = (char *)syscall(SYS_brk, 0);
    char *end = top + 3 * 4096;
    int grew = (char *)syscall(SYS_brk, end) == end;
    memset(top, 0x5a, end - top);
    syscall(SYS_brk, top);
    syscall(SYS_brk, end);
    char *page = (char *)(((uintptr_t)top + 4095) & ~(uintptr_t)4095);
    int zero = 1;
    for (char *c = page; c < end; c++) zero &= *c == 0;
    printf("brk grown: %s, shrunk and grown again: whole pages zeroed: %s\n", grew ? "yes" : "no", zero ? "yes" : "no");
    syscall(SYS_brk, top);
}

static int efd_blocking;
static void *poke_later(void *arg) {
    usleep(10000);
    uint64_t v = 5;
    write(efd_blocking, &v, 8);
    return 0;
}

/* The descriptor layer: access modes, offsets, flags shared by dup, blocking. */
static void open_file_checks(void) {
    signal(SIGPIPE, SIG_IGN); /* Linux would end the program at the EPIPE below */
    int p[2];
    pipe2(p, 0);
    printf("lseek on a pipe: %s, pread: %s\n", res(lseek(p[0], 0, SEEK_SET)), res(pread(p[0], (char[1]){0}, 1, 0)));
    printf("write to a pipe's read end: %s, read from its write end: %s\n", res(write(p[0], "x", 1)), res(read(p[1], (char[1]){0}, 1)));
    int d = dup(p[0]);
    fcntl(d, F_SETFL, O_NONBLOCK);
    printf("O_NONBLOCK set through a dup: read %s\n", res(read(p[0], (char[1]){0}, 1)));
    close(d);

    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN | EPOLLOUT}, out;
    epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &ev);
    close(p[1]);
    int n = epoll_wait(ep, &out, 1, 0);
    printf("pipe read end, writer closed: %d event(s) %#x\n", n, n > 0 ? out.events : 0);
    close(p[0]);
    pipe2(p, 0);
    epoll_ctl(ep, EPOLL_CTL_ADD, p[1], &ev);
    close(p[0]);
    n = epoll_wait(ep, &out, 1, 0);
    printf("pipe write end, reader closed: %d event(s) %#x\n", n, n > 0 ? out.events : 0);
    printf("zero-length write without a reader: %s, one byte: %s\n", res(write(p[1], "", 0)), res(write(p[1], "x", 1)));
    close(p[1]);
    close(ep);

    int f = open("flags.txt", O_RDWR | O_CREAT | O_TRUNC, 0644);
    write(f, "abc", 3);
    lseek(f, 0, SEEK_SET);
    fcntl(f, F_SETFL, O_APPEND | O_NONBLOCK);
    int fl = fcntl(f, F_GETFL);
    write(f, "X", 1);
    printf("F_SETFL O_APPEND|O_NONBLOCK on a file: rdwr %s append %s nonblock %s; write lands at the end, offset %ld\n",
           (fl & O_ACCMODE) == O_RDWR ? "yes" : "no", fl & O_APPEND ? "yes" : "no", fl & O_NONBLOCK ? "yes" : "no",
           (long)lseek(f, 0, SEEK_CUR));
    close(f);
    int r = open("flags.txt", O_RDONLY), w = open("flags.txt", O_WRONLY);
    printf("write to O_RDONLY: %s, read from O_WRONLY: %s, ftruncate O_RDONLY: %s\n", res(write(r, "x", 1)),
           res(read(w, (char[1]){0}, 1)), res(ftruncate(r, 0)));
    close(r);
    close(w);

    efd_blocking = eventfd(0, 0);
    pthread_t t;
    pthread_create(&t, 0, poke_later, 0);
    uint64_t v = 0;
    long got = read(efd_blocking, &v, 8);
    printf("blocking eventfd read: %ld bytes, value %llu\n", got, (unsigned long long)v);
    pthread_join(t, 0);
    close(efd_blocking);
}

// clock_nanosleep returns the error (not -1 and errno). A negative time
// is EINVAL also when it's absolute (it's before boot, not far ahead).
static void time_checks(void) {
    struct timespec neg_sec = {-1, 0}, neg_nsec = {0, -1};
    printf("clock_nanosleep TIMER_ABSTIME, negative seconds: %s, negative nanoseconds: %s\n",
           err(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &neg_sec, NULL)),
           err(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &neg_nsec, NULL)));
}

/* --- vDSO: libc's clock_gettime there agrees with the syscall --- */
static long long ts_ns(struct timespec t) { return t.tv_sec * 1000000000LL + t.tv_nsec; }

static void vdso_checks(void) {
    struct timespec a, b, c, ra, rb;
    clock_gettime(CLOCK_MONOTONIC, &a);
    syscall(SYS_clock_gettime, CLOCK_MONOTONIC, &b);
    clock_gettime(CLOCK_MONOTONIC, &c);
    clock_getres(CLOCK_MONOTONIC, &ra);
    syscall(SYS_clock_getres, CLOCK_MONOTONIC, &rb);
    printf("vdso: %s; CLOCK_MONOTONIC from it and the syscall in order: %s; same resolution: %s\n",
           getauxval(AT_SYSINFO_EHDR) ? "mapped" : "none",
           ts_ns(a) <= ts_ns(b) && ts_ns(b) <= ts_ns(c) ? "yes" : "no",
           ts_ns(ra) == ts_ns(rb) ? "yes" : "no");
}

/* Many separate mappings (a page apart, so none merge): each is made, or
 * fails with ENOMEM at the kernel's limit (Linux's map count), and the
 * process goes on. Last: the mappings stay. */
static void many_mappings(void) {
    long page = 4096;
    char *base = mmap(0, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    base += 1L << 30; // past where the program's own mappings grow
    int ok = 1, failed = 0;
    for (int i = 0; i < 200; i++) {
        char *want = base + 2 * i * page;
        char *p = mmap(want, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
        if (p == MAP_FAILED) {
            if (errno != ENOMEM) ok = 0;
            failed = 1;
        } else {
            if (failed || p != want) ok = 0; // none made after a failure
            p[0] = 1;
        }
    }
    printf("200 separate mappings: each made, or ENOMEM from then on: %s\n", ok ? "yes" : "no");
}

int main(void) {
    cond_broadcast();
    futex_bitset();
    epoll_checks();
    mem_checks();
    io_checks();
    path_checks();
    dir_checks();
    fd_checks();
    more_checks();
    open_file_checks();
    time_checks();
    vdso_checks();
    many_mappings();
    return 0;
}

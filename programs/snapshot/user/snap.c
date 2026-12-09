// A tool whose executions continue a snapshot (`Tool::snapshot`): its
// startup reads /in/config and starts a helper thread that waits in
// epoll_wait on an eventfd; then the main thread reads its run's entry
// from descriptor 3 (the snapshot point), hands it to the helper through
// the eventfd, and the helper writes /out/<entry> with a byte the startup
// wrote to a pipe. A second helper computes meanwhile, spinning until the
// main thread has its entry: at the snapshot point it runs on another core,
// so taking the snapshot waits for it to leave that core.
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/stat.h>
#include <unistd.h>

static int efd, ep, pipefd[2];
static char config[16], entry[64];
static int go, stopped;

static void *spinner(void *arg) {
    (void)arg;
    while (!__atomic_load_n(&go, __ATOMIC_ACQUIRE)) {
    }
    __atomic_store_n(&stopped, 1, __ATOMIC_RELEASE);
    return 0;
}

static void *helper(void *arg) {
    (void)arg;
    struct epoll_event ev;
    while (epoll_wait(ep, &ev, 1, -1) != 1) {
    }
    uint64_t n;
    read(efd, &n, sizeof n);
    char byte = '?';
    read(pipefd[0], &byte, 1);
    mkdir("/out", 0755);
    char path[96];
    snprintf(path, sizeof path, "/out/%s", entry);
    FILE *f = fopen(path, "w");
    fprintf(f, "%s: config %s, from the helper thread, pipe %c, spinner %s\n", entry, config, byte,
            __atomic_load_n(&stopped, __ATOMIC_ACQUIRE) ? "stopped" : "still spinning");
    fclose(f);
    return 0;
}

int main(void) {
    int fd = open("/in/config", O_RDONLY);
    ssize_t n = read(fd, config, sizeof config - 1);
    close(fd);
    config[n > 0 ? n : 0] = 0;
    efd = eventfd(0, 0);
    ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.fd = efd};
    epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev);
    pipe(pipefd);
    write(pipefd[1], "p", 1); // read after the snapshot
    pthread_t t, s;
    pthread_create(&t, 0, helper, 0);
    pthread_create(&s, 0, spinner, 0);
    usleep(10000); // the helper waits in epoll_wait at the snapshot
    n = read(3, entry, sizeof entry - 1);
    entry[n > 0 ? n : 0] = 0;
    __atomic_store_n(&go, 1, __ATOMIC_RELEASE);
    pthread_join(s, 0);
    uint64_t one = 1;
    write(efd, &one, sizeof one);
    pthread_join(t, 0);
    return 0;
}

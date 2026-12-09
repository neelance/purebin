// Starts a child with posix_spawn (vfork + exec), its stdout a pipe;
// reads what it wrote, waits for it. Then an exec the harness refuses,
// and fork: the child changes its copy of memory, talks with the parent
// over a socketpair, then execs; the parent waits with waitid. Last, a
// SIGCHLD handler that writes to a pipe (as libuv's does): a forked child
// killed, the parent's read of that pipe answered by the handler. And a
// forked child that crashes: killed by SIGSEGV, the parent goes on.
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int sigpipe[2];
static volatile int sigchld;

static void on_sigchld(int sig) {
    sigchld++;
    char c = (char)sig;
    write(sigpipe[1], &c, 1);
}

int main(void) {
    int p[2];
    if (pipe2(p, O_CLOEXEC) != 0) { perror("pipe2"); return 1; }
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, p[1], 1);
    char *argv[] = {"child", "hello from the parent", NULL};
    char *envp[] = {"GREETING=hi", NULL};
    pid_t pid;
    int r = posix_spawn(&pid, "/usr/bin/child", &fa, NULL, argv, envp);
    if (r != 0) { printf("posix_spawn: %s\n", strerror(r)); return 1; }
    close(p[1]);
    printf("parent %d started child %d (its parent: me? %s)\n", getpid(), pid, pid != getpid() ? "yes" : "no");
    char buf[256];
    size_t n = 0;
    ssize_t got;
    while ((got = read(p[0], buf + n, sizeof buf - 1 - n)) > 0) n += got;
    buf[n] = 0;
    printf("child wrote: %s", buf);
    int st;
    pid_t w = waitpid(pid, &st, 0);
    printf("waitpid: %s, exited %d, code %d\n", w == pid ? "that child" : "other", WIFEXITED(st), WEXITSTATUS(st));
    printf("waitpid again: %s\n", waitpid(-1, &st, 0) < 0 && errno == ECHILD ? "ECHILD" : "?");

    r = posix_spawn(&pid, "/usr/bin/nope", NULL, NULL, argv, envp);
    printf("posix_spawn /usr/bin/nope: %s\n", strerror(r));

    static volatile int shared = 1;
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv) != 0) { perror("socketpair"); return 1; }
    fflush(stdout);
    pid = fork();
    if (pid < 0) { perror("fork"); return 1; }
    if (pid == 0) {
        shared = 2;
        char ping[5] = {0};
        if (read(sv[1], ping, 4) == 4 && strcmp(ping, "ping") == 0) write(sv[1], "pong", 4);
        char *fargv[] = {"child", shared == 2 ? "forked, my copy changed" : "?", NULL};
        execve("/usr/bin/child", fargv, envp);
        _exit(127);
    }
    close(sv[1]);
    write(sv[0], "ping", 4);
    char pong[8] = {0};
    n = 0;
    while ((got = read(sv[0], pong + n, sizeof pong - 1 - n)) > 0) n += got; // to end of file: the child exec'd (cloexec)
    printf("socketpair: the child answered %s\n", pong);
    siginfo_t info;
    if (waitid(P_PID, pid, &info, WEXITED | WNOWAIT) != 0) { perror("waitid"); return 1; }
    printf("waitid (WNOWAIT): pid %s, %s, code %d\n", info.si_pid == pid ? "that child" : "other", info.si_code == CLD_EXITED ? "exited" : "?", info.si_status);
    if (waitid(P_ALL, 0, &info, WEXITED) != 0) { perror("waitid"); return 1; }
    printf("waitid: reaped %s; again: %s\n", info.si_pid == pid ? "it" : "other", waitid(P_ALL, 0, &info, WEXITED) < 0 && errno == ECHILD ? "ECHILD" : "?");
    printf("fork: my copy is still %d\n", shared);

    if (pipe2(sigpipe, O_CLOEXEC) != 0) { perror("pipe2"); return 1; }
    struct sigaction sa = {0};
    sa.sa_handler = on_sigchld;
    sa.sa_flags = SA_RESTART;
    if (sigaction(SIGCHLD, &sa, NULL) != 0) { perror("sigaction"); return 1; }
    pid = fork();
    if (pid < 0) { perror("fork"); return 1; }
    if (pid == 0) {
        char c;
        read(sigpipe[0], &c, 1); // nothing comes: it waits to be killed
        _exit(0);
    }
    if (kill(pid, SIGKILL) != 0) { perror("kill"); return 1; }
    char c = 0;
    if (read(sigpipe[0], &c, 1) != 1) { perror("read"); return 1; }
    printf("kill: the handler ran %d time(s), wrote signal %d\n", sigchld, c);
    w = waitpid(pid, &st, 0);
    printf("waitpid: %s, killed %d, signal %d\n", w == pid ? "that child" : "other", WIFSIGNALED(st), WTERMSIG(st));

    pid = fork();
    if (pid < 0) { perror("fork"); return 1; }
    if (pid == 0) {
        *(volatile int *)0 = 1; // a crash
        _exit(0);
    }
    w = waitpid(pid, &st, 0);
    printf("a child that crashed: %s, killed %d, signal %d\n", w == pid ? "that child" : "other", WIFSIGNALED(st), WTERMSIG(st));
    return 0;
}

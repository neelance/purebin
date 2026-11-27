// Goes to /src and starts the reader there (posix_spawn: vfork + exec),
// then waits for it. It reads nothing of /src itself.
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    if (chdir("/src") != 0) { perror("chdir"); return 1; }
    char *argv[] = {"reader", NULL};
    char *envp[] = {NULL};
    pid_t pid;
    int r = posix_spawn(&pid, "/usr/bin/reader", NULL, NULL, argv, envp);
    if (r != 0) { printf("posix_spawn: %s\n", strerror(r)); return 1; }
    int st;
    waitpid(pid, &st, 0);
    printf("parent: reader exited with %d\n", WEXITSTATUS(st));
    return 0;
}

// Starts the writer (posix_spawn: vfork + exec) and waits for it: how
// did it end?
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>

int main(void) {
    char *argv[] = {"writer", NULL};
    char *envp[] = {NULL};
    pid_t pid;
    int r = posix_spawn(&pid, "/usr/bin/writer", NULL, NULL, argv, envp);
    if (r != 0) { printf("posix_spawn: %s\n", strerror(r)); return 1; }
    int st;
    if (waitpid(pid, &st, 0) != pid) { perror("waitpid"); return 1; }
    if (WIFEXITED(st)) printf("parent: writer exited with %d\n", WEXITSTATUS(st));
    if (WIFSIGNALED(st)) printf("parent: writer was killed (signal %d)\n", WTERMSIG(st));
    return 0;
}

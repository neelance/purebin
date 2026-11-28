// Starts itself as a child (posix_spawn: vfork, then execve) 100 times,
// waiting for each; calls sync() after the 10th and the 100th, which the
// harness answers by measuring the kernel's memory. The child exits at once.
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) return 0;
    for (int i = 1; i <= 100; i++) {
        pid_t pid;
        char *args[] = {"spawner", "child", 0};
        if (posix_spawn(&pid, "/bin/spawner", 0, 0, args, environ) != 0) return 1;
        int status;
        if (waitpid(pid, &status, 0) != pid || status != 0) return 2;
        if (i == 10 || i == 100) sync();
    }
    return 0;
}

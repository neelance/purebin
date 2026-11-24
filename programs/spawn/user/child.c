// Prints its arguments, an environment variable and whether its parent
// is the one that started it, then exits with 3.
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
    printf("child %d of %d: %s, GREETING=%s\n", getpid(), getppid(), argc > 1 ? argv[1] : "-", getenv("GREETING"));
    return 3;
}

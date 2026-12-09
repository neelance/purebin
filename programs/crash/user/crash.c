// With the argument "crash", a null write: the process is killed by
// SIGSEGV. Without, it exits 0.
#include <string.h>

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "crash") == 0) *(volatile int *)0 = 1;
    return 0;
}

// Prints argv[1] and exits with argv[2] (0 if not given).
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    puts(argc > 1 ? argv[1] : "");
    return argc > 2 ? atoi(argv[2]) : 0;
}

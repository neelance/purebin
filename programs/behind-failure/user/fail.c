// The tool "fail": writes /out/made.txt, then exits 2 (a failed run: its
// output isn't ready).
#include <stdio.h>

int main(void) {
    FILE *f = fopen("/out/made.txt", "w");
    fputs("made\n", f);
    fclose(f);
    return 2;
}

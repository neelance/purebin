// wc: counts lines, words and bytes on stdin, plus an FNV-1a hash of the
// bytes, so a test can tell the data arrived intact and in order.
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>

int main(void) {
    unsigned char buf[4096];
    unsigned long lines = 0, words = 0, bytes = 0;
    uint32_t hash = 2166136261u;
    int in_word = 0;
    ssize_t n;
    while ((n = read(0, buf, sizeof buf)) > 0) {
        for (ssize_t i = 0; i < n; i++) {
            unsigned char c = buf[i];
            hash = (hash ^ c) * 16777619u;
            if (c == '\n') lines++;
            int space = c == ' ' || c == '\n' || c == '\t';
            if (!space && !in_word) words++;
            in_word = !space;
        }
        bytes += n;
    }
    printf("%lu lines, %lu words, %lu bytes, fnv1a %08x\n", lines, words, bytes, hash);
    return n < 0 ? 1 : 0;
}

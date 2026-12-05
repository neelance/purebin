// Reads /src/make.txt (its input), then writes /out/big.bin (1.5 MiB:
// byte i is i % 251) and /out/small.txt.
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

static unsigned char big[1536 << 10];

int main(void) {
    char seed[64];
    int fd = open("/src/make.txt", O_RDONLY);
    if (fd < 0 || read(fd, seed, sizeof seed) < 0) return printf("make: can't read /src/make.txt\n"), 1;
    close(fd);
    for (size_t i = 0; i < sizeof big; i++) big[i] = (unsigned char)(i % 251);
    if (mkdir("/out", 0755) < 0) return printf("make: can't make /out\n"), 1;
    fd = open("/out/big.bin", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || write(fd, big, sizeof big) != sizeof big) return printf("make: can't write /out/big.bin\n"), 1;
    close(fd);
    fd = open("/out/small.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || write(fd, "small\n", 6) != 6) return printf("make: can't write /out/small.txt\n"), 1;
    return close(fd), 0;
}

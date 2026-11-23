// A tiny HTTP client: GET http://127.0.0.1:<port><path> (default 8080 and
// "/") and print the status line and the body (not the other headers:
// Date changes).
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv) {
    int port = argc > 1 ? atoi(argv[1]) : 8080;
    const char *path = argc > 2 ? argv[2] : "/";
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, "127.0.0.1", &a.sin_addr);
    if (connect(fd, (struct sockaddr *)&a, sizeof a) < 0) {
        printf("fetch: connect: %s\n", strerror(errno));
        return 1;
    }
    char req[512];
    int req_len = snprintf(req, sizeof req, "GET %s HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n", path);
    write(fd, req, req_len);
    static char buf[65536];
    size_t len = 0;
    ssize_t n;
    while ((n = read(fd, buf + len, sizeof buf - 1 - len)) > 0) len += n; // until the server closes
    buf[len] = 0;
    char *eol = strstr(buf, "\r\n");
    char *body = strstr(buf, "\r\n\r\n");
    if (!eol || !body) {
        printf("fetch: bad response (%zu bytes)\n", len);
        return 1;
    }
    body += 4;
    size_t body_len = strlen(body);
    printf("fetch: %.*s: %s%s", (int)(eol - buf), buf, body, body_len > 0 && body[body_len - 1] == '\n' ? "" : "\n");
    return 0;
}

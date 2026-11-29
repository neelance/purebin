// TCP over loopback in one process: binding, refused and in-use ports,
// listen/connect/accept, addresses, epoll readiness, data both ways,
// shutdown, close, non-blocking calls, socket options, a bigger transfer.
// Prints what happened, so the output can be compared with Linux.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static struct sockaddr_in addr(const char *ip, int port) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, ip, &a.sin_addr);
    return a;
}

static void result(const char *what, int r) {
    printf("%s: %s\n", what, r < 0 ? strerror(errno) : "ok");
}

static int port_of(int fd, int peer) {
    struct sockaddr_in a;
    socklen_t len = sizeof a;
    if ((peer ? getpeername(fd, (struct sockaddr *)&a, &len) : getsockname(fd, (struct sockaddr *)&a, &len)) < 0) return -errno;
    return ntohs(a.sin_port);
}

static void show_addr(const char *what, int fd, int peer) {
    struct sockaddr_in a;
    socklen_t len = sizeof a;
    int r = peer ? getpeername(fd, (struct sockaddr *)&a, &len) : getsockname(fd, (struct sockaddr *)&a, &len);
    if (r < 0) {
        printf("%s: %s\n", what, strerror(errno));
        return;
    }
    char ip[16];
    inet_ntop(AF_INET, &a.sin_addr, ip, sizeof ip);
    int port = ntohs(a.sin_port);
    if (port >= 32768 && port <= 60999)
        printf("%s: %s, an ephemeral port (len %u)\n", what, ip, len);
    else
        printf("%s: %s:%d (len %u)\n", what, ip, port, len);
}

static void show_events(const char *what, int ep) {
    struct epoll_event ev[4];
    int n = epoll_wait(ep, ev, 4, 0);
    printf("%s: %d ready", what, n);
    for (int i = 0; i < n; i++) printf(" [fd %d:%s%s%s%s]", ev[i].data.fd, ev[i].events & EPOLLIN ? " IN" : "", ev[i].events & EPOLLOUT ? " OUT" : "",
                                       ev[i].events & EPOLLRDHUP ? " RDHUP" : "", ev[i].events & EPOLLHUP ? " HUP" : "");
    printf("\n");
}

static void watch(int ep, int fd, unsigned events) {
    struct epoll_event ev = {.events = events, .data.fd = fd};
    epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev);
}

static int get_int(int fd, int level, int name) {
    int v = -1;
    socklen_t len = sizeof v;
    if (getsockopt(fd, level, name, &v, &len) < 0) return -errno;
    return v;
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    char buf[64];
    struct sockaddr_in a;

    int srv = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct stat st;
    fstat(srv, &st);
    struct stat st2;
    fstat(srv, &st2);
    printf("socket: fd %d, a socket: %s, same inode at each fstat: %s\n", srv, S_ISSOCK(st.st_mode) ? "yes" : "no",
           st.st_ino == st2.st_ino ? "yes" : "no");
    show_addr("unbound getsockname", srv, 0);
    int one = 1;
    result("setsockopt SO_REUSEADDR", setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one));
    printf("SO_REUSEADDR: %d, SO_TYPE: %d, SO_ERROR: %d, SO_ACCEPTCONN: %d\n", get_int(srv, SOL_SOCKET, SO_REUSEADDR),
           get_int(srv, SOL_SOCKET, SO_TYPE), get_int(srv, SOL_SOCKET, SO_ERROR), get_int(srv, SOL_SOCKET, SO_ACCEPTCONN));
    a = addr("10.1.2.3", 8080);
    result("bind 10.1.2.3:8080", bind(srv, (struct sockaddr *)&a, sizeof a));
    a = addr("127.0.0.1", 8080);
    result("bind 127.0.0.1:8080", bind(srv, (struct sockaddr *)&a, sizeof a));
    int other = socket(AF_INET, SOCK_STREAM, 0);
    a = addr("0.0.0.0", 8080);
    result("bind 0.0.0.0:8080 again", bind(other, (struct sockaddr *)&a, sizeof a));
    a = addr("127.0.0.1", 8081);
    result("connect to 8081 (nobody listens)", connect(other, (struct sockaddr *)&a, sizeof a));
    close(other);
    result("listen", listen(srv, 16));
    show_addr("listening getsockname", srv, 0);
    printf("SO_ACCEPTCONN: %d\n", get_int(srv, SOL_SOCKET, SO_ACCEPTCONN));
    result("read from the listener", read(srv, buf, sizeof buf));

    fcntl(srv, F_SETFL, O_NONBLOCK);
    result("accept4 with none waiting (non-blocking)", accept4(srv, NULL, NULL, 0));
    int ep = epoll_create1(EPOLL_CLOEXEC);
    watch(ep, srv, EPOLLIN);
    show_events("epoll, nothing waiting", ep);

    int cli = socket(AF_INET, SOCK_STREAM, 0);
    result("read before connecting", read(cli, buf, sizeof buf));
    show_addr("getpeername before connecting", cli, 1);
    a = addr("127.0.0.1", 8080);
    result("connect to 8080", connect(cli, (struct sockaddr *)&a, sizeof a));
    result("connect again", connect(cli, (struct sockaddr *)&a, sizeof a));
    show_addr("client getsockname", cli, 0);
    show_addr("client getpeername", cli, 1);
    show_events("epoll, a connection waiting", ep);

    struct sockaddr_in peer;
    socklen_t plen = sizeof peer;
    int conn = accept4(srv, (struct sockaddr *)&peer, &plen, SOCK_CLOEXEC);
    printf("accept4: fd %d, peer is the client: %s, addrlen %u\n", conn, ntohs(peer.sin_port) == port_of(cli, 0) ? "yes" : "no", plen);
    show_addr("accepted getsockname", conn, 0);
    printf("accepted getpeername is the client: %s\n", port_of(conn, 1) == port_of(cli, 0) ? "yes" : "no");
    show_events("epoll, after accepting", ep);

    // Data both ways.
    watch(ep, conn, EPOLLIN | EPOLLRDHUP);
    show_events("epoll on the connection, nothing sent", ep);
    printf("write: %zd\n", write(cli, "hello", 5));
    show_events("epoll after the client wrote", ep);
    ssize_t n = read(conn, buf, sizeof buf);
    printf("server read: %zd \"%.*s\"\n", n, (int)n, buf);
    printf("send: %zd\n", send(conn, "world!", 6, 0));
    n = recv(cli, buf, 3, 0);
    printf("client recv 3: %zd \"%.*s\"\n", n, (int)n, buf);
    n = recvfrom(cli, buf, sizeof buf, 0, NULL, NULL);
    printf("client recvfrom: %zd \"%.*s\"\n", n, (int)n, buf);
    result("recv with nothing there (MSG_DONTWAIT)", recv(cli, buf, sizeof buf, MSG_DONTWAIT));
    fcntl(cli, F_SETFL, O_NONBLOCK);
    result("read with nothing there (O_NONBLOCK)", read(cli, buf, sizeof buf));

    // Half close: the server reads end of file but can still write.
    result("shutdown(client, SHUT_WR)", shutdown(cli, SHUT_WR));
    show_events("epoll after the client's SHUT_WR", ep);
    printf("server read: %zd\n", read(conn, buf, sizeof buf));
    printf("server write after it: %zd\n", write(conn, "bye", 3));
    n = read(cli, buf, sizeof buf);
    printf("client read: %zd \"%.*s\"\n", n, (int)n, buf);
    result("client write after SHUT_WR", write(cli, "x", 1));
    close(conn);
    printf("client read after the server closed: %zd\n", read(cli, buf, sizeof buf));
    close(cli);

    // A bigger transfer, non-blocking on both ends.
    int c2 = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int nd = 1;
    result("setsockopt TCP_NODELAY", setsockopt(c2, IPPROTO_TCP, TCP_NODELAY, &nd, sizeof nd));
    printf("TCP_NODELAY: %d\n", get_int(c2, IPPROTO_TCP, TCP_NODELAY));
    int r = connect(c2, (struct sockaddr *)&a, sizeof a);
    if (r < 0 && errno == EINPROGRESS) {
        // Linux finishes the handshake right away over loopback.
        int w = epoll_create1(0);
        watch(w, c2, EPOLLOUT);
        struct epoll_event ev;
        epoll_wait(w, &ev, 1, 1000);
        close(w);
        r = get_int(c2, SOL_SOCKET, SO_ERROR);
    }
    printf("non-blocking connect: %s\n", r == 0 ? "connected" : strerror(r < 0 ? errno : r));
    int s2 = accept4(srv, NULL, NULL, SOCK_NONBLOCK);
    static char big[100000], got[100000];
    for (int i = 0; i < (int)sizeof big; i++) big[i] = (char)(i * 7 + i / 251);
    size_t sent = 0, recvd = 0;
    while (recvd < sizeof big) {
        if (sent < sizeof big) {
            ssize_t k = write(c2, big + sent, sizeof big - sent);
            if (k > 0) sent += k;
        }
        ssize_t k = read(s2, got + recvd, sizeof got - recvd);
        if (k > 0) recvd += k;
    }
    printf("transfer: %zu bytes sent, %zu received, same: %s\n", sent, recvd, memcmp(big, got, sizeof big) == 0 ? "yes" : "no");
    close(c2);
    close(s2);

    // Free ports: bind to port 0, listen without bind.
    int p0 = socket(AF_INET, SOCK_STREAM, 0);
    a = addr("127.0.0.1", 0);
    result("bind 127.0.0.1:0", bind(p0, (struct sockaddr *)&a, sizeof a));
    show_addr("its getsockname", p0, 0);
    int l0 = socket(AF_INET, SOCK_STREAM, 0);
    result("listen without bind", listen(l0, 1));
    show_addr("its getsockname", l0, 0);
    close(srv);
    int again = socket(AF_INET, SOCK_STREAM, 0);
    a = addr("127.0.0.1", 8080);
    result("bind 8080 after closing the listener", bind(again, (struct sockaddr *)&a, sizeof a));
    return 0;
}

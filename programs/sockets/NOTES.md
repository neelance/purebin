# sockets

Kernel for `bin/sockets`: a static program (Rust on musl's libc, source in
`user/`) that uses TCP over loopback within one process, through
`purebin_net` (a `Net` namespace, `Sockets` bound to it and the descriptor
table). It checks:

- binding: a non-local address (`EADDRNOTAVAIL`), a port in use
  (`EADDRINUSE`), port 0 and `listen` without `bind` (an ephemeral port),
  rebinding after the listener closed;
- connecting: nobody listening (`ECONNREFUSED`), connected twice
  (`EISCONN`), non-blocking connect;
- `accept4` (non-blocking with nothing waiting: `EAGAIN`), musl's
  `accept`, local and peer addresses on all three sockets;
- epoll readiness of the listener and the connection (`EPOLLIN`,
  `EPOLLRDHUP` after the peer's `SHUT_WR`);
- data both ways (`write`/`read`, `send`/`recv`/`recvfrom`, partial
  reads), `MSG_DONTWAIT` and `O_NONBLOCK` with nothing there,
  `shutdown(SHUT_WR)` (the peer reads end of file and can still write;
  writing after it is `EPIPE`), end of file after the peer closes;
- `ENOTCONN` before connecting, socket options (`SO_REUSEADDR`,
  `SO_TYPE`, `SO_ERROR`, `SO_ACCEPTCONN`, `TCP_NODELAY`), `fstat`;
- a 100 KB transfer with both ends non-blocking.

It prints nothing that depends on the kernel's choices (ephemeral ports
show as "an ephemeral port", no buffer sizes). `expected.txt` is the
output on Linux (7.1, arm64, a Podman VM) of the program's C version,
which made the same calls, identical over two runs. To run the binary
there:

```bash
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./sockets && chmod +x ./sockets && ./sockets; cd / && rm -rf $d' < bin/sockets
```

Not covered here (one process, no blocking calls that wait for another
thread): blocking `accept`/`read` woken by another program;
`programs/devserver` does that. Shortcuts: see `crates/purebin-net/src/lib.rs`.

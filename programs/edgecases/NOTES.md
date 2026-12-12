# edgecases

Kernel for `bin/edgecases`: a static program (`user/edgecases.rs`: musl,
pthreads) that checks Linux behaviors purebin used to get wrong. They
were found by comparing purebin's handlers with Fuchsia Starnix and
gVisor. It tests the library, not a real application.

Each line prints what the kernel did (an errno name, a count, file
contents), not a pass/fail judgment, so `expected.txt` is simply the
output of the same binary on a real Linux kernel (7.1, arm64, a Podman VM),
identical over three runs:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./edgecases && chmod +x ./edgecases && ./edgecases; cd / && rm -rf $d' < bin/edgecases
```

Paths are relative so it can run in a temporary directory there; purebin
resolves them against `/`.

What it covers: condvar broadcast to 4 waiters (`FUTEX_REQUEUE`),
`FUTEX_WAIT_BITSET` with an absolute deadline, `epoll_ctl` on a regular
file, an epoll timeout with unrelated eventfd writes going on (checked to
fail when restarts reset the timeout), `MAP_FIXED_NOREPLACE`, `brk` shrink
then grow, `writev`/`readv` with a bad second buffer, negative
`pread`/`pwrite` offsets, bad fd plus bad buffer, `F_SETFL O_APPEND`,
`pwrite` on an `O_APPEND` fd, trailing slashes, over-long paths and names, paths over 255 bytes made of
shorter names,
`st_nlink` after unlink; directories: `mkdir`, `stat`, `EISDIR`/`ENOTDIR`
cases, listing and `rewinddir`, `getdents64` with a too-small buffer,
`rmdir` of a non-empty directory and of a file, `unlink` of a directory;
descriptors: `dup` sharing the offset and outliving the original,
`dup3` errors and onto an open fd, `dup2` to itself, `F_DUPFD`/
`F_DUPFD_CLOEXEC`, `F_GETFD` after opens with and without `O_CLOEXEC`
(and after `ioctl` `FIOCLEX`/`FIONCLEX`; `TCGETS` on a file: `ENOTTY`),
closing twice, writing through `dup(1)`.
(Listings are printed sorted: Linux lists in hash order, purebin in
creation order. Parent directories that purebin creates on demand, where
Linux says `ENOENT`, are deliberately not tested.)

The timing lines allow wide margins (>= 20 ms and < 1 s; >= 50 ms and
< 200 ms) so they pass emulated and with `--accel`.

## Shortcuts taken

- `rt_sigprocmask` is ignored (no signals are ever delivered).
- `mprotect` is ignored: thread stack guard pages are not enforced.
- `munmap` frees the pages' RAM, but the addresses are never reused.
- `ioctl` fails with `ENOTTY` (stdout is not a terminal).

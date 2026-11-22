# hello-glibc

Kernel for `bin/hello-glibc`: a dynamically linked C program (glibc) that
uses printf, argv, an environment variable, malloc/free, libm through the
PLT, and `dladdr`. The kernel loads glibc's dynamic loader (the program's
`PT_INTERP`), which opens and maps `libm.so.6`, `libc.so.6` and
`libdl.so.2` from the in-memory files, as on Linux.

`expected.txt` is the output of the same binary on a real Linux kernel
(7.1, arm64, Fedora 44 in a Podman VM):

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./hello-glibc && chmod +x ./hello-glibc && GREETING="hi there" ./hello-glibc one "two words"; cd / && rm -rf $d' < bin/hello-glibc
```

## Shortcuts taken

- `mprotect` and `munmap` are ignored: all pages stay RWX and memory is
  never freed. The loader reserves each library's span, maps the segments
  over it, then unmaps the slack and write-protects RELRO; none of that
  matters here.
- `rseq` fails with `ENOSYS`, and `set_robust_list` only checks its length
  (one thread, no robust mutexes).
- `getrandom` is deterministic (glibc's malloc seeds its tcache with it).
- The libraries are in a `ReadOnly` file system: served in place from the
  kernel image (the loader's `mmap` copies what it maps).
- No `/etc/ld.so.cache`: the loader then searches its default directory,
  `/lib64`, which is where the libraries are.

## Where the binaries come from

- `bin/hello-glibc`: `user/build.sh` (zig, linked against glibc 2.28, so
  it runs with any newer glibc).
- `bin/lib/`: copied from the Podman VM (`glibc-2.43-8.fc44.aarch64`), e.g.
  `podman machine ssh 'cat /lib64/libc.so.6' > bin/lib/libc.so.6`. All
  from one glibc: the loader and libc must match.

  | file | SHA-256 |
  |---|---|
  | `ld-linux-aarch64.so.1` (from `/lib`) | `5fc26a94423f7110018393305aa1cbafe3cb9e58ef64d76e0880a2c7311dbcb0` |
  | `libc.so.6` | `e9f85625bf50ff0387f742dd8df0cb294f565135720915223f1a02c2ec5c4c9e` |
  | `libm.so.6` | `b3305817dbaa7350da178a06e918011e644f87fd089d8207151bd0903b81d7b4` |
  | `libdl.so.2` | `258afa548975f5cca77828b9d6cb55508faed7dbd9474b035ef05272b0e8995e` |

# hello-c

Kernel for `bin/hello`: a static C program (musl via `zig cc`) that uses
printf, argv, an environment variable, malloc/free, and `brk` directly.

## Shortcuts taken

- `ioctl` always fails with `ENOTTY` (stdout is never a terminal; the only
  ioctl is musl's `TIOCGWINSZ` check, which then picks full buffering).
- `sched_getaffinity` reports a single CPU.
- `munmap` frees the pages' RAM, but the addresses are never reused. The
  program allocates < 1 MiB.

## Things worth knowing

- zig's musl uses **Zig's own allocator** for malloc (`heap.PageAllocator`),
  not musl's mallocng. It only uses `mmap`/`munmap` and asks for the CPU count
  (`sched_getaffinity`). A binary from a regular musl toolchain would use `brk`
  instead; `user/hello.c` calls `brk` directly so that handler is tested too.

## Where the binary comes from

`user/hello.c`, built with `user/build.sh` (needs `zig` and `rustc` on PATH):
`zig cc -target aarch64-linux-musl -static -O2`, then `llvm-objcopy --strip-debug`
(musl's debug info is ~1.4 MB; symbols are kept for crash reports).

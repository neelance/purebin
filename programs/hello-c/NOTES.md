# hello-c

Kernel for `bin/hello`: a static program calling musl as a C program
would, the pattern for the test programs (`user/*.rs`): printf, argv, an
environment variable, malloc/free, and `brk` directly. It was C once
(`hello.c`, replaced in 51188f5); its name and its first line ("Hello
from C") stayed.

## Shortcuts taken

- `ioctl` always fails with `ENOTTY` (stdout is never a terminal; the only
  ioctl is musl's `TIOCGWINSZ` check, which then picks full buffering).
- `munmap` frees the pages' RAM, but the addresses are never reused. The
  program allocates < 1 MiB.

## Things worth knowing

- musl's malloc (mallocng) takes its first memory from the program break
  (`brk`), then `mmap`s; the program also grows the break itself, so
  `brk` is tested past what malloc asks for.

## Where the binary comes from

`user/hello.rs`, built by xtask (`rustc --target
aarch64-unknown-linux-musl`, then `llvm-objcopy --strip-debug`; symbols
are kept for crash reports). xtask's `user_bins` module says how such
files are written.

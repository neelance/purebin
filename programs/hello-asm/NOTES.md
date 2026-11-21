# hello-asm

Kernel for `bin/hello`: a hand-written assembly program that writes one line
to stdout and calls `exit_group(3)`. The nonzero exit code checks that the
program's exit status reaches the host.

## Shortcuts taken

- None beyond the library defaults: only `write` (fd 1/2) and `exit_group` exist.

## Where the binary comes from

`user/hello.S`, built with `user/build.sh` (Apple clang assembles, Rust's
`rust-lld` links; needs `rustc` on PATH).

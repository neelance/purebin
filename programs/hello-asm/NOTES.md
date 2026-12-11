# hello-asm

Kernel for `bin/hello`: the smallest program, which writes one line to
stdout and calls `exit_group(3)` (after musl's start, `set_tid_address`). The nonzero exit code checks that the
program's exit status reaches the host.

## Shortcuts taken

- None beyond the library defaults: only `set_tid_address`, `write` (fd 1/2)
  and `exit_group` exist.

## Where the binary comes from

`user/hello.rs`, built by xtask with rustc when it changed (`bin/` isn't
in the repository). It was assembly once (`hello.S`, in the history);
the name stayed.

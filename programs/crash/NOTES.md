# crash

Kernel for `bin/crash`.

## Shortcuts taken

- `kill(pid, sig)` sends `sig` to the caller, whatever `pid`: the "sp0"
  case raises SIGUSR1 at itself, so its handler is entered with the
  stack pointer near 0.

## Where the binary comes from

`user/crash.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).

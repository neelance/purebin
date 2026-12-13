# late-file

Kernel for `bin/late` (`user/late.rs`): it opens `/late/f`, whose
bytes come 100 ms after they're first asked for (`Late`, the harness's
fetcher, woken by its poll then), as a large result's from the action
cache do. `Late` also raises SIGUSR1 50 ms in, while the open waits.
That wait is a future (`Ctx::run_again_after`), uninterruptible: the
open succeeds, `openat` runs twice (parked, then again), and the
handler runs once the bytes came, before the open returns. The program
checks that by time: the handler ran at least 90 ms after the open
began.

## Shortcuts taken

- `rt_sigprocmask` is accepted and ignored; the only signal is the
  harness's.

## Where the binary comes from

`user/late.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).

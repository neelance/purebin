# hello-rust

Kernel for `bin/hello`: a static Rust `std` program (aarch64-unknown-linux-musl)
using args/env, HashMap, a ~4 MiB Vec, `Instant`, floats, and a caught panic
(stack unwinding through `.eh_frame`).

## Shortcuts taken

- Signals are never delivered: `rt_sigaction`, `rt_sigprocmask` and
  `sigaltstack` are accepted and ignored. Rust installs a SIGSEGV handler for
  stack overflows; with these shortcuts a stack overflow is reported by the
  kernel as a crash instead of Rust's "stack overflow" message.
- `mprotect` is ignored: the guard page below Rust's signal stack isn't enforced.
- `munmap` frees the pages' RAM, but the addresses are never reused (the
  program needs ~5 MiB).
- `ppoll` reports fds 0-2 as open and not ready (Rust's startup check).
- `getrandom` is real randomness: HashMap seeds differ every run, so the
  program prints nothing in a HashMap's order.
- Only elapsed time matters here (`clock_gettime`).
- The panic message goes to fd 2, which `write` sends to the host's stderr;
  `expected.txt` only covers stdout.

## Where the binary comes from

`user/` is a standalone Cargo project (its own `[workspace]`), targeting
`aarch64-unknown-linux-musl` and linking with Rust's bundled `rust-lld`
(`user/.cargo/config.toml`). xtask builds it and strips debug info.

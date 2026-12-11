# bench

Micro-benchmarks for comparing CPU emulation and hardware acceleration
(`cargo xtask run bench --emulate` vs `cargo xtask run bench`): syscall round
trip, a tight integer loop, a 32 MiB allocation + memset, and threads:
a futex ping-pong between two, `sched_yield` while another yields, each
again with 200 more threads waiting (what the scheduler's looks at its
threads cost).

Measured 2026-11-21 (Apple Silicon, QEMU 11.1.3), emulated → accelerated:
a `getpid` round trip 1025 ns → 74 ns (trap, dispatch and register
save included); the dependent integer loop 1.56 → 1.62 ns/iter (simple
arithmetic translates almost 1:1); `malloc` 32 MiB 14.3 → 9.5 ms;
`memset` 7.0 → 10.5 GB/s.

No `expected.txt`: the output is timings, so this isn't part of `xtask test`.

## Shortcuts taken

- Standard musl C set; `munmap` frees the pages' RAM, but the addresses
  are never reused.

## Where the binary comes from

`user/bench.rs`, built by xtask (rustc, musl, static).

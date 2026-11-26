# bench

Micro-benchmarks for comparing CPU emulation and hardware acceleration
(`cargo xtask run bench --emulate` vs `cargo xtask run bench`): syscall round
trip, a tight integer loop, and a 32 MiB allocation + memset. Results and
analysis: `docs/HW_ACCEL.md`.

No `expected.txt`: the output is timings, so this isn't part of `xtask test`.

## Shortcuts taken

- Standard musl C set; `munmap` ignored (memory never freed).

## Where the binary comes from

`user/bench.c`, built with `user/build.sh` (zig, musl, static).

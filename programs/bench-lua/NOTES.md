# bench-lua

The Lua 5.4.7 interpreter (same binary as `programs/lua`) running
`files/bench.lua`: recursive calls, table sort, string building and
matching, timed with `os.clock`.

Measured 2026-11-21 (Apple Silicon, QEMU 11.1.3), emulated → accelerated:
`fib(27)` 66.0 → 4.7 ms, sorting 200k numbers 471 → 41 ms, a 1 MB
string 461 → 43 ms. Interpreters, branches and memory access are where
emulation costs 10-15×.

No `expected.txt`: the output is timings, so this isn't part of `xtask test`.

## Shortcuts taken

- Same as `programs/lua`, plus `mremap` (`sys::mem::mremap_copy`): Lua's
  large tables grow via realloc, which musl does with `mremap`. Growing
  copies into a new region and frees the old one's pages.

## Where the binary comes from

`bin/lua` is a copy of `programs/lua/bin/lua` (see `programs/lua/user/build.sh`).

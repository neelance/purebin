# bench-node

Node 26 (`purebin_node`, V8) running `files/bench.js` twice, one run
after the other (`purebin_timeline::steps`: the second starts once the
first ended, so they don't share the CPU): with V8's JIT, then with
`--jitless` (V8's interpreter only). Three workloads, timed with
`performance.now()`: recursive calls (`fib(27)`), sorting 200,000
numbers, and building a 1 MB string and matching a regular expression
over it. Each prints a check value, the same in both runs.

Measured 2026-11-30 (Apple Silicon, macOS 27.2, QEMU 11.1.3), two runs
each, accelerated → emulated:

| | JIT | `--jitless` |
|---|---|---|
| fib | 4.0 → 102 ms (25×) | 8.5 → 110 ms (13×) |
| sort | 34 → 490 ms (14×) | 44 → 578 ms (13×) |
| strings | 14 → 179 ms (13×) | 18 → 284 ms (16×) |

Emulation costs 13-16× for V8's interpreter, as it did for Lua's.
With the JIT, short workloads gain little under emulation: QEMU has to
translate the code V8 has just generated, so `fib` is barely faster
than without the JIT there (102 vs 110 ms), while accelerated the JIT
halves it.

Not timed: Node's start (loading it and its libraries from the store,
which the first run fetches from cache.nixos.org).

No `expected.txt`: the output is timings, so this isn't part of `xtask test`.

## Shortcuts taken

- Node's own (`programs/node`), plus `statx`: Node looks the script up
  as a module.

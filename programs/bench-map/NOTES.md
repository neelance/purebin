# bench-map

A map of 200 short Node runs (`purebin_map::Map`), the shape of a build
step over many files: `files/item.js` renders one generated item (3,000
rows of JSON) to an HTML page through 300 compiled templates, then
checksums the page. Every run continues one snapshot
(`Tool::snapshot`) taken after Node's start and the script's setup, at
the read of descriptor 3, so a run is mostly its own work: about 30 ms
on one core. At most 8 execute at once (`max_executions`: Node starts
about a dozen threads, within `MAX_THREADS`). A warm-up run (item
`warmup`, not in the map) fetches Node and takes the snapshot; the
map's runs are timed from its end to the map's result. The runs aren't
answered from the action cache (no `use_for_runs`), so each boot
executes all 200.

Measured 2026-12-08 (Apple Silicon, 18 cores, macOS 27.2, QEMU 11.1.3,
accelerated, debug build), two boots each. The core count came from a
temporary change to xtask's `-smp`; kernels use every core QEMU gives
(`cores`).

| cores | time for 200 runs | at most at once |
|---|---|---|
| 1 | 6.08–6.14 s | 1 |
| 2 | 3.11–3.23 s | 2 |
| 4 | 1.74–1.82 s | 4 |
| 8 | 1.52–1.69 s | 8 |
| 18 | 1.55–1.58 s | 7 |

A run's page faults and memory, thread and clock syscalls run under its
domain's lock, beside the other runs'. More cores stop helping at about
8: what is left under the one kernel lock is serial. In the map's
1.6 s, the idle duty holds it about 0.65 s (the graph's steps, which
start each run from the snapshot and take its result), the runs'
`exit_group` about 75 ms, and their other syscalls (files, epoll,
writes) wait behind those.

No `expected.txt`: the output is timings, so this isn't part of
`xtask test`.

## Shortcuts taken

- Node's own (`programs/devserver`'s NOTES), plus `mkdirat` for the
  page's directory.

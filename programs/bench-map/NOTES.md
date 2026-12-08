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
| 1 | 5.71–5.77 s | 1 |
| 2 | 2.81–2.85 s | 2 |
| 4 | 1.62–1.72 s | 4 |
| 8 | 1.14–1.19 s | 8 |
| 18 | 1.18–1.21 s | 8 |

A run's page faults and memory, thread and clock syscalls run under its
domain's lock, beside the other runs'. More cores stop helping at about
8, where `max_executions` caps it, and what is left under the one
kernel lock is serial. Of the map's 1.2 s, the idle duty holds that
lock about 0.2 s for the graph's steps:

- starting runs from the snapshot: about 70 ms, mostly taking on its
  read sets (0.25 ms a run). Its page tables are shared, not copied
  (`mmu::share_space`): each run copies the 40 or so it writes under
  later, under its own domain's lock;
- walking the graph before each step: about 50 ms (0.1 ms a walk over
  its 206 nodes).

Checking the snapshot's reads against a run's inputs is done once for
the map, since every run has the same input trees. The runs' `exit_group`
takes about 75 ms, and their other syscalls (files, epoll, writes) wait
behind these.

No `expected.txt`: the output is timings, so this isn't part of
`xtask test`.

## Shortcuts taken

- Node's own (`programs/devserver`'s NOTES), plus `mkdirat` for the
  page's directory.

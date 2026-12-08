# bench-map

A map of 200 short Node runs (`purebin_map::Map`), the shape of a build
step over many files: `files/item.js` renders one generated item (3,000
rows of JSON) to an HTML page through 300 compiled templates, then
checksums the page. Every run continues one snapshot
(`Tool::snapshot`) taken after Node's start and the script's setup, at
the read of descriptor 3, so a run is mostly its own work: about 30 ms
on one core. At most 16 execute at once (`max_executions`: Node starts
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
| 1 | 5.49–5.58 s | 1 |
| 2 | 2.88–2.91 s | 2–3 |
| 4 | 1.48–1.50 s | 4 |
| 8 | 0.83–0.85 s | 8 |
| 18 | 0.61–0.62 s | 16 |

A run's page faults and memory, thread and clock syscalls run under its
domain's lock, beside the other runs', and so do its syscalls on its own
eventfds, epoll instances and stdio (`OpenFile::local`) and a thread's
`exit`; a fault takes no other lock but
rarely memory's (each core keeps frames of its own). So up to 8 at
once, a run takes about 31 ms, as alone: 200 runs of 31 ms, 8 at a
time, is 0.78 s.

At 16 at once the map isn't twice as fast: the one kernel lock is held
about 0.42 s of the map's 0.62 s, and the runs' syscalls that take it
wait for it about 1.7 s in all: `read` of descriptor 3 and of the input
files (0.6 s), `openat` (0.24 s), `close` of input files, `exit_group`,
`mkdirat`, the page's `write` and `statx`; the harness's own processes
(the cache proxy) wait 0.33 s. Taking one of them off the lock moves
its wait to the others (a thread's `exit` waited 0.36 s before it ran
under its domain's lock alone, and the map was no faster): what counts
is how long the lock is held. The idle duty holds it about 0.27 s for
the graph's steps, in calls of up to 0.5 ms before it lets a waiting
core go first:

- starting runs from the snapshot: mostly taking on its read sets
  (0.25 ms a run). Its page tables are shared, not copied
  (`mmu::share_space`): each run copies the 40 or so it writes under
  later, under its own domain's lock;
- walking the graph before each step: 0.1 ms a walk over its 206
  nodes.

Checking the snapshot's reads against a run's inputs is done once for
the map, since every run has the same input trees. The runs'
`exit_group` holds the kernel lock about 80 ms.

No `expected.txt`: the output is timings, so this isn't part of
`xtask test`.

## Shortcuts taken

- Node's own (`programs/devserver`'s NOTES), plus `mkdirat` for the
  page's directory.

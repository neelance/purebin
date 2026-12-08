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

Measured 2026-12-08 (Apple M5 Pro: 6 "Super" and 12 "Performance"
cores, macOS 27.2, QEMU 11.1.3, accelerated, debug build), two boots
each, the last row six. The core count came from a
temporary change to xtask's `-smp`; kernels use every core QEMU gives
(`cores`).

| cores | time for 200 runs | at most at once |
|---|---|---|
| 1 | 5.49–5.58 s | 1 |
| 2 | 2.88–2.91 s | 2–3 |
| 4 | 1.48–1.50 s | 4 |
| 8 | 0.83–0.85 s | 8 |
| 18 | 0.62–0.65 s | 16 |

A run's page faults and memory, thread and clock syscalls run under its
domain's lock, beside the other runs', and so do its syscalls on its own
eventfds, epoll instances and stdio, its reads of input files
(`OpenFile::local`) and a thread's `exit`; a fault takes no other lock
but
rarely memory's (each core keeps frames of its own). So up to 8 at
once, a run takes about 31 ms, as alone: 200 runs of 31 ms, 8 at a
time, is 0.78 s.

At 16 at once the map isn't twice as fast: a run takes about 44 ms.
About 3 ms of that is waiting for the one kernel lock, held about
0.32 s of the map's 0.6 s: the runs' `read` of descriptor 3, `openat`,
`exit_group`, `mkdirat`, `statx`, the page's `write` and `close` wait
about 0.6 s in all. Most of the rest is the host: past 6 at once, runs
share its slower cores. So taking more off the lock barely shows (a
thread's `exit` waited 0.36 s before it ran under its domain's lock
alone, and the map was no faster). A release build is only about 4%
faster: the runs' time is Node's.

Each domain has a readiness key of its own (`fd::ready_key`): a run's
eventfd write wakes only its own epoll wait, not every run's and the
harness's cache proxy's, which took the kernel lock 1,450 times during
the map for nothing. The idle duty holds the lock about 0.18 s for the graph's
steps, in calls of up to 0.5 ms before it lets a waiting core go first:

- walking the graph before each step: 0.12 ms a walk over its 215
  nodes (48 ms);
- a run's end: its read set as text for its record, 724 lines
  (0.2 ms a run, 39 ms), most of them the snapshot's, whose text is
  made once (`ReadSet`);
- deciding to start a run (the engine: 0.17 ms a run, 34 ms) and
  starting it from the snapshot (0.06 ms). The snapshot's read set is
  shared, not copied (`Reads::import`), and so are its page tables
  (`mmu::share_space`): each run copies the 40 or so it writes under
  later, under its own domain's lock.

Checking the snapshot's reads against a run's inputs is done once for
the map, since every run has the same input trees. The runs'
`exit_group` holds the kernel lock about 80 ms.

No `expected.txt`: the output is timings, so this isn't part of
`xtask test`.

## Shortcuts taken

- Node's own (`programs/devserver`'s NOTES), plus `mkdirat` for the
  page's directory.

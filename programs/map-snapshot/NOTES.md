# map-snapshot

A map (`purebin_map`) runs codegen's `gen` on `a.def` and `b.def`; the
reader (`user/reader.c`) mounts its published tree at `/gen` and starts
after the first publish. It reads `/gen/a.h`, sleeps 300 ms, then reads
`/gen/b.h`. Its `nanosleep` handler (the harness's) edits both `.def`
files before sleeping: the map runs gen again and publishes a new tree
while the reader sleeps. The reader's run must still see the tree it
started with (`b.h` says BETA, not TWO): a mounted map reader is one
snapshot per run, as an `Output`'s is. Its exit handler prints how often
the map had published by then: 2 proves the new tree existed during the
run (a publish after the reader's end would let a broken snapshot pass).
The kernel exits with the reader's status; no driver.

`bin/gen` is `programs/codegen`'s (a link). Rebuild `bin/reader` with
`user/build.sh` (zig).

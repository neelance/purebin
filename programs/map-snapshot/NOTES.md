# map-snapshot

A map (`purebin_map`) runs codegen's `gen` on `a.def` and `b.def`; the
reader (`user/reader.c`) mounts its published tree at `/gen` and starts
after the first publish. It reads `/gen/a.h`, sleeps 300 ms, then reads
`/gen/b.h`. While it sleeps, the harness edits both `.def` files: the map
runs gen again and publishes a new tree. The reader's run must still
see the tree it started with (`b.h` says BETA, not TWO): a mounted map
reader is one snapshot per run, as an `Output`'s is.

`bin/gen` is `programs/codegen`'s (a link). Rebuild `bin/reader` with
`user/build.sh` (zig).

# map-mounts

A map (`purebin_map`) runs codegen's `gen` on `a.def`, which includes
`config/x.inc`: a timeline given to every run at `/config` (the tool's
second mount point, `Tool::new`; each run's inputs, `Graph::run`),
besides the map's input at `/`. (A tool's setup that mounted it itself
would panic: the map couldn't check those reads.) The harness edits `x.inc` once the step has
published: the run must run again (its reads of `/config` changed), and
its cache record must hold those reads too.

Before that, the first run's input changes while it runs: the harness's
`mkdirat` handler (gen makes its output's directories, from `/`, after
reading its inputs) edits
`/a.def` once. The run is stored with what it read; the input's tree
changed, so the map evaluates again, asks the cache, misses (the run read
the old `/a.def`) and runs it again: the first tree published already has
the edit (`FIELD ZERO`). (The run doesn't block, so it's stored before
the new evaluation asks: waiting for a run in flight is cache-hits'.)

`bin/gen` is `programs/codegen`'s (a link).

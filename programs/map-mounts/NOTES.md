# map-mounts

A map (`purebin_map`) runs codegen's `gen` on `a.def`, which includes
`config/x.inc`: a `Source` given to every run at `/config` (`Map::mount`),
besides the map's input at `/`. (A tool's setup that mounted it itself
would panic: the map couldn't check those reads.) The harness edits `x.inc` once the step has
published: the run must run again (its reads of `/config` changed), and
its cache record must hold those reads too.

`bin/gen` is `programs/codegen`'s (a link).

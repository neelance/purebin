# codegen

Kernel for a mapped build step (`purebin_map`): `bin/gen`, a stand-in code
generator (a static musl program, `user/gen.rs`, built by xtask),
runs once per `.def` file of an input tree in RAM (`files/`). A run reads
its `.def` file and the files its `include` lines name, and writes
`<name>.h` and `<name>.count` next to it, in its own layer. The mapping returns every
run's output as a layer (not the input); the map overlays them and publishes the result.

The input is a `Source` set to versions, each the last one with one edit.
The step is observed for each (setup's `async` block): once it has settled
for a version, the harness prints what ran, what came from the action
cache and how often a tree was published, then moves the input on:

- editing `b.def` reruns only its run; editing `common.inc` reruns the
  two runs that include it; editing `README` reruns nothing (the
  published tree is the same);
- a new `.def` file adds a run; putting back the first `b.def` is a cache
  hit (a run with exactly those reads was stored in this boot);
- `schema/a.h` added to the input: `a.def`'s run executes again (it
  writes `schema/a.h` next to its input, so it read that the file
  wasn't there), and its output, not the input's file, is published;
  removed again, the first run's result stands;
- a `.def` file whose run fails (exit 3) publishes nothing; fixed, it's a
  cache hit, and failing again with the same contents is a cache hit
  too (the failed run was stored); removing it removes its run.

The test's cache starts empty, so the first pass runs gen 3 times; with
`cargo xtask run` (the cache kept) a second boot hits for every run.

## Shortcuts taken

- Two workers, each a process of its own, on the kernel's cores.
- gen gets only the syscalls it makes: no memory syscalls (static
  buffers), stderr only for its error message.

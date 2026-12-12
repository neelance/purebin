# map-reuse

Two runs of one tool are executed in one pooled process image, and the
result of one must not become the other's. The tool, `slowcopy` (`user/slowcopy.rs`),
sleeps, then copies a file into its output; the sleeps let the scheduler
take steps while runs are in flight.

Four runs: `slow` (300 ms) and `quick` (50 ms) copy a.txt and b.txt to
x.txt; `on_slow` and `on_quick` copy their input's x.txt to y.txt, with
the same arguments (one cache key), 400 ms each. The mapping returns `on_slow`,
then `on_quick` as layers (the later layer wins y.txt), so the scheduler asks them
in that order, each after its input: `slow`, `on_slow`, `quick`,
`on_quick`.

1. `slow` and `quick` run at once; `quick` ends first, and `on_quick` runs
   in its released image.
2. `slow` ends; `on_slow` asks the cache and waits for `on_quick`'s run
   (the same key).
3. `on_quick` ends; `on_slow`, ahead of it, finds that
   no record holds for its input (slow's x.txt) and runs, in the image
   `on_quick` just released, before `on_quick` has taken its result.

`on_quick`'s y.txt must come from quick's x.txt ("from b"). Before a run
took its result when its program exited, it read it from the pooled
worker afterwards, and got `on_slow`'s ("from a").

## Shortcuts taken

- The tool's table is what musl's stdio and `nanosleep` need.

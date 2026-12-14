# map-chain

A map whose runs are a chain per item (`Map::new` with two `Tool`s): for each `.def`
file, `gen` (codegen's tool, `bin/gen` links to it) writes a `.h`, then
`size` (`user/size.rs`, built by xtask) mounts gen's output at
`/` and writes `<name>.size` (the header's size and first field). Only the sizes are the map's layers; gen's headers are inputs of the size runs, not outputs of the
map.

The input is a source set to versions, one edit each, stepped through once the map has its
result for each (setup's `async` block), printing how often each
tool ran and how many of its runs were answered from the action cache:

- the first version: both gens and both sizes run;
- `b.def` edited: its gen and its size run again, `a`'s don't;
- `README` edited: nothing runs (no run read it), the result is the
  same (the input isn't in it);
- `a.def` uppercased: gen runs again and writes the same `a.h` (it
  uppercases anyway), so `a`'s size's result stands, not even asked
  (early cutoff);
- `b.def` made to fail while `a.def` is edited: `b`'s gen fails (exit
  3), so `b`'s size is behind a failure (not run), while `a`'s gen and
  size run beside it; the map's result, once they're done, is no tree
  (exit 105, behind the failure: `purebin_run::tree`), naming `b`'s gen
  only;
- `b.def` put back: gen from the cache, its `b.h` the same as before the
  failure, so size's result stands (not even asked); the tree as before;
- `b.def` removed: the mapping no longer returns `b`'s size, so it lets go
  of its result, and of its hold on `b`'s gen, which lets go of its
  own (`purebin_posix::fs::Hold`);
- `b.def` put back unchanged: both decide again, and both are cache
  hits. Had `b`'s gen kept its result (only layers let go), its
  hits would stay at 1.

`expected.txt` was written from the run and checked by hand against the
list above.

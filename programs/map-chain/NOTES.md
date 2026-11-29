# map-chain

A map whose runs are a chain per item (`Map::new` with two `Tool`s): for each `.def`
file, `gen` (codegen's tool, `bin/gen` links to it) writes a `.h`, then a
Lua step (`files/size.lua`, `bin/lua` links to `programs/lua`'s) mounts
gen's output at `/` and the script at `/tool`, and writes `<name>.size`
(the header's size and first field). Only the sizes are merged into the
result; gen's headers are inputs of the size runs, not outputs of the
map.

The input is a timeline of edits, stepped through once the map has its
result for each (`purebin_timeline::steps`), printing how often each
tool ran:

- the first version: both gens and both sizes run;
- `b.def` edited: its gen and its size run again, `a`'s don't;
- `README` edited: nothing runs (no run read it), the result changes
  (the input is in it);
- `a.def` uppercased: gen runs again and writes the same `a.h` (it
  uppercases anyway), so `a`'s size is a cache hit (early cutoff);
- `b.def` made to fail: gen fails (exit 3), `b`'s size isn't run, the map
  has no tree (exit 1);
- `b.def` put back: both from the cache, the tree as before.

`expected.txt` was written from the run and checked by hand against the
list above.

# leaks-outputs

`bin/writer` (from `user/writer.c`, built by xtask with zig), a tool's
run, copies `/in/n` to `/out/n`, writes 20 KiB to `/out/data` and exits;
its output is a tree. The harness changes `/in/n` 100 times
(`purebin_timeline::steps`), and each time the run is executed again. The
kernel's memory (heap bytes in use, RAM in use) after the 100th
execution must equal that after the 10th.

What it checks: file contents are `Bytes` (counted page frames). A
run's output shares the bytes the execution wrote in its layer (a `Ram`);
the next execution empties the layer (the tree keeps them), and the next
output replaces the tree, whose bytes then have no holder and are freed. Before,
each run made a new `Ram` and every tree's bytes were `&'static`: +22 KiB
of RAM and +1.3 KiB of heap per run.

Its input `/in` is a `Source` the harness changes before each
execution: each execution's view of it (a `TreeFs`) and the source's latest one are
replaced every time, and the old ones are freed once the kernel is idle
(`kernel::at_idle`). Leaking them instead shows +944 heap bytes per run.

Each execution also makes a link, `/out/link` (`symlinkat`): link targets are
`Rc<[u8]>`, owned by the `Ram` and the trees that hold them (they were
leaked `&'static` bytes: +16 heap bytes per run).

# leaks-outputs

`bin/writer` (from `user/writer.c`, built by `user/build.sh` with zig)
writes 20 KiB to `/out/data` and exits; `/out` is an `Output` published
as a tree after each run, and the harness reruns the program 100 times
(`purebin_timeline::steps`). The kernel's memory (heap bytes in use, RAM
in use) after the 100th run must equal that after the 10th.

What it checks: file contents are `Bytes` (counted page frames). A
published tree shares the bytes the run wrote in the output's `Ram`; the
next run empties that `Ram` (the tree keeps them), and the next publish
replaces the tree, whose bytes then have no holder and are freed. Before,
each run made a new `Ram` and every tree's bytes were `&'static`: +22 KiB
of RAM and +1.3 KiB of heap per run.

It also mounts `/in`, a `Source` the harness changes before each run:
each run's view of it (a `TreeFs`) and the source's latest one are
replaced every time, and the old ones are freed once the kernel is idle
(`kernel::at_idle`). Leaking them instead shows +944 heap bytes per run.

Each run also makes a link, `/out/link` (`symlinkat`): link targets are
`Rc<[u8]>`, owned by the `Ram` and the trees that hold them (they were
leaked `&'static` bytes: +16 heap bytes per run).

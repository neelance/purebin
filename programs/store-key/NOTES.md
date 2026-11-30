# store-key

The tool `version` (`user/version.c`: the version in
`/src/package.json` into `/out/result.txt`) has two runs, with npm's
tree (`lib/node_modules/npm` of its store path) at `/src`: `a` with Node
26's npm, `b` with Node 24's (`purebin_node`'s pins). Both read the same
paths, so only the tree's identity tells them apart: a tree inside a
store path is content-addressed by that store path (`Kind::Named`), and
a run's record holds it, so `b` is executed instead of taking `a`'s
record. As when a harness picks the version with a kernel argument,
which isn't part of the kernel image.

Needs cache.nixos.org the first time (then the store paths are cached).
`bin/version` is built by `user/build.sh` (zig; xtask runs it when the source changed).

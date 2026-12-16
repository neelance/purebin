# store-key

The tool `version` (`user/version.rs`: the version in
`/src/package.json` into `/result.txt`) has two runs, with npm's
tree (`lib/node_modules/npm` of its store path) at `/src`: `a` with Node
26's npm, `b` with Node 24's (`purebin_node`'s pins). Both read the same
paths, so only the tree's identity tells them apart: a tree inside a
store path is named by that store path (`Tree::named`: its paths'
identities are the name and the path), and a run's record holds them, so `b` is executed instead of taking `a`'s
record. `b`'s is cut from the store with `fs::at`, and is asked for before
the store path is fetched: the contents then come in that same tree.
As when a harness picks the version with a kernel argument,
which isn't part of the kernel image.

Needs cache.nixos.org the first time (then the store paths are cached).
`bin/version` is built by xtask from `user/version.rs` (rustc) when it changes.

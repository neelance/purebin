# store-key

The same cached action, `version` (Lua, `files/version.lua`: the version
in `/src/package.json` into `/out/result.txt`), runs twice with npm's
tree (`lib/node_modules/npm` of its store path) at `/src`: `a` with Node
26's npm, `b` with Node 24's (`purebin_node`'s pins). Both read the same
paths, so only the tree's identity tells them apart: a tree inside a
store path is content-addressed by that store path (`Kind::Named`), and
the action's cache key holds it, so `b` runs instead of taking `a`'s
record. As when a harness picks the version with a kernel argument,
which isn't part of the kernel image.

Needs cache.nixos.org the first time (then the store paths are cached).
`bin/lua` is `programs/lua`'s (a link).

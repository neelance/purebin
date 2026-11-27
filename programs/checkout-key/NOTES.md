# checkout-key

Two checkouts of octocat/Hello-World by commit: master (`7fd1a60b`, a
README) and the `test` branch's commit (`b3cbd5bb`, a README and a
CONTRIBUTING.md). The same cached action, `show` (Lua, `files/show.lua`:
the first line of each file into `/out/result.txt`), runs over each tree
at `/src`.

A commit given at boot (`kernel_arg!`) or resolved from a branch isn't
part of the kernel image, so the action's cache key must hold what it
read of the tree: `b` reads a CONTRIBUTING.md that `a` found missing, so
it runs instead of taking `a`'s record from the cache.

`c` runs the action over the branch master, which git resolves at every
boot (to master's commit, `a`'s tree). The action must decide whether
the cache has its run once the tree is there, not while git resolves
the branch (an empty tree: a miss): then it's `a`'s cache hit.

Needs github.com: the branch is resolved at every boot (the trees are
cached after the first time).
`bin/lua` is `programs/lua`'s (a link).

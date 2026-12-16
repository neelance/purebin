# late-dirs

Kernel for a tree whose directories come late: each is known by its hash
(`TreeBuilder::dir_fetched`), and its entries arrive 2 ms after something
first looks into it. The tool `ops` (`user/ops.rs`) makes every file
syscall on a directory of its own, so each call is the first to look into
that one. It runs twice, on a tree that is all there and on the same one
with every directory late, its binary's included. Both runs must print,
write and read the same.

- A path that leads through a late directory waits for its entries
  (`Files::looking`), and the syscall starts over once they're there. So a
  call that changes something must do all its looking first, or it would
  change it twice.
- `stat` of a directory needs only its parent's entries: `/d/untouched` is
  never asked for. Every other directory is asked for once.
- `rmdir` and a listing need the directory's own entries.
- At its end the program execs itself from a late directory.

`ops gone` looks into a directory whose entries can't be had, in a tree
nothing can make again: `EIO`, and the directory itself can still be
`stat`ed. It isn't taken for an empty one. The same for a whole tree
that can't be had, whose root can't be `stat`ed either: the run starts
and finds that out, rather than wait for it forever.

## Shortcuts taken

- The second program image (`again`) is the same binary under another
  name, since a harness decides each exec.

## Where the binary comes from

`user/ops.rs`, built by xtask with rustc when it changed (`bin/` isn't in
the repository).

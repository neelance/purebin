# late-trees

Kernel for trees that come late: each directory of `/d` is a tree mounted
there (`TREES`), named (`Tree::to_come`), and arrives 2 ms after something
first looks into it. A run waits for its unnamed inputs' contents, but for
a named one only until its variable is ready. The Nix store's is once its
paths are there; a tree mounted directly, as here, always is, so the
program is the first to look into it. `ops` (`user/ops.rs`) makes every
file syscall on a tree of its own. It runs twice, with all of them
there and with all of them late, its binary's included. Both runs must
print, write and read the same.

- A path that leads into a tree that isn't here waits for it
  (`Files::looking`), and the syscall starts over once it is. So a call
  that changes something must do all its looking first, or it would
  change it twice.
- Every tree is asked for once. Even a `stat` of its root needs it: what
  is there may be a file or a link.
- At its end the program execs itself from a late tree.

`ops list` lists `/d` first, with a late tree mounted in it: the listing
waits for that tree and has it.

`ops gone` looks into an unnamed tree that can't be had, and that nothing
can make again: the run starts and finds that out, rather than wait for
it forever, and every call is `EIO`. It isn't taken for an empty one.

## Shortcuts taken

- The second program image (`again`) is the same binary under another
  name, since a harness decides each exec.

## Where the binary comes from

`user/ops.rs`, built by xtask with rustc when it changed (`bin/` isn't in
the repository).

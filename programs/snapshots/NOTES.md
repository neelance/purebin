# snapshots

A file system that changes from outside, seen through snapshots
(`purebin_posix::fs::Snapshot`: what `purebin_host::Host::new` gives for a host
directory). A `Ram` the harness edits stands for the host's directory,
so the test needs no host and is deterministic: after each edit the
harness checks the snapshot at once (`snap.check()`), where a host
directory's is checked while the kernel polls (at most every 100 ms)
and when a program exits.

Two runs of the tool "copy" (`user/copy.c`) copy `/a.txt` and `/b.txt`:
- `a.txt` edited: a new snapshot; `a` executes again, `b` (its read of
  `b.txt` holds in the new snapshot) doesn't;
- `c.txt` added: no new snapshot (nothing listed `/` or looked for
  `c.txt`);
- `b.txt` edited: a new snapshot; only `b` executes again.

Not covered here: a real host directory edited while the kernel runs
(xtask can't edit one during a test); `devserver-host` does it by hand.

## Where the binary comes from

`user/copy.c`, built by xtask with zig when it changed (`bin/` isn't in
the repository).

# source-edits

A tree the harness edits (`purebin_posix::fs::Source`: a variable holding
trees, as a host directory, `purebin_host::Host`, is). Two runs of the
tool "copy" (`user/copy.rs`) copy `/a.txt` and `/b.txt`:
- `a.txt` edited: `a` executes again, `b` (its read of `b.txt` holds in
  the new tree) doesn't;
- `c.txt` added: neither does (nothing listed `/` or looked for
  `c.txt`);
- `b.txt` edited: only `b` executes again.

Not covered here: a host directory edited while the kernel runs (xtask
can't edit one during a test); `devserver-host` does it by hand.

## Where the binary comes from

`user/copy.rs`, built by xtask with rustc when it changed (`bin/` isn't in
the repository).

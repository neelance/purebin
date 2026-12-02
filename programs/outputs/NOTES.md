# outputs

A tool's output is what its filter (`Tool::keep`) keeps of the
program's view when it ends. `bin/change` (`user/change.c`) changes its
input at `/` in every way a run can: appends to `/a.txt`, deletes
`/b.txt`, makes `/empty`, writes `/tmp/scratch.txt` and its result
`/out/result.txt`. Three tools run it:
- the default (`purebin_posix::fs::written_except_tmp`): what it wrote, the empty
  directory it made included, without `/tmp`;
- everything: the input with its changes (`/b.txt` isn't there: an
  output has no whiteouts, a deleted file is just absent), and the
  tool's own files (its binary at `/bin/change`);
- `purebin_posix::fs::written_under(&["/out"])`, and `output().at("/out")`, that
  directory as a variable of its own.

## Where the binary comes from

`user/change.c`, built by xtask with zig when it changed (`bin/` isn't
in the repository).

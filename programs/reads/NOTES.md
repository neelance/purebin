# reads

Kernel for read tracking: `src` is a `Source` mounted at `/src`, an
input, so its `Files` records what the program sees of it
(`files.inputs()`), and `Reads::changed()`
says whether that is still what it would see. A static C program (musl,
`zig cc`, source in `user/`) reads two files (one through a link), lists a
directory, stats a file without reading it and looks for two missing
paths. Its `exit_group` is a handler in the harness: it prints the
recorded reads, then edits `src` from the kernel and prints what
`changed()` reports after each edit:

- a file never read, or a read file rewritten with the same bytes:
  unchanged (content hashes, not times);
- new contents, a missing file appearing, a file added to a listed
  directory, a file where a directory was looked for, a new size of a
  stat-only file, a link's new target: changed, naming the path;
- everything put back: unchanged again.

Before the edits, it checks the reads 30 times with nothing changed, as
a rule watching the program does at each idle check: only the first
re-reads what the program read (re-hashes the files); the others see
the source still holding the tree it verified (`Reads::rechecks`: 1).
After the edits, the count is one more per check that followed an edit
(11 in all).

`expected.txt` is this kernel's own output (nothing to compare with on
Linux); the SHA-256 prefixes match `shasum -a 256` on the host.

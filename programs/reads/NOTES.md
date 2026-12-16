# reads

Kernel for read tracking: `src` is a `Source` mounted at `/src`, an
input, so its `Files` records what the program sees of it
(`files.inputs()`), and `Reads::changed()`
says whether that is still what it would see. A static program (musl,
`rustc`, source in `user/`) reads four files (two through links, one
named with a tab), lists a directory, stats a file without reading it and looks for two missing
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
a rule watching the program does at each idle check: none re-reads what
the program read, since the source still holds the tree the run was
given (`Reads::rechecks`: 0). Nor does a check after an edit that gives
that tree again: the same bytes written again, or everything put back.
After any other, a check re-reads only
the paths under what the edit made new (`Reads::rereads`): the root and
the edited paths, not the files under `lib` or a file the edit left as
it was (shared by the source's new tree); a name missing in both trees
holds too. Then the source is set to copies built anew with every hash
computed, as a host directory's trees are (its listings give the
hashes): an identical one re-reads nothing, one with `lib/c.js` changed
re-reads the root, `lib` and that file. One check per edit
that gives another tree compares paths (8 in all).

Last, the reads as a run keeps them (`ReadSet`) are checked against the
source as the run found it, and as the cache finds them, by their shape
and hash (`Reads::values_in`): the program also read a link whose target
is `-` and a file whose name holds a tab, values the text behind both
escapes. They hold; a new target of that link
doesn't.

`expected.txt` is this kernel's own output (nothing to compare with on
Linux); the SHA-256 prefixes match `shasum -a 256` on the host.

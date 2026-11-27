# child-reads

`bin/parent` (C, musl, `user/parent.c`) changes to `/src` and starts
`bin/reader` (`user/reader.c`) with `posix_spawn`, then waits for it. The
reader opens `in.txt` relative to the directory it inherited and prints it.
The parent reads nothing of `/src` itself.

A rerun rule watches the parent (`sys::rerun::when_changed`). Once the
parent has exited, the harness edits `/src/in.txt` (a `Source`): the
reader's read must count as the program's, so the parent runs again and
the reader prints the new contents.

Rebuild the binaries with `user/build.sh` (zig).

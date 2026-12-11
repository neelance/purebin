# child-reads

`bin/parent` (musl, `user/parent.rs`) changes to `/src` and starts
`bin/reader` (`user/reader.rs`) with `posix_spawn`, then waits for it. The
reader opens `in.txt` relative to the directory it inherited and prints it.
The parent reads nothing of `/src` itself.

The reader shares its parent's files (a child's are its parent's), so
one read set. Once the parent has
exited, the harness prints what the program read of `/src`: the
directory (the parent's `chdir`) and `in.txt` with its hash, which only
the reader opened. A rule or a cache key over the parent holds the
child's read, so an edit of `in.txt` would run it again (a child's
reads lost would give a stale cache hit).

The binaries are built by xtask from `user/*.rs` (rustc) when they change.

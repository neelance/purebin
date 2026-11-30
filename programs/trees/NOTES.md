# trees

`sys::fs::Tree`, the immutable tree value. The
harness builds trees and prints what must hold: an update makes a new
tree and leaves the old one as it was, sharing what it didn't touch
(`same_node`) and copying the path it changed; equal contents hash
equally whatever order they were built in, and a change changes the
hash; a `Ram` copied into a tree (`Tree::from_fs`) and a tree's mounted
view read back hash as the tree. Then a C program (`user/show.c`)
reads files and a link of the tree mounted at `/data`.

Last, a variable changing during a run: a `Source` mounted at `/src`.
It reads `/src/a.txt`, calls `unlink` (an `unlinkat` whose handler,
the harness's, edits the source and fails with `ENOENT`), and reads it
again. Both reads must say `one`: the run keeps the tree it was given
when it started (`Files::mount` of a `Var`), while the source already
says `two`. (This was `programs/map-snapshot`, with a map, a C reader
and a sleep; any variable shows it.)

`bin/show` is built by `user/build.sh` (zig; xtask runs it when the source changed).

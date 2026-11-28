# trees

`sys::fs::Tree`, the immutable tree value (`docs/TREES.md`, step 1). The
harness builds trees and prints what must hold: an update makes a new
tree and leaves the old one as it was, sharing what it didn't touch
(`same_node`) and copying the path it changed; equal contents hash
equally whatever order they were built in, and a change changes the
hash; a `Ram` copied into a tree (`Tree::from_fs`) and a tree's mounted
view read back hash as the tree. Then Lua (`programs/lua`'s binary)
reads files and a link of the tree mounted at `/data`.

No shortcuts beyond `programs/lua`'s.

# trees

`purebin_posix::fs::Tree`, the immutable tree value. The
harness builds trees and prints what must hold: an update makes a new
tree and leaves the old one as it was, sharing what it didn't touch
(`same_node`) and copying the path it changed; equal contents hash
equally whatever order they were built in, and a change changes the
hash; a tree's view (`Tree::view`) read back (`Tree::from_fs`) hashes
as the tree. The tree at a path (`Tree::at`) is whatever is there: a
directory or a file, and an empty directory where nothing is, which the
log says (`expected_log`); an identity is `sha256:` and the hash, or a named tree's
name and the path. An overlay's identity is made of its layers'
(over an empty directory, the tree's own), the same however they were
grouped; the tree at a path of it is the upper's where the upper has a
file there, the lower's where the upper has nothing, the two overlaid
where both have directories, and an empty directory where a file of the
upper hides it. It's identified by what it holds, a named layer's too, and
the same whether it was asked for before a layer came or after. Of three
layers, a file in the middle one hides the bottom's directory, and the
top's directory there hides the file. With a middle layer to come, what
is at any path is to come. A layer to come that turns out to be cut
where nothing is has no part in the overlay's identity, as if it had been known;
an empty directory over one is all the overlay holds. Two thousand
layers folded one at a time make one flat overlay (nested, they
overflowed the kernel's stack). A tree whose contents come later (`Tree::stored`,
with a `Load` of the harness's that holds them back until told): the
tree at a path of it has nothing to look at until then, and the same value when
asked again; once they come, it and an overlay over the tree hash, and
identify, as they would have. A named one, and the tree at a path of it,
has its name's identity and hash from the start. A file whose bytes are fetched
(`TreeBuilder::file_fetched`, with a `Fetch` that holds them back) has
no bytes until they come, never an empty file's: `walk` and `get` say
`bytes: None`, `read` none, a file opened from the view reads `EIO`;
once they come, all three have them. Then a program (`user/show.rs`) reads files and a
link of the tree mounted at `/data`, a file tree mounted at `/one.txt`
(a file there), and a path with nothing there mounted at `/none` (an
empty directory).

Last, a variable changing during a run: a `Source` mounted at `/src`.
It reads `/src/a.txt`, calls `unlink` (an `unlinkat` whose handler,
the harness's, edits the source and fails with `ENOENT`), and reads it
again. Both reads must say `one`: the run keeps the tree it was given
when it started (`Files::mount` of a `Var`), while the source already
says `two`. (This was `programs/map-snapshot`, with a map, a C reader
and a sleep; any variable shows it.)

`bin/show` is built by xtask from `user/show.rs` (rustc) when it changes.

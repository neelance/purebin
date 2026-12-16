# cache-trees

Kernel for trees stored in the action cache and read back from the host,
with no program of its own. The harness makes a tree of 3084 entries
(3000 small files in 40 directories, which go into packs; a 400 KiB file,
a blob of its own; three symbolic links, two with names that aren't
UTF-8: over 1 MiB of blobs, so a tree read
back has its files fetched when opened, `EAGER`), so its manifest is larger than a
chunk (`purebin_cache`, `CHUNK`): it is stored in chunks and a
list of them. The same tree without `/pkg-07` is stored too: most of its
chunks are the first tree's. Each is stored under a key made from its
hash (`Cache::put_named_tree`, as `purebin_git` stores a checkout) and
read back (`Cache::named_tree`, which always asks the host: no tree is
kept in memory for it); the output says whether what was read has the
tree's hash (known from the manifest, without the files' bytes), and
how many files it has (counted without fetching any).
`expected.txt` was written by hand.

Then the second tree as read back, none of its files here (nothing has
read its packs yet), is stored again under a key of its own and read
back: a tree the cache read is stored by its manifest's lines, which say
where the cache has its files (a pack and an offset), not by their
bytes. Any other way fails (`EIO`: the bytes aren't here). Its part at
`/pkg-05` (75 files) is kept as a run's output's part is once an
execution reads it (`Engine::keep`, called by the harness here): its
lines of that manifest, under the part's own hash, read back by that
hash (`Cache::stored_tree`). An earlier boot's record would read back
the same, so the harness checks the part was stored in this boot first
(`Cache::contents_kept` before the read returns: a part is stored when
the cache is next polled, before the host answers).

Then `sum` runs over that tree read back and stored again (none of its
files here) with an argument: it writes that file (`/in/pkg-03/lib/new.txt`)
and exits. Its output is that file; overlaid on the tree
(`Tree::overlay`), the files it didn't write are the tree's, shared, not
copied (a copy of one not fetched yet would be empty), so the overlay
hashes as the tree with the new file.

Then `sum` (`user/sum.rs`, in the tree at `/bin/sum`) runs from the first
tree read back, mounted at `/in`: its binary's bytes are fetched before
it starts (`Run`'s wait for its binary), and every file it opens is
fetched then (the open waits for the pack it's in). It prints how many
files it read, their bytes and an FNV-1a hash over paths and contents
(not `/in/bin`, whose bytes are the compiler's): the expected line was
computed on the Mac from the same files.

Last, a tree of one file is stored with a `p` line that puts the file
at the start of `/large.bin`'s blob, where other bytes are (a manifest
the harness writes itself: what a damaged or forged one would hold).
Read back, the slice doesn't have the file's hash, so the tree isn't read
back; without that check it was, with `/large.bin`'s bytes as the file's.
It comes last because the blob is then lost for the boot (a miss for any
tree in it).

The keys and blobs are the same in every boot and every test (the key is
the tree's hash), so a later boot reads what an earlier one wrote: the
read is tested either way.

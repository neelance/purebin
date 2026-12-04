# cache-trees

Kernel for trees stored in the action cache and read back from the host,
with no program of its own. The harness makes a tree of 3082 entries
(3000 small files in 40 directories, which go into packs; a 400 KiB file,
a blob of its own; a symbolic link: over 1 MiB of blobs, so a tree read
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
back: a tree from the cache is stored by where the cache has its files
(`Fetch::stored_at`: a pack and an offset), not by their bytes, as a
run's output holding a hit's files is (`purebin_posix::fs::under`).

Then `sum` runs over that tree read back and stored again (none of its
files here) with an argument: it writes that file (`/in/pkg-03/lib/new.txt`)
and exits. Its output is all of `/in` (`purebin_posix::fs::under`): the
files it didn't write are the input's, shared, not copied (a copy of one
not fetched yet would be empty), so the output hashes as the tree with
the new file.

Then `sum` (`user/sum.c`, in the tree at `/bin/sum`) runs from the first
tree read back, mounted at `/in`: its binary's bytes are fetched before
it starts (`Run`'s wait for its binary), and every file it opens is
fetched then (the open waits for the pack it's in). It prints how many
files it read, their bytes and an FNV-1a hash over paths and contents
(not `/in/bin`, whose bytes are the compiler's): the expected line was
computed on the Mac from the same files.

The keys and blobs are the same in every boot and every test (the key is
the tree's hash), so a later boot reads what an earlier one wrote: the
read is tested either way.

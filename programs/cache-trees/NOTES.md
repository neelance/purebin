# cache-trees

Kernel for trees stored in the action cache and read back from the host,
with no program of its own. The harness makes a tree of 3082 entries
(3000 small files in 40 directories, which go into packs; a 100 KiB file,
a blob of its own; a symbolic link), so its manifest is larger than a
chunk (`purebin_host::cache`, `CHUNK`): it is stored in chunks and a
list of them. The same tree without `/pkg-07` is stored too: most of its
chunks are the first tree's. Each is stored under a key made from its
hash (`Cache::put_named_tree`, as `purebin_git` stores a checkout) and
read back (`Cache::named_tree`, which always asks the host: no tree is
kept in memory for it); the output says whether what was read has the
tree's hash. `expected.txt` was written by hand.

The keys and blobs are the same in every boot and every test (the key is
the tree's hash), so a later boot reads what an earlier one wrote: the
read is tested either way.

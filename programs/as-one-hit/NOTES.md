# as-one-hit

Kernel for a run that decides on an identity, without the contents it
names: what an all-hits boot of a harness with a large `node_modules`
does.

`make` (`lost-blob`'s binary, linked) writes `/out/big.bin` (1.5 MiB)
and `/out/small.txt`; `sum` (`cache-trees`' binary, linked) reads
`make`'s output's `/out`, cached as one (`fs::cache_as_one`), at `/in`,
and the input at `/in/src`. The input moves through three versions
(a `Source` setup's `async` block sets to each):

1. both execute. `make`'s output is over 1 MiB: its record holds its
   hash. Once `sum` reads its `/out` (`Var::used`), that part's
   contents are stored under its own hash, and its hash under the
   output's hash and the path (`Engine::keep`, a `(hash, path)`
   record). The rest of the output isn't, though a run of `make` given
   all of it (`again`, at `/given`) executes first: it doesn't read it
   (the harness checks: `Cache::contents_kept`);
2. `/make.txt` edited: both execute again;
3. `/make.txt` back, and this boot's results forgotten (`Cache::evict`
   of a blob nobody has: results are read from the host again). `make`'s
   first result is a hit known by its hash alone (`Tree::stored`).
   `sum`'s first result read `/in` as one, its identity: it's known
   from `make`'s output's hash and the path by one record
   (`Tree::identified`, `Load::hash_at`), so `sum` hits without
   `make`'s contents: read 0 times (`Cache::contents_read`);
4. `/sum.txt` edited, and this boot's results forgotten again: `make`
   hits, `sum` executes. Its input, `make`'s `/out`, is read by the hash
   the `(hash, path)` record holds, from that part's own contents
   (`Load::load_at`): read once.

`expected.txt` is the kernel's output (checked by hand: the last
two phases' counts).

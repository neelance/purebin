# as-one-hit

Kernel for a run that decides on an identity, without the contents it
names: what an all-hits boot of a harness with a large `node_modules`
does.

`make` (`lost-blob`'s binary, linked) writes `/out/big.bin` (1.5 MiB)
and `/out/small.txt` (its input's first line, so another output for
another input: the last one's `/out`, still here, doesn't do); `sum` (`cache-trees`' binary, linked) reads
`make`'s output's `/out`, cached as one (`fs::cache_as_one`), at `/in`,
and the input at `/in/src`. The input moves through three versions
(a `Source` setup's `async` block sets to each):

1. both execute. `make`'s record holds its output's hash. Once `sum`
   reads its `/out` (`Var::used`), that part's contents are stored under
   its own hash, and its hash under the output's hash and the path
   (`Engine::keep`, a `(hash, path)` record). The rest of the output
   isn't, though a run of `make` given all of it (`again`, at `/given`)
   executes first: it doesn't read it (the harness checks:
   `Cache::contents_kept`);
2. `/make.txt` edited: both execute again;
3. `/make.txt` back, and this boot's results forgotten (`Cache::evict`
   of a blob nobody has: results are read from the host again). `make`'s
   first result is a hit known by its hash alone (`Tree::stored`).
   `sum`'s first result read `/in` as one, its identity: it's known
   from `make`'s output's hash and the path by one record
   (`Tree::part`), so `sum` hits without
   `make`'s contents: read 0 times (`Cache::contents_read`). Its
   binary is in that input too, and isn't looked for either before
   `sum` must execute;
4. `/sum.txt` edited, and this boot's results forgotten again: `make`
   hits, `sum` executes. Its input, `make`'s `/out`, is read by the hash
   the `(hash, path)` record holds, from that part's own contents
  : read once.

Then a part that is only compared. `part` (`user/part.rs`) copies its
input to `/outside.txt` and writes the same `/out/big.bin` for every
input. Its consumer (`sum` again) is given its `/out` with its `/none`,
where nothing is, over it, and `/none` on its own, each cached as one.
The overlay's identity is `/out`'s, whether `part` just executed or hit:
the empty layer's hash says it adds nothing. The input moves through three
versions: `part` executes for each, its consumer only for the first, as
`/out` stays the same, so the later outputs' `/out` is never read. Back
at the first version and then the second, this boot's results forgotten
each time, `part` hits: the hash of each output's `/out` and `/none` was
kept once their variable knew it (`Use::Identity`), though the consumer
neither read it nor, its input being the same, asked for anything.
Without that, `part` executes again, in every boot. `part`'s input has
the boot's time in it, so that no earlier boot recorded those hashes. Last, the
consumer's other input changes (`more`, at `/in/more`), with `part` at its
third version: the consumer executes, and `part` still hits, as
`/out`'s contents are stored under their hash and an empty directory's
are known.

Then a folder cut from an overlay: `cut` (`sum` again) is given `/out` of
`part`'s input with its output over it, cached as one. That's identified
by the overlay and the path (`at:<hex>`), which needs no contents. For
the first two versions `cut` executes, and `part` again before it: the
overlay needs all of `part`'s output, and only its `/out` was stored. It
executes for the second though its `/out` is the same: the overlay is
another. Back at the first version, this boot's results forgotten, both
hit: nothing is fetched or made again to learn the folder's identity.

Last, code that can't wait for contents. A map is over the output of
`writes` (`sum` with an argument, which writes `/out/new.txt`). Back at
the first version, this boot's results forgotten, `writes` hits, and the
map calls its mapping once the output's names came from the host: they
were stored when the map first looked. Then setup reads a file of
`part`'s input through an overlay with `part`'s output, which has
nothing there. It's a layer all the same, so it's stored: forgotten, it
hits. At the end it reads `part`'s `/outside.txt` (`purebin_run::tree`).
Only `/out` was stored of that output, so its hit can't be had whole and
`part` executes again. Read once, all of it is stored: the second time
it hits.

And a part whose hash is recorded but whose contents aren't stored on
their own: setup reads all of `make`'s output, and its `/out` is only
asked for its identity. Forgotten, `make` hits, and reading `/out` cuts it
from the whole output's contents: `make` doesn't execute. (`make.txt` has
the boot's time in it: once read, the part is stored, for later tests
too.)

`expected.txt` is the kernel's output (checked by hand: the counts of
each phase after a forgotten result).

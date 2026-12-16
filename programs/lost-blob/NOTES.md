# lost-blob

Kernel for the fallback when the action cache lost a file's bytes: a
result whose files can't all be had is a miss, and its producer
executes again.

`make` writes `/out/big.bin` (1.5 MiB: a blob of its own, fetched when
opened) and `/out/small.txt` (the first line of its input). Three runs
of `sum` read `make`'s `/out` at `/in`, and the input at `/in/src`: as
it is, through a map, and through an overlay over another tree. `OF`
only gives each a key of its own. The input moves through five versions
(a `Source` setup's `async` block sets to each):

1. all execute;
2. `/make.txt` loses its second line, and all execute again; `make`'s
   output is the same;
3. `/make.txt` edited: all execute again, and the output is another;
4. `/make.txt` as in 2, `/sum.txt` edited, and the host lost
   `big.bin`'s blob (`Cache::evict`, a hidden test hook: the blob is
   missing from then on, and the results this boot read or stored are
   forgotten, so `make`'s result is a hit read back from the host). Each
   `sum` executes and opens `big.bin`, whose bytes the cache can't give:
   the blob is marked lost, `make`'s output says it is (`Var::lost`),
   `make` decides again (the hit holding a lost blob is a miss now) and
   executes, and each `sum`'s execution is aborted with no result
   (`INPUT_LOST`: not an aborted run's 104 and backoff), deciding again
   once `make` is ready, and executes: 5x, once aborted.

   `make`'s new output has the identity of the one that was lost. What
   was made of that one, the map's tree, the overlay and the folder they
   are cut from, is made again all the same (`MadeOf`): kept, it would
   give each `sum` the lost file again, forever;
5. `/make.txt` as in 1: `make`'s result for it, read back from the host,
   has the same output as the one whose blob was lost. The cache knows
   an output's tree once, whichever results have it: the one lost was
   replaced when `make` stored it again, so it's a hit with that tree,
   and only the `sum`s execute.

`make`'s output is over 1 MiB: its record holds its hash, and its
contents are stored once a `sum` first reads it (`Var::used`); in the
fourth phase `make`'s hit is known by its hash alone, and the `sum`s
wait while its manifest is read (`Tree::stored`) before they decide.

A program reading a file whose bytes can't be had and whose producer
can't make it again (a host directory, a fetched store path) gets EIO.

`expected.txt` is the kernel's output (checked by hand: the fourth
phase's sum differs from the second's only by `sum.txt`).

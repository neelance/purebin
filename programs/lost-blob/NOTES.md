# lost-blob

Kernel for the fallback when the action cache lost a file's bytes: the
run that made the file executes again while whoever reads it waits.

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
   the open goes on waiting while `make` executes again
   (`Run::make_again`), whose result stands meanwhile, and gets the bytes
   from its new output, found by their hash. So each `sum` executes once
   for this version, through the map and the overlay too, which know
   nothing of it;
5. `/make.txt` as in 1: `make`'s result for it, read back from the host,
   has the same output as the one whose blob was lost. The cache knows
   an output's tree once, whichever results have it: the one lost was
   replaced when `make` stored it again, so it's a hit with that tree,
   and only the `sum`s execute.

`make`'s record holds its output's hash, and that output's
contents are stored once a `sum` first reads it (`Var::used`); in the
fourth phase `make`'s hit is known by its hash alone, and the `sum`s
wait while its manifest is read (`Tree::stored`) before they decide.

A program reading a file whose bytes can't be had and that no run makes
(a host directory, a fetched store path) gets EIO. `programs/lost-again`
has the cases where the run makes something else, or fails.

`expected.txt` is the kernel's output (checked by hand: the fourth
phase's sum differs from the second's only by `sum.txt`).

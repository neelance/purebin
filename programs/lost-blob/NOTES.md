# lost-blob

Kernel for the fallback when the action cache lost a file's bytes: a
result whose files can't all be had is a miss, and its producer
executes again.

`make` writes `/out/big.bin` (1.5 MiB: a blob of its own, fetched when
opened) and `/out/small.txt`; `sum` reads `make`'s output at `/in` and
the input at `/in/src`. The input moves through four versions
(a `Source` setup's `async` block sets to each):

1. both execute;
2. `/make.txt` edited: both execute again;
3. `/make.txt` back, `/sum.txt` edited, and the host lost `big.bin`'s
   blob (`Cache::evict`, a hidden test hook: the blob is missing from
   then on, and the results this boot read or stored are forgotten, so
   `make`'s first result is a hit read back from the host). `sum`
   executes, opens `big.bin`, whose bytes the cache can't give: the
   blob is marked lost, `make`'s output says it is (`Var::lost`), `make`
   decides again (the hit holding a lost blob is a miss now) and
   executes, and `sum`'s execution is aborted with no result
   (`INPUT_LOST`: not an aborted run's 104 and backoff), deciding again
   once `make` is ready, and executes: `sum` ran 4x, once aborted;
4. `/make.txt` edited again: `make`'s result for it, read back from
   the host, has the same output as the one whose blob was lost. The
   cache knows an output's tree once, whichever results have it: the
   one lost was replaced when `make` stored it again, so it's a hit
   with that tree, and only `sum` executes.

`make`'s output is over 1 MiB: its record holds its hash, and its
contents are stored when `sum` first executes over it (`Var::used`);
in the third phase `make`'s hit is known by its hash alone, and `sum`
waits while its manifest is read (`Tree::stored`) before it decides.

A program reading a file whose bytes can't be had and whose producer
can't make it again (a host directory, a fetched store path) gets EIO.

`expected.txt` is the kernel's output (checked by hand: the third
phase's sum differs from the second's only by `sum.txt`).

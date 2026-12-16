# lost-again

Kernel for a run that executes again while its result stands, since the
action cache lost a file of its output that a program waits for
(`purebin_run`'s `again` module).

`step make` writes `/out/big.bin` (1.5 MiB: a blob of its own, fetched
when opened) and `/out/stamp.txt`; `step read` reads `make`'s `big.bin`
at `/in` and the input's `/read.txt`. There are four pairs of them, each
a tool of its own under which at most one execution is allowed at once
(`max_executions(1)`). `big.bin` is another file in each. The input moves
through four versions:

1. all execute;
2. `/make.txt` edited: all execute again;
3. `/make.txt` as in 1, `/read.txt` edited, and the host lost each
   `big.bin` (`Cache::evict`, a hidden test hook). Each `make` hits, and
   each `read` executes and opens `big.bin`, which holds the one place
   its tool has. `make` executes again in that place, since the one
   holding it waits for contents: without that rule the kernel hangs
   here. Then:
   - *the same*: `make` writes the same output, and `read` goes on;
   - *another stamp*: `stamp.txt` has the time, so the output is another.
     `big.bin` is the same, so `read` goes on with it all the same. The
     new output is `make`'s result from then on; `read` read nothing that
     differs, so its result stands;
   - *all another*: `big.bin` depends on the time too, so the one `read`
     was given can't be had. It's aborted with no result (`INPUT_LOST`)
     and executes again on the new output: once more than the others;
   - *a failure*: the time can't be had a third time (a handler of this
     tool's), and `make` exits with 3 and has no output. `read` is
     aborted too, and then behind that failure;
4. `/make.txt` another, whose first two bytes are those of 1: all execute
   again. *A failure*'s `make` has the time again and writes the output
   that couldn't be had in 3. It's a tree of the same identity, so `read`
   would be shown the one it had, whose `big.bin` is lost for good; it's
   shown the new one (`fs::replaced_lost`). Without that it gets `EIO`.

The output has no times: `read` says how long the file is and whether
its bytes are in `make`'s order, which holds whatever the time.

`expected.txt` is the kernel's output (checked by hand: the counts above).

# retry-run

A run of the tool "writer" (`programs/waitpid-kill`'s `bin/writer`:
writes 1 MiB to `/tmp/big`) whose layer (over the root it mounts at `/`) may hold 256
KiB (`Files::ram_limit`, in the tool's setup): the write past it fails as when RAM runs out, so the
kernel aborts the execution (`Process::abort`). An abort isn't a result
of the run's inputs: the run has no status while it's retried (it isn't
ready, and a wait for it goes on), and it's executed again after a
backoff without any input changing; it waits for the outside meanwhile,
which keeps the kernel up. The tool sets a short backoff and a limit
(`Tool::retry_backoff(50, 1_000, 2)`: 50 ms after the first abort in a
row, doubling, two retries; the default is 5 s up to a minute, five
retries). After the last retry the abort is the run's result: status
104 (`Failure::ABORTED`), until what it read changes.

The exit code is that status: the kernel waits for two retries (50 ms,
then 100 ms: the harness checks that 150 ms or more passed), each
aborted again, and the third abort is the answer. Retries are noticed
by the graph's subsystem at a round of the kernel's idle work, at least
every `IDLE_POLL_NS` (100 ms), so a wait may be longer than the backoff.

A second tool runs the same writer with an `openat` the kernel doesn't
serve (`Ctx::unsupported`). That abort isn't to be retried
(`Abort::retry` false): retrying can't serve the call, so the run
executes again only when what it read changes. The wait needs it all
along, so a retry would come within the writer's backoff; the harness
checks that it executed once, aborted that way, with status 104.

A third tool, "flaky", runs `programs/behind-failure`'s `fail 0`
(writes `/made.txt`, exits 0) with an `openat` that aborts the first
execution to be retried (`Process::abort(.., true)`, as a lost
connection would), and serves the retry's. The retry succeeds: two
executions, status ok. A run of `show` mounting its output waits
through the retry (a retrying run isn't ready, not failed: its reader
isn't behind a failure) and executes once, after the success; it prints
`show started: made` on fd 1, which is the kernel's stdout, so it's the
first line of `expected.txt`, before the harness's report.

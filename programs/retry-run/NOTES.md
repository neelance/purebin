# retry-run

A run of the tool "writer" (`programs/aborted-child`'s `bin/writer`:
writes 1 MiB to `/tmp/big`) whose layer (over `Tool::root`) may hold 256
KiB (`Files::ram_limit`, in the tool's setup): the write past it fails as when RAM runs out, so the
kernel aborts the execution (`Process::abort`). An abort isn't a result
of the run's inputs: the run's status is known at once (104,
`EXIT_ABORTED`), and it's executed again after a backoff without any
input changing; its tool keeps the kernel up meanwhile (`keeps_alive`).
The tool sets a short backoff (`Tool::retry_backoff(50, 1_000)`: 50 ms
after the first abort in a row, doubling; the default is 5 s up to a
minute).

The exit code is the run's status once it was executed three times
(`Thrice`), so the kernel waits for two retries (50 ms, then 100 ms:
the harness checks that 150 ms or more passed); each is aborted again.

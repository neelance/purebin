# retry-run

A run of the tool "writer" (`programs/aborted-child`'s `bin/writer`:
writes 1 MiB to `/tmp/big`) whose scratch root may hold 256 KiB
(`Ram::ram_limit`): the write past it fails as when RAM runs out, so the
kernel aborts the execution (`Program::abort`). An abort isn't a result
of the run's inputs: the run's status is known at once (104,
`EXIT_ABORTED`), and it's executed again after a backoff (5 s after the
first abort in a row, doubling up to a minute) without any input
changing; its tool keeps the kernel up meanwhile (`keeps_alive`).

The exit code is the run's status once it was executed twice (`Twice`),
so the kernel waits for the retry; it's aborted again. The test takes
about 5 s (the backoff).

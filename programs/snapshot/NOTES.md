# snapshot

Kernel for a tool whose executions continue a snapshot (`Tool::snapshot`).
`bin/snap` (`user/snap.rs`, musl with pthreads) reads `/in/config`,
makes an eventfd and an epoll instance watching it, starts a helper
thread that waits in `epoll_wait`, sleeps 10 ms (so the helper waits
when the snapshot is taken), then reads its run's entry from descriptor
3: the snapshot point. It hands the entry to the helper through the
eventfd; the helper writes `/out/<entry>`, with a byte the startup
wrote to a pipe (read after the snapshot: its copy has it). A second
helper spins until the main thread has its entry, so it runs on another
core at the snapshot point: the process is frozen and the snapshot taken
once that core has left it (`Process::stop`, `NotStopped::Yet`); each
clone's spinner goes on from there and stops. A third helper opens
`/late/f`, whose bytes come 1 s after they're first asked for (`Late`,
the harness's fetcher, woken by its poll then): at the snapshot point it
waits for them, a wait that only runs `openat` again once they came
(`Ctx::run_again_after`). The snapshot doesn't wait for it: it's dropped,
and each clone's helper runs `openat` again and waits itself. So the
first version's lines say `late file -` (not read when the main thread
had its entry); the second's `L` (here by then).

Three runs (`a`, `b`, `c`) over one input, with the plain engine
(every run executes) and room for as many executions as there are
cores. The first is a fresh process, which stops there as the
snapshot; the others wait for it rather than start fresh beside it.
Each of the three, the first included, continues a clone of it (memory, the
threads, the eventfd, the epoll instance, the pipe, what it read). Then
the input's `/config` changes: the snapshot read it, so it doesn't hold;
the first run of the new version is a fresh process again and takes the
next snapshot, which the three continue. The
output is each run's file and the tool's counts. The syscall summary
shows `clone` and `nanosleep` twice: only the fresh processes started.

## Where the binary comes from

`user/snap.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).

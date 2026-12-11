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
clone's spinner goes on from there and stops.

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

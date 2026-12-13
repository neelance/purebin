# snapshot

Kernel for a tool whose executions continue a startup (`Tool::start`).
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
`/late/f`, whose bytes come 1 s after they're first asked for (an
`async` block waiting on a `clock::Timer`): at the snapshot point it
waits for them, a wait that only runs `openat` again once they came
(`Ctx::run_again_after`). The snapshot doesn't wait for it: it's dropped,
and each clone's helper runs `openat` again and waits itself. So the
first version's lines say `late file -` (not read when the main thread
had its entry); the second's `L` (here by then).

Five runs (`a` to `e`) over one input, with the plain engine (every run
executes) and room for as many executions as there are cores. `d`'s
stage mounts `/more` after `start`, so its clones are of another program
(`Stopped::clone_running` with that program). `e`'s stage is a second
`start` (`+n`): a startup that continues the first one, reads `+n` from
descriptor 3 (`snap` keeps an entry starting with `+` as a prefix and
reads again) and stops at that second read; `e` continues it (`e +n:
...`). So each version takes two snapshots, and six executions continue
one (four runs, the nested startup, `e`). The runs wait for the startup,
an execution of its own that stops at descriptor 3 as the snapshot; each
run continues a clone of it (memory, the threads, the eventfd, the epoll
instance, the pipe, what it read). Then the input's `/config` changes:
the startup read it, so it is taken again, and the four continue the new
one. With config `x`, `snap` exits with 3 before descriptor 3: the
startup is stopped at that exit instead (`Process::hold_exit`), a
snapshot like any other, and each run is a clone that runs the exit (`a:
exit 3`), as a fresh execution would have ended; the nested startup's
clone is held at the same exit, and `e` continues that. So this version
too takes two snapshots, and six executions continue one. With config
`o`, `snap` keeps `/in/config` open at descriptor 3: a regular file,
which a snapshot can't copy. The startup is aborted, not retried until
what it read changes, and its runs are behind that failure (`a: exit
105`), `e` behind the nested startup, which is behind it. With config
`k`, `snap` crashes before descriptor 3: a crash can't be held as an
exit can, so the startup is aborted (`its startup crashed (signal 11)`,
pinned by `expected_log`) and its runs are behind it, as for `o`. With
config `3` both are taken again.

Before the snapshot point `snap` writes `/out/log` (`startup config
N`; the nested startup appends `startup +n`), closed by then; each run
appends `run X`. A clone starts with a copy of its startup's file layer
(`Files::continue_writes`: entries, deletions, `st_dev` and `st_ino`;
bytes shared until written), so `a`'s log is the startup's line and
`run a` only, though `b` to `d` appended to theirs at the same time,
and `e`'s has both startups' lines. With config `w`, `snap` writes the
log and exits with 0 before descriptor 3: each run's clone exits with
0, its output the startup's files (`a: no file`, its log the startup's
line), at both levels. `fopen(..., "a")` asks `fcntl(F_GETFL)`
(`fds.fcntl()`).

The harness waits for each run before printing it: the runs' first
failure is known as soon as `a` has its code, maybe before `e` has
one.

Then a map (`purebin_map::Map`) runs a tool of its own startup (config
`m`, no `/late`) per entry. Its runs hold the startup: with the entries
gone, the runs let go of their results and the startup of its stopped
process; entry `a` back, the startup is taken again (2 snapshots). The
output is each run's file or exit code and the tool's counts. The
syscall summaries show `nanosleep` four times for the first tool and
twice for the map's: only the startups that reached the snapshot point
ran it (with config `o` too, which was then aborted).

## Where the binary comes from

`user/snap.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).

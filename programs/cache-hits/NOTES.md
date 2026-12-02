# cache-hits

Kernel for the action cache's keys and hits, in three parts, one after
another (`purebin_machine::exit_code::phases`), each with tools of its own and a
header line in the output. `expected.txt` was written by hand.

## 1. A run in flight, then its input edited

A run that is never executed. `a` and `b` are runs of the tool "copy"
(`bin/copy` sleeps 50 ms, then copies `/src/in.txt` to `/out/copy.txt`;
its root is a scratch tree) with the same arguments and inputs, each of
its own tool of that name (one tool's runs with the same arguments and
inputs would be one run). `a` is executed first (a miss); `b` decides
while `a`'s execution is in flight (the sleep makes the kernel idle),
waits for it to be stored, then finds `a`'s record and takes its result
without an execution (a hit). Without the wait, `b` would miss too and
execute. `c`, a run of its own tool (`user/show.c`), executes once `b`
has its output (it mounts `b`'s) and shows what it got. Then the harness
edits `/src/in.txt`: `a` is executed again (a miss), `b` must notice the
edit too and get a second hit, and `c` executes again with `b`'s new
output.

The bug this caught (when `b` was still a cached program, not a run): a
program's `Fds` and `Files` used to learn their program at its first
syscall. `b` never makes one, so its `Files` took `c`'s start for its
own and cleared `b`'s read sets; the edit then never reached `b` (1
cache hit instead of 2). Subsystem instances belong to their process
from construction (`Fds::new(p)`).

## 2. Runs that differ only in their arguments

Two runs, `a` and `b`, of the tool `echo` (`user/echo.c`: its argument
into `/out/said.txt`), with argv `one` and `two` and no inputs (a root,
`Tool::root`). They read nothing that tells them apart: only the
arguments do, so a run's key holds argv (and the environment): `b` is
executed instead of taking `a`'s record. Kernel arguments that reach a
run's argv (not part of the kernel image) are covered the same way.

## 3. A labelled tool's key

A tool keyed by a label (`Tool::identity`) has records that stand for
any kernel: what the kernel image held for it must be in them. That's
its root (`Tool::root`) and its own files (`Tool::files`: its binary, at
`/bin/conf`), the harness's, recorded as inputs after the others. Four tools
of one name and label stand for four kernels: `a` executes, `b` (the
same) waits for it and hits, `c` (another `/etc/conf.txt` in its root)
and `d` (another binary, `user/conf2.c`, which writes "v2 " first) miss.

Labelled records are kept across tests (`target/purebin-cache`), so
which run executed depends on earlier runs: the output is each run's
result, which a record of another run would get wrong. The programs
print nothing for the same reason: only an execution's output reaches
the terminal.

## Where the binaries come from

`user/copy.c`, `user/show.c`, `user/echo.c`, `user/conf.c` and
`user/conf2.c`, built by xtask with zig when they changed (`bin/` isn't
in the repository). One syscall table serves them all.

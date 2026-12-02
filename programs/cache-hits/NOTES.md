# cache-hits

Kernel for the action cache's keys and hits, in three parts, one after
another (`purebin_machine::exit_code::phases`), each with tools of its own and a
header line in the output. `expected.txt` was written by hand.

## 1. Two tools, then their input edited

`a` and `b` are runs of two tools with the same binary (`bin/copy`
sleeps 50 ms, then copies `/src/in.txt` to `/out/copy.txt`; its root is
a scratch tree), the same arguments and the same inputs. Each executes:
the action cache keys a run by its tool's position in the kernel, so
another tool's records aren't a run's, whatever its binary (a tool's
setup, which reads can't see, could differ). `c`, a run of its own tool
(`user/show.c`), executes once `b` has its output (it mounts `b`'s) and
shows what it got. Then the harness edits `/src/in.txt`: `a` and `b`
execute again, and `c` executes again with `b`'s new output. An
execution in flight with the same key is waited for only by a labelled
tool's runs (part 3).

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
of one label stand for four kernels: `a` executes, `b` (the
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

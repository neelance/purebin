# cache-hits

Kernel for the action cache's keys and hits, in four parts, one after
another (setup's `async` block), each with tools of its own and a
header line in the output. `expected.txt` was written by hand.

## 1. Two tools, then their input edited

`a` and `b` are runs of two tools with the same binary (`bin/copy`
sleeps 50 ms, then copies `/src/in.txt` to `/copy.txt`; its root is
a scratch tree), the same arguments and the same inputs. Each executes:
the action cache keys a run by its tool's position in the kernel, so
another tool's records aren't a run's, whatever its binary (a tool's
setup, which reads can't see, could differ). `c`, a run of its own tool
(`user/show.rs`), executes once `b` has its output (it mounts `b`'s) and
shows what it got. Then the harness edits `/src/in.txt`: `a` and `b`
execute again, and `c` executes again with `b`'s new output. An
execution in flight with the same key is waited for only by a labelled
tool's runs (part 3).

## 2. Runs that differ only in their arguments

Two runs, `a` and `b`, of the tool `echo` (`user/echo.rs`: its argument
into `/said.txt`), with argv `one` and `two` and no mounts but its
binary's (an empty root). They read nothing that tells them apart: only the
arguments do, so a run's key holds argv (and the environment): `b` is
executed instead of taking `a`'s record. Kernel arguments that reach a
run's argv (not part of the kernel image) are covered the same way.

## 3. A labelled tool's key

A tool keyed by a label (`Tool::identity`) has records that stand for
any kernel: what the kernel image held for it must be in them. That's
its root (a tree mounted at `/`) and its binary (mounted read-only at
`/bin`, `Tool::mount_read_only`), the harness's, recorded as inputs like
any mount. Four tools
of one label stand for four kernels: `a` executes, `b` (the
same) waits for it and hits, `c` (another `/etc/conf.txt` in its root)
and `d` (another binary, `user/conf2.rs`, which writes "v2 " first) miss.

A label for a tool's mounts (`Tool::mounts_identity`) stands for what
they hold: `e` and `f` mount other binaries at `/bin` (`conf2`, `conf`)
under one label, "conf binary 1", so `f`, decided once `e` has its
result, gets `e`'s record and says `v2 one` too. That's the promise the
label makes, broken here on purpose to show the key holds the label, not
the binary. Their key holds no architecture: a kernel of the other
architecture hits their records (measured: `cargo xtask run
--arch=x86_64 cache-hits` after an aarch64 run hit both).

Labelled records are kept across tests (the action cache), so
which run executed depends on earlier runs: the output is each run's
result, which a record of another run would get wrong. The programs
print nothing for the same reason: only an execution's output reaches
the terminal.

## 4. A value a run depends on

A run of `echo` depends on a value of the harness (`Tool::depends_on`),
which is `one`, then `two`, then `one` again. The program sees nothing
of it and reads the same each time, but the value is in the run's key:
it executes for each of the two, and for `one` again it hits the first
record.

## Where the binaries come from

`user/copy.rs`, `user/show.rs`, `user/echo.rs`, `user/conf.rs` and
`user/conf2.rs`, built by xtask with rustc when they changed (`bin/` isn't
in the repository). One syscall table serves them all.

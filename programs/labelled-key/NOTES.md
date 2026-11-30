# labelled-key

A tool keyed by a label (`Tool::identity`) has records that stand for
any kernel: what the kernel image held for it must be in them. That's
its root (`Tool::root`) (the harness's files: recorded as an input after the
others) and its embedded binary (its SHA-256 in the key). Four tools of
one name and label stand for four kernels: `a` executes, `b` (the same)
waits for it and hits, `c` (another `/etc/conf.txt` in its root (`Tool::root`))
and `d` (another binary, `user/conf2.c`, which writes "v2 " first) miss.

Labelled records are kept across tests (`target/purebin-cache`), so
which run executed depends on earlier runs: the output is each run's
result, which a record of another run would get wrong. The programs
print nothing for the same reason: only an execution's output reaches
the terminal.

## Where the binaries come from

`user/conf.c` and `user/conf2.c`, built by xtask with zig when they
changed (`bin/` isn't in the repository).

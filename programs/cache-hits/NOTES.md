# cache-hits

Kernel for a run that is never executed. `a` and `b` are runs of the
tool "copy" (`bin/copy` sleeps 50 ms, then copies `/src/in.txt` to
`/out/copy.txt`; its root is a scratch tree) with the same arguments and
inputs, each of its own tool of that name (one tool's runs with the
same arguments and inputs would be one run). `a` is executed first (a
miss); `b` decides while `a`'s execution is in flight (the sleep makes
the kernel idle), waits for it to be stored, then finds `a`'s record and
takes its result without an execution (a hit). Without the wait, `b`
would miss too and execute. `c`, a program (`user/show.c`), starts once
`b` has its output (it mounts `b`) and shows what it got. Then the harness edits
`/src/in.txt`: `a` is executed again (a miss), and `b` must notice the
edit too and get a second hit.

The bug this caught (when `b` was still a cached program, not a run): a program's `Fds` and
`Files` used to learn their program at its first syscall. `b` never
makes one, so its `Files` took `c`'s start for its own and cleared
`b`'s read sets; the edit then never reached `b` (1 cache hit instead
of 2). Subsystem instances belong to their program from construction
(`Fds::new(p)`).

`bin/copy` and `bin/show` are built from `user/copy.c` and
`user/show.c` by `user/build.sh` (zig). `expected.txt` was written by
hand.

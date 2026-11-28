# cache-hits

Kernel for a cached action whose program never runs. `a` and `b` are the
same action ("copy": `bin/copy` sleeps 50 ms, then copies `/src/in.txt`
to `/out/copy.txt`) with the same inputs. `a` runs first (a miss); `b`
decides while `a`'s run is in flight (the sleep makes the kernel idle),
waits for it to be stored, then finds `a`'s record and publishes it
without running (a hit). Without the wait, `b` would miss too and run.
`c` starts once `b` has published and shows what it got. Then the
harness edits `/src/in.txt`: `a` runs again (a miss), and `b`, whose
reads came from the cache record, must notice the edit too and get a
second hit.

The bug this catches: a program's `Fds` and `Files` used to learn their
program at its first syscall. `b` never makes one, so its `Files` took
`c`'s start for its own and cleared `b`'s read sets; the edit then never
reached `b` (1 cache hit instead of 2). Subsystem instances now belong
to their program from construction (`Fds::new(p)`).

`bin/lua` links to `programs/lua/bin/lua`; `bin/copy` is built from
`user/copy.c` by `user/build.sh` (zig). `expected.txt` was written by
hand.

# argv-key

Two runs, `a` and `b`, of the tool `echo` (`user/echo.c`: its argument
into `/out/said.txt`), with argv `one` and `two` and no inputs (a
scratch root). They read nothing that tells them apart: only the
arguments do, so a run's key holds argv (and the environment): `b` is
executed instead of taking `a`'s record. Kernel arguments that reach a
run's argv (not part of the kernel image) are covered the same way.

`bin/echo` is built by `user/build.sh` (zig; xtask runs it when the source changed).

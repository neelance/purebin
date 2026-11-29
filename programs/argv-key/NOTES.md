# argv-key

Two runs, `a` and `b`, of the tool `echo` (Lua, `files/echo.lua`: its
argument into `/out/said.txt`), with argv `one` and `two` and the same
input (the script). They read nothing that tells them apart: only the
arguments do, so a run's key holds argv (and the environment): `b` is
executed instead of taking `a`'s record. Kernel arguments that reach a
run's argv (not part of the kernel image) are covered the same way.

`bin/lua` is `programs/lua`'s (a link).

# argv-key

Two programs, `a` and `b`, are the same cached action, `echo` (Lua,
`files/echo.lua`: its argument into `/out/said.txt`), with argv `one` and
`two`. They read nothing that tells them apart: only the arguments do,
so the action's key holds argv (and the environment): `b` runs instead
of taking `a`'s record. Kernel arguments that reach a program's argv
(not part of the kernel image) are covered the same way.

`bin/lua` is `programs/lua`'s (a link).

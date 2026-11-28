# idle-checks

A Lua program reads `/src/in.txt` of a `Source` and prints it, under a
rerun rule (`sys::rerun::when_changed`). Then the kernel is idle 30
times with nothing changed: the rule checks each time, but it should
re-read what the program read (re-hash the file) only once, then see
from the source still holding the same tree that nothing changed. After the edit: one
re-read finds the change, the program runs again, and its new reads
are verified once: 3 in all.

`bin/lua` is `programs/lua`'s (a link).

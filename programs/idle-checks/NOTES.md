# idle-checks

A C program (`user/read.c`) reads `/src/in.txt` of a `Source` and
prints it. Once it
exited, the harness checks its reads again (`Reads::changed`, what a
rule watching it does at each idle check) 30 times with nothing
changed: only the first re-reads what the program read (re-hashes the
file); the others see the source still holding the same tree. After an
edit, the next check re-reads and finds `/src/in.txt` changed: 2 in all.

`bin/read` is built by `user/build.sh` (zig; xtask runs it when the source changed).

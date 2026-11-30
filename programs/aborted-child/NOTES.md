# aborted-child

`bin/parent` (C, musl, `user/parent.c`) starts `bin/writer`
(`user/writer.c`) with `posix_spawn` and waits for it with `waitpid`. The
writer writes 1 MiB to `/tmp/big`, but the root file system may hold
only 256 KiB (`Ram::ram_limit`): the write that goes past it fails as
when RAM runs out, which the kernel doesn't count as the program's doing,
so it aborts the writer's run (`Program::abort`). The parent must still
learn that its child ended: `waitpid` reports it killed by signal 9, as
Linux reports a process the kernel killed.

The binaries are built by `user/build.sh` (zig; xtask runs it when the source changed).

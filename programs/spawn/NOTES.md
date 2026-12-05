# spawn

`bin/parent` (C, musl, `user/parent.c`) starts `bin/child` with
`posix_spawn`: musl's `posix_spawn` makes a child with `clone(CLONE_VM |
CLONE_VFORK)` that runs on a stack in the parent's memory, applies the file
actions (`dup2` of the pipe's write end to stdout) to its own copy of the
descriptor table, and calls `execve`. The parent waits until then, reads the
pipe to its end and reaps the child with `waitpid` (exit code 3). A second
`posix_spawn` of `/usr/bin/nope` fails with `ENOENT`: the child's `execve`
is refused, it reports the errno through musl's internal `O_CLOEXEC` pipe
and exits with 127, and `posix_spawn` reaps it and returns the error.

Then `fork` (musl: `clone(SIGCHLD)`, no `CLONE_VM`): the child gets a copy
of the parent's memory, changes a variable in it and execs `bin/child`; the
parent, which goes on at once, still sees its own value. Before its exec
the child answers the parent over a `socketpair` (`AF_UNIX`, a connected
pair from `purebin_net`, in no `Net`); its end closes at the exec
(`SOCK_CLOEXEC`), so the parent reads to end of file. The parent waits
with `waitid`: once with `WNOWAIT` (the child stays), then reaping it.

Which program an `execve` runs is the harness's decision (`procs.on_exec`
on the parent's program): `/usr/bin/child` runs the `child` program;
nothing is looked up in a file system (there is none here).

Shortcuts (see `purebin_posix::spawn`): no signals (no `SIGCHLD`); `rt_sigprocmask`
is accepted and ignored; the child's descriptor table and `Files` (none
here) are made by its program's setup.

The binaries are built by xtask from `user/*.c` (zig) when they change.

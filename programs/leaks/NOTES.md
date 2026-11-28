# leaks

`bin/spawner` (from `user/spawner.c`, built by `user/build.sh` with zig)
starts itself as a child 100 times (`posix_spawn`: vfork, then `execve`
into the `child` template), waiting for each. After the 10th and the
100th it calls `sync()`, which the harness answers by measuring the
kernel's memory: heap bytes in use (`purebin::heap::stats`) and RAM in use
(`mmu::free_memory`). The second measurement must equal the first: a
process made at run time costs nothing once its template's images
(syscall table, `Fds`, ...) are pooled, and its argv, environment and
working directory are its own and go with it.

What it caught: a page per process (a released process's subsystem
table was overwritten, not freed), then the per-process `Fds` (two per
child: the vfork child's and the exec'd image's), the parent's setup
running again for each child (a `Pipes`), and the strings `execve` copied
(path, argv, envp), all leaked.

What it doesn't cover: trees' file contents and the map's outputs (their
bytes are still `&'static`: `docs/IDEAS.md`, "Freeing trees").

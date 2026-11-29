# pipeline

Kernel for `lua /gen.lua | wc`: two programs in one kernel, each with its
own address space, descriptor table and syscall handlers, connected by a
pipe (`sys::pipe::new`, wired with `fds.set`). It tests running several
programs, not an application.

- `bin/lua` is a link to `programs/lua/bin/lua` (the kernel includes it
  through the link; xtask follows it to symbolize lua's addresses).
- `bin/wc` is `user/wc.c` (zig, static musl): counts lines, words and
  bytes on stdin and prints an FNV-1a hash of them, so the output shows
  the data arrived complete and in order.
- `files/gen.lua` writes about 100 KB, more than a pipe holds (64 KiB), so
  lua blocks on a full pipe, wc runs, and they take turns.
- lua exits first; its descriptors close, so wc reads end of file, prints
  and exits. The kernel's exit code is wc's, as a shell pipeline's
  status (`purebin::exit_code::last(&[lua, wc])`).

`expected.txt` is the output of the same pipeline on Linux (7.1, arm64, a
Podman VM), identical over two runs:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
COPYFILE_DISABLE=1 tar --no-xattrs -chf - bin/lua bin/wc files/gen.lua | podman machine ssh 'd=$(mktemp -d) && cd $d && tar -xf - && chmod +x bin/* && ./bin/lua files/gen.lua | ./bin/wc; cd / && rm -rf $d'
```

## Shortcuts taken

- lua: as in `programs/lua` (`munmap` frees the pages' RAM, but the
  addresses are never reused).
- The pipe returns a short count when a write only partly fits (Linux
  would block until it all fit); musl's stdio writes the rest.

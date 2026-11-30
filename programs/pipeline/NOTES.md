# pipeline

Kernel for `gen | wc`: two programs in one kernel, each with its
own address space, descriptor table and syscall handlers, connected by a
pipe (`sys::pipe::new`, wired with `fds.set`). It tests running several
programs, not an application.

- `bin/gen` and `bin/wc` are `user/gen.c` and `user/wc.c` (zig, static
  musl, `user/build.sh`). wc counts lines, words and
  bytes on stdin and prints an FNV-1a hash of them, so the output shows
  the data arrived complete and in order.
- gen writes about 100 KB, more than a pipe holds (64 KiB), so it
  blocks on a full pipe, wc runs, and they take turns.
- gen exits first; its descriptors close, so wc reads end of file, prints
  and exits. The kernel's exit code is wc's, as a shell pipeline's
  status (`purebin::exit_code::last(&[gen, wc])`).

`expected.txt` is the output of the same pipeline on Linux (7.1, arm64, a
Podman VM), identical over two runs, recorded when gen was a Lua script
writing the same bytes (gen.c's output gives the same counts and hash
here). To check it there again:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
COPYFILE_DISABLE=1 tar --no-xattrs -chf - bin/gen bin/wc | podman machine ssh 'd=$(mktemp -d) && cd $d && tar -xf - && chmod +x bin/* && ./bin/gen | ./bin/wc; cd / && rm -rf $d'
```

## Shortcuts taken

- The pipe returns a short count when a write only partly fits (Linux
  would block until it all fit); musl's stdio writes the rest.

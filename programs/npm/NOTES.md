# npm

Kernel for `npm --version`: npm 11.20.0, as shipped in the Node.js
tarball, running on the official Node.js build (v26.13.1, see
`programs/node`). Node and npm's ~2,000 files are downloaded by the kernel
(`programs/node/src/dist.rs`, from nodejs.org the first time, then from
the cache); npm is mounted read-only at `/usr/lib/node_modules/npm`; the root is a writable `Ram` (Node writes
its compile cache to `/tmp`) holding glibc's loader and Node's libraries.

`expected.txt` is the output on Linux (7.1, arm64, a Podman VM), with the
same binary, libraries and npm, run from a directory holding `node` and
`npm/` (from the tarball's `bin/node`, `lib/node_modules/npm`) and
`libatomic.so.1` (`programs/node/bin/lib`):

```bash
COPYFILE_DISABLE=1 tar --no-xattrs -cf - node npm libatomic.so.1 | podman machine ssh 'd=$(mktemp -d) && cd $d && tar -xf - && HOME=$d LD_LIBRARY_PATH=. ./node --single-threaded npm/bin/npm-cli.js --version'
```


## Shortcuts taken

All of `programs/node`'s (`--single-threaded`, no io_uring, no
capabilities, ignored `mprotect`/`munmap`/`madvise`/`prctl`), plus:

- `socket` fails with `EAFNOSUPPORT` (`sys::no_sockets`): no networking;
  `os.networkInterfaces()` sees none. `npm --version` needs no network.
- `getppid` is 0 (no parent).
- `HOME=/root` and `PATH=/usr/bin` are the whole environment.

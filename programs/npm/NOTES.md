# npm

Kernel for `npm --version`: npm 11.20.0, as shipped in the Node.js
tarball, running on the official Node.js build (v26.13.1, see
`programs/node`). npm's ~2,000 files come from one embedded tar archive,
mounted read-only at `/usr/lib/node_modules/npm`
(`sys::fs::ReadOnly::from_tar`); the root is a writable `Ram` (Node writes
its compile cache to `/tmp`) holding glibc's loader and Node's libraries.

`expected.txt` is the output on Linux (7.1, arm64, a Podman VM), with the
same binary, libraries and archive:

```bash
cd programs/node
COPYFILE_DISABLE=1 tar --no-xattrs -cf - -C bin node npm.tar -C lib libatomic.so.1 | podman machine ssh 'd=$(mktemp -d) && cd $d && tar -xf - && mkdir npm && tar -xf npm.tar -C npm && HOME=$d LD_LIBRARY_PATH=. ./node --single-threaded npm/bin/npm-cli.js --version'
```

The binary and the archive aren't committed: `programs/node/user/fetch.sh`
downloads Node and builds `bin/npm.tar` from it. `bin/node` here links to
`programs/node/bin/node` (for symbols); the kernel includes Node's files
by relative path. Without them, `xtask test` skips this program.

## Shortcuts taken

All of `programs/node`'s (`--single-threaded`, no io_uring, no
capabilities, ignored `mprotect`/`munmap`/`madvise`/`prctl`), plus:

- `socket` fails with `EAFNOSUPPORT` (`sys::no_sockets`): no networking;
  `os.networkInterfaces()` sees none. `npm --version` needs no network.
- `getppid` is 0 (no parent).
- `HOME=/root` and `PATH=/usr/bin` are the whole environment.

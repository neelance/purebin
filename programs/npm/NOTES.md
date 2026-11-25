# npm

Kernel for `npm --version`: npm 11.20.0 (nixpkgs' `nodejs-slim_26`
npm output) running on Node.js 26.13.1 from nixpkgs (see
`programs/node`). Node, npm's ~2,000 files and their libraries come from
the Nix binary cache (`programs/node/src/dist.rs`, the first time, then
from the cache); the store is mounted at `/nix/store`, npm read-only at
`/usr/lib/node_modules/npm`; the root is a writable `Ram` (Node writes
its compile cache to `/tmp`).

`expected.txt` is the output on Linux (7.1, arm64, a Podman VM) of the
same npm version with the official Node build, which this kernel ran
before.


## Shortcuts taken

All of `programs/node`'s (`--single-threaded`, no io_uring, no
capabilities, ignored `mprotect`/`munmap`/`madvise`/`prctl`), plus:

- `socket` fails with `EAFNOSUPPORT` (`sys::no_sockets`): no networking;
  `os.networkInterfaces()` sees none. `npm --version` needs no network.
- `getppid` is 0 (no parent).
- `HOME=/root` and `PATH=/usr/bin` are the whole environment.

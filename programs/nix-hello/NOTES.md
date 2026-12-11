# nix-hello

nixpkgs' `hello` (GNU hello 2.12.3 for aarch64-linux, built with glibc)
from cache.nixos.org, run with `--greeting`. The harness pins one store
path (`/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3`, from
Hydra's `nixpkgs:unstable:hello.aarch64-linux`); `purebin_fetch::nix` fetches its
closure (hello, glibc, libgcc, libidn2, libunistring), checks each
narinfo's signature (cache.nixos.org's key) and each NAR's hashes, and
unpacks them into the downloads' store. The program, a tool's run, sees only its
closure at `/nix/store` (`hello.store()`: an input, so it executes once
the closure is all there); after it ran, the harness lists what that view
holds (store path names without their hashes, in the store's order):
the five store paths, not the fetcher's curl, which the same store has.
The binary names its loader and libraries by full store path: no search
paths to set up.

A second boot takes everything from the cache (`xtask test` copies the
narinfos and NARs into each test's cache, so the test needs no network
once they were fetched).

## Shortcuts taken

- `getrandom` is real randomness; hello prints none of it.
- The store is in RAM (about 48 MB here, glibc's locale data most of it).

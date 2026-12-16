# late-loader

nixpkgs' `hello` (`programs/nix-hello`'s pins), dynamically linked, from a
store whose every directory and file is known by its hash and comes 2 ms
after something first asks for it. It starts twice, each time from a late
store of its own:

- as a tool's run, which starts once its binary and the dynamic loader the
  binary names (`PT_INTERP`) are here (`fs::file_at`);
- exec'd by `start` (`user/start.rs`), a static program that is all there:
  the `execve` waits for both.

The kernel maps both itself, so neither can be waited for later. The
libraries (`libc.so.6`) the loader opens, and its opens wait. Each run
asks for these three files alone.

## Shortcuts taken

- `getrandom` is real randomness; hello prints none of it.

## Where the binary comes from

`user/start.rs`, built by xtask with rustc when it changed (`bin/` isn't in
the repository). `hello` is fetched from cache.nixos.org.

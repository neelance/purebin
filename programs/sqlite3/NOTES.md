# sqlite3

Kernel for nixpkgs' SQLite 3.54.0 shell (aarch64-linux, glibc, from
cache.nixos.org), run as `sqlite3 -readonly /data/app.db` with
`files/queries.sql` on stdin, no env.

## Shortcuts taken

- `fcntl` locks (`F_SETLK`/`F_SETLKW`) are always granted (`fds.fcntl()`).
  Safe: single process, single thread, and the database is opened read-only.
- `faccessat` (`sys::fs::faccessat`): embedded files exist and are readable,
  anything else is `ENOENT`. Safe: SQLite only checks for the database and
  its (absent) journal files.
- `/data` is not a directory in the fs (`newfstatat("/data")` → `ENOENT`);
  SQLite's path canonicalisation tolerates it and only needs the file.
- `munmap` frees the pages' RAM, but the addresses are never reused (a
  20 KiB db needs little).
- No `HOME`: the shell asks glibc for the user's entry (glibc tries nscd
  over a Unix socket: refused, `sys::no_sockets`), prints a warning to
  stderr and skips `~/.sqliterc`.
- `mprotect` does nothing (every page is read/write/execute).
- `getrandom` is deterministic.
- Signals are never delivered; the shell only installs SIGINT/SIGPIPE handlers.
- All ready-made handler shortcuts apply (uid 0, pid 1, one CPU, clock at
  2026-01-01). The queries don't print time, pid, or random values.

## Where the binary comes from

The Nix store: the harness pins the shell's store path
(`/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin`, from
Hydra's `nixpkgs:unstable:sqlite.aarch64-linux`, build 354663314);
`purebin_fetch::nix` fetches its closure (it, glibc, zlib) with every
signature and hash checked, and the program sees it at `/nix/store`,
where its loader and libraries are by full path. `files/app.db` and
`files/queries.sql` are the database and stdin.

## History

The kernel originally had custom `fcntl` (locks) and `faccessat` handlers;
both became library handlers after this program's M5 run.

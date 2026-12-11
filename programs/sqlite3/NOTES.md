# sqlite3

Kernel for nixpkgs' SQLite 3.54.0 shell (aarch64-linux, glibc, from
cache.nixos.org), run twice, one after the other
(`purebin_machine::exit_code::phases`), each a tool's run (its closure an input) with files of its own
and the same syscall table, no env:

1. `sqlite3 -readonly /data/app.db` with `files/queries.sql` on stdin:
   queries on the embedded database.
2. `sqlite3 /data/new.db` with `files/script.sql` on stdin: it creates a
   new database, inserts 2000 rows in a transaction, creates an index,
   updates, deletes, queries, and runs `PRAGMA integrity_check`. The
   database (~400 KB) and its rollback journal (`/data/new.db-journal`,
   created and deleted on every commit) live in the process's layer.

## How the expected output was made

The first part: the kernel's output, checked by hand. The second: the
Mac's own `sqlite3` (3.54.0) on the same script:

```bash
sqlite3 new.db < files/script.sql
```

It matches exactly, including `PRAGMA page_count` (100), so the database
pages SQLite wrote through our kernel have the same layout as on a real
file system.

## Shortcuts taken

- `fcntl` locks (`F_SETLK`/`F_SETLKW`) are always granted (`fds.fcntl()`).
  Safe: one process at a time, single thread.
- `fchown` (SQLite gives the journal the database's owner when running as
  root) does nothing: every file belongs to root. `fsync` and `fdatasync`
  do nothing: files are in RAM, there is nothing to make durable.
- `mremap` grows by copying (the old pages are freed).
- `faccessat` (`purebin_posix::fs::faccessat`): embedded files exist and are readable,
  anything else is `ENOENT`. Safe: SQLite only checks for the database and
  its (absent) journal files.
- The first run's `/data` is only the database's parent (made with it);
  the second's is an empty directory.
- `munmap` frees the pages' RAM, but the addresses are never reused (a
  20 KiB db needs little).
- No `HOME`: the shell asks glibc for the user's entry (glibc tries nscd
  over a Unix socket: refused, `purebin_posix::no_sockets`), prints a warning to
  stderr and skips `~/.sqliterc`.
- `mprotect` does nothing (every page is read/write/execute).
- `getrandom` is real randomness (SQLite seeds its PRNG with it).
- Signals are never delivered; the shell only installs SIGINT/SIGPIPE handlers.
- All ready-made handler shortcuts apply (uid 0, pid 1, every core as a CPU).
  The clock is real: the queries don't print time, pid, or random values.

## Where the binary comes from

The Nix store: the harness pins the shell's store path
(`/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin`, from
Hydra's `nixpkgs:unstable:sqlite.aarch64-linux`, build 354663314);
`purebin_fetch::nix` fetches its closure (it, glibc, zlib) with every
signature and hash checked, and the program sees it at `/nix/store`,
where its loader and libraries are by full path. `files/app.db` and
`files/queries.sql` are the first run's database and stdin,
`files/script.sql` the second's stdin.

## History

The kernel originally had custom `fcntl` (locks) and `faccessat` handlers;
both became library handlers after this program's M5 run.

# sqlite3

Kernel for `bin/sqlite3` (SQLite 3.54.1 shell), run as
`sqlite3 -readonly /data/app.db` with `files/queries.sql` on stdin, no env.

## Shortcuts taken

- `fcntl` `F_SETLK`/`F_SETLKW` (6/7) return 0 without locking. Safe: single
  process, single thread, and the database is opened read-only.
- `faccessat` returns 0 if the path is an embedded file, else `ENOENT`; the
  mode argument is ignored. Safe: the shell only checks that `/data/app.db`
  exists.
- `/data` is not a directory in the fs (`newfstatat("/data")` → `ENOENT`);
  SQLite's path canonicalisation tolerates it and only needs the file.
- `MUNMAP` is ignored (memory never freed; 128 MiB is plenty for a 20 KiB db).
- No `HOME`: the shell prints a warning to stderr and skips `~/.sqliterc`.
- Signals are never delivered; the shell only installs SIGINT/SIGPIPE handlers.
- All ready-made handler shortcuts apply (uid 0, pid 1, one CPU, clock at
  2026-01-01). The queries don't print time, pid, or random values.

## Where the binary comes from

`user/build.sh`: downloads the SQLite 3.54.1 amalgamation (SHA3-256 checked)
and builds with zig, `-DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION`.
`files/app.db` and `files/queries.sql` are the database and stdin.

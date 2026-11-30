# sqlite3-rw

Kernel for nixpkgs' SQLite 3.54.0 shell (the same store path as
`programs/sqlite3`)
creating and writing a new database: `sqlite3 /data/new.db` with
`files/script.sql` on stdin. It inserts 2000 rows in a transaction, creates
an index, updates, deletes, queries, and runs `PRAGMA integrity_check`. The
database (~400 KB) and its rollback journal (`/data/new.db-journal`,
created and deleted on every commit) live in kernel RAM.

## How the expected output was made

The Mac's own `sqlite3` (3.54.0) on the same script:

```bash
sqlite3 new.db < files/script.sql > expected.txt
```

It matches exactly, including `PRAGMA page_count` (100), so the database
pages SQLite wrote through our kernel have the same layout as on a real
file system.

## Shortcuts taken

- `fcntl` locks always granted: single process.
- `fchown` (SQLite gives the journal the database's owner when running as
  root) does nothing: every file belongs to root.
- `fsync` does nothing: files are in RAM, there is nothing to make durable.
- `mremap` grows by copying (the old pages are freed); `munmap` frees the
  pages' RAM, but the addresses are never reused.
- No directories: `/data/new.db` is created without a `/data` directory.
- `fdatasync` does nothing too.
- No `HOME`: the shell warns on stderr that it can't read `~/.sqliterc`
  (glibc's nscd lookup over a Unix socket is refused first).
- `mprotect` does nothing; `getrandom` is deterministic.

## Where the binary comes from

The Nix store, as in `programs/sqlite3` (the same pinned store path).

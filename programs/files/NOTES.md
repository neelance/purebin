# files

Kernel for `bin/files`: a test of writable in-memory files. It creates,
appends to, extends (with a hole), truncates, renames and unlinks files,
writes a 1 MiB file, uses stdio on files, and edits the embedded
`/data/in.txt` in place.

## How the expected output was made

The program takes a base directory as `argv[1]`. The kernel passes `/`.
Its C version (`user/files.c`, replaced by `user/files.rs` in 309d097)
ran natively on a Mac with a scratch directory `root` as `argv[1]`,
holding `data/in.txt` ("original contents" and a newline); its stdout
is `expected.txt`. The Rust file can't run there: its constants are
Linux's.

So `expected.txt` is what macOS's real file system does, not what our
kernel does. The same run produces `expected_files/`: `root/data/in.txt`
(edited in place) and `root/report.txt` (created). The kernel exports
both (`files.export`) and `xtask test` compares them byte for byte.

## Shortcuts taken

- Library file system shortcuts (see `crates/purebin-posix/src/fs.rs`): no directories
  (`/tmp_a.txt` etc. need no parent directory).
- `munmap` frees the pages' RAM, but the addresses are never reused.

## Where the binary comes from

`user/files.rs`, built by xtask (rustc, musl, static).

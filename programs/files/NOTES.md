# files

Kernel for `bin/files`: a test of writable in-memory files. It creates,
appends to, extends (with a hole), truncates, renames and unlinks files,
writes a 1 MiB file, uses stdio on files, and edits the embedded
`/data/in.txt` in place.

## How the expected output was made

The program takes a base directory as `argv[1]`. The kernel passes `/`.
`expected.txt` is the output of a C program making the same calls
(`user/files.c`, in the history), run natively on a Mac with a scratch
directory `root` as `argv[1]`, holding `data/in.txt` ("original
contents" and a newline). `user/files.rs` can't run there: its
constants are Linux's.

So `expected.txt` is what macOS's real file system does, not what our
kernel does. The same run produces `expected_files/`: `root/data/in.txt`
(edited in place) and `root/report.txt` (created). The kernel exports
both (`files.export`) and `xtask test` compares them byte for byte.

## Shortcuts taken

- `munmap` frees the pages' RAM, but the addresses are never reused.

## Where the binary comes from

`user/files.rs`, built by xtask (rustc, musl, static).

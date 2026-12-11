# files

Kernel for `bin/files`: a test of writable in-memory files. It creates,
appends to, extends (with a hole), truncates, renames and unlinks files,
writes a 1 MiB file, uses stdio on files, and edits the embedded
`/data/in.txt` in place.

## How the expected output was made

The program takes a base directory as `argv[1]`. The kernel passes `/`;
its C version (`user/files.c`, before `user/files.rs` replaced it: the
Rust file's constants are Linux's) ran natively on a Mac against a
scratch directory:

```bash
clang -O2 -o files-host user/files.c
mkdir -p root/data && printf 'original contents\n' > root/data/in.txt
./files-host root > expected.txt
```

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

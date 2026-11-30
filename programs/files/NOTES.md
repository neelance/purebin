# files

Kernel for `bin/files`: a C test of writable in-memory files. It creates,
appends to, extends (with a hole), truncates, renames and unlinks files,
writes a 1 MiB file, uses stdio on files, and edits the embedded
`/data/in.txt` in place.

## How the expected output was made

`user/files.c` takes a base directory as `argv[1]`. The kernel passes `/`;
on a Mac it runs natively against a scratch directory:

```bash
clang -O2 -o files-host user/files.c
mkdir -p root/data root/out && printf 'original contents\n' > root/data/in.txt
./files-host root > expected.txt
```

So `expected.txt` is what macOS's real file system does, not what our
kernel does. The same run produces `expected_files/`: `root/data/in.txt`
(edited in place) and `root/out/report.txt` (created). The kernel exports
both (`files.export`) and `xtask test` compares them byte for byte. (On the
host, `root/out/` must exist first; the kernel has no directories.)

## Shortcuts taken

- Library file system shortcuts (see `crates/purebin-posix/src/fs.rs`): no directories
  (`/tmp_a.txt` etc. need no parent directory).
- `munmap` frees the pages' RAM, but the addresses are never reused.

## Where the binary comes from

`user/files.c`, built by xtask (zig, musl, static).

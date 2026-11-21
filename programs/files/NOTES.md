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
mkdir -p root/data && printf 'original contents\n' > root/data/in.txt
./files-host root > expected.txt
```

So `expected.txt` is what macOS's real file system does, not what our
kernel does.

## Shortcuts taken

- Library file system shortcuts (see `purebin/src/fs.rs`): no directories
  (`/tmp_a.txt` etc. need no parent directory), memory never freed.
- `munmap` ignored.

## Where the binary comes from

`user/build.sh` (zig, musl, static).

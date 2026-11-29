# lua

Kernel for `bin/lua`: the Lua 5.4.7 interpreter running `files/main.lua`
(`lua /main.lua /data/words.txt`). The script counts words in a data file,
seeks, reads the whole file, reads a line from stdin and opens a missing file.

## Shortcuts taken

- Files are the two embedded ones (the script only reads them); there are no
  directories.
- `munmap` frees the pages' RAM, but the addresses are never reused.
- Signals are ignored (lua.c only installs a SIGINT handler).
- `clock_gettime` starts at 2026-01-01; Lua only uses it to seed `math.random`,
  which the script doesn't use.

## Things worth knowing

- Built with zig's musl, so malloc is Zig's allocator (mmap + CPU count).
- musl's stdio reads files with `readv` (user buffer + FILE buffer) and seeks
  with `lseek`.

## Where the binary comes from

`user/build.sh` downloads Lua 5.4.7 from lua.org, checks its SHA-256
(published on lua.org/ftp), and builds `src/*.c` minus `luac.c` with
`zig cc -target aarch64-linux-musl -static -O2 -DLUA_USE_POSIX`, then strips
debug info. Needs curl, zig and rustc on PATH.

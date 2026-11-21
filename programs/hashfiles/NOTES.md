# hashfiles

Kernel for `bin/hashfiles`: prints the SHA-256 and size of each file on its
command line (`/data/hello.txt`, `/data/blob.bin`, `/data/missing.bin`) and
exits with 1 because the last one doesn't exist.

## Shortcuts taken

- **Files:** `/data/hello.txt` and `/data/blob.bin` are read-only in-memory
  files (`k.file`); `/data/missing.bin` is simply not registered, so
  `openat` returns `ENOENT` and std prints "No such file or directory (os error 2)".
- **`fcntl`:** `sys::io::fcntl_cloexec` — musl's `open` calls
  `fcntl(fd, F_SETFD, FD_CLOEXEC)` after the `O_CLOEXEC` open std does. It
  succeeds and does nothing (there is no `exec`). Any other `fcntl` command
  would fail with `EINVAL`; this binary uses none.
- **`fstat` / `newfstatat`:** ready-made; only `st_size` matters here
  (`fs::read` uses it as a capacity hint, `fs::metadata().len()` is printed).
  Mode 0444 and boot-time timestamps are never looked at.
- **Memory:** `munmap` and `mprotect` do nothing (memory is never freed or
  protected). The program maps well under 1 MiB in total (largest: ~200 KiB
  for the SHA-256 message copy of `blob.bin`), so never reusing it is fine.
- **Rust std startup:** `ppoll` (fds 0-2 reported open), `rt_sigaction`,
  `rt_sigprocmask`, `sigaltstack` (signals never delivered) — all ready-made
  shortcuts; the program doesn't depend on any of them.
- No stdin and no environment variables: argv is all the program gets.

Every registered handler is used (checked with `cargo xtask trace`). Notably
*not* used: `statx` (Rust std on musl goes straight to `fstat`), `lseek`,
`ioctl`, `getrandom`, `clock_gettime`.

## Where the binary comes from

- Built from `user/` (Rust 2024, std, no dependencies) with `user/build.sh`:
  `cargo build --release` for `aarch64-unknown-linux-musl`, linked with
  `rust-lld`, then `llvm-objcopy --strip-debug` (symbols kept). The binary in
  `bin/` was supplied pre-built and copied as-is (not rebuilt here).
- `files/` holds the two data files it reads.

# sysinfo

Kernel for `bin/sysinfo`: prints uname fields, cwd, the local date, pid/uid/gid.

## Shortcuts taken

- `uname` (`purebin_posix::process::uname`): fixed strings `Linux` / `purebin` /
  `6.1.0-purebin` / `#1` / `aarch64` / domain `(none)`.
- `getcwd` (`purebin_posix::fs::getcwd`): always `/` (matches how purebin resolves
  relative paths).
- `getuid`, `getgid` (`purebin_posix::process::getuid_root`): always 0 (root).
- `getpid`: always 1.
- `clock_gettime`: the harness's own `new_year`, always 2026-01-01
  00:00:00 UTC, so the printed date is the same every run (the kernel's
  clock is the real time). The program reads no other clock.
- Time zone: musl looks for `TZ` (no environment) and then opens
  `/etc/localtime`; `purebin_posix::fs::openat` returns `ENOENT` (no such file), so musl
  falls back to UTC, which prints `UTC` for `%Z`. If a file system with
  `/etc/localtime` is ever added, this output changes.
- `ioctl(TCGETS)` on stdout fails with `ENOTTY`, so musl fully buffers stdout
  (after the first line, which is written before musl notices).
- No `brk`/`mmap`: the program doesn't allocate.

## Library changes made for this program

- Added `purebin_posix::process::uname`, `purebin_posix::process::getuid_root` (also for
  `GETEUID`/`GETGID`/`GETEGID`) and `purebin_posix::fs::getcwd`, all in `purebin_machine::ready::ALL`.

## Where the binary comes from

- xtask builds `bin/sysinfo` from `user/sysinfo.rs` with
  `rustc --target aarch64-unknown-linux-musl -C opt-level=2`, then strips debug info.

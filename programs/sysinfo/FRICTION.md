# Friction log: sysinfo

Written as I went. Each entry: what I was trying to do, what happened, what would have helped.

## 1. Ready-made handler table has a duplicated header row

- Trying to: scan the "Ready-made handlers" table in `docs/WRITING_A_KERNEL.md`.
- Happened: the markdown starts with a 2-column header (`Handler | Shortcut`) followed by a
  3-column header (`Syscall(s) | Handler | Shortcut`), so it renders as a broken table.
  Readable in raw form, but sloppy.
- Would help: delete the stale 2-column header.

## 2. `cargo xtask new` doesn't take the source, build script or expected output

- Trying to: scaffold the program with everything I was given.
- Happened: `new` copies only the binary. I copied `sysinfo.c`, `build.sh` and `expected.txt`
  in by hand. Fine, and the "next:" hint does mention expected.txt. Minor.
- Would help: nothing needed; maybe have `new` print the layout (`user/`, `files/`) it expects.

## 3. No ready-made `uname`, `getcwd`, `getuid`/`getgid`

- Trying to: run past `uname`, which the stop report flagged with "no ready-made handler".
- Happened: I wrote them as library handlers (they're generic: any C program calling
  `uname`/`getcwd`/`getuid` needs them). Needed to read `purebin/src/sys/process.rs`,
  `sys/fs.rs` and `sys/mod.rs` to see the conventions, the `ALL` table, and which `Errno`
  constants exist (`ERANGE` is in `syscall.rs`). Easy, but the guide doesn't list the
  `Errno` constants or say where they live.
- Also guessed the values: `nodename: purebin`, `release: 6.1.0-purebin` come from
  `expected.txt`, so the "spec" here really is the expected file. The guide has no
  conventions for identity values (hostname, kernel release, uid) a kernel should report.
- Would help: a "system identity" row in the handler table (or those handlers existing),
  and a one-liner in the guide: "Errno constants: `purebin::Errno::*`, see `syscall.rs`".

## 4. First output line appears before later syscalls, rest at the end

- Trying to: understand why `sysname:  Linux` printed before the stop at `getcwd` but
  `nodename:` didn't.
- Happened: thought my uname handler might be broken for later fields. `trace` showed
  musl's stdout starts line-buffered, writes the first line, then the `ioctl(TCGETS)`
  failure switches it to full buffering. Not a kernel problem.
- Would help: a sentence in the guide: "stdout isn't a tty, so musl buffers output; a
  STOP may hide lines the program already printed. Use `trace` to see writes."

## 5. Time zone fallback is implicit

- Trying to: get `%Z` = `UTC`.
- Happened: the trace showed musl opens `/etc/localtime`; registering `sys::fs::openat`
  (ENOENT) was enough. I knew musl's fallback from memory; the guide says nothing about
  time zones. Also, the expected `00:00` relies on the clock starting at the boot epoch
  and the run finishing within a minute — not stated anywhere except the time.rs comment.
- Would help: a "Time" note in the guide: "localtime → `/etc/localtime` ENOENT → UTC;
  wall clock = 2026-01-01 00:00 UTC + uptime".

## 6. What went well

- Every stop report pointed straight at the next syscall with the call site
  (`<do_tzset+0x1f0>`, `<__map_file+0x28>`), so I never had to disassemble anything.
- Once a handler is in `sys::ALL`, the stop report suggests it immediately (seen for
  `getcwd`), which confirmed my library change was wired up.
- Copying `programs/hello-c/src/main.rs`'s set as a starting point skipped three iterations.

## Summary

- `cargo xtask run` iterations: 7 (plus 1 `trace`, then `test`).
- Verdict: smooth. The guide plus the stop reports were enough to finish in under ten
  minutes of work. The only real gap is that common "identity" syscalls (uname, getcwd,
  getuid) had no ready-made handlers, which forced reading library source for
  conventions; those now exist. Small doc fixes: the broken table header, buffering
  note, time/timezone note, where `Errno` constants live.

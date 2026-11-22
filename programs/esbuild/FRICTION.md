# Friction log: esbuild (M7)

Written as I go. Each entry: what I was trying to do, what happened, what
would have helped.

## Setup

1. **Starting point.** Read CLAUDE.md, the guide and IDEAS.md. IDEAS.md has
   nothing about directories, though the task warned that esbuild needs them;
   so the directory design is from scratch. Started `setup` from
   `programs/gostuff` (the guide's tip), plus the file handlers I expect.
   Fine.
2. **Binary size.** The binary is 11 MiB (others are ≤ 2.4 MiB); `include_bytes!`
   is the only way in, so it lands in git. No guidance on large binaries.

## Getting esbuild to run (5 runs/traces to a passing test)

3. **Run 1 stopped at `ioctl(0, TCGETS)`** with the right suggestion
   (`ioctl_not_a_tty`) and its shortcut note. One line, done. The gostuff
   set covered all of Go's startup: no other stop before esbuild's own work.
4. **Run 2: esbuild printed `Could not resolve "src/main.ts"`, exit 1, and
   0 UNSUPPORTED.** The guide's "When the program prints an error" section
   sent me to `trace`, which showed `openat("/src", O_RDONLY|O_CLOEXEC)` =
   ENOENT. So the UNSUPPORTED mechanism didn't fire: `openat` only reports
   UNSUPPORTED for `O_DIRECTORY`, and Go's `os.Open` on a directory doesn't
   pass it. A plain ENOENT for a path that is a *prefix of existing files*
   would have been a good place for an UNSUPPORTED line ("/src is a
   directory; there are no directories"). Moot now that directories exist.
5. **The trace hid the second path.** `openat#56(-100, 0x2148227656, ...)`
   showed no string: `preview` skips text shorter than 2 bytes, so `"/"`
   was invisible. I had to compute from the addresses that it was the byte
   after `"/src\0"`. Fixed: path arguments now show even one byte.
6. **Designing directories: no IDEAS.md entry, and "How the kernel works"
   doesn't cover the file system** (it covers traps, threads, memory). I had
   to read `fs.rs` and `sys/fs.rs` in full (~750 lines), which was fine:
   both are clear and the module docs state the shortcuts. Knowing Go's
   `os` package (how `os.Open`, `Readdirnames`, `MkdirAll` call into the
   kernel) mattered more than anything in the repo. A short "file system"
   bullet in "How the kernel works" would have saved the reading; I added one.
7. **Two borrow-checker errors** from `match *self.get(fd)? { .. if
   self.file(..) .. }` in `fs.rs`: the guard borrows `self` while the
   scrutinee holds a mutable borrow. Copy the `Fd` out first. Ordinary Rust,
   one rebuild.
8. **Run 4 passed** (exit 0, both files byte-identical), and `--accel` too.
   The threads were barely used: GOMAXPROCS is 1 (one CPU), so esbuild's
   goroutines all ran on one OS thread; the trace shows only `[t1]` doing
   file work, `clone` twice (sysmon + one spare M).
9. **Summary helped with NOTES.md**: every handler with its shortcut note and
   count in one place; "registered but never called" listed the gostuff
   leftovers (`epoll_pwait exit sched_yield tgkill prctl getpid`).

## Library change: directories

10. **Design choice.** Considered (a) implicit directories (a directory
    exists if some file path starts with it) versus (b) directory entries
    in the file table. Chose (b) with parents created on demand: listing,
    `rmdir`, empty directories (`mkdir out` before writing into it) and
    `stat` all fall out naturally, and the old "`/tmp/x` works without
    `/tmp`" behavior stays, so no existing program changed. An open
    directory reuses `Fd::File` (offset = listing position), so `lseek`
    (rewinddir), `close`, `fcntl`, `fstat` and `epoll_ctl` (EPERM) needed
    no changes. "How the kernel works" was enough for the parts it covers
    (handlers never wait, state is in module statics/`Kernel`); for the
    file system I read the source (entry 6).
11. **Testing the feature beyond esbuild.** The task asks for reusable
    library code, but esbuild only exercises the happy path. I added
    directory cases to `programs/edgecases`, whose expected output comes
    from real Linux in a Podman VM (its NOTES.md has the one-liner). That
    worked well: Linux confirmed every errno I guessed (`unlink` of a
    directory is `EISDIR`, not `EPERM`; `getdents64` into a too-small buffer
    is `EINVAL`). Friction: the VM was stopped (`podman machine start`
    first; the NOTES one-liner doesn't say so), and my first version
    printed two results from one `printf` whose argument evaluation order
    is unspecified in C; same binary on both sides so it would have
    passed, but I made it sequential.
12. **zig's malloc asks for the CPU count.** The new edgecases section
    calls `opendir`, the first malloc in that program, so the kernel
    stopped at `sched_getaffinity`. The guide mentions this under "Getting
    a binary" ("asks for CPU count"), and the stop report suggested the
    right handler; one rebuild. I listed it in the new "Directories"
    typical set.
13. **The edgecases test failure was hard to read with `| tail`**: `xtask
    test` prints the whole syscall summary after the diff, so piping
    through `tail -30` showed only the summary and "0 passed". Running it
    with `cargo xtask run edgecases 2>/dev/null | diff expected.txt -`
    showed the diff and then the STOP. Suggestion: `xtask test` could print
    the first differing line (or the STOP line) last, after the summary.

## Did the stop reports, shortcut notes and summary help?

- Yes. The only stop (`ioctl TCGETS`) came with the right handler and its
  shortcut in one line. The summary at exit, with each handler's note, was
  my checklist for NOTES.md, and "registered but never called" showed which
  gostuff-copied handlers this run doesn't use.
- Where they didn't help: a *missing feature* (directories) showed up as a
  plain ENOENT from `openat`, and esbuild turned that into "Could not
  resolve", with 0 UNSUPPORTED. The trace found it at once, but only
  because I knew Go's `os.Open` on a directory doesn't pass `O_DIRECTORY`.

## Counts and verdict

- `cargo xtask run`/`trace` iterations for esbuild: 6 (2 runs to the
  directory error, 1 trace, 1 passing run after the library change, 2
  traces to inspect the file-system calls); edgecases: 2 runs.
- Verdict: the workflow scaled to a real 11 MiB Go tool with little
  friction. The gostuff handler set covered Go's runtime completely; the
  only real work was the file-system feature, which the task's hint
  ("directory support") made easy to anticipate. Without that hint, the
  "Could not resolve" error plus 0 UNSUPPORTED would have been the weakest
  point of the loop: a kernel limitation that looks like a program error.
  Top wishes: (1) UNSUPPORTED-style hints for missing kernel features that
  surface as plain errnos, (2) a file-system bullet in "How the kernel
  works" (added), (3) test failures whose last lines say what failed.

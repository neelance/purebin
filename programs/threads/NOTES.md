# threads

Kernel for `bin/threads`: a static C program (musl pthreads via `zig cc`)
that tests the library's thread support rather than a real application.
Four threads hold values in FP/SIMD registers (v0, v16, v31, both halves,
plus FPCR's rounding mode) and in a `__thread` variable across raw
`sched_yield` syscalls, so every yield switches threads; they also share a
mutex-protected counter, wait on a condition variable, sleep, and are joined.
Then 600 threads are alive at once (each waits until all exist), more
than the kernel's thread table starts with, so it grows.

Checked that it detects breakage: without restoring FP registers on a
switch it reports ~800 lost registers; without restoring `TPIDR_EL0` musl's
stdio prints nothing.

## Shortcuts taken

- `rt_sigprocmask` is ignored (musl blocks signals around `clone`; none are
  ever delivered).
- `mprotect` is ignored: thread stack guard pages are not enforced.
- `munmap` frees the pages' RAM, but the addresses are never reused (604
  thread stacks).
- `ioctl` fails with `ENOTTY` (stdout is not a terminal).

## Things worth knowing

- musl's `pthread_create` passes `CLONE_DETACHED`, which Linux ignores;
  `purebin_posix::thread::clone` accepts it.
- `pthread_join` waits on the thread's `CLONE_CHILD_CLEARTID` word with
  `futex`; `purebin_posix::thread::exit_thread` zeroes and wakes it.
- The program can't run on macOS (raw Linux syscall numbers in inline asm);
  the expected output is fixed by construction.

## Where the binary comes from

`user/threads.c`, built by xtask (needs `zig` and `rustc`).

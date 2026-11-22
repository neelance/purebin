# Friction log: gostuff

Written as I went. Each entry: what I was trying to do, what happened, what
would have helped.

1. **Orientation: the guide says "single core, single thread, no
   interrupts" and nothing else about threads.** Expected (the task warned
   me), but it means the guide had nothing to offer for the core problem.
   To plan thread support I had to read `trap.rs` (how a trap frame is saved
   on the one kernel stack and restored), `syscall.rs` (where a handler's
   result is written to x0), `kernel.rs` (the global `Kernel`), `boot.rs`
   (FP is enabled at EL1/EL0 via CPACR) and `mmu.rs` (eager mapping, bump
   frame allocator, no unmap). All short and readable; the architecture
   notes in `trap.rs` ("from here on the kernel only runs inside traps")
   were the key fact: the kernel stack is empty between traps, so switching
   threads can be done by swapping the saved trap frame.
   *Would have helped:* a short "kernel architecture" section in the guide
   (one kernel stack, trap frame layout, where the result is written), for
   people who need to extend the library rather than just use it.

2. **First runs: Go reserves ~600 MiB of address space at startup.** The
   trace showed `mmap(0, 0x20000000, PROT_NONE, ...)` = `ENOMEM` and Go
   died with "failed to reserve page summary memory". `mmap_anonymous`
   mapped (and zeroed) every page eagerly and refused anything larger than
   free RAM. Go reserves big `PROT_NONE` ranges and maps parts of them later
   with `MAP_FIXED`; its arena index alone is a 32 MiB read/write mapping
   that is barely touched. I made anonymous mappings demand-zero (pages are
   mapped on the first fault, `Ctx::user_bytes` faults them in for
   handlers). Not threads-related, but the first wall any Go program hits.
   The trace made the diagnosis easy: the `ENOMEM` line sat right above Go's
   own fatal error.
   *Would have helped:* the guide's "What the kernel provides" saying
   "anonymous mmap is eager, so reservations count against RAM" would have
   let me predict this from reading alone.

3. **Go asked for 64 address hints first.** Before falling back to
   `mmap(NULL, ...)` Go tries hint addresses like `0x51dfec000000` (above
   the 39-bit address space); our `mmap` ignores hints, Go sees the
   mismatch, `munmap`s and tries the next (each with a `prctl` to name the
   mapping). ~190 wasted syscalls, harmless.
   Noting it because it fills the trace and looks alarming at first.

4. **Building a program crate with plain `cargo build` in its directory
   fails** with `ld: unknown options: -T` (it builds for the host). CLAUDE.md
   says so ("Program crates build only for aarch64-unknown-none-softfloat");
   I forgot. Use `cargo xtask run`. A `.cargo/config.toml` per program crate
   setting the target would make the mistake impossible.

5. **Designing threads: what I had to know that no tool told me.** The stop
   report for `clone` would have walked me one syscall at a time into
   `futex`, `nanosleep`, then (for the timer) `epoll_create1`, `eventfd2`,
   `epoll_ctl`, `epoll_pwait`. But the blocking *semantics* had to be
   designed before the first threaded run, and for that I read Go's runtime
   source (`runtime/sys_linux_arm64.s`, `os_linux.go`, `netpoll_epoll.go`,
   `time.go`; GOROOT is on this Mac, which made it cheap). The key surprise
   was that Go's timers sleep in `epoll_pwait` (the network poller), not in
   `futex` or `nanosleep`, even in a program without any I/O.
   *Would have helped:* the guide's typical sets now list Go's syscalls and
   where timers come from.

6. **Where the library's design made threads awkward** (all solvable, none
   big):
   - Handlers are `fn(ctx, args) -> SysResult`: the result must be known
     when the handler returns. Blocking needed a side channel: the handler
     calls `ctx.block(key, deadline, on_wake)` and returns the *timeout*
     result; a later `wake` overwrites x0 in the saved frame, or rewinds the
     pc by 4 to re-run the syscall (`OnWake::Restart`, used by epoll, which
     must recompute which fds are ready). Workable because the kernel never
     runs nested and its stack is empty between traps; a handler that really
     needs to sleep mid-way (e.g. a blocking read that has copied half its
     data) can't be written this way.
   - `dispatch` writes x0 and then returns into assembly that restores the
     frame. The thread switch had to be bolted on at the very end of
     `dispatch` (swap the frame contents in place). Fine, but it means a
     switch can only happen after a syscall, never after a fault or an IRQ.
   - Global state lives either in `Kernel` (behind the crate-private
     `kernel::get()`) or in per-module `static mut`s; I added two more (thread
     table, epoll table). The thread table can't sit in `Kernel` without
     moving ~27 KiB into `.data` (`Kernel::new()` isn't all zeroes).
   - `Fd` is a `Copy` enum matched exhaustively in four places; adding
     `EventFd` and `Epoll` meant touching `fs.rs`, `sys/fs.rs` and
     `sys/io.rs`. The compiler found every place, so this was easy.
   - Several single-thread assumptions were baked into names and docs:
     `sys::process::exit` registered for `EXIT` ("single-threaded, so `exit`
     also ends the whole program"), `getpid` doubling as `gettid`, and
     `set_tid_address` returning a constant. I split `EXIT` and `GETTID` into
     `sys::thread` and made `set_tid_address` per thread; existing programs
     keep working unchanged.
   - The trace and stop reports assumed one thread. Trace lines now get a
     `[tN]` prefix once a second thread exists, blocking calls print
     `blocks` instead of a meaningless result, and resumption is logged
     (`futex woken = 0x0`, `nanosleep timed out = 0x0`). Without that the
     trace interleaves threads unreadably.

7. **FP/SIMD registers on a soft-float kernel.** The kernel target has no
   FP, so I wasn't sure inline/global asm could even name `q0`. It can, with
   `.arch_extension fp` / `.arch_extension simd` in `global_asm!`. My one
   build error was `stp x1, x2, [x0, #512]` (offset out of range for
   `stp`); the assembler message was clear. No library guidance existed on
   where FP state lives; CLAUDE.md's gotcha ("traps don't save them") was
   the hint that the hardware registers still hold the program's values
   during a trap, so saving them at switch time is enough.

8. **Gostuff passed on the first threaded run.** After demand-zero `mmap`
   and the thread/futex/epoll handlers, the output matched immediately,
   emulated and with `--accel`, and stayed stable over 10 repeated runs.
   That made me suspicious that the FP/TLS save was untested: with
   GOMAXPROCS = 1 every goroutine runs on one OS thread, so gostuff never
   switches threads with live FP state. I added `programs/threads` (musl
   pthreads: FP registers and a `__thread` variable held across raw
   `sched_yield`) and checked it fails when the FP restore or the TPIDR
   restore is removed (799 lost registers / no output).

9. **The new diagnostics paid off on the second program.** musl's
   `pthread_create` passes `CLONE_DETACHED` (ignored by Linux since 2.6).
   My `clone` rejected unknown flags with `UNSUPPORTED: ... clone flags
   0x400000`, and because `pthread_create` then waited for a thread that
   never started, the kernel printed `DEADLOCK: every thread is blocked`
   with the waiting thread's pc (`__timedwait_cp`) instead of hanging QEMU
   forever. One-line fix. Without the deadlock report this would have been
   a silent hang under emulation.

10. **Small things.** `xtask new` refuses nothing but the workspace glob
    `programs/*` means a stray directory without `Cargo.toml` under
    `programs/` breaks every cargo command ("failed to load manifest for
    workspace member"). I hit it by staging the C source in
    `programs/threads-user/` before scaffolding. `xtask new` could accept a
    `--user <dir>` to copy the source in. Also: `trace` output is
    unfiltered and long for Go (~700 syscalls, 114 of them `rt_sigaction`);
    I filtered with `grep -v`. A `--only futex,clone` filter or a
    `--threads` view would help.

## Iterations

`cargo xtask run`/`trace` runs for gostuff until it passed: **6** (2 `run`,
4 `trace`): stop at `sched_getaffinity` → permissive trace showing the
`mmap` `ENOMEM` → trace after demand-zero `mmap` (stopped at `clone`) →
first threaded run, correct output → two traces to check scheduling and
counts. Plus 6 runs for `programs/threads` (2 of them deliberate mutants).

## Verdict

The guide's loop (run → stop report → handler) works for Go too, but it
gets you only the syscall *names*; the hard part was designing blocking,
which no report can tell you, and for which I read the library's trap and
dispatch code and Go's runtime source. The library was small and clear
enough that adding threads took ~1,000 added lines, many of them doc
comments (thread table and switching ~430, clone/futex/sleep handlers,
eventfd/epoll, demand-zero mmap), without restructuring anything. Biggest risks left: no preemption (a busy-waiting
program hangs, though the deadlock report doesn't catch that case), and no
signal delivery (a Go program that relies on a nil-pointer panic, i.e.
SIGSEGV → panic, would crash with a fault report instead of recovering).

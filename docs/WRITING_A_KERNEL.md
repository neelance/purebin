# Writing a kernel for a program

You have a static AArch64 Linux binary and want it to run on its own tiny
kernel. You don't implement Linux; you implement exactly the syscalls this
binary makes, with whatever shortcuts are safe for it.

## The loop

```bash
cargo xtask new <name> path/to/binary   # scaffolds programs/<name>/
cargo xtask run <name>                  # stops at the first missing syscall
# add the handler it suggests to programs/<name>/src/main.rs, run again, repeat
```

Tip: start `setup` from the closest existing program's `src/main.rs` (C,
Rust, file reading, SQLite...) instead of from empty; it saves several runs.

A stop looks like this:

```
[kernel] STOP: unimplemented syscall mmap#222(0x0, 0x1f000, 0x3, 0x22, -1, 0x0)
[kernel]   at pc 0x1016bc0 <mmap+0xa0>, lr(x30) 0x1016550 <heap.PageAllocator.map+0xbc>
[kernel]   ready-made handler: k.syscall(nr::MMAP, sys::mem::mmap_anonymous);
```

- `name#number(args)` shows only the syscall's real arguments. Paths and
  `write` buffers are shown in quotes; other pointers are shown as addresses.
- `xtask` adds `<function+offset>` to addresses using the binary's symbol
  table (Rust names are demangled). `lr` is usually the caller of the libc
  wrapper: it tells you *why* the program makes this call. Keep symbols in
  binaries (strip debug info only).
- **Output may be missing at a stop.** stdout is never a terminal here, so
  libc buffers it: lines the program printed but hadn't flushed yet are lost
  when the kernel stops. That doesn't mean your handlers are wrong. Use
  `cargo xtask trace <name>` to see the actual `write` calls.

### When the program prints an error instead of stopping

A handler that *exists* can still return an error, and the program may
report it in its own words (SQLite: "disk I/O error", a C tool: "Invalid
argument"). Two things to check:

1. `[kernel] UNSUPPORTED: ...` lines on stderr. Ready-made handlers print one
   when the program asks for something they deliberately don't do (e.g. an
   unknown `fcntl` command, opening a directory). The line shows the
   call and the call site; write a custom handler for that case.
2. Otherwise run `cargo xtask trace <name>` and look for negative results
   (`= -22 (EINVAL)`) just before the error appears.

When the output is right, record it and run the test:

```bash
# programs/<name>/expected.txt   exact stdout
# programs/<name>/expected_exit  exit code, if not 0
cargo xtask test <name>
```

`cargo xtask trace <name>` logs every syscall with its result. Use it to
see what the program does before and after a problem. Traces of big
runtimes are long (Go: ~700 calls); `--only=futex,clone,epoll_pwait` keeps
just those syscalls' lines (including their `woken`/`timed out` lines) and
everything that isn't a trace line.

### Checking files the program writes

Files live in the guest's RAM, so the host can't see them, unless the kernel
exports them. Add one line per file to `setup`:

```rust
k.export("/out/report.txt");
```

At exit the kernel tells the host where each exported file is in memory (as
it is then; "didn't exist" if the program never created it or deleted it),
and xtask copies the bytes straight out of guest RAM through QEMU's control
socket (QMP `pmemsave`). That is fast: a 100 MiB file takes about half a
second, emulated or with `--accel`.

- `cargo xtask run`/`trace`/`test` save them under
  `target/purebin-files/<name>/` (e.g. `target/purebin-files/files/out/report.txt`).
- `cargo xtask test` compares every file in `programs/<name>/expected_files/`
  with the export at the same path (`expected_files/out/report.txt` ↔
  `/out/report.txt`), byte for byte, and fails on a difference, a missing
  `k.export`, or a file the program didn't create.
- A kernel with exports doesn't power off by itself: it waits for xtask to
  copy the files and quit QEMU. Run it through `cargo xtask`, not plain QEMU.

### The syscall summary

Every run ends with a summary on stderr: each syscall the program made, how
often, and which handler answered it, i.e. which shortcuts the result
depends on.

```
[kernel] syscall summary: 192 calls of 19 kinds, 0 UNSUPPORTED
[kernel]   fcntl                  43  sys::io::fcntl
[kernel]   munmap                 24  sys::ignore
[kernel]   ...
[kernel]   registered but never called: lseek write readv
```

Use it to write NOTES.md (every handler listed is a behavior the program
relies on) and to spot handlers you registered but this run doesn't need.
"Never called" doesn't mean "never needed": error paths or other inputs may
use them.

## The setup function

```rust
purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello"]); // ELF and argv
    k.env(&["HOME=/"]);                                     // optional
    k.file("/data/in.txt", include_bytes!("../files/in.txt")); // optional
    k.stdin(include_bytes!("../files/input.txt"));          // optional (or b"...")
    k.syscall(nr::WRITE, sys::io::write);                    // ready-made
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
    k.syscall(nr::MUNMAP, sys::ignore);                      // shortcut: returns 0
    k.syscall(nr::IOCTL, |_ctx, _args| Err(Errno::ENOTTY));  // custom closure
    k.syscall(nr::UMASK, my_umask);                          // custom fn (below)
}

purebin::handler! {
    /// `umask(mask)`: shortcut, every file is 0644 so the mask never matters.
    fn my_umask(_ctx, _mask: u32) -> SysResult {
        Ok(0o022)
    }
}
```

- `nr::*` has every AArch64 syscall number.
- One line per syscall. To replace a ready-made handler, change the function
  on its line; a later `k.syscall` for the same number also replaces it.
- Ready-made handlers live in `purebin/src/sys/`; each documents its shortcuts.
- Custom handlers, three forms:
  - **`handler!` (preferred):** declare typed arguments, taken from x0, x1, ...
    in order; trailing ones you don't need can be left out. Types: `u64`,
    `usize`, `i64`, `u32`, `i32`, `FdNum` (a file descriptor; `.raw()` for
    `ctx.fs()`), `UserPtr<T>` (a checked pointer: `.read(ctx)`,
    `.write(ctx, v)`, `.add(n)`, `.is_null()`; for `UserPtr<u8>` also
    `.bytes(ctx, len)`, `.bytes_mut(ctx, len)`, `.cstr(ctx, max)`). See
    `purebin/src/args.rs`, and `purebin/src/sys/` for many examples.
  - A plain `fn(ctx: &mut Ctx, args: [u64; 6]) -> SysResult` (args = x0..x5).
  - A closure `|ctx, args| ...` for one-liners. It must not capture variables
    (compile error).
- Return `Ok(value)` or `Err(Errno::...)`; the program sees `-errno`. Named
  constants (`Errno::ENOENT`, `EBADF`, `EINVAL`, `ERANGE`, `ENOSYS`, ...) are
  in `purebin/src/syscall.rs`; for any other, use `Errno(n)` with the Linux number.
- Return values follow the *raw* syscall, not the libc wrapper (e.g. raw
  `getcwd` returns the length including the NUL, not a pointer).
- `Ctx` reads and writes program memory safely: `user_bytes`, `user_bytes_mut`,
  `user_cstr`, `read_user::<T>`, `write_user`. All return `EFAULT` for
  unmapped addresses.
- `ctx.fs()` is the file system and fd table: `get(fd)` (the open
  descriptor, or `EBADF`, so `ctx.fs().get(fd)?;` validates an fd),
  `read`, `write`, `close`, `alloc`, `lookup(path)`. `ctx.process()` has the
  load address, program break and mmap cursor.
- `k.permissive()` makes every missing syscall return `-ENOSYS` (logged)
  instead of stopping. Useful to see how far a program gets; don't ship it.

## Ready-made handlers

| Syscall(s) | Handler | Shortcut |
|---|---|---|
| `WRITE`, `WRITEV`, `PWRITE64` | `sys::io::write`, `writev`, `pwrite64` | fd 1 → stdout, fd 2 → stderr, or a file opened for writing; a bad later `writev` buffer gives a short count; `pwrite` on `O_APPEND` appends (as Linux) |
| `READ`, `READV`, `PREAD64` | `sys::io::read`, `readv`, `pread64` | stdin (`k.stdin`) and files |
| `LSEEK`, `CLOSE` | `sys::io::lseek`, `sys::io::close` | |
| `OPENAT` | `sys::fs::openat` | read/write, `O_CREAT`/`O_EXCL`/`O_TRUNC`/`O_APPEND`; no directories |
| `FSTAT`, `NEWFSTATAT` | `sys::fs::fstat`, `sys::fs::newfstatat` | files are mode 0644, owned by root |
| `FTRUNCATE`, `TRUNCATE` | `sys::fs::ftruncate`, `sys::fs::truncate` | |
| `UNLINKAT`, `RENAMEAT`, `RENAMEAT2` | `sys::fs::unlinkat`, `sys::fs::renameat` | unlinked files live on while open; removing directories UNSUPPORTED |
| `FSYNC`, `FDATASYNC` | `sys::fs::fsync` | nothing to flush (files are in RAM) |
| `FCHOWN`, `FCHMOD` / `FCHOWNAT`, `FCHMODAT` | `sys::fs::fchown_fchmod_ignore` / `fchownat_fchmodat_ignore` | do nothing (all files root's, 0644) |
| `FCNTL` | `sys::io::fcntl` | single process: close-on-exec moot, locks always granted; `F_SETFL` toggles `O_APPEND`; other commands UNSUPPORTED |
| `FACCESSAT`, `FACCESSAT2` | `sys::fs::faccessat` | existing files readable and writable; exec → `EACCES` |
| `IOCTL` | `sys::io::ioctl_not_a_tty` | every ioctl fails with `ENOTTY` |
| `BRK` | `sys::mem::brk` | grows up to 64 MiB past the image; shrinking zeroes the released pages |
| `MMAP` | `sys::mem::mmap_anonymous` | anonymous only, demand-zero (pages mapped on first touch); file mappings fail with `ENODEV`; address hints ignored; `MAP_FIXED_NOREPLACE` → `EEXIST` if in use |
| `MREMAP` | `sys::mem::mremap_copy` | grow = new region + copy (old one kept); shrink = same address |
| `MUNMAP`, `MPROTECT`, `MADVISE`, ... | `sys::ignore` | does nothing, returns 0 |
| `EXIT_GROUP` | `sys::process::exit` | ends the kernel with the status (also fine for `EXIT` without threads) |
| `EXIT` | `sys::thread::exit_thread` | ends the calling thread; the last one ends the program |
| `SET_TID_ADDRESS` | `sys::process::set_tid_address` | returns the thread id; the address is cleared and woken at thread exit |
| `GETPID` | `sys::process::getpid` | returns 1 |
| `GETTID` | `sys::thread::gettid` | the calling thread's id (main thread: 1) |
| `CLONE` | `sys::thread::clone` | threads only (`CLONE_VM \| CLONE_THREAD`); no `fork` |
| `FUTEX` | `sys::thread::futex` | `WAIT`, `WAIT_BITSET` (absolute timeout), `WAKE`, `WAKE_BITSET`, `REQUEUE`, `CMP_REQUEUE` (musl's condvar broadcast); others UNSUPPORTED |
| `NANOSLEEP` | `sys::thread::nanosleep` | blocks the thread; others run meanwhile |
| `SCHED_YIELD` | `sys::thread::sched_yield` | switches to the next runnable thread |
| `TGKILL`, `TKILL` | `sys::thread::tgkill_drop_sigurg` | drops `SIGURG` (Go's preemption request); other signals UNSUPPORTED |
| `EVENTFD2`, `EPOLL_CREATE1`, `EPOLL_CTL`, `EPOLL_PWAIT` | `sys::poll::*` | eventfds (non-blocking only) and epoll; a waiting thread sleeps until an eventfd write or its timeout; regular files can't be watched (`EPERM`, as Linux) |
| `PRLIMIT64` | `sys::process::prlimit64` | everything unlimited except `RLIMIT_NOFILE` (= fd table size); setting does nothing |
| `GETUID`, `GETEUID`, `GETGID`, `GETEGID` | `sys::process::getuid_root` | returns 0 (root) |
| `UNAME` | `sys::process::uname` | `Linux purebin 6.1.0-purebin #1 aarch64` |
| `GETCWD` | `sys::fs::getcwd` | always `/` |
| `SCHED_GETAFFINITY` | `sys::process::sched_getaffinity_one_cpu` | one CPU |
| `PPOLL` | `sys::io::ppoll_none_ready` | every fd valid, none ready, never blocks |
| `RT_SIGACTION`, `RT_SIGPROCMASK`, `SIGALTSTACK` | `sys::signal::*_ignore` | signals are never delivered |
| `CLOCK_GETTIME` | `sys::time::clock_gettime` | wall clock starts at 2026-01-01 at boot |
| `GETRANDOM` | `sys::random::getrandom_deterministic` | same bytes every run |

Typical sets (see `programs/*/src/main.rs`):

- **Static musl C:** `SET_TID_ADDRESS`, `IOCTL`, `WRITEV`, `EXIT_GROUP`, plus
  `BRK`/`MMAP`/`MUNMAP` if it allocates.
- **Reading files (musl stdio):** `OPENAT`, `READ`, `READV`, `LSEEK`, `CLOSE`.
- **Writing files (musl):** `OPENAT`, `WRITE`, `READ`, `LSEEK`, `CLOSE`,
  plus what the program does to them: `PWRITE64`/`PREAD64`, `FTRUNCATE`,
  `NEWFSTATAT`, `RENAMEAT`, `UNLINKAT`; stdio's `fopen("a")` adds `FCNTL`
  (see `programs/files`).
- **SQLite-style database (read-only file):** C set plus `OPENAT`,
  `FACCESSAT`, `FSTAT`, `NEWFSTATAT`, `FCNTL` (locks), `PREAD64`, `READ`,
  `READV`, `LSEEK`, `CLOSE`, `GETPID`, `GETUID`, `GETEUID`, `CLOCK_GETTIME`,
  `RT_SIGACTION`, `RT_SIGPROCMASK` (see `programs/sqlite3`). Writing a
  database adds `PWRITE64`, `FSYNC`, `UNLINKAT` (the journal), `FCHOWN` and
  `MREMAP` (see `programs/sqlite3-rw`).
- **System identity:** `UNAME`, `GETCWD`, `GETPID`, `GETUID`/`GETGID`;
  `localtime` also needs `OPENAT` (see Time below).
- **Rust std (musl):** `SET_TID_ADDRESS`, `PPOLL`, `RT_SIGACTION`,
  `RT_SIGPROCMASK`, `SIGALTSTACK`, `BRK`, `MMAP`, `MUNMAP`, `MPROTECT`,
  `WRITE`, `EXIT_GROUP`; `GETRANDOM` for HashMap, `CLOCK_GETTIME` for
  `Instant`, `GETTID` if it panics. Reading files adds `OPENAT`, `FCNTL`
  (musl's `open` sets `FD_CLOEXEC`), `FSTAT` (`fs::read` size hint),
  `NEWFSTATAT` (`fs::metadata`), `READ`, `CLOSE`.
- **Threads (musl pthreads):** C set plus `MMAP`, `MPROTECT` (guard page),
  `MUNMAP`, `RT_SIGPROCMASK`, `CLONE`, `FUTEX`, `EXIT` (→
  `sys::thread::exit_thread`, not `sys::process::exit`), plus `NANOSLEEP`/
  `SCHED_YIELD` if the program sleeps or yields (see `programs/threads`).
- **Go (static, `CGO_ENABLED=0`):** `SCHED_GETAFFINITY`, `OPENAT`, `READ`,
  `CLOSE`, `FCNTL`, `PRLIMIT64`, `MMAP`, `MUNMAP`, `MADVISE`, `PRCTL` (both
  `sys::ignore`), `RT_SIGACTION`, `RT_SIGPROCMASK`, `SIGALTSTACK`, `CLONE`,
  `GETTID`, `FUTEX`, `NANOSLEEP`, `CLOCK_GETTIME`, `WRITE`, `EXIT_GROUP`;
  timers (`time.Sleep`, `time.After`) add `EPOLL_CREATE1`, `EVENTFD2`,
  `EPOLL_CTL`, `EPOLL_PWAIT`; under contention or preemption also
  `SCHED_YIELD`, `TGKILL`, `GETPID`, `EXIT` (see `programs/gostuff`).
  The trace starts with ~190 `mmap`/`prctl`/`munmap` calls: Go tries 64
  address hints above our 39-bit address space, sees each ignored, and
  falls back. Harmless.

If a handler would be useful to other programs, add it to the library:

1. a documented `pub fn` in `purebin/src/sys/`, written with `handler!` like
   the existing ones (say what shortcut it takes),
2. an entry in the `ALL` list in `sys/mod.rs`, so stop reports suggest it,
3. a row in the table above (and a line in the typical sets, if it belongs to one),
4. for cases it deliberately doesn't handle (a kernel limitation, not a
   program mistake): `return Err(ctx.unsupported(Errno::EINVAL, format_args!("...")))`,
   so the refusal shows up as an `UNSUPPORTED` line instead of a silent error.

## Getting a binary

- C: `zig cc -target aarch64-linux-musl -static -O2 -o out prog.c`, then
  `llvm-objcopy --strip-debug out` (see `programs/hello-c/user/build.sh`).
  Note: zig's musl uses Zig's allocator for malloc (mmap only, asks for CPU count).
- Rust: a standalone Cargo project in `user/` with its own `[workspace]`,
  `target = "aarch64-unknown-linux-musl"` and `linker = "rust-lld"` in
  `user/.cargo/config.toml` (see `programs/hello-rust/user/`).
- Assembly: see `programs/hello-asm/user/build.sh`.
- Existing C projects: see `programs/lua/user/build.sh` (download with a
  pinned SHA-256, build with zig).
- Keep the source and build script in `programs/<name>/user/`; data files
  the program reads go in `programs/<name>/files/`.
- Don't stage anything in a new directory under `programs/` before
  `xtask new`: every directory there must be a crate, or all cargo commands
  fail with "failed to load manifest for workspace member".

## Choosing a shortcut

Prefer the smallest behavior that keeps *this* program correct:

- A syscall whose result the program ignores: return `Ok(0)`.
- A query with a fixed answer (uid, terminal size, clock): return a constant.
- Something the program can live without (signals, `madvise`): `Ok(0)`, or an
  error the program handles (check with `trace`).
- Anything the output depends on: implement it properly.

Write every shortcut down in `programs/<name>/NOTES.md`, so a later change
to the binary doesn't silently break an assumption.

## Exit codes

| Code | Meaning |
|---|---|
| program's own | the program called `exit`/`exit_group` |
| 101 | kernel panic or kernel fault (bug in the kernel or a handler) |
| 102 | STOP: unimplemented syscall |
| 103 | DEADLOCK: every thread is blocked without a timeout (see Threads) |
| 132 / 133 / 135 / 139 | program crashed: illegal instruction / BRK / bus error / segfault (like a shell's 128 + signal) |

A crash prints the decoded fault (e.g. "data abort (write), translation fault
at level 2 (address not mapped)"), the fault address, pc (with function name),
sp and all registers. To see the instructions:
`llvm-objdump -d --start-address=<pc> bin/<file>` (llvm-objdump ships in
`$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## What the kernel provides

- The ELF's `PT_LOAD` segments mapped and copied in (static or static-pie;
  static-pie loads at `0x10_0000_0000`). Shortcut: all pages are RWX.
- A 1 MiB stack at the top of the 39-bit address space (`k.stack_size(..)`),
  with argc/argv/envp/auxv as Linux lays them out. Shortcut: `AT_RANDOM` is
  fixed, so runs are reproducible.
- `ctx.process()` has the load bias, entry, end of the image (the initial
  program break) and the stack bottom.
- Files live in kernel RAM. `k.file(path, data)` adds one with initial
  contents (copied to RAM on its first write); programs can create, write,
  truncate, rename and unlink files. There are no directories: any path can
  be created (`/tmp/x` without a `/tmp`), and relative paths resolve against
  `/`. Shortcuts: memory is never freed, every file is 0644 and root's, and
  all files together share the 128 MiB of RAM (running out gives `ENOSPC`
  with an UNSUPPORTED line). `k.stdin(data)` is what fd 0 reads. Handlers
  can use `ctx.fs()` (see `purebin/src/fs.rs`) for custom behavior, e.g. a
  fake `/proc` file.
- Written files are not visible on the host; check them from the program's
  own output (e.g. print them back, or `PRAGMA integrity_check`).
- Time: the wall clock is 2026-01-01 00:00:00 UTC plus uptime
  (`sys::time::clock_gettime`), so a program that prints the date or time to
  the minute gives the same output every run. There is no time zone: musl
  reads `TZ`, then opens `/etc/localtime`; with neither (`openat` → `ENOENT`),
  local time is UTC. Set `k.env(&["TZ=..."])` if the program needs another zone.
- Anonymous `mmap` is demand-zero: it only reserves address space, and a
  page gets RAM when first touched (by the program, or by a handler through
  `Ctx::user_bytes`). Go reserves ~600 MiB of address space at startup; this
  makes that free. The program break (`brk`) is mapped eagerly.
- Single core, no interrupts. 128 MiB RAM, never freed. Threads: see below.

## Threads

Programs that call `clone` (Go's runtime always does, pthreads programs
when they create a thread) get real threads on the one CPU, from the
library (`purebin/src/thread.rs`, handlers in `sys::thread` and `sys::poll`):

- **Cooperative.** A thread runs until it blocks (`futex` wait, `nanosleep`,
  `epoll_pwait`), yields (`sched_yield`) or exits; then the next runnable
  thread runs (round-robin). No timer interrupts, so no preemption: a thread
  that spins in user space waiting for another, without any syscall, hangs.
  Runtimes spin briefly and then make a syscall, so they are fine.
- Each thread keeps its own registers, FP/SIMD registers and `TPIDR_EL0`
  (TLS). Thread ids: main thread 1 (= pid), then 2, 3, ...; at most 32 alive.
- When every thread is blocked, the CPU waits for the earliest timeout. If no
  thread has a timeout, the kernel prints `DEADLOCK` with each thread's wait
  (syscall, key, pc, lr) and exits with 103.
- `trace` prefixes lines with the thread (`[t2] futex#98(...) blocks`) and
  logs when a blocked thread continues (`[t2] futex woken = 0x0`,
  `nanosleep timed out = 0x0`).
- Signals are still never delivered (see `tgkill_drop_sigurg`).

### Blocking in your own handler

A handler never waits itself. It asks to be blocked after it returns:

```rust
use purebin::thread::{self, OnWake};

// Sleep until thread::wake(key, n) or the deadline (ns since boot,
// sys::time::uptime_ns()). Other threads run meanwhile.
ctx.block(key, Some(deadline), OnWake::Return(0)); // woken: syscall returns 0
return Err(Errno::ETIMEDOUT);                       // timed out: this result

ctx.block(key, None, OnWake::Restart); // woken: the syscall runs again from scratch
                                      // (if it blocks again, the first deadline still holds)
thread::wake(key, 1);                 // in another handler: wake one waiter (FIFO)
ctx.yield_now();                      // let other threads run first
ctx.tid();                            // calling thread's id
```

Keys are `u64`s: a futex uses its user address; kernel objects use the
address of something in the kernel (never a user address), e.g.
`fs::ready_key()`, which every eventfd write wakes and `epoll_pwait` waits on.

## How the kernel works (for library changes)

Enough to change the library itself, e.g. to add a kernel feature:

- **One kernel stack, used only inside traps.** After boot, the kernel runs
  only when the program traps (syscall, fault). `trap.rs` saves the
  program's general registers, `sp`, `pc` and `pstate` in a `TrapFrame` on
  that stack, calls Rust, and restores the frame on return. Between traps
  the kernel stack is empty, and nothing in the kernel waits.
- **FP/SIMD registers are not saved by traps.** The kernel is soft-float, so
  they keep the program's values through every trap. Only thread switches
  save and restore them (`thread.rs`).
- **Syscalls:** `syscall::dispatch` looks up the handler by number, calls it
  with a `Ctx` (which wraps the frame) and the six argument registers, logs
  it if tracing, writes the result to `x0`, then calls
  `thread::schedule_if_needed`, which may swap the frame for another
  thread's. So a handler's result must be known when it returns; to wait,
  it calls `ctx.block(...)` (see Threads).
- **Faults from the program:** a translation fault in a demand-zero region
  maps a page and retries (`mmu::fault_in`); anything else is reported and
  ends the kernel. Kernel faults and panics exit with 101.
- **Memory:** one address space (TTBR0) for kernel and program; RAM is
  identity-mapped for the kernel. Physical frames come from a bump allocator
  and are never freed (`mmu.rs`). The kernel reads program memory directly
  through user addresses after checking them (`Ctx::user_bytes`, which also
  faults in demand-zero pages).
- **State:** the `Kernel` built by `setup` (handlers, files, process info)
  plus a few module statics (thread table, epoll table, demand-zero
  regions). Single core and no interrupts, so nothing runs concurrently.
- **Exit:** `purebin::exit` prints the summary, announces exported files,
  writes the exit marker to the second UART and powers off (`console.rs`).


## Output channels

- Program fd 1 → QEMU stdout (what `test` compares).
- Program fd 2 and `[kernel]` lines → QEMU stderr.
- Add `--accel` to `run`, `trace` or `test` to use the Mac's hypervisor
  instead of CPU emulation (much faster for compute-heavy programs; same
  results).
